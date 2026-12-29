/** A device control, never a general tunnel for plugin calls. Admission
 * carries only a method name. Parameters follow on this channel alone,
 * and a write is irrevocable once its end marker was sent. */
import { CONTROL_ANSWER_BYTES, CONTROL_ARGUMENT_BYTES } from '@jush-ai/protocol'
import type { DeviceScope, PluginCallOptions } from '@jush-ai/web-ui/plugins/page'
import { z } from 'zod'
import { ApiError, apiRequest, readSizedResponse, REQUEST_TIMEOUT_MS, writeHeaders } from '../api/client'
import { controlReplySchema, openedSchema, type WriteEnd } from '../api/generated/web-api'
import { bindingOn, directRouteOn, type DirectRoute } from '.'
import { bytesToEnd, eitherPath } from './operations'
import { ChannelFailed, openOn } from './peer'

export async function windowControl(
  plugin: string,
  method: string,
  params: object,
  on: DeviceScope,
  kind: 'looks' | 'operates',
  path: string,
  options?: PluginCallOptions,
): Promise<unknown> {
  const { conversation, device } = on
  const id = device ?? bindingOn(conversation, null)?.device.id
  if (!id)
    throw new ApiError(409, 'device_not_found', 'The device is no longer available')
  const deadline = AbortSignal.timeout(options?.timeoutMs ?? REQUEST_TIMEOUT_MS)
  const signal = options?.signal ? AbortSignal.any([options.signal, deadline]) : deadline
  const write = kind === 'operates'
  const body = JSON.stringify(params)
  const bytes = new TextEncoder().encode(body)
  function routeOf(): DirectRoute | null {
    if (bytes.length > CONTROL_ARGUMENT_BYTES)
      return null
    const route = directRouteOn(conversation, device)
    if (!route || route.deviceId !== id)
      return null
    const current = () => {
      const target = bindingOn(conversation, device)?.device
      return route.current() && !!target && !target.restricted && target.route !== 'server'
    }
    return current() ? { ...route, current } : null
  }
  const relay = async () => {
    signal.throwIfAborted()
    const headers = write ? await writeHeaders(id, signal) : {}
    const response = await apiRequest(path, {
      body, headers: { 'Content-Type': 'application/json', ...headers }, method: 'POST', signal,
      timeoutMs: options?.timeoutMs, waits: !write, redirect: 'error',
    })
    return await readSizedResponse(response, z.unknown())
  }
  try {
    const answer = await eitherPath(routeOf, async (peer, route, sent) => {
      const control = { conversation, plugin, method, primary: device === null }
      const channel = await openOn(peer, route, { op: 'control', control }, openedSchema, true, signal)
      try {
        const opened = await channel.answer()
        if (!opened.ok)
          throw new ChannelFailed('The device did not admit the control')
        signal.throwIfAborted()
        await channel.sendBytes(bytes)
        signal.throwIfAborted()
        const end: WriteEnd = { end: true }
        await channel.sendText(JSON.stringify(end))
        if (write)
          sent()
        const first = await channel.next()
        if (first?.kind !== 'text')
          throw new ChannelFailed('The control ended without a result')
        const reply = controlReplySchema.safeParse(parse(first.text))
        if (!reply.success)
          throw new ChannelFailed('The control did not return a valid result')
        const result = reply.data
        if (result.kind === 'refused')
          throw new ApiError(409, 'plugin_refused', result.message, result.reason)
        if (result.kind === 'failed')
          throw new ApiError(500, 'plugin_failed', 'The control failed')
        if (result.length > CONTROL_ANSWER_BYTES)
          throw new ChannelFailed('The control exceeded its answer limit')
        const output = await bytesToEnd(() => channel.next(), result.length)
        signal.throwIfAborted()
        return { value: parse(output), bytes: output.length }
      } catch (error) {
        signal.throwIfAborted()
        throw error
      } finally {
        channel.close()
      }
    }, relay, 'plugin', (answer) => answer.bytes)
    return answer.value
  } catch (error) {
    signal.throwIfAborted()
    throw error
  }
}

function parse(value: string | Uint8Array<ArrayBuffer>): unknown {
  try {
    return JSON.parse(typeof value === 'string' ? value : new TextDecoder('utf-8', { fatal: true }).decode(value))
  } catch {
    throw new ChannelFailed('The control returned unreadable JSON')
  }
}
