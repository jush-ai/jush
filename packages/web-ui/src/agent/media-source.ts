import { computed, inject, provide, type InjectionKey, type Ref } from 'vue'
import type { DocumentSource, MediaSource as ContentMediaSource, ThumbnailSize, ToolMediaSource } from '@jush-ai/protocol'

/**
 * Where the bytes of an image, a video or a document are: an address, or a
 * blob of the user's own, which the backend serves. A transcript never holds
 * a medium's bytes.
 */
export type MediaSource = ContentMediaSource | DocumentSource | ToolMediaSource

/**
 * The attribute a thumbnail `<img>` carries with the address of its full-size
 * original, so hover previews, Copy Image, Save Image, and comments always use
 * the original bytes rather than the downscaled thumbnail.
 */
export const FULL_SRC_ATTRIBUTE = 'data-full-src'

/**
 * The full-resolution address of `image`: its `data-full-src` when the element
 * displays a thumbnail, else its own loaded address.
 */
export function imageFullSrc(image: HTMLImageElement): string {
  return image.getAttribute(FULL_SRC_ATTRIBUTE) || image.currentSrc || image.src
}

/**
 * Whether a media type is a raster image that the blob routes can serve as a
 * WebP thumbnail. SVGs stay vector originals.
 */
export function isThumbnailableImage(mediaType: string): boolean {
  const bare = mediaType.split(';', 1)[0]?.trim().toLowerCase() ?? ''
  return bare.startsWith('image/') && bare !== 'image/svg+xml'
}

/**
 * Where the page loads a blob of the user's own, seen as `mediaType`, or a
 * cached WebP thumbnail at `thumb`: the product's blob route, or a gallery's
 * fixture.
 */
export type BlobUrl = (ref: string, mediaType: string, thumb?: ThumbnailSize) => string

const blobUrlKey: InjectionKey<BlobUrl> = Symbol('blob-url')

/**
 * Tells every component below where blobs load from; the app's root says it
 * once.
 */
export function provideBlobUrl(url: BlobUrl): void {
  provide(blobUrlKey, url)
}

/**
 * Where a media source loads from: its URL, or the blob it references (at
 * `thumb` when requesting a small preview of a raster image). Empty while
 * there is no source.
 */
export function useMediaUrl(
  source: () => MediaSource | undefined,
  thumb?: ThumbnailSize,
): Readonly<Ref<string>> {
  const address = useMediaAddress()
  return computed(() => {
    const value = source()
    return value ? address(value, thumb) : ''
  })
}

/**
 * Where any media source loads from, for a component that reads addresses
 * outside its render, such as a copy.
 */
export function useMediaAddress(): (source: MediaSource, thumb?: ThumbnailSize) => string {
  const blobUrl = inject(blobUrlKey, null)
  if (!blobUrl) {
    throw new Error('Nothing says where blobs load from: the app provides it with provideBlobUrl')
  }
  return (source, thumb) => source.type === 'url'
    ? source.url
    : blobUrl(source.ref, source.mediaType, thumb && isThumbnailableImage(source.mediaType) ? thumb : undefined)
}
