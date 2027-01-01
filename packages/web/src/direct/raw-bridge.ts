/** Only the originating page can offer a peer. The worker owns the HTTP
 * response and offset. This side holds one live binding and passes back
 * only bytes actually consumed, as credit to the file channel. */
import { watch } from 'vue'
import { z } from 'zod'
import { DIRECT_MESSAGE_BYTES, DIRECT_QUEUE_BYTES, TRANSFER_IDLE_MS } from '@jush-ai/protocol'
import { readOpenedSchema, readProofSchema, type ReadOpened } from '../api/generated/web-api'
import { directRouteOn, type DirectRoute } from '.'
import { blobRoute, gitRoute, rawRoute } from './routes'
import { directBody } from './operations'
import { blobWindow, copyPeers } from './blobs'
import { PictureRead } from './local'
import { ChannelFailed, failureReason, openOn, type DirectPeer, type OperationChannel } from './peer'
import { contentHeaders, rangeAnswer, rangeBytes, rangeHeaders, rangeStatus, rawAnswer, rawFileHeaders, type RawRequest } from './raw'
import type { RelayReason } from './traffic'

const requestSchema = z.object({
  type: z.literal('jush-direct-raw'),
  url: z.string(),
  range: z.string().nullable(),
  ifNoneMatch: z.string().nullable(),
  transfer: z.literal(true),
  cachedWindows: z.boolean().optional(),
  windows: z.object({ action: z.boolean(), end: z.int().positive().optional() }).optional(),
  head: z.boolean().optional(),
  device: z.string().optional(),
  resume: z.object({ device: z.string(), proof: readProofSchema }).optional(),
})
type RequestOfPage = z.infer<typeof requestSchema>

// Only the identity of an offer crosses the port, not a peer's addresses.
const peers = new WeakMap<DirectPeer, number>()
let nextPeer = 0
function numberOf(peer: DirectPeer): number {
  if (!peers.has(peer))
    peers.set(peer, ++nextPeer)
  return peers.get(peer)!
}

/** A one-shot offer, not repeated polling of the page by a slow reader.
 * The lease also reclaims the watch if the worker disappears. */
function offer(url: URL, device: string | undefined, after: string | null | undefined, port: MessagePort): void {
  const blob = blobRoute(url.pathname)
  const target = rawRoute(url.pathname)
  const ready = () => {
    if (blob)
      return Array.from(copyPeers(blob), numberOf).join(',')
    const route = target && directRouteOn(target.conversation, target.device)
    const peer = route && (!device || route.deviceId === device) && route.device.current()
    return peer ? String(numberOf(peer)) : ''
  }
  const close = () => {
    clearTimeout(timer)
    stop()
    port.close()
  }
  const timer = setTimeout(() => {
    port.postMessage({ type: 'expired' })
    close()
  }, TRANSFER_IDLE_MS)
  const publish = (value: string, changed: boolean) => {
    if (!value) {
      after = undefined
    } else if (value !== after) {
      port.postMessage({ type: 'ready', peers: value, changed })
      close()
    }
  }
  const stop = watch(ready, (value) => publish(value, true))
  port.onmessage = close
  // A stalled read needs a change, not the current choice again.
  if (after !== null)
    publish(ready(), false)
}

/** Answers only the worker that controls this signed-in page. Older
 * workers don't expect progress messages. Let them use the relay. */
export function answerRawRequests(container: ServiceWorkerContainer): void {
  container.addEventListener('message', (event: MessageEvent) => {
    const data = event.data
    const port = event.ports[0]
    if (!port || (data?.type !== 'jush-direct-raw' && data?.type !== 'jush-follow-read'))
      return
    const url = typeof data.url === 'string' && URL.canParse(data.url) ? new URL(data.url) : null
    if (container.controller && event.source === container.controller && url?.origin === location.origin && !location.pathname.startsWith('/s/')) {
      if (data.type === 'jush-follow-read')
        return offer(url, data.device, data.after, port)
      const request = requestSchema.safeParse(data)
      if (request.success) {
        void serve(url, request.data, port)
        return
      }
    }
    port.postMessage({ type: 'network', reason: 'unsupported' })
    port.close()
  })
  container.startMessages()
}

