import {
  UPLOAD_CHUNK_BYTES,
  UPLOAD_COMPLETE_HEADER,
  UPLOAD_OFFSET_HEADER,
} from '@jush-agent/protocol'
import { delay } from '@jush-agent/utils'
import type { ClaimFile, UploadedFile, UploadFile } from '@jush-agent/web-ui/agent/message-input/attachments'
import { readImage } from '@jush-agent/web-ui/agent/message-editor/intake'
import type { BlobUrl } from '@jush-agent/web-ui/agent/media-source'
import type { KeepPicture } from '@jush-agent/web-ui/agent/comments/pictures'
import { coded, environmental } from '@jush-agent/web-ui/infra/errors'
import { PAGE_HEADER, PAGE_ID } from '@jush-agent/web-ui/infra/log'
import { ApiError, apiError, apiRequest, apiUrl, invalidResponse, readResponse, unreachable, untilReached } from './client'
import {
  type AttachmentDto,
  attachmentAnswerSchema,
  attachmentCheckAnswerSchema,
  attachmentUploadAnswerSchema,
} from '@jush-agent/protocol'
import { hashFileSha256 } from './sha256'

/**
 * Where the page loads a blob of the user's own, seen as `mediaType`: a message's
 * upload or a tool's medium.
 */
export const blobUrl: BlobUrl = (ref, mediaType) =>
  apiUrl(`/blobs/${encodeURIComponent(ref)}?${new URLSearchParams({ type: mediaType })}`)

/** The media type a file's bytes are sent as. */
function sentMediaType(file: File): string {
  return file.type || 'application/octet-stream'
}

/**
 * How long an upload may go without a byte moving before it fails, the
 * backend's own stall rule (`crates/core-device-access/src/access.rs`).
 */
const UPLOAD_STALL_MS = 60_000

/**
 * Sends a file's raw bytes, reporting how many have gone as they go. A try
 * that cannot reach the backend waits for it and sends the bytes again from
 * the start, as every request of the page does (`untilReached`); only the
 * backend's own answer fails the upload. Resolves with the answer's JSON,
 * or null for an answer without a body.
 */
export function uploadBytes(
  path: string,
  file: File,
  options: {
    method?: 'POST' | 'PUT'
    mediaType?: string
    signal: AbortSignal
    progress: (sent: number) => void
  },
): Promise<unknown> {
  return untilReached(() => sendBytes(path, file, options), options.signal)
}

/**
 * One try of an upload. It ends once nothing has moved for a minute, however
 * long it takes in all; the wait for the answer after the last byte counts
 * too. Every exit releases the XHR listeners and the timer.
 */
function sendBytes(
  path: string,
  file: File,
  options: {
    method?: 'POST' | 'PUT'
    mediaType?: string
    signal: AbortSignal
    progress: (sent: number) => void
  },
): Promise<unknown> {
  const { signal } = options
  return new Promise((resolve, reject) => {
    signal.throwIfAborted()
    const xhr = new XMLHttpRequest()
    let stall: ReturnType<typeof setTimeout> | undefined
    const cleanup = () => {
      xhr.onload = null
      xhr.onerror = null
      xhr.onabort = null
      xhr.upload.onprogress = null
      clearTimeout(stall)
      signal.removeEventListener('abort', abort)
    }
    const fail = (error: Error) => {
      cleanup()
      reject(error)
    }
    const stop = (reason: unknown) => {
      cleanup()
      xhr.abort()
      reject(reason)
    }
    const abort = () => stop(signal.reason)
    const moved = () => {
      clearTimeout(stall)
      // A deadline, as a request's own timeout is: the backend did not answer in time.
      stall = setTimeout(() => stop(environmental(new DOMException('Upload stalled.', 'TimeoutError'))), UPLOAD_STALL_MS)
    }
    xhr.open(options.method ?? 'POST', apiUrl(path))
    xhr.withCredentials = true
    xhr.setRequestHeader(PAGE_HEADER, PAGE_ID)
    xhr.setRequestHeader('Content-Type', options.mediaType ?? sentMediaType(file))
    xhr.upload.onprogress = (event) => {
      moved()
      options.progress(event.loaded)
    }
    // No answer came, which fetch reports as a TypeError: the backend could not be reached.
    xhr.onerror = () => fail(environmental(coded(new TypeError('Upload connection failed.'), 'upload_connection_failed')))
    xhr.onabort = () => fail(coded(new Error('Upload cancelled.'), 'upload_cancelled'))
    xhr.onload = () => {
      if (xhr.status < 200 || xhr.status >= 300) {
        fail(apiError(xhr.status, xhr.responseText, undefined, xhr.statusText))
        return
      }
      try {
        const body: unknown = xhr.responseText ? JSON.parse(xhr.responseText) : null
        cleanup()
        resolve(body)
      } catch (error) {
        fail(error instanceof Error ? error : new Error(String(error)))
      }
    }
    signal.addEventListener('abort', abort, { once: true })
    moved()
    try {
      xhr.send(file)
    } catch (error) {
      fail(error instanceof Error ? error : new Error(String(error)))
    }
  })
}

