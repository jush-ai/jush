import { computed, inject, provide, type InjectionKey, type Ref } from 'vue'
import type { BlobPreview, DocumentSource, MediaSource as ContentMediaSource, ToolMediaSource } from '@jush-agent/protocol'

/**
 * Where the bytes of an image, a video or a document are: an address, or a
 * blob of the user's own, which the backend serves. A transcript never holds
 * a medium's bytes.
 */
export type MediaSource = ContentMediaSource | DocumentSource | ToolMediaSource

/**
 * The original behind an image thumbnail or a video poster. Opening,
 * copying, saving and comments always use this address.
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

export type ThumbnailSize = Exclude<BlobPreview, 'waveform'>

/**
 * Where the page loads a blob of the user's own, seen as `mediaType`, or a
 * cached WebP thumbnail at `thumb`: the product's blob route, or a gallery's
 * fixture. Empty where the page has no address for it, as a program's page
 * may, which then opens nothing.
 */
export type BlobUrl = (ref: string, mediaType: string, thumb?: ThumbnailSize) => string

const blobUrlKey: InjectionKey<BlobUrl> = Symbol('blob-url')

/** A preview of an original on this page's blob route; none for a local file or an outside URL. */
export type PreviewUrl = (src: string, preview: BlobPreview) => string | undefined
const previewKey: InjectionKey<PreviewUrl> = Symbol('blob-preview')

export function usePreviewUrl(): PreviewUrl {
  return inject(previewKey, () => undefined)
}

/**
 * Only an explicit lack of a decoder (204) or an older server (unknown
 * preset, or the recording itself) asks the browser to preview the original.
 * In particular, losing the network must never start a larger download.
 */
export async function readPreview(url: string | undefined, signal: AbortSignal): Promise<Response | null> {
  if (!url)
    return null
  const response = await fetch(url, { signal })
  if (response.status === 204 || response.status === 400
    || (response.ok && response.headers.get('content-type')?.startsWith('video/'))) {
    await response.body?.cancel()
    return null
  }
  if (!response.ok)
    throw new Error(`Preview failed: ${response.status}`)
  return response
}

/**
 * Tells every component below where blobs load from; the app's root says it
 * once.
 */
export function provideBlobUrl(url: BlobUrl, preview?: PreviewUrl): void {
  provide(blobUrlKey, url)
  if (preview)
    provide(previewKey, preview)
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
