/**
 * The page's side of its service worker: the worker hands the page each `GET` of a raw
 * file route the page made, and the page, which holds the peer, answers it
 * over the conversation's direct channel with the relay's status and
 * headers, its bytes as the worker pulls them. A request the page cannot
 * answer directly goes to the network, the relay, which also answers a
 * version the file no longer has.
 */
import { watch } from 'vue'
import { z } from 'zod'
import { readOpenedSchema } from '../api/generated/web-api'
import { directRouteOn, type DirectRoute } from '.'
import { blobRoute, rawRoute } from './routes'
import { blobWindow } from './blobs'
import { ChannelFailed, openOn, type DirectPeer, type OperationChannel } from './peer'
import { rawAnswer, type RawRequest } from './raw'

/** A request the worker hands the page. */
const rawRequestSchema = z.object({
  type: z.literal('jush-direct-raw'),
  url: z.string(),
  range: z.string().nullable(),
  ifNoneMatch: z.string().nullable(),
})

/** What the worker asks of a body: its next bytes, or to stop. */
const pullSchema = z.object({ type: z.enum(['pull', 'cancel']) })

/**
 * Answers the requests the page's service worker hands it, for the page's
 * lifetime; `offline/page.ts` registers the worker.
 */
export function answerRawRequests(container: ServiceWorkerContainer): void {
  container.addEventListener('message', (event: MessageEvent) => {
    const request = rawRequestSchema.safeParse(event.data)
    const port = event.ports[0]
    if (!request.success || !port)
      return
    const url = new URL(request.data.url)
    if (url.origin !== location.origin || location.pathname.startsWith('/s/')) {
      port.postMessage({ type: 'network' })
      port.close()
    } else if (blobRoute(url.pathname)) {
      const reading = new AbortController()
      port.onmessage = (message) => {
        if (message.data?.type === 'cancel')
          reading.abort()
      }
      void blobWindow(url, request.data.range, reading.signal).then((answer) => {
        if (answer)
          port.postMessage({ type: 'window', ...answer }, [answer.bytes.buffer])
        else
          port.postMessage({ type: 'network' })
      }, () => port.postMessage({ type: 'network' })).finally(() => port.close())
    } else {
      void serve(request.data, port)
    }
  })
  // A listener added this way hears the worker only once the page starts
  // its messages, which the worker's requests wait for.
  container.startMessages()
}

/** Answers one request on `port`: over the direct channel when the page can, or by sending it to the network. */
async function serve(request: z.infer<typeof rawRequestSchema>, port: MessagePort): Promise<void> {
  const url = new URL(request.url)
  const target = rawRoute(url.pathname)
  const path = url.searchParams.get('path')
  const route = target ? directRouteOn(target.conversation, target.device) : null
  const peer = route?.device.current()
  if (!route || !peer || !path) {
    port.postMessage({ type: 'network' })
    port.close()
    return
  }
  const raw: RawRequest = {
    path,
    version: url.searchParams.get('version'),
    download: url.searchParams.get('download') === 'true',
    range: request.range,
    ifNoneMatch: request.ifNoneMatch,
  }
  let body: OperationChannel<unknown> | null = null
  let length = 0
  try {
    const answer = await answerOf(peer, route, raw)
    body = answer.body
    length = answer.length
    if (!route.current()) {
      body?.close()
      throw new DOMException('The device changed.', 'AbortError')
    }
    port.postMessage({ type: 'answer', status: answer.status, headers: answer.headers, body: body !== null })
  } catch (error) {
    if (error instanceof ChannelFailed)
      route.device.failed(peer)
    // The relay answers what the channel did not: a version the file no
    // longer has, a refusal, or a channel that failed.
    port.postMessage({ type: 'network' })
    port.close()
    return
  }
  if (body)
    pump(body, length, port, () => route.device.failed(peer), route.current)
  else
    port.close()
}

/** The relay's answer to `raw`, and the open channel of its bytes when it sends any. */
async function answerOf(
  peer: DirectPeer,
  route: DirectRoute,
  raw: RawRequest,
): Promise<{ status: number; headers: Record<string, string>; body: OperationChannel<unknown> | null; length: number }> {
  // What the file is, its size and version, without its bytes; a version
  // the URL names that it no longer has is refused.
  const probe = await openOn(peer, route,
    { ...route.scope, op: 'read', path: raw.path, length: 0, ...(raw.version ? { version: raw.version } : {}) },
    readOpenedSchema,
  )
  const file = await probe.answer()
  probe.close()
  const answer = rawAnswer(raw, file)
  if (!answer.bytes)
    return { status: answer.status, headers: answer.headers, body: null, length: 0 }
  // The part, of that version only.
  const read = await openOn(peer, route,
    { ...route.scope, op: 'read', path: raw.path, offset: answer.bytes.offset, length: answer.bytes.length, version: file.version },
    readOpenedSchema,
  )
  await read.answer()
  return { status: answer.status, headers: answer.headers, body: read, length: answer.bytes.length }
}

/**
 * Hands the worker the body's bytes as it pulls them; its last answer says
 * whether the body ended complete, with all `length` of its bytes, or cut
 * short, which the browser sees as a failed transfer.
 */
function pump(body: OperationChannel<unknown>, length: number, port: MessagePort, failed: () => void, current: () => boolean): void {
  let received = 0
  let pulling = Promise.resolve()
  let closed = false
  const close = (type?: 'end' | 'failed') => {
    if (closed)
      return
    closed = true
    unwatch()
    body.close()
    if (type)
      port.postMessage({ type })
    port.close()
  }
  const unwatch = watch(current, () => close('failed'))
  port.onmessage = (event) => {
    const asked = pullSchema.safeParse(event.data)
    if (!asked.success)
      return
    if (asked.data.type === 'cancel')
      return close()
    pulling = pulling.then(async () => {
      try {
        const message = await body.next()
        if (closed)
          return
        if (message === null)
          return close(received === length ? 'end' : 'failed')
        if (message.kind !== 'bytes' || received + message.bytes.length > length)
          return close('failed')
        received += message.bytes.length
        port.postMessage({ type: 'bytes', bytes: message.bytes }, [message.bytes.buffer])
      } catch {
        if (!closed)
          failed()
        close('failed')
      }
    })
  }
}
