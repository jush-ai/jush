import { MODEL_MEDIA_MAX_BYTES, type UserContentBlock } from '@jush-agent/protocol'
import { delay } from '@jush-agent/utils'
import { onBeforeUnmount } from 'vue'
import { provideBlobUrl } from '@jush-agent/web-ui/agent/media-source'
import type { MessageEditContent } from '@jush-agent/web-ui/agent/message-editing'
import { clampUnit, encodeRemoteReference, type ClaimFile, type UploadedFile, type UploadFile } from '@jush-agent/web-ui/agent/message-input/attachments'
import { galleryBlobUrl, galleryHoldsBlob } from './blobs'

const PROTOTYPE_UPLOAD_MS = 1400
/** How long the stand-in takes to answer a claim of a stored file, one request's round trip. */
const CLAIM_MS = 150
/** How much of a text file the backend's answer carries. */
const SNIPPET_CHARS = 160

/** Prototype host: an upload that sweeps from 0 to 1 in PROTOTYPE_UPLOAD_MS, a report per frame. */
export async function sweepUpload(signal: AbortSignal, report: (progress: number) => void): Promise<void> {
  const started = performance.now()
  while (!signal.aborted) {
    const progress = clampUnit((performance.now() - started) / PROTOTYPE_UPLOAD_MS)
    report(progress)
    if (progress >= 1)
      return
    await delay(16, signal)
  }
}

/** Sent files outlive the composer when a session switches to the frame's windows. */
export function provideGalleryUploads(nextAttachment: number) {
  const uploads = galleryUploads(nextAttachment)
  provideBlobUrl((ref, mediaType, thumb) => uploads.sentFileUrl(ref, mediaType) ?? galleryBlobUrl(ref, mediaType, thumb))
  onBeforeUnmount(uploads.release)
  return uploads
}

/**
 * The gallery's stand-in for the backend's uploads: a file sweeps its
 * progress as a slow network would, and the answer says what the backend
 * would, a text file's opening among it. The files stay in the page under
 * their blob names, so a message that received one can show its picture.
 */
export function galleryUploads(nextAttachment = 1) {
  const blobs = new Map<string, { file: File; url: string }>()

  const upload: UploadFile = async (file, options) => {
    await sweepUpload(options.signal, options.progress)
    options.signal.throwIfAborted()
    const sha256 = [...crypto.getRandomValues(new Uint8Array(32))].map((byte) => byte.toString(16).padStart(2, '0')).join('')
    blobs.set(sha256, { file, url: URL.createObjectURL(file) })
    const answer: UploadedFile = { id: crypto.randomUUID(), mediaType: file.type || 'application/octet-stream', sha256 }
    if (file.type.startsWith('text/')) {
      const text = await file.slice(0, SNIPPET_CHARS * 4).text()
      answer.snippet = text.replace(/\r\n?/g, '\n').trimStart().slice(0, SNIPPET_CHARS)
    }
    return answer
  }

  /**
   * Makes an upload of a blob the gallery holds, a fixture's or one uploaded
   * in this page, as the backend does for a pasted message's file; null for
   * any other, as for a file of another account.
   */
  const claim: ClaimFile = async (file, signal) => {
    await delay(CLAIM_MS, signal)
    if (!galleryHoldsBlob(file.sha256) && !blobs.has(file.sha256)) {
      return null
    }
    return { id: crypto.randomUUID(), mediaType: file.mediaType, sha256: file.sha256 }
  }

  /** Only a file the specimen actually holds can be opened or saved. */
  function sentFileUrl(sha256: string, mediaType: string): string | undefined {
    return blobs.get(sha256)?.url ?? (galleryHoldsBlob(sha256) ? galleryBlobUrl(sha256, mediaType) : undefined)
  }

  /** Where a blob's picture loads from: one uploaded in this page, or a fixture's. */
  function picture(sha256: string, mediaType: string): string | undefined {
    if (!mediaType.startsWith('image/')) {
      return undefined
    }
    return sentFileUrl(sha256, mediaType)
  }

  function attachmentId(): string {
    return `a${nextAttachment++}`
  }

  /**
   * An edit's content as the transcript would record it once the backend
   * took it: each file the edit added becomes its attachment record, with its
   * picture before it when it is one.
   */
  function received(content: readonly MessageEditContent[]): UserContentBlock[] {
    return content.flatMap((part): UserContentBlock[] => {
      if (part.type === 'remote_file') {
        return [{ type: 'reference', reference: encodeRemoteReference(part.device, part.path, part.deviceId) }]
      }
      if (part.type !== 'upload') {
        return [part]
      }
      const blob = blobs.get(part.sha256)
      const sizeBytes = blob?.file.size ?? 0
      const record: UserContentBlock = {
        type: 'attachment',
        name: part.fileName,
        id: attachmentId(),
        mediaType: part.mediaType,
        sizeBytes,
        sha256: part.sha256,
        ...(part.snippet ? { snippet: part.snippet } : {}),
      }
      return part.mediaType.startsWith('image/') && blob && sizeBytes <= MODEL_MEDIA_MAX_BYTES
        ? [{ type: 'image', source: { type: 'url', url: blob.url } }, record]
        : [record]
    })
  }

  /** Lets the page's copies go, when the specimen that holds them does. */
  function release(): void {
    for (const blob of blobs.values()) {
      URL.revokeObjectURL(blob.url)
    }
    blobs.clear()
  }

  return { upload, claim, picture, received, release, sentFileUrl, attachmentId }
}
