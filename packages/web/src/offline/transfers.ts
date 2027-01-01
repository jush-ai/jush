/** One response, one consumer position. Network reads stream until the
 * page offers a direct path. Keep the old reader until its replacement
 * has proved the next bytes. A failed direct read takes the same exit as
 * a new window of a snapshot that no longer has a local copy. */
import { errorBodySchema, RECONNECT_FOR_MS, RECONNECT_PAUSE_MS, TRANSFER_IDLE_MS, UPLOAD_CHUNK_BYTES } from '@jush-ai/protocol'
import { delay } from '@jush-ai/utils'
import { blobRoute, gitRoute, PICTURE_ACTION } from '../direct/routes'
import { Transfer, type Path, type RelayReason } from '../direct/traffic'
import { exactBytes, windowEnd, windowRange } from '../direct/window'
import { Offer, pageRead, ReadFailed, type Answer, type Resume, type Sender, type Windows } from './read-port'
import { Receipt, span, type Span } from './receipt'

function discard(response: Response): void {
  void response.body?.cancel().catch(() => {})
}

// WebKit accepts only-if-cached but can send a GET on a miss. Checking
// Request.cache can't distinguish it. Skip the speculative fetch there;
// ordinary relay reads and the page's verified cache still work.
const agent = globalThis.navigator?.userAgent ?? ''
const cacheOnly = !/AppleWebKit\//.test(agent) || /(?:Chrome|Chromium)\//.test(agent)

/** Do not serve an unversioned file from a possibly stale cache entry.
 * A cache miss is a network error in Fetch. */
async function cached(request: Request, file: boolean): Promise<Response | null> {
  if (!cacheOnly || !['default', 'force-cache'].includes(request.cache)
    || (file && !new URL(request.url).searchParams.has('version')) || request.headers.has('if-none-match'))
    return null
  try {
    const response = await fetch(request, { mode: 'same-origin', cache: 'only-if-cached', redirect: 'error' })
    if ((response.status === 200 && !request.headers.has('range'))
      || (response.status === 206 && span(response, request.headers.get('range'), file)))
      return response
    discard(response)
  } catch {
    request.signal.throwIfAborted()
  }
  return null
}

/** Count time only while asking for data. A paused player has no pending
 * read. Cancellation stops both the wait and the underlying request. */
async function progress<T>(pending: Promise<T>, signal: AbortSignal): Promise<T> {
  const stop = Promise.withResolvers<never>()
  const abort = () => stop.reject(signal.reason)
  const timer = setTimeout(() => stop.reject(new ReadFailed('stalled')), TRANSFER_IDLE_MS)
  signal.addEventListener('abort', abort, { once: true })
  try {
    if (signal.aborted)
      abort()
    return await Promise.race([pending, stop.promise])
  } finally {
    clearTimeout(timer)
    signal.removeEventListener('abort', abort)
  }
}

// Only Fetch and a fetch body's reader identify a transport error by
// TypeError. A malformed response or a hashing error must never retry.
class Disconnected extends Error {}

function lost(error: unknown): never {
  if (error instanceof TypeError)
    throw new Disconnected()
  throw error
}

/** One clock per missing window, shared by both paths. Reopening or
 * replaying an unverified prefix must not buy another minute. */
class Recovery {
  readonly signal: AbortSignal
  private readonly timeout = new AbortController()
  private timer?: ReturnType<typeof setTimeout>
  private furthest = -1

  constructor(signal: AbortSignal) {
    this.signal = AbortSignal.any([signal, this.timeout.signal])
    this.received(0)
  }

  received(bytes: number): void {
    if (bytes > this.furthest) {
      this.furthest = bytes
      this.close()
      this.timer = setTimeout(() => this.timeout.abort(new ReadFailed('stalled')), RECONNECT_FOR_MS)
    }
  }

  close(): void {
    clearTimeout(this.timer)
  }
}

/** Read at most the exact window. Don't trust a declared length or
 * consume an unbounded body when a proxy ignores the range. */
async function checkedWindow(response: Response, length: number, signal: AbortSignal, recovery?: Recovery): Promise<Uint8Array<ArrayBuffer>> {
  if (!response.body || length > UPLOAD_CHUNK_BYTES)
    throw new ReadFailed('failed')
  return exactBytes(response.body, length, (reader) => progress(reader.read().catch(lost), signal),
    (used) => recovery?.received(used))
}

function reason(error: unknown): RelayReason {
  return error instanceof ReadFailed ? error.reason : 'failed'
}

