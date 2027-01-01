import { isThumbnailableImage, provideBlobUrl, type BlobUrl, type PreviewUrl } from '@jush-ai/web-ui/agent/media-source'
import { configureBrowserDownloads } from '@jush-ai/web-ui/files/download'
import { apiUrl } from './client'

/** A page reads blobs from its own namespace, the account's or one share's. */
function blobRoute(path: string) {
  const prefix = apiUrl(`${path}/blobs/`)
  const preview: BlobUrl = (ref, mediaType, thumb) => {
    const params = new URLSearchParams({ type: mediaType })
    if (thumb && isThumbnailableImage(mediaType))
      params.set('thumb', thumb)
    return `${prefix}${encodeURIComponent(ref)}?${params}`
  }

  const derived: PreviewUrl = (src, preset) => {
    if (!src.startsWith(prefix) && !src.startsWith(location.origin + prefix))
      return undefined
    const address = new URL(src, location.href)
    if (!address.pathname.startsWith(prefix))
      return undefined
    const type = address.searchParams.get('type')?.split(';', 1)[0]?.toLowerCase()
    if (!type || (preset === 'waveform' ? !type.startsWith('audio/') : !type.startsWith('video/') && !isThumbnailableImage(type)))
      return undefined
    // A hover card plays animations. Only the card presets distinguish an
    // animated PNG or WebP from a still; small tile keys can hold old stills.
    if (type === 'image/gif' || type === 'image/avif')
      return undefined
    const card = (type === 'image/png' || type === 'image/webp') && (preset === 'sm' || preset === 'md')
    address.searchParams.set('thumb', card ? 'lg' : preset)
    if (type.startsWith('image/'))
      address.searchParams.set('preview', 'only')
    return address.href
  }

  // Safari can open an inline PDF even on a download link. Without `type`
  // (and `thumb`) the same route sends the original bytes as an attachment.
  // Leave all other addresses alone.
  function download(url: string): string {
    if (!url.startsWith(prefix) && !url.startsWith(location.origin + prefix))
      return url
    const address = new URL(url, location.href)
    if (!address.pathname.startsWith(prefix))
      return url
    address.searchParams.delete('type')
    address.searchParams.delete('thumb')
    address.searchParams.delete('preview')
    return address.href
  }
  return { preview, derived, download }
}

export const blobUrl = blobRoute('').preview

/** Sets up both forms of the page's blob addresses at its root. */
export function providePageBlobs(path = ''): BlobUrl {
  const route = blobRoute(path)
  provideBlobUrl(route.preview, route.derived)
  configureBrowserDownloads(route.download)
  return route.preview
}
