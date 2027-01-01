/**
 * A page owns one File and one ticket. Direct and relayed attempts both
 * replace only the current window's transport. The shard alone publishes;
 * if its answer goes missing, ask about that ticket, never start over.
 */
import { errorCodeSchema, RECONNECT_FOR_MS, RECONNECT_PAUSE_MS, TRANSFER_IDLE_MS, UPLOAD_OFFSET_HEADER, UPLOAD_WINDOW_BYTES } from '@jush-ai/protocol'
import { delay } from '@jush-ai/utils'
import { UploadAttention } from '@jush-ai/web-ui/files/file-uploads'
import type { FileUploadOptions } from '@jush-ai/web-ui/files/types'
import { ApiError, apiRequest, readResponse, unreachable, writeHeaders } from './client'
import { uploadStateSchema, type StartUpload, type UploadState, type UploadWindow, type WindowReceipt } from './generated/web-api'
import { hashBytes } from './sha256'

// Leave room for a status request and a new attempt before an idle stage
// or a retained answer expires. Only a control round trip has this limit.
const CHECK_AFTER_MS = Math.min(TRANSFER_IDLE_MS, RECONNECT_FOR_MS) / 3

type Path = 'relay' | 'direct'
export interface UploadRoute {
  /** Null means the channel went away. Reconcile before switching paths. */
  direct?(ticket: string, window: UploadWindow, bytes: Uint8Array<ArrayBuffer>, signal: AbortSignal): Promise<WindowReceipt | null>
  took(path: Path, count: number): void
}

/** One deadline across failed requests, status checks and takeovers.
 * Only new staged bytes (or a confirmed opening) clear the loss. */
class Recovery {
  private readonly timeout = new AbortController()
  private timer?: ReturnType<typeof setTimeout>
  readonly signal: AbortSignal

  constructor(signal?: AbortSignal) {
    this.signal = signal ? AbortSignal.any([signal, this.timeout.signal]) : this.timeout.signal
  }

  lost(): void {
    this.timer ??= setTimeout(() => this.timeout.abort(new ApiError(408, 'transfer_stalled', 'The upload stalled')), RECONNECT_FOR_MS)
  }

  clear(): void {
    clearTimeout(this.timer)
    this.timer = undefined
  }

  /** Only for reads, unused tickets, or the same opening or cancellation. */
  async reach<T>(send: () => Promise<T>): Promise<T> {
    for (;;) {
      this.signal.throwIfAborted()
      try {
        return await send()
      } catch (error) {
        this.signal.throwIfAborted()
        if (!unreachable(error))
          throw error
        this.lost()
        await delay(RECONNECT_PAUSE_MS, this.signal)
      }
    }
  }
}

/** Fetch can forbid redirects, unlike XHR. While a long PATCH is still
 * pending, check actual progress instead of timing the whole body or
 * counting what the browser handed to a proxy. */
async function relayWindow(
  endpoint: string, headers: Record<string, string>, window: UploadWindow, bytes: Uint8Array<ArrayBuffer>,
  signal: AbortSignal, observe: (offset: number) => void,
): Promise<UploadState> {
  const done = new AbortController()
  const active = AbortSignal.any([signal, done.signal])
  const send = async () => {
    const response = await apiRequest(endpoint, {
      method: 'PATCH', body: bytes, signal: active, redirect: 'error', waits: false, reportsConflict: true, timeoutMs: null,
      headers: {
        ...headers, 'Content-Type': 'application/octet-stream', [UPLOAD_OFFSET_HEADER]: String(window.offset),
        'Upload-Attempt': String(window.attempt), 'Upload-Digest': window.digest,
      },
    })
    return readResponse(response, uploadStateSchema)
  }
  const watch = async () => {
    let offset = window.offset
    // Some proxies receive the entire body before forwarding its first
    // byte. A snapshot without progress is not proof of a broken request.
    // Keep time for a status round trip and a replacement before expiry.
    const idle = TRANSFER_IDLE_MS - 2 * RECONNECT_PAUSE_MS
    let until = performance.now() + idle
    for (;;) {
      await delay(Math.max(0, Math.min(CHECK_AFTER_MS, until - performance.now())), active)
      active.throwIfAborted()
      const response = await apiRequest(endpoint, {
        headers, signal: active, cache: 'no-store', redirect: 'error', waits: false, timeoutMs: CHECK_AFTER_MS,
      })
      const state = await readResponse(response, uploadStateSchema)
      if (state.state !== 'receiving' || state.offset === window.offset + bytes.length)
        return state
      if (state.offset <= offset) {
        if (performance.now() >= until)
          throw new DOMException('No upload progress', 'TimeoutError')
        continue
      }
      until = performance.now() + idle
      offset = state.offset
      observe(offset)
    }
  }
  try {
    return await Promise.race([send(), watch()])
  } finally {
    done.abort()
  }
}