function mayConnect(why: RelayReason): boolean {
  return why === 'unavailable' || why === 'policy' || why === 'slower' || why === 'stalled' || why === 'failed'
}

/** Media elements use no-cors, which strips a replacement Range. These
 * requests are to our own origin and must not follow a redirect. */
function network(request: Request, signal: AbortSignal, range?: string, resume?: Resume): Promise<Response> {
  if (!range)
    return fetch(request, { mode: 'same-origin', redirect: 'error', signal })
  return fetch(request, {
    mode: 'same-origin', cache: 'no-store', redirect: 'error', signal,
    headers: { range, ...(resume && { 'x-jush-resume': JSON.stringify([resume.device, resume.proof]) }) },
  })
}

interface Read {
  request: Request
  client: Sender
  transfer: Transfer
  file: boolean
  windows?: Windows
  cancel: AbortController
  signal: AbortSignal
}

function follow(read: Read, device?: string): Offer | undefined {
  const { transfer, client, request, windows } = read
  if (mayConnect(transfer.reason))
    return new Offer(client, request.url, device, windows && transfer.reason === 'stalled' ? null : undefined)
}

/** Reopen only at `offset`. On a file the acknowledgment, the window
 * hash and all the response headers must agree before returning a byte. */
async function resumeAt(
  read: Read, part: Span, offset: number, receipt: Receipt | null, direct: boolean,
  resume = receipt?.proof(), recovery?: Recovery,
): Promise<{ bytes: Uint8Array; path: Path } | { response: Response }> {
  const { client, request, file } = read
  const signal = recovery?.signal ?? read.signal
  if (file && !receipt)
    throw new ReadFailed('unsupported')
  const end = part.offset + part.length
  // File receipts cover a full window from the consumer's position.
  const through = file ? Math.min(end, offset + UPLOAD_CHUNK_BYTES) : direct ? windowEnd(offset, end) : end
  const range = windowRange(offset, through)
  const proof = await resume
  signal.throwIfAborted()
  const answer = direct ? await pageRead(client, request, range, signal, proof, undefined, read.windows, end)
    : { response: await progress(network(request, signal, range, proof).catch(lost), signal) }
  if ('reason' in answer)
    throw new ReadFailed(answer.reason)
  const { response } = answer
  if (proof && !direct && response.status === 409) {
    const failure = errorBodySchema.safeParse(await progress(response.json(), signal))
    if (failure.success && failure.data.code === 'device_offline')
      throw new Disconnected()
    throw new ReadFailed('refused')
  }
  const actual = span(response, range, file)
  if (!actual || actual.size !== part.size || actual.offset !== offset || actual.length !== through - offset) {
    discard(response)
    throw new ReadFailed('changed')
  }
  if (!file) {
    if (!direct && response.body)
      return { response }
    if (!answer.window || answer.window.length !== Math.min(UPLOAD_CHUNK_BYTES, actual.length)) {
      discard(response)
      throw new ReadFailed('failed')
    }
    return { bytes: answer.window, path: answer.cached ? 'cache' : 'direct' }
  }
  const bytes = await checkedWindow(response, actual.length, signal, recovery)
  await receipt!.check(response, bytes)
  return { bytes, path: direct ? 'direct' : 'relay' }
}

