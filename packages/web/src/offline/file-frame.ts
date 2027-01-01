/** A download link can bypass the worker entirely. A frame reaches it,
 * but without the initiating page's ID. Ask our own controller for a URL
 * it can match once. With no acknowledgment, use the ordinary link. */
import { TRANSFER_IDLE_MS } from '@jush-ai/protocol'
import type { FileFrame } from '@jush-ai/web-ui/files/download'
import { blobRoute, fileFrame, gitRoute, PICTURE_ACTION, rawRoute } from '../direct/routes'

/** Scope the gesture to this request. A simultaneous read of the same URL
 * must not inherit it. Never set a header on a share or another origin. */
export function requestOriginal(href: string, signal?: AbortSignal): Promise<Response> {
  const url = new URL(href, location.href)
  if (navigator.serviceWorker?.controller && window.top === window && url.origin === location.origin
    && blobRoute(url.pathname) && !url.searchParams.has('thumb'))
    return fetch(url, { signal, headers: { [PICTURE_ACTION]: '1' } })
  return fetch(href, { signal })
}

// Leave time for a link click within the press on an older worker that
// doesn't recognize the request. No peer or network round trip is needed.
const ACK_MS = 1000

export function prepareFrame(href: string, name: string | null): Promise<FileFrame | null> | undefined {
  const worker = navigator.serviceWorker?.controller
  if (!worker || window.top !== window || !URL.canParse(href, location.href))
    return
  const url = new URL(href, location.href)
  if (url.origin !== location.origin)
    return
  // Save Image supplies the preview address, not the toolbar's download
  // address. Keep its pinned file version or Git revision.
  if (name !== null && (rawRoute(url.pathname) || gitRoute(url.pathname)))
    url.searchParams.set('download', 'true')
  if (fileFrame(url) !== (name === null ? 'pdf' : 'download'))
    return
  const { port1, port2 } = new MessageChannel()
  const ready = Promise.withResolvers<FileFrame | null>()
  const handled = Promise.withResolvers<boolean | undefined>()
  const close = (ok?: boolean) => {
    clearTimeout(timer)
    port1.close()
    ready.resolve(null)
    handled.resolve(ok)
  }
  let timer = setTimeout(() => close(false), ACK_MS)
  port1.onmessageerror = () => close(false)
  port1.onmessage = ({ data }) => {
    if (navigator.serviceWorker.controller !== worker || typeof data !== 'string' || !data.startsWith('#'))
      return close(false)
    ready.resolve({ url: url.href + data, handled: handled.promise })
    // If the controller changes, an ordinary download can finish without
    // telling us. Don't report it as a failure. Once the worker takes the
    // request it keeps the wait alive until the browser takes the reply.
    clearTimeout(timer)
    timer = setTimeout(() => close(), TRANSFER_IDLE_MS)
    port1.onmessage = ({ data }) => {
      if (data !== 'waiting')
        return close(data === true)
      clearTimeout(timer)
      timer = setTimeout(() => close(false), TRANSFER_IDLE_MS)
    }
  }
  try {
    worker.postMessage({ type: 'jush-file-frame', url: url.href, name }, [port2])
  } catch {
    close(false)
  }
  return ready.promise
}