async function readWindow(file: File, start: number, end: number): Promise<ArrayBuffer> {
  try {
    const bytes = await file.slice(start, end).arrayBuffer()
    if (bytes.byteLength === end - start)
      return bytes
  } catch {
    // A File can become unreadable after it was picked.
  }
  throw new UploadAttention('unreadable')
}

function refused(state: Extract<UploadState, { state: 'failed' }>): ApiError {
  const { code, status, message } = state.error
  const parsed = errorCodeSchema.safeParse(code)
  return new ApiError(status, parsed.success ? parsed.data : null, message)
}

function unsupported(error: unknown): boolean {
  return error instanceof ApiError && (error.status === 405 || (error.status === 404 && (!error.code || error.code === 'not_found')))
}

/** Probe only before a destructive replacement, before either path can
 * remove the old tree. Ordinary uploads check support on their own POST. */
export async function checkUpload(endpoint: string, signal: AbortSignal): Promise<void> {
  try {
    const response = await apiRequest(endpoint, {
      method: 'HEAD', signal, waits: false, cache: 'no-store', redirect: 'error', timeoutMs: CHECK_AFTER_MS,
    })
    if (response.status !== 204)
      throw new UploadAttention('reload')
  } catch (error) {
    if (unsupported(error))
      throw new UploadAttention('reload')
    throw error
  }
}