async function serve(url: URL, request: RequestOfPage, port: MessagePort): Promise<void> {
  const reading = new AbortController()
  const { signal } = reading
  port.onmessage = () => reading.abort()
  port.onmessageerror = () => reading.abort()
  const progress = () => port.postMessage({ type: 'progress' })
  const network = (reason: RelayReason, device?: string) => {
    if (!signal.aborted)
      port.postMessage({ type: 'network', reason, device })
    port.close()
  }
  if (blobRoute(url.pathname)) {
    const windows = request.windows && new PictureRead(request.windows.action, request.windows.end)
    let idle: ReturnType<typeof setTimeout> | undefined
    signal.addEventListener('abort', () => {
      clearTimeout(idle)
      windows?.close()
      port.close()
    }, { once: true })
    const pull = async (range: string | null) => {
      clearTimeout(idle)
      idle = undefined
      port.onmessage = () => reading.abort()
      let why: RelayReason = 'no_copy'
      try {
        const answer = await blobWindow(url, range, signal, progress, (reason) => { why = reason }, windows)
        if (signal.aborted)
          return
        if (!answer)
          return port.postMessage({ type: 'network', reason: why })
        // Older workers treat a cache hit as the end of the response. They
        // can consume partial hits as ordinary direct windows.
        if (!request.cachedWindows && answer.bytes.length < Number(answer.headers['content-length']))
          answer.cached = false
        const { next, ...part } = answer
        port.postMessage({ type: 'window', ...part, more: !!next }, [answer.bytes.buffer])
        if (!next)
          return
        // Only the gap between pulls is idle. A progressing window can
        // take longer than the lease, and a worker can go away altogether.
        idle = setTimeout(() => {
          port.postMessage({ type: 'failed', reason: 'stalled' })
          reading.abort()
        }, TRANSFER_IDLE_MS)
        port.onmessage = ({ data }) => {
          if (data?.type === 'pull' && data.range === next)
            return void pull(next)
          if (data?.type !== 'cancel')
            port.postMessage({ type: 'failed', reason: 'failed' })
          reading.abort()
        }
      } catch (error) {
        if (!signal.aborted)
          port.postMessage({ type: 'network', reason: failureReason(error) })
      } finally {
        if (idle === undefined)
          reading.abort()
      }
    }
    return pull(request.range)
  }
  const git = gitRoute(url.pathname)
  const target = git ? { conversation: git, device: null } : rawRoute(url.pathname)
  const path = url.searchParams.get('path')
  const route = target && directRouteOn(target.conversation, target.device)
  if (!route || !path)
    return network('unavailable')
  const expected = request.resume?.device ?? request.device
  if (expected && expected !== route.deviceId)
    return network('changed')
  const peer = route.device.current()
  if (!peer)
    return network(route.device.relayReason(), route.deviceId)
  const raw: RawRequest = {
    path, version: url.searchParams.get('version'), download: url.searchParams.get('download') === 'true',
    range: request.range, ifNoneMatch: request.ifNoneMatch,
  }
  const usable = () => route.current() && route.device.current() === peer
  if (git) {
    const params = url.searchParams
    if (request.resume || params.size !== new Set(params.keys()).size
      || [...params.keys()].some((key) => !['path', 'directory', 'commit', 'download'].includes(key))
      || ![null, 'true', 'false'].includes(params.get('download')))
      return network('unsupported')
    try {
      const { bytes, readAt, size } = await directBody(peer, route, {
        ...route.scope, op: 'git_file', directory: params.get('directory'),
        file: { kind: 'contents', path, commit: params.get('commit') }, range: request.range, head: !!request.head,
      }, signal, progress)
      if (!usable() || size == null)
        return network(route.current() ? 'failed' : 'changed')
      const part = rangeAnswer(request.range, size)
      const requested = rangeBytes(part)
      if (bytes.length !== (request.head ? 0 : requested?.length ?? 0))
        return network('failed')
      const headers = {
        ...rawFileHeaders(false), ...contentHeaders(path, raw.download), ...rangeHeaders(part),
        'x-jush-read-at': `${readAt.epoch}.${readAt.number}`,
        ...(requested && { 'content-length': String(requested.length) }),
      }
      const status = rangeStatus(part)
      if (bytes.length)
        port.postMessage({ type: 'window', status, headers, bytes, cached: false }, [bytes.buffer])
      else
        port.postMessage({ type: 'answer', status, headers, body: false })
      port.close()
    } catch (error) {
      if (!signal.aborted && error instanceof ChannelFailed && usable())
        route.device.failed(peer)
      network(route.current() ? failureReason(error) : 'changed')
    }
    return
  }
  let body: OperationChannel<ReadOpened> | undefined
  try {
    const file = await describe(peer, route, raw, signal)
    const answer = rawAnswer(raw, file)
    if (!usable())
      return network(route.current() ? route.device.relayReason() : 'changed', route.deviceId)
    if (!answer.bytes) {
      port.postMessage({ type: 'answer', status: answer.status, headers: answer.headers, body: false })
      port.close()
      return
    }
    progress()
    body = await openOn(peer, route, {
      ...route.scope, op: 'read', path, ...answer.bytes, version: file.version, credit: true,
      ...(request.resume && { proof: request.resume.proof }),
    }, readOpenedSchema, true, signal)
    const opened = await body.answer()
    if (!route.current() || opened.version !== file.version || file.size !== opened.size || opened.readAt.epoch !== file.readAt.epoch) {
      body.close()
      return network('changed', route.deviceId)
    }
    if (route.device.current() !== peer) {
      body.close()
      return network(route.device.relayReason(), route.deviceId)
    }
    signal.throwIfAborted()
    const { mark, readAt } = opened
    const headers = {
      ...answer.headers, 'x-jush-read-size': String(file.size), 'x-jush-read-device': route.deviceId,
      'x-jush-read-at': `${readAt.epoch}.${readAt.number}`,
      ...(mark && { 'x-jush-read-stamp': mark.stamp }),
      ...(mark?.digest && { 'x-jush-read-digest': mark.digest }),
      ...(mark?.window && { 'x-jush-read-window': mark.window }),
    }
    port.postMessage({ type: 'answer', status: answer.status, headers, body: true })
    pump(body, answer.bytes.length, port, route, peer, reading)
  } catch (error) {
    body?.close()
    if (!signal.aborted && error instanceof ChannelFailed && usable())
      route.device.failed(peer)
    network(route.current() ? failureReason(error) : 'changed', route.deviceId)
  }
}