interface ChunkOutcome {
  status: number
  offset: number | null
  body: unknown
}

function parseOffsetHeader(value: string | null): number | null {
  if (!value) {
    return null
  }
  const parsed = Number(value)
  return Number.isSafeInteger(parsed) && parsed >= 0 ? parsed : null
}

/** Sends one chunk of a resumable attachment upload with per-chunk stall detection. */
function sendChunk(
  path: string,
  chunk: Blob,
  options: {
    mediaType: string
    offset: number
    complete: boolean
    signal: AbortSignal
    progress: (loaded: number) => void
  },
): Promise<ChunkOutcome> {
  const { signal } = options
  if (signal.aborted) {
    return Promise.reject(signal.reason)
  }
  return new Promise((resolve, reject) => {
    const xhr = new XMLHttpRequest()
    let settled = false
    let stall: ReturnType<typeof setTimeout> | undefined
    const cleanup = () => {
      xhr.onload = null
      xhr.onerror = null
      xhr.onabort = null
      xhr.upload.onprogress = null
      clearTimeout(stall)
      signal.removeEventListener('abort', abort)
    }
    const fail = (reason: unknown) => {
      if (settled) {
        return
      }
      settled = true
      cleanup()
      reject(reason)
    }
    const stop = (reason: unknown) => {
      if (settled) {
        return
      }
      settled = true
      cleanup()
      xhr.abort()
      reject(reason)
    }
    const abort = () => stop(signal.reason)
    const moved = () => {
      clearTimeout(stall)
      stall = setTimeout(() => stop(environmental(new DOMException('Upload stalled.', 'TimeoutError'))), UPLOAD_STALL_MS)
    }
    xhr.open('PUT', apiUrl(path))
    xhr.withCredentials = true
    xhr.setRequestHeader(PAGE_HEADER, PAGE_ID)
    xhr.setRequestHeader('Content-Type', options.mediaType)
    xhr.setRequestHeader(UPLOAD_OFFSET_HEADER, String(options.offset))
    xhr.setRequestHeader(UPLOAD_COMPLETE_HEADER, options.complete ? '?1' : '?0')
    xhr.upload.onprogress = (event) => {
      moved()
      options.progress(event.loaded)
    }
    xhr.onerror = () => fail(environmental(coded(new TypeError('Upload connection failed.'), 'upload_connection_failed')))
    xhr.onabort = () => fail(coded(new Error('Upload cancelled.'), 'upload_cancelled'))
    xhr.onload = () => {
      const offset = parseOffsetHeader(xhr.getResponseHeader(UPLOAD_OFFSET_HEADER))
      if (xhr.status === 204 || xhr.status === 409 || xhr.status === 404) {
        cleanup()
        settled = true
        resolve({ status: xhr.status, offset, body: null })
        return
      }
      if (xhr.status < 200 || xhr.status >= 300) {
        fail(apiError(xhr.status, xhr.responseText, undefined, xhr.statusText))
        return
      }
      try {
        const body: unknown = xhr.responseText ? JSON.parse(xhr.responseText) : null
        cleanup()
        settled = true
        resolve({ status: xhr.status, offset, body })
      } catch (error) {
        fail(error instanceof Error ? error : new Error(String(error)))
      }
    }
    signal.addEventListener('abort', abort, { once: true })
    moved()
    try {
      xhr.send(chunk)
    } catch (error) {
      fail(error instanceof Error ? error : new Error(String(error)))
    }
  })
}

/** Portion of the progress ring reserved for streaming SHA-256 on large files. */
const HASH_PROGRESS_SHARE = 0.1

/** Initial backoff when a chunk PUT fails and HEAD shows zero forward progress. */
const CHUNK_RETRY_BASE_MS = 1_000

/** Maximum backoff between non-advancing chunk retries. */
const CHUNK_RETRY_CAP_MS = 30_000