export async function uploadFile(
  endpoint: string, device: string, path: string, file: File, options: FileUploadOptions, route?: UploadRoute,
): Promise<void> {
  if (!Number.isSafeInteger(file.size) || file.size < 0)
    throw new UploadAttention('unreadable')
  const recovery = new Recovery(options.signal)
  const { signal } = recovery
  let headers: Record<string, string> | undefined
  let phase: 'transferring' | 'finishing' | 'settled' = 'transferring'
  const control = async (method: 'POST' | 'GET' | 'DELETE', start?: StartUpload, active = signal) => {
    const finish = method === 'POST' && !start
    const response = await apiRequest(finish ? `${endpoint}/finish` : endpoint, {
      method, signal: active, cache: 'no-store', redirect: 'error', waits: false, reportsConflict: finish, timeoutMs: CHECK_AFTER_MS,
      headers: { ...headers, ...(start && { 'Content-Type': 'application/json' }) },
      ...(start && { body: JSON.stringify(start) }),
    })
    return readResponse(response, uploadStateSchema)
  }
  const status = () => recovery.reach(() => control('GET'))
  let offset = 0
  let ceiling = 0
  const observe = (at: number, path: Path) => {
    if (!Number.isSafeInteger(at) || at < offset || at > ceiling)
      throw new UploadAttention('unconfirmed')
    if (at > offset) {
      recovery.clear()
      route?.took(path, at - offset)
      offset = at
      options.progress(offset)
    }
  }
  try {
    headers = await recovery.reach(() => writeHeaders(device, signal))
    recovery.clear()
    const start: StartUpload = { path, size: file.size, replace: options.replace }
    let state = await recovery.reach(() => control('POST', start))
    recovery.clear()
    let attempt = 0
    let direct = route?.direct
    let buffer: { start: number; bytes: ArrayBuffer; digest: string } | undefined
    for (;;) {
      if (state.state === 'failed' || state.state === 'cancelled' || state.state === 'unknown')
        phase = 'settled'
      switch (state.state) {
        case 'published': return
        case 'failed': throw refused(state)
        case 'unknown': throw new UploadAttention('unconfirmed')
        case 'cancelled':
          signal.throwIfAborted()
          throw new ApiError(409, 'conversation_busy', 'The upload was cancelled')
        case 'ready': {
          if (offset !== file.size)
            throw new UploadAttention('unconfirmed')
          signal.throwIfAborted()
          phase = 'finishing'
          try {
            state = await control('POST')
          } catch (error) {
            signal.throwIfAborted()
            if (!unreachable(error))
              throw new UploadAttention('unconfirmed')
            recovery.lost()
            state = await status()
          }
          continue
        }
        case 'opening':
        case 'publishing':
          recovery.lost()
          await delay(RECONNECT_PAUSE_MS, signal)
          state = await status()
          continue
        case 'receiving': break
      }
      if (phase === 'finishing') {
        // The last direct receipt can beat the shard's ready message.
        // Only status may turn this into an accepted publication intent.
        recovery.lost()
        await delay(RECONNECT_PAUSE_MS, signal)
        state = await status()
        continue
      }
      signal.throwIfAborted()
      if (!buffer || offset === ceiling) {
        if (offset >= file.size || offset % UPLOAD_WINDOW_BYTES !== 0)
          throw new UploadAttention('unconfirmed')
        buffer = undefined
        ceiling = Math.min(file.size, offset + UPLOAD_WINDOW_BYTES)
        const bytes = await readWindow(file, offset, ceiling)
        signal.throwIfAborted()
        buffer = { start: offset, bytes, digest: await hashBytes(bytes) }
      }
      if (!Number.isSafeInteger(++attempt))
        throw new UploadAttention('unconfirmed')
      signal.throwIfAborted()
      const window: UploadWindow = { attempt, offset, digest: buffer.digest }
      const bytes = new Uint8Array(buffer.bytes, offset - buffer.start)
      const via = direct ? 'direct' : 'relay'
      if (direct) {
        const receipt = await direct(headers['X-Jush-Write']!, window, bytes, signal)
        if (receipt) {
          if (receipt.offset < offset || (!receipt.conflict && receipt.offset !== ceiling))
            throw new UploadAttention('unconfirmed')
          if (receipt.conflict)
            direct = undefined
          state = receipt.offset === file.size ? { state: 'ready' } : { state: 'receiving', offset: receipt.offset }
        } else {
          direct = undefined
          recovery.lost()
          state = await status()
        }
      } else {
        try {
          state = await relayWindow(endpoint, headers, window, bytes, signal, at => observe(at, 'relay'))
        } catch (error) {
          signal.throwIfAborted()
          if (!unreachable(error))
            throw error
          recovery.lost()
          state = await status()
        }
      }
      if (state.state === 'ready')
        observe(file.size, via)
      if (state.state === 'receiving') {
        // A status lookup can trail the direct receipt of the preceding
        // window. Never rewind or charge those bytes a second time.
        observe(Math.max(offset, state.offset), via)
        if (offset === window.offset) {
          recovery.lost()
          if (via === 'relay')
            await delay(RECONNECT_PAUSE_MS, signal)
        }
      }
    }
  } catch (error) {
    if (phase === 'settled')
      throw error
    if (headers && options.signal.aborted) {
      // The transfer signal is already aborted. DELETE spends an unopened
      // ticket too. Never claim cancellation after a rename won the race.
      if (phase === 'finishing') {
        // A second DELETE can only join the same cancellation or read its
        // result. A dropped reply is not evidence that cancellation won.
        const check = new Recovery()
        check.lost()
        try {
          const outcome = await check.reach(() => control('DELETE', undefined, check.signal)).catch(() => null)
          if (outcome?.state === 'published')
            return
          if (outcome?.state === 'failed')
            throw refused(outcome)
          if (outcome?.state !== 'cancelled')
            throw new UploadAttention('unconfirmed')
        } finally {
          check.clear()
        }
      } else {
        void control('DELETE', undefined, AbortSignal.timeout(RECONNECT_FOR_MS)).catch(() => {})
      }
      throw options.signal.reason
    }
    if (phase === 'finishing')
      throw new UploadAttention('unconfirmed')
    if (unsupported(error))
      throw new UploadAttention('reload')
    if (headers)
      void control('DELETE', undefined, AbortSignal.timeout(RECONNECT_FOR_MS)).catch(() => {})
    throw error
  } finally {
    recovery.clear()
  }
}
