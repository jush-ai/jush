import { previewMediaType } from '@jush-ai/protocol'

/** From a deliberate zoom or copy to the controlling worker, not the relay. */
export const PICTURE_ACTION = 'X-Jush-Picture-Action'

/** Only a private, content-addressed route. A share never asks a device. */
export function blobRoute(pathname: string): string | null {
  return /^\/api\/blobs\/([0-9a-f]{64})$/.exec(pathname)?.[1] ?? null
}

/** A revision is one bounded answer, never a resumable working file. */
export function gitRoute(pathname: string): string | null {
  const match = /^\/api\/conversations\/([^/]+)\/changes\/raw$/.exec(pathname)
  if (!match)
    return null
  try {
    const conversation = decodeURIComponent(match[1]!)
    return conversation.includes('/') ? null : conversation
  } catch {
    return null
  }
}

/** The same raw file routes in the worker and its page. A malformed URL stays with the server. */
export function rawRoute(pathname: string): { conversation: string; device: string | null } | null {
  const match = /^\/api\/conversations\/([^/]+)(?:\/devices\/([^/]+))?\/fs\/raw$/.exec(pathname)
  if (!match)
    return null
  try {
    const conversation = decodeURIComponent(match[1]!)
    const device = match[2] ? decodeURIComponent(match[2]) : null
    return conversation.includes('/') || device?.includes('/') ? null : { conversation, device }
  } catch {
    return null
  }
}

/** Frame navigations have no initiating client ID. Only a native save or
 * an inline PDF on the private read routes can reserve one. */
export function fileFrame(url: URL): 'download' | 'pdf' | null {
  const { pathname, searchParams: query } = url
  if (url.hash || url.username || url.password)
    return null
  if (blobRoute(pathname)) {
    if (query.has('thumb'))
      return null
    const type = query.get('type')
    return type === null ? 'download' : type === 'application/pdf' ? 'pdf' : null
  }
  const path = query.get('path')
  if (!path || (!rawRoute(pathname) && !gitRoute(pathname)))
    return null
  if (query.get('download') === 'true')
    return 'download'
  return previewMediaType(path) === 'application/pdf' ? 'pdf' : null
}
