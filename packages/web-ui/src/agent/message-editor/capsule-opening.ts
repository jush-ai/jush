import { downloadUrl } from '../../files/download'
import type { ConversationFiles } from '../../markdown/types'
import type { MessageCapsule } from './capsules'

/** A sent file outside the media viewer: a path on this device or the owner's stored copy. */
export function capsuleOpening(capsule: MessageCapsule, files: ConversationFiles | undefined): (() => void) | null {
  const { path, device, attachmentId, name, reference } = capsule
  if (path && !device && files?.open)
    return () => files.open?.({ path, line: null })
  if (reference?.type !== 'stored' || !files?.sentFileUrl)
    return null

  const { sha256, mediaType, size } = reference
  const url = files.sentFileUrl(sha256, mediaType)
  if (!url)
    return null
  const preview = files.openAttachment
  // A document without its attachment record still has a name and a blob.
  return preview && attachmentId && size !== undefined
    ? () => preview(attachmentId, { name, url, size, sha256, mediaType })
    : () => downloadUrl(url, name)
}
