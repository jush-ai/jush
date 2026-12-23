import { provideBlobUrl, type BlobUrl } from '@jush-agent/web-ui/agent/media-source'
import { configureBrowserDownloads } from '@jush-agent/web-ui/files/download'
import { apiUrl } from './client'

/** A page reads blobs from its own namespace, the account's or one share's. */
function blobRoute(path: string) {
  const route = apiUrl(`${path}/blobs/`)
  const preview: BlobUrl = (ref, mediaType) =>
    `${route}${encodeURIComponent(ref)}?${new URLSearchParams({ type: mediaType })}`

  // Safari can open an inline PDF even on a download link. Without `type`
  // the same route sends an attachment. Leave all other addresses alone.
  function download(url: string): string {
    if (!url.startsWith(route) && !url.startsWith(location.origin + route))
      return url
    const address = new URL(url, location.href)
    if (!address.pathname.startsWith(route))
      return url
    address.searchParams.delete('type')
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
