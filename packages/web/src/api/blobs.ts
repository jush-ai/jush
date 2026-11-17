import { provideBlobUrl, type BlobUrl } from '@jush-agent/web-ui/agent/media-source'
import { configureBrowserDownloads } from '@jush-agent/web-ui/files/download'
import { apiUrl } from './client'

/** A page reads blobs from its own namespace, the account's or one share's. */
function blobRoute(path: string) {
  // Read at each use: a program's page says where its API is only once its
  // elements start, after this module loads.
  const route = () => apiUrl(`${path}/blobs/`)
  const preview: BlobUrl = (ref, mediaType) =>
    `${route()}${encodeURIComponent(ref)}?${new URLSearchParams({ type: mediaType })}`

  // Safari can open an inline PDF even on a download link. Without `type`
  // the same route sends an attachment. Leave all other addresses alone.
  function download(url: string): string {
    const prefix = route()
    if (!url.startsWith(prefix) && !url.startsWith(location.origin + prefix))
      return url
    const address = new URL(url, location.href)
    if (!address.pathname.startsWith(prefix))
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
