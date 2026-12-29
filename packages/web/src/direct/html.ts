/** The only message from a preview is a hello from the server's empty,
 * opaque frame. It can never name a file or receive a second answer. */
import { watch } from 'vue'
import { DIRECT_CONNECT_MS, DIRECT_QUEUE_BYTES, PROBE_LOST_MS, UPLOAD_CHUNK_BYTES } from '@jush-ai/protocol'
import type { FileContents, HtmlPage } from '@jush-ai/web-ui/files/types'
import { openedSchema, readOpenedSchema } from '../api/generated/web-api'
import { bindingOn, type DirectRoute } from '.'
import { bytesToEnd, eitherPath, type RouteOf } from './operations'
import { ChannelRefused, openOn, type DirectPeer } from './peer'
import type { Reference } from './html-images'

interface Image {
  start: number
  end: number
  image: Blob
}

type OpenPage = NonNullable<FileContents['htmlPage']>

export function directHtml(routeOf: RouteOf, grant: OpenPage): OpenPage {
  return async (path, file, signal) => {
    const page = await grant(path, file, signal)
    const route = routeOf()
    const peer = route?.device.current()
    const prefix = /^\/api\/html\/[a-f0-9]+\//.exec(page.url)?.[0]
    if (!route?.primary || !peer || page.device !== route.deviceId || !prefix || !file.version
      || typeof MessageChannel === 'undefined' || !globalThis.crypto?.subtle || !Uint8Array.prototype.toHex)
      return page
    const device = () => bindingOn(route.scope.conversation, null)?.device
    const bound = () => {
      const current = device()
      return route.current() && !!current && !current.restricted
    }
    const live = { ...route, current: () => bound() && device()?.route !== 'server' && route.device.current() === peer }
    if (!live.current())
      return page
    const target = new URL(page.url, location.origin)
    // A kept text entry can predate revalidation. Even a file with the
    // same size and modification time can contain different scripts. Check
    // the device name resolved by the grant, not the original input path.
    const check = AbortSignal.any([signal, AbortSignal.timeout(PROBE_LOST_MS)])
    const place = decodeURIComponent(target.pathname.slice(prefix.length))
    const same = await before(check, matches(file.text, place, live, peer, check), false)
    signal.throwIfAborted()
    if (!bound())
      throw new DOMException('The device changed.', 'AbortError')
    if (!same || !live.current())
      return page
    // The browser consumes a UTF-8 signature before parsing the document.
    const text = file.text.replace(/^\uFEFF/, '')
    const frame = new URL(target)
    frame.pathname = frame.pathname.replace('/html/', '/html-open/')
    frame.searchParams.set('device', route.deviceId)
    // This challenge never goes in a request or a referrer.
    frame.hash = crypto.getRandomValues(new Uint32Array(4)).join('-')
    return {
      url: frame.href,
      connect(element, ended, failed) {
        connect(element, ended, failed, page, frame, live, bound, peer, text, target, prefix)
      },
    }
  }
}

async function matches(text: string, place: string, route: DirectRoute, peer: DirectPeer, signal: AbortSignal) {
  const bytes = new TextEncoder().encode(text)
  const digest = new Uint8Array(await crypto.subtle.digest('SHA-256', bytes)).toHex()
  signal.throwIfAborted()
  const channel = await openOn(peer, route, {
    ...route.scope, op: 'html', place, read: { kind: 'document', digest },
  }, openedSchema, true, signal)
  try {
    return (await channel.answer()).ok
  } finally {
    channel.close()
  }
}

/** The parser's import and the browser's digest can't themselves be canceled. */
async function before<T>(signal: AbortSignal, work: Promise<T>, fallback: T): Promise<T> {
  const timed = Promise.withResolvers<T>()
  const stop = () => timed.resolve(fallback)
  signal.addEventListener('abort', stop, { once: true })
  try {
    if (signal.aborted)
      stop()
    return await Promise.race([timed.promise, work.catch(() => fallback)])
  } finally {
    signal.removeEventListener('abort', stop)
  }
}