function stream(
  read: Read, answer: Answer, initial: Path, part: Span | null, receipt: Receipt | null = null, offer?: Offer,
): Response {
  const { signal, cancel, transfer, file } = read
  const { response } = answer
  const { status, statusText, headers } = response
  // A page cache hit can be just the first window. A native cache hit
  // already owns the whole response stream.
  const movable = part && (initial !== 'cache' || answer.window) && (!file || receipt)
  let offset = part?.offset ?? 0
  const end = part ? offset + part.length : answer.window?.length ?? null
  let path = initial
  let reader = response.body?.getReader()
  let first = answer.window
  const stopReader = () => {
    void reader?.cancel().catch(() => {})
    reader = undefined
    offer?.close()
    offer = undefined
  }
  const abort = () => {
    stopReader()
    transfer.finish('cancelled', path)
  }
  const finish = (outcome: 'complete' | 'failed' | 'cancelled') => {
    signal.removeEventListener('abort', abort)
    stopReader()
    transfer.finish(outcome, path)
    cancel.abort()
  }
  signal.addEventListener('abort', abort, { once: true })
  if (!movable) {
    offer?.close()
    offer = undefined
  }
  // Chromium can expose an empty stream for a 204, but Response rejects
  // even an empty stream for a status that cannot have a body.
  if ((!reader && !first) || status === 204 || status === 205 || status === 304) {
    finish(response.ok || status === 304 ? 'complete' : 'failed')
    return new Response(null, { status, statusText, headers })
  }
  let rejoining: Recovery | undefined
  const next = async (): Promise<Uint8Array | undefined> => {
    if (first) {
      const bytes = first
      first = undefined
      return bytes
    }
    const disconnected = () => rejoining ??= new Recovery(signal)
    if (reader) {
      // An optional move must not lose the old reader's outstanding chunk.
      const pending = reader.read()
      try {
        let chunk = await progress(offer ? offer.until(pending) : pending, signal)
        while (chunk === 'ready') {
          const candidate = offer!
          candidate.close()
          offer = undefined
          if (part) {
            try {
              const moved = await resumeAt(read, part, offset, receipt, true)
              if ('bytes' in moved) {
                stopReader()
                path = moved.path
                return moved.bytes
              }
            } catch (error) {
              signal.throwIfAborted()
              transfer.reason = reason(error)
              if (mayConnect(transfer.reason) || transfer.reason === 'busy')
                offer = candidate.following()
            }
          }
          chunk = await progress(offer ? offer.until(pending) : pending, signal)
        }
        if (!chunk.done)
          return chunk.value
        if (end === null || end === offset)
          return undefined
        throw new ReadFailed('failed')
      } catch (error) {
        signal.throwIfAborted()
        if (!movable || reason(error) === 'changed' || (file && reason(error) === 'refused'))
          throw error
        if (receipt)
          disconnected()
        transfer.reason = reason(error)
        stopReader()
        path = path === 'direct' ? 'relay' : 'direct'
      }
    }
    if (!part || !movable)
      throw new ReadFailed('unsupported')
    // This proof names only the bytes already delivered to the consumer.
    // A failed window contributes nothing, even after a partial fetch.
    const proof = receipt?.proof()
    const resume = async (direct: boolean) => {
      const moved = await resumeAt(read, part, offset, receipt, direct, proof, rejoining)
      rejoining?.signal.throwIfAborted()
      if ('bytes' in moved) {
        path = moved.path
        return moved.bytes
      }
      path = 'relay'
      reader = moved.response.body!.getReader()
      const chunk = await progress(reader.read().catch(lost), signal)
      if (chunk.done)
        throw new ReadFailed('failed')
      return chunk.value
    }
    if (path === 'direct' || path === 'cache' || offer?.offered) {
      offer?.close()
      offer = undefined
      try {
        return await resume(true)
      } catch (error) {
        signal.throwIfAborted()
        transfer.reason = reason(error)
        if (transfer.reason === 'changed' || (file && transfer.reason === 'refused'))
          throw error
        if (receipt)
          disconnected()
      }
    }
    // A move need not be the last. Subscribe once while on the relay,
    // rather than asking the page again on every window.
    offer ??= follow(read, receipt?.device)
    for (;;) {
      try {
        return await resume(false)
      } catch (error) {
        signal.throwIfAborted()
        if (!receipt || !(error instanceof Disconnected))
          throw error
        const recovery = disconnected()
        await delay(RECONNECT_PAUSE_MS, recovery.signal)
        recovery.signal.throwIfAborted()
      }
    }
  }
  const body = new ReadableStream<Uint8Array>({
    async pull(controller) {
      try {
        signal.throwIfAborted()
        const bytes = await next().finally(() => {
          rejoining?.close()
          rejoining = undefined
        })
        signal.throwIfAborted()
        if (!bytes) {
          finish(response.ok ? 'complete' : 'failed')
          controller.close()
          return
        }
        if (!bytes.length || (end !== null && offset + bytes.length > end))
          throw new ReadFailed('failed')
        offset += bytes.length
        if (receipt && offset !== end)
          await receipt.add(bytes)
        signal.throwIfAborted()
        controller.enqueue(bytes)
        transfer.took(path, bytes.length)
        if (offset === end) {
          finish('complete')
          controller.close()
        }
      } catch (error) {
        finish(signal.aborted ? 'cancelled' : 'failed')
        throw error
      }
    },
    cancel() { finish('cancelled') },
  }, { highWaterMark: 0 })
  return new Response(body, { status, statusText, headers })
}