/**
 * Maximum consecutive retries without advancing `offset` (either `PUT` failing
 * with `HEAD` returning the same offset, or repeated `409` responses at the
 * same offset) before failing so a proxy rejecting `PUT` bodies cannot spin
 * forever while `HEAD` succeeds.
 */
const MAX_STALLED_CHUNK_RETRIES = 6

/**
 * Maximum fresh upload sessions opened if the server repeatedly loses or
 * invalidates sessions (for example during repeated restarts) so a multi-GB
 * upload does not re-transfer indefinitely.
 */
const MAX_SESSION_RESTARTS = 2

/**
 * Uploads a large file in `UPLOAD_CHUNK_BYTES` resumable chunks so it crosses
 * reverse-proxy request caps cleanly and resumes from the server's accepted
 * offset after a dropped connection.
 */
async function uploadChunked(
  file: File,
  query: URLSearchParams,
  mediaType: string,
  options: { signal: AbortSignal; progress: (fraction: number) => void },
): Promise<UploadedFile> {
  const startQuery = new URLSearchParams(query)
  startQuery.set('size', String(file.size))

  for (let restarts = 0; restarts <= MAX_SESSION_RESTARTS; restarts += 1) {
    const started = await apiRequest(`/attachments/uploads?${startQuery}`, {
      method: 'POST',
      headers: { 'Content-Type': mediaType },
      signal: options.signal,
    })
    const answer = await readResponse(started, attachmentUploadAnswerSchema)
    if (answer.kind === 'done') {
      options.progress(1)
      return uploadedFile(answer.attachment)
    }
    const uploadPath = `/attachments/uploads/${encodeURIComponent(answer.id)}`
    const chunkBytes = answer.chunkBytes
    let finished = false
    let remoteGone = false
    let deleteSent = false
    const deleteRemote = () => {
      if (deleteSent || finished || remoteGone) {
        return
      }
      deleteSent = true
      void fetch(apiUrl(uploadPath), {
        method: 'DELETE',
        credentials: 'same-origin',
        headers: { [PAGE_HEADER]: PAGE_ID },
      }).catch(() => {})
    }
    options.signal.addEventListener('abort', deleteRemote, { once: true })
    try {
      let offset = 0
      let sessionLost = false
      let stalledRetries = 0
      while (!sessionLost) {
        const end = Math.min(offset + chunkBytes, file.size)
        const complete = end >= file.size
        const slice = file.slice(offset, end)
        let outcome: ChunkOutcome
        try {
          outcome = await sendChunk(uploadPath, slice, {
            mediaType,
            offset,
            complete,
            signal: options.signal,
            progress: (loaded) => options.progress(file.size ? Math.min(1, (offset + loaded) / file.size) : 1),
          })
        } catch (error) {
          const stalled = error instanceof ApiError && error.code === 'transfer_stalled'
          if (options.signal.aborted || (!unreachable(error) && !stalled)) {
            throw error
          }
          // Wait for the backend and query the accepted offset to resume.
          let head: Response
          try {
            head = await apiRequest(uploadPath, { method: 'HEAD', signal: options.signal })
          } catch (headError) {
            if (headError instanceof ApiError && headError.status === 404) {
              remoteGone = true
              sessionLost = true
              break
            }
            throw headError
          }
          const serverOffset = parseOffsetHeader(head.headers.get(UPLOAD_OFFSET_HEADER))
          if (serverOffset === null || serverOffset > file.size) {
            sessionLost = true
            break
          }
          if (serverOffset > offset) {
            offset = serverOffset
            stalledRetries = 0
            options.progress(file.size ? Math.min(1, offset / file.size) : 1)
            continue
          }
          stalledRetries += 1
          if (stalledRetries > MAX_STALLED_CHUNK_RETRIES) {
            throw error
          }
          const waitMs = Math.min(CHUNK_RETRY_CAP_MS, CHUNK_RETRY_BASE_MS * 2 ** (stalledRetries - 1))
          await delay(waitMs, options.signal)
          offset = serverOffset
          continue
        }

        if (outcome.status === 204) {
          offset = outcome.offset ?? end
          stalledRetries = 0
          options.progress(file.size ? Math.min(1, offset / file.size) : 1)
          continue
        }
        if (outcome.status === 409) {
          if (outcome.offset === null || outcome.offset > file.size) {
            sessionLost = true
            break
          }
          if (outcome.offset > offset) {
            offset = outcome.offset
            stalledRetries = 0
            options.progress(file.size ? Math.min(1, offset / file.size) : 1)
            continue
          }
          stalledRetries += 1
          if (stalledRetries > MAX_STALLED_CHUNK_RETRIES) {
            sessionLost = true
            break
          }
          const waitMs = Math.min(CHUNK_RETRY_CAP_MS, CHUNK_RETRY_BASE_MS * 2 ** (stalledRetries - 1))
          await delay(waitMs, options.signal)
          offset = outcome.offset
          continue
        }
        if (outcome.status === 404) {
          remoteGone = true
          sessionLost = true
          break
        }
        const parsed = attachmentAnswerSchema.safeParse(outcome.body)
        if (!parsed.success) {
          throw invalidResponse(parsed.error)
        }
        finished = true
        options.progress(1)
        return uploadedFile(parsed.data.attachment)
      }
      if (restarts === MAX_SESSION_RESTARTS) {
        throw new Error('Upload session expired before the upload completed.')
      }
    } finally {
      options.signal.removeEventListener('abort', deleteRemote)
      deleteRemote()
    }
  }
  throw new Error('Upload session expired before the upload completed.')
}

