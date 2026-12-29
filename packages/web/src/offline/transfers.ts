/**
 * Private media never enters the worker's build cache. A cache-only fetch
 * checks the browser's own cookie-varying entries without contacting the
 * server. On a miss only the requesting page can answer, one window per
 * pull. Each later window starts at the first byte not delivered yet.
 */
import { DIRECT_CONNECT_MS } from '@jush-ai/protocol'
import { rangeAnswer, rangeBytes, rangeHeaders, rangeStatus } from '../direct/raw'

interface Sender {
  url: string
  postMessage(message: unknown, transfer: MessagePort[]): void
}

interface WindowAnswer {
  status: number
  headers: Headers
  bytes: Uint8Array<ArrayBuffer>
  cached: boolean
}

function readWindow(value: unknown): WindowAnswer | null {
  if (!value || typeof value !== 'object' || !('type' in value) || value.type !== 'window'
    || !('status' in value) || (value.status !== 200 && value.status !== 206)
    || !('headers' in value) || !value.headers || typeof value.headers !== 'object'
    || !('bytes' in value) || !(value.bytes instanceof Uint8Array) || !(value.bytes.buffer instanceof ArrayBuffer) || !value.bytes.length)
    return null
  const headers = new Headers()
  for (const [key, item] of Object.entries(value.headers)) {
    if (typeof item !== 'string')
      return null
    headers.set(key, item)
  }
  const bytes = new Uint8Array(value.bytes.buffer, value.bytes.byteOffset, value.bytes.byteLength)
  return { status: value.status, headers, bytes, cached: 'cached' in value && value.cached === true }
}

/** Keep the existing request envelope: an older page recognizes it and
 * sends a route it doesn't serve to the network immediately. */
async function pageWindow(client: Sender, url: string, range: string | null, signal: AbortSignal): Promise<WindowAnswer | null> {
  signal.throwIfAborted()
  const { port1: port, port2 } = new MessageChannel()
  const answer = Promise.withResolvers<unknown>()
  const cancel = () => {
    port.postMessage({ type: 'cancel' })
    answer.resolve(null)
  }
  const timer = setTimeout(cancel, DIRECT_CONNECT_MS)
  signal.addEventListener('abort', cancel, { once: true })
  port.onmessage = (message) => answer.resolve(message.data)
  port.onmessageerror = cancel
  try {
    client.postMessage({ type: 'jush-direct-raw', url, range, ifNoneMatch: null }, [port2])
    const data = await answer.promise
    signal.throwIfAborted()
    return readWindow(data)
  } catch {
    signal.throwIfAborted()
    return null
  } finally {
    signal.removeEventListener('abort', cancel)
    clearTimeout(timer)
    port.close()
  }
}

/** Require the exact part, not just a successful status. A server or
 * proxy that ignores Range must never append the whole object to a prefix. */
function span(answer: Pick<WindowAnswer, 'headers' | 'status'>, range: string | null) {
  const { status, headers } = answer
  const length = Number(headers.get('content-length'))
  const size = status === 206 ? Number(headers.get('content-range')?.split('/')[1]) : length
  if (!Number.isSafeInteger(size) || size < 1 || !Number.isSafeInteger(length) || length < 1)
    return null
  const part = rangeAnswer(range, size)
  const bytes = rangeBytes(part)
  if (!bytes || status !== rangeStatus(part) || bytes.length !== length
    || (rangeHeaders(part)['content-range'] ?? null) !== headers.get('content-range'))
    return null
  return { ...bytes, size }
}

async function cached(request: Request): Promise<Response | null> {
  if (!['default', 'force-cache', 'only-if-cached'].includes(request.cache))
    return null
  try {
    const response = await fetch(request, { mode: 'same-origin', cache: 'only-if-cached', redirect: 'error' })
    if (response.status === 200 && !request.headers.has('range'))
      return response
    if (response.status === 206 && span(response, request.headers.get('range')))
      return response
    void response.body?.cancel().catch(() => {})
  } catch {
    // A cache miss is a network error in Fetch. Not all browsers support
    // this lookup for a navigation.
  }
  return null
}

export async function answerBlob(request: Request, source: Promise<Sender | undefined>): Promise<Response> {
  const client = await source.catch(() => undefined)
  if (!client || new URL(client.url).origin !== new URL(request.url).origin || new URL(client.url).pathname.startsWith('/s/')
    || request.headers.has('authorization') || request.credentials === 'omit')
    return fetch(request)
  const hit = await cached(request)
  if (hit)
    return hit
  if (request.cache === 'only-if-cached')
    return fetch(request)
  const cancel = new AbortController()
  const signal = AbortSignal.any([request.signal, cancel.signal])
  const range = request.headers.get('range')
  const first = await pageWindow(client, request.url, range, signal)
  if (!first)
    return fetch(request)
  const preset = new URL(request.url).searchParams.get('thumb')
  const part = span(first, preset === 'waveform' ? null : range)
  if (!part || first.bytes.length > part.length)
    return fetch(request)
  const { status, headers } = first
  if (first.bytes.length === part.length)
    return new Response(first.bytes, { status, headers })
  // A derived object must have arrived whole. A preset may be encoded
  // differently on another device, so never splice two encodings.
  if (preset)
    return fetch(request)
  let offset = part.offset
  const end = offset + part.length
  let next: Uint8Array<ArrayBuffer> | null = first.bytes
  let relay: ReadableStreamDefaultReader<Uint8Array> | null = null
  const stream = new ReadableStream<Uint8Array>({
    async pull(controller) {
      signal.throwIfAborted()
      if (!next && !relay) {
        const remaining = `bytes=${offset}-${end - 1}`
        const answer = await pageWindow(client, request.url, remaining, signal)
        if (answer && span(answer, remaining)?.size === part.size) {
          next = answer.bytes
        } else {
          // Media elements use no-cors, which strips a replacement Range.
          const resumed = await fetch(request, { mode: 'same-origin', headers: { range: remaining }, signal })
          if (!resumed.body || span(resumed, remaining)?.size !== part.size) {
            void resumed.body?.cancel().catch(() => {})
            throw new Error('The server did not resume the requested snapshot')
          }
          relay = resumed.body.getReader()
        }
      }
      const bytes = next ?? (await relay!.read()).value
      next = null
      signal.throwIfAborted()
      if (!bytes?.length || offset + bytes.length > end) {
        cancel.abort()
        throw new Error('The snapshot has the wrong length')
      }
      offset += bytes.length
      controller.enqueue(bytes)
      if (offset === end) {
        controller.close()
        void relay?.cancel().catch(() => {})
      }
    },
    cancel() {
      cancel.abort()
      void relay?.cancel().catch(() => {})
    },
  })
  return new Response(stream, { status, headers })
}