function connect(
  element: HTMLIFrameElement, ended: AbortSignal, failed: () => void, page: HtmlPage, frame: URL, route: DirectRoute,
  bound: () => boolean, peer: DirectPeer, text: string, target: URL, prefix: string,
): void {
  const waiting = new AbortController()
  const signal = AbortSignal.any([ended, waiting.signal])
  const loading = new AbortController()
  // Parse and fetch while the frame travels. The frame and the page
  // communicate only once, so a slow image must not hold the first paint.
  const pending = AbortSignal.any([ended, loading.signal])
  const prepared = prepare(text, target, prefix, route, peer, pending)
  const fallback = () => {
    if (pending.aborted)
      return
    waiting.abort()
    loading.abort()
    if (bound())
      element.src = page.url
    else
      failed()
  }
  // Losing the binding invalidates this grant even if the same device
  // returns before the images arrive. Retry must ask for a new one.
  if (!bound())
    return fallback()
  const stop = watch(bound, fallback, { flush: 'sync' })
  pending.addEventListener('abort', stop, { once: true })
  // Stop listening before sending any document bytes. In particular, a
  // timeout must not run an already delivered script a second time.
  const timer = setTimeout(fallback, DIRECT_CONNECT_MS)
  signal.addEventListener('abort', () => clearTimeout(timer), { once: true })
  window.addEventListener('message', (event) => {
    if (event.source !== element.contentWindow || event.origin !== 'null'
      || event.data?.type !== 'jush-html-frame' || event.data.url !== frame.href)
      return
    waiting.abort()
    const port = event.ports[0]
    if (!port) {
      fallback()
      return
    }
    const load = async () => {
      const images = await prepared
      if (pending.aborted)
        return
      if (!route.current()) {
        fallback()
        return
      }
      port.postMessage({ text, images })
      loading.abort()
    }
    void load().catch(fallback).finally(() => port.close())
  }, { signal })
}

/** Never block the document on an unbounded number of channels, bytes,
 * or round trips. Spend at most one transfer window on the static images
 * combined. Other references still work, through their original URLs. */
async function prepare(text: string, target: URL, prefix: string, route: DirectRoute, peer: DirectPeer, ended: AbortSignal): Promise<Image[]> {
  // The optional parse builds a tree with source offsets on the page's
  // thread. Keep its input within one small channel queue. A large page
  // still gets the document directly without constructing a second DOM.
  if (text.length > DIRECT_QUEUE_BYTES || !/<img\b/i.test(text) || /<script\b/i.test(text))
    return []
  // A quarter second is a ceiling on the extra wait for optional images,
  // including a cold import. The frame's own round trip overlaps this time.
  const signal = AbortSignal.any([ended, AbortSignal.timeout(250)])
  const saved = new Map<string, Blob>()
  let refs: Reference[] = []
  const collect = async () => {
    const { references } = await import('./html-images')
    signal.throwIfAborted()
    refs = references(text, target, prefix)
    const pending = new Map(refs.map(ref => [ref.place, ref]))
    // Leave the peer's other channels available for user actions. Each
    // worker takes a share of the window and returns the unused bytes.
    const workers = Math.min(4, pending.size)
    let left: number = UPLOAD_CHUNK_BYTES
    let free = workers
    const items = pending.values()
    const worker = async () => {
      for (const ref of items) {
        if (signal.aborted || !route.current())
          return
        const length = Math.floor(left / free)
        if (!length)
          return
        left -= length
        free--
        const image = await eitherPath(() => route, (on, bound) => readImage(on, bound, ref, length, signal),
          async () => null, 'html', (image) => image?.size ?? 0).catch(() => null)
        left += length - (image?.size ?? 0)
        free++
        if (image && !signal.aborted)
          saved.set(ref.place, image)
      }
    }
    await Promise.all(Array.from({ length: workers }, worker))
  }
  await before(signal, collect(), undefined)
  const images: Image[] = []
  for (const { start, end, place } of refs) {
    const image = saved.get(place)
    if (image)
      images.push({ start, end, image })
  }
  return images
}

async function readImage(peer: DirectPeer, route: DirectRoute, { place, type }: Reference, length: number, signal: AbortSignal) {
  const channel = await openOn(peer, route, { ...route.scope, op: 'html', place, read: { kind: 'image', length } }, readOpenedSchema, true, signal)
  try {
    const { size } = await channel.answer()
    if (size > length)
      throw new ChannelRefused('too_large', 413, 'The image does not fit the preview')
    const bytes = await bytesToEnd(() => channel.next(), size)
    return new Blob([bytes], { type })
  } catch (error) {
    signal.throwIfAborted()
    throw error
  } finally {
    channel.close()
  }
}
