import type { ConversationAttachment } from '@jush-agent/protocol'
import type { BlobUrl } from '../agent/media-source'
import type { MessageAttachment } from './types'

/** `attachment` as a message shows it, its bytes from `blobUrl`. */
export function describedAttachment(attachment: ConversationAttachment, blobUrl: BlobUrl): MessageAttachment {
  return {
    name: attachment.name,
    mediaType: attachment.mediaType,
    url: blobUrl(attachment.blob, attachment.mediaType),
    size: attachment.size,
    sha256: attachment.blob,
    width: attachment.width,
    height: attachment.height,
    ...(attachment.source ? { source: attachment.source } : {}),
  }
}