export async function answerRead(
  request: Request, source: Promise<Sender | undefined>, nativeDownload = false,
): Promise<Response> {
  const action = nativeDownload || request.headers.get(PICTURE_ACTION) === '1'
  if (request.headers.has(PICTURE_ACTION)) {
    const headers = new Headers(request.headers)
    headers.delete(PICTURE_ACTION)
    request = new Request(request, { headers })
  }
  const client = await source.catch(() => undefined)
  const url = new URL(request.url)
  const git = gitRoute(url.pathname)
  const file = !blobRoute(url.pathname)
  if (!client || new URL(client.url).origin !== url.origin || new URL(client.url).pathname.startsWith('/s/')
    || request.headers.has('authorization') || request.credentials === 'omit' || request.headers.has('if-range')
    || request.headers.has('x-jush-resume') || request.cache === 'only-if-cached')
    return fetch(request)
  const preview = !file && url.searchParams.has('thumb')
  const transfer = new Transfer(git ? 'git' : file ? 'file' : preview ? 'preview' : 'blob', (item) => {
    try { client.postMessage(item, []) } catch { /* The page has gone. */ }
  })
  const cancel = new AbortController()
  const signal = AbortSignal.any([request.signal, cancel.signal])
  const windows = !file && !preview ? { action } : undefined
  const read = { client, request, file, transfer, cancel, signal, windows }
  const range = request.headers.get('range')
  let offer: Offer | undefined
  try {
    const hit = !git && await cached(request, file)
    signal.throwIfAborted()
    if (hit)
      return stream(read, { response: hit }, 'cache', preview ? null : span(hit, range, file))
    const direct = async (device?: string): Promise<Response | undefined> => {
      const first = await pageRead(client, request, range, signal, undefined, device, windows)
      signal.throwIfAborted()
      if ('reason' in first) {
        transfer.reason = first.reason
        if (first.reason === 'changed')
          throw new ReadFailed('changed')
        waitingFor = first.device ?? device
        return
      }
      // A revision is decoded once. Even a range at HEAD must not resume
      // from a later commit after the answer has started.
      if (git) {
        const { response, window } = first
        const empty = request.method === 'HEAD' || response.status === 416 || response.headers.get('content-length') === '0'
        if (!response.body && (empty ? !window : !!window && span(response, range, false)?.length === window.length))
          return stream(read, first, 'direct', null)
        discard(response)
        transfer.reason = 'failed'
        return
      }
      const part = span(first.response, preview && url.searchParams.get('thumb') === 'waveform' ? null : range, file)
      const valid = file ? !first.window && (!first.response.body || !!part)
        : first.window && part && (first.window.length === part.length || (!preview && first.window.length === UPLOAD_CHUNK_BYTES && first.window.length < part.length))
      if (valid) {
        const receipt = file && part ? Receipt.of(first.response, part) : null
        // A disk download must outlive the tab that supplies its peer.
        // Commit to a nonempty stream only if it can resume without it.
        if (nativeDownload && file && first.response.body && !receipt) {
          discard(first.response)
          transfer.reason = 'unsupported'
          return
        }
        return stream(read, first, first.cached ? 'cache' : 'direct', preview ? null : part, receipt)
      }
      discard(first.response)
      transfer.reason = 'failed'
    }
    let waitingFor: string | undefined
    const first = await direct()
    if (first)
      return first
    if (!git && !preview)
      offer = follow(read, waitingFor)
    // A peer can become ready even before the relay sent its headers.
    // Nothing was delivered, so use a fresh direct read, not a receipt.
    const relay = new AbortController()
    const pending = network(request, AbortSignal.any([signal, relay.signal]))
    let response: Response | 'ready'
    try {
      response = await progress(offer ? offer.until(pending) : pending, signal)
    } catch (error) {
      signal.throwIfAborted()
      relay.abort()
      // A relay error isn't evidence that the stalled peer recovered.
      if (offer && (!windows || transfer.reason !== 'stalled' || offer.offered)) {
        offer.close()
        transfer.reason = reason(error)
        const replacement = await direct(waitingFor)
        if (replacement)
          return replacement
      }
      throw error
    }
    while (response === 'ready') {
      const candidate = offer!
      candidate.close()
      offer = undefined
      const replacement = await direct(waitingFor)
      if (replacement) {
        relay.abort()
        void pending.then(discard, () => {})
        return replacement
      }
      if (mayConnect(transfer.reason) || transfer.reason === 'busy')
        offer = candidate.following()
      response = await progress(offer ? offer.until(pending) : pending, signal)
    }
    signal.throwIfAborted()
    const part = git || preview ? null : span(response, range, file)
    return stream(read, { response }, 'relay', part, file && part ? Receipt.of(response, part) : null, offer)
  } catch (error) {
    offer?.close()
    transfer.finish(signal.aborted ? 'cancelled' : 'failed', 'relay')
    cancel.abort()
    throw error
  }
}
