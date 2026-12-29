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