/**
 * Asks for an upload of the blob the user holds already, which sends no
 * bytes; null when the user's blobs do not hold it and the bytes must go.
 */
async function uploadHeld(query: URLSearchParams, mediaType: string, signal: AbortSignal): Promise<UploadedFile | null> {
  const response = await apiRequest(`/attachments?${query}`, {
    method: 'POST',
    headers: { 'Content-Type': mediaType },
    signal,
  })
  const { attachment } = await readResponse(response, attachmentCheckAnswerSchema)
  return attachment && uploadedFile(attachment)
}

/** The upload `attachment` names, with what the backend read of the file. */
function uploadedFile(attachment: AttachmentDto): UploadedFile {
  return {
    id: attachment.id,
    mediaType: attachment.mediaType,
    sha256: attachment.sha256,
    ...(attachment.snippet ? { snippet: attachment.snippet } : {}),
  }
}

/**
 * Makes an upload of a file a pasted message names by its blob, which sends
 * no bytes; null when the user's blobs do not hold it, as one of another account
 * or one since deleted.
 */
export const claimStoredFile: ClaimFile = async (file, signal) => {
  const query = new URLSearchParams({ name: file.name, sha256: file.sha256 })
  return uploadHeld(query, file.mediaType, signal)
}

/**
 * Uploads a file a message will carry: its bytes become a blob of the user's,
 * and the answer names the upload a frame refers to, with the media type and
 * the opening the backend read. A file whose blob the user holds already sends
 * no bytes: the page names the file's SHA-256 first, and sends the bytes,
 * naming it again, only when the backend does not hold them. The main composer
 * and the edit composer both upload through this.
 */
export const uploadAttachment: UploadFile = async (file, options) => {
  const large = file.size > UPLOAD_CHUNK_BYTES
  const sha256 = await hashFileSha256(file, {
    signal: options.signal,
    progress: large ? (fraction) => options.progress(fraction * HASH_PROGRESS_SHARE) : undefined,
  })
  const mediaType = sentMediaType(file)
  const query = new URLSearchParams({ name: file.name, sha256 })
  const held = await uploadHeld(query, mediaType, options.signal)
  if (held) {
    options.progress(1)
    return held
  }
  if (large) {
    return uploadChunked(file, query, mediaType, {
      signal: options.signal,
      progress: (fraction) => options.progress(HASH_PROGRESS_SHARE + fraction * (1 - HASH_PROGRESS_SHARE)),
    })
  }
  const sent = attachmentAnswerSchema.safeParse(await uploadBytes(`/attachments?${query}`, file, {
    signal: options.signal,
    progress: (sent) => options.progress(file.size ? sent / file.size : 1),
  }))
  if (!sent.success) {
    throw invalidResponse(sent.error)
  }
  return uploadedFile(sent.data.attachment)
}

/**
 * Keeps a picture the page shows, a device image's bytes at the version it
 * shows or a picture of the web the page can read, as a blob of the user's: an
 * upload of its bytes, which sends none the user holds already. A comment and a
 * side question quote it so, and Send to Conversation adds it to another draft.
 */
export const keepPicture: KeepPicture = async (src, name) => {
  // Read as a pasted image is: the page's sign-in only for its own address, within a bounded time.
  const bytes = await readImage(src)
  if (!bytes) {
    throw new Error('The page cannot read this picture.')
  }
  const file = new File([bytes], name, { type: bytes.type })
  const upload = await uploadAttachment(file, { signal: new AbortController().signal, progress: () => {} })
  return { sha256: upload.sha256, mediaType: upload.mediaType }
}
