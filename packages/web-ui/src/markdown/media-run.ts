import { FULL_SRC_ATTRIBUTE } from '../agent/media-source'
import { posterSize } from '../files/video-poster'
import { declaredSize, loadedSize, tileBox, tileFrame, type PixelSize } from '../files/thumbnail'

/**
 * A message's images and videos, lone and in runs, which stand in blocks of
 * their own (`render.ts`).
 */
const MESSAGE_MEDIA = ':is(.media-lone, .media-run) :is(img, video)'

/**
 * The size a render gave a message's medium from its attachment's record
 * (`render.ts`); null when it gave none.
 */
function renderedSize(element: HTMLElement): PixelSize | null {
  const { width, height } = element.dataset
  if (width === undefined || height === undefined)
    return null
  return declaredSize({ width: Number(width), height: Number(height) })
}

/**
 * How wide the block a message's medium stands in is: the message's width, or a
 * list item's within it.
 */
function blockWidth(element: HTMLElement): number {
  return element.closest<HTMLElement>('.media-lone, .media-run')?.clientWidth ?? 0
}

/**
 * Sizes an image or a video of a message as a tile, in a block `width` pixels
 * wide, by its size once loaded, else by the size its render gave it from its
 * record, which is known before its bytes arrive. An image whose size neither
 * gives yet is held within its tile's frame, which fits it the same way once it
 * loads. A block that is not laid out, 0 pixels wide, leaves it as it is.
 */
export function fitMessageMedium(element: HTMLImageElement | HTMLVideoElement, width = blockWidth(element)): void {
  if (width === 0)
    return
  // Prefer the original dimensions recorded on the element when present so a
  // thumbnail's smaller pixel size never overrides declared dimensions.
  const video = element instanceof HTMLVideoElement
  const size = renderedSize(element) ?? loadedSize(element) ?? (video ? posterSize(element) : null)
  const box = tileBox(size ?? null, video ? 'video' : 'image', width)
  const frame = box ? null : tileFrame(width)
  element.style.width = box ? `${box.width}px` : ''
  element.style.height = box ? `${box.height}px` : ''
  element.style.maxWidth = frame ? `${frame.width}px` : ''
  element.style.maxHeight = frame ? `${frame.height}px` : ''
}

/**
 * Sizes every image and video of the message under `root` as a tile: after
 * a render replaced them, and when the message's width changed. Every
 * block's width is read before any medium changes, so the page lays out
 * once.
 */
export function fitMessageMedia(root: ParentNode): void {
  const media = [...root.querySelectorAll<HTMLImageElement | HTMLVideoElement>(MESSAGE_MEDIA)]
  const widths = media.map(blockWidth)
  media.forEach((element, index) => fitMessageMedium(element, widths[index]))
}

/** A picture of a message, as its preview on hover shows it. */
export interface MessagePicture {
  element: HTMLImageElement | HTMLVideoElement
  kind: 'image' | 'video'
  src: string
  /**
   * Its size from its render, else from its bytes once loaded; null before
   * either.
   */
  size: PixelSize | null
  /** Its alt text. */
  caption: string
}

/**
 * The pictures of the message under `root`, each a tile with its preview on
 * hover.
 */
export function messagePictures(root: ParentNode): MessagePicture[] {
  return [...root.querySelectorAll<HTMLImageElement | HTMLVideoElement>(MESSAGE_MEDIA)].map(messagePicture)
}

/**
 * The preview of a message's picture `element`: its picture, its size, known
 * from its attachment's record before its bytes arrive, and its alt text.
 */
export function messagePicture(element: HTMLImageElement | HTMLVideoElement): MessagePicture {
  const isVideo = element instanceof HTMLVideoElement
  const fullSrc = element.getAttribute(FULL_SRC_ATTRIBUTE)
  return {
    element,
    kind: isVideo ? 'video' : 'image',
    src: fullSrc ?? element.getAttribute('src') ?? '',
    // Never mistake a thumbnail's loaded dimensions for the original's when
    // `data-full-src` points to the full image; `PicturePreview` measures the
    // full image on load if declared dimensions are absent.
    size: renderedSize(element) ?? (isVideo ? posterSize(element) ?? loadedSize(element) : fullSrc ? null : loadedSize(element)),
    caption: (isVideo ? element.closest('a')?.getAttribute('data-attachment-video') : element.getAttribute('alt')) ?? '',
  }
}