async function describe(peer: DirectPeer, route: DirectRoute, raw: RawRequest, signal: AbortSignal) {
  const probe = await openOn(peer, route,
    { ...route.scope, op: 'read', path: raw.path, length: 0, ...(raw.version ? { version: raw.version } : {}) },
    readOpenedSchema, true, signal,
  )
  try {
    return await probe.answer()
  } finally {
    probe.close()
  }
}

function pump(
  body: OperationChannel<ReadOpened>, length: number, port: MessagePort, route: DirectRoute,
  peer: DirectPeer, reading: AbortController,
): void {
  let received = 0
  let owed = 0
  let pulling = false
  const close = (reason?: RelayReason) => {
    if (reading.signal.aborted)
      return
    stop()
    clearTimeout(timer)
    reading.abort()
    body.close()
    if (reason)
      port.postMessage({ type: reason === 'none' ? 'end' : 'failed', reason })
    port.close()
  }
  const stop = watch(() => route.current() && route.device.current() === peer, () => {
    close(route.current() ? route.device.relayReason() : 'changed')
  })
  let timer = setTimeout(() => close('stalled'), TRANSFER_IDLE_MS)
  port.onmessageerror = () => close('failed')
  port.onmessage = async (event) => {
    if (event.data?.type !== 'pull' || pulling)
      return close()
    pulling = true
    clearTimeout(timer)
    try {
      // The runner has already sent the final window. It can close before
      // the consumer drains it; a late grant would be a spurious failure.
      if (owed >= DIRECT_MESSAGE_BYTES && received - owed + DIRECT_QUEUE_BYTES < length) {
        await body.sendText(JSON.stringify({ grant: owed }))
        owed = 0
      }
      const message = await body.next()
      if (reading.signal.aborted)
        return
      if (!route.current() || route.device.current() !== peer)
        return close(route.current() ? route.device.relayReason() : 'changed')
      if (message === null && received === length)
        return close('none')
      if (message?.kind !== 'bytes' || !message.bytes.length || received + message.bytes.length > length)
        throw new ChannelFailed('The file has the wrong length')
      received += message.bytes.length
      owed += message.bytes.length
      port.postMessage({ type: 'bytes', bytes: message.bytes }, [message.bytes.buffer])
      timer = setTimeout(() => close('stalled'), TRANSFER_IDLE_MS)
    } catch (error) {
      if (!reading.signal.aborted && route.current())
        route.device.failed(peer)
      close(failureReason(error))
    } finally {
      pulling = false
    }
  }
}
