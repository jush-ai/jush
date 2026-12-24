import { isThumbnailableImage, provideBlobUrl, type BlobUrl } from '@jush-ai/web-ui/agent/media-source'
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
    return address.href
  }
  return { preview, download }
}

export const blobUrl = blobRoute('').preview

/** Sets up both forms of the page's blob addresses at its root. */
export function providePageBlobs(path = ''): BlobUrl {
  const route = blobRoute(path)
  provideBlobUrl(route.preview)
  configureBrowserDownloads(route.download)
  return route.preview
}
