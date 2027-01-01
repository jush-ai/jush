import {
  OPEN_CONVERSATION,
  WORKER_LOG,
  WORDS_CACHE,
  WORDS_KEY,
  notificationWordsSchema,
  productPage,
  pushedNotification,
  type NotificationWords,
} from './notifications'
import { DIRECT_CONNECT_MS, TRANSFER_IDLE_MS } from '@jush-ai/protocol'
import { mediaHeaders } from '../direct/raw'
import { blobRoute, fileFrame, gitRoute, rawRoute } from '../direct/routes'
import { answerRead } from './transfers'

/**
 * The page's one service worker, served from the root so that its scope is the
 * whole origin. It has three jobs:
 *
 * - The direct channel's raw requests
 *   (`packages/web/src/direct/raw-bridge.ts`): a `GET` of a conversation's raw
 *   file route, a Git revision (including `HEAD`), or a private blob goes to the
 *   page that made it. The page answers it over its direct channel when it has
 *   one to the conversation's device, or sends it to the network.
 *   A native download or PDF frame names that page once, before opening.
 * - Opening offline: a navigation of the app goes to the network first and,
 *   only when the network fails, is answered with the page of the build that
 *   last ran. That build's hashed files are kept as its pages fetch them and
 *   answered from the cache. One build is kept.
 * - Push notifications: it shows every push the backend sends, worded from the
 *   words the page left it, since a browser shows one of its own for a push
 *   that shows none, or ends the subscription. One whose words cannot be read
 *   still shows. A click on one opens its conversation, in a page of the
 *   product that is open, never a share's, or a new one.
 *
 * It answers nothing else from a cache: not `build.json`, other API calls, the page
 * connection or a share's page. It imports only what needs no page.
 */

declare const self: ServiceWorkerGlobalScope

/** Where a build's hashed files lie, whose names change with their content. */
const HASHED = '/assets/'

/**
 * The prefix of a build's cache, `jush-build-<id>`: the build's page under
 * `PAGE_KEY`, its hashed files under their own URLs, and, once a page of the
 * build ran, `RAN_KEY`.
 */
const BUILD_CACHE = 'jush-build-'
const PAGE_KEY = '/'
/** Marks the build whose page last ran, the one a failed navigation is answered with. */
const RAN_KEY = '/.jush-ran'

/** What a proxy in front of the backend answers while the backend is away. */
const PROXY_AWAY = new Set([502, 503, 504])

/** The build a page names in its `<meta name="jush-build">`, which `vite build` writes in. */
const BUILD_META = /<meta name="jush-build" content="([^"]+)"/

/**
 * The build each page of this origin runs, by its client id, as soon as
 * the worker knows it: from the page its navigation brought, or from the
 * page's own word (`jush-page`) when the worker did not answer its
 * navigation, as on the first visit. The web browser stops an idle worker
 * while its pages stay open, so each is kept in `CLIENTS` too, which a
 * worker started again reads.
 */
const clientBuilds = new Map<string, Promise<string | null>>()

/** The cache of each page's build, under `/<client id>`, for a worker started again. */
const CLIENTS = 'jush-clients'

/** Notes that client `id` runs the build `build` resolves with, once it does. */
function setClientBuild(id: string, build: Promise<string | null>): Promise<void> {
  clientBuilds.set(id, build)
  return build.then(async (known) => {
    if (known)
      await (await caches.open(CLIENTS)).put(`/${id}`, new Response(known))
  })
}

/** The build client `id` runs; read back from `CLIENTS` by a worker started again. */
function clientBuild(id: string): Promise<string | null> {
  let build = clientBuilds.get(id)
  if (!build) {
    build = caches.open(CLIENTS)
      .then((cache) => cache.match(`/${id}`))
      .then((kept) => kept?.text() ?? null)
    clientBuilds.set(id, build)
  }
  return build
}

self.addEventListener('install', () => {
  void self.skipWaiting()
})

self.addEventListener('activate', (event) => {
  event.waitUntil(self.clients.claim())
})

self.addEventListener('fetch', (event) => {
  const url = new URL(event.request.url)
  if (url.origin !== self.location.origin)
    return
  if (event.request.mode === 'navigate' && event.request.destination === 'iframe') {
    const open = frames.get(url.href)
    if (open && event.request.method === 'GET' && event.request.credentials !== 'omit') {
      open(event)
      return
    }
  }
  const git = gitRoute(url.pathname)
  if (event.request.method !== 'GET' && !(git && event.request.method === 'HEAD'))
    return
  if ((git || blobRoute(url.pathname) || rawRoute(url.pathname)) && event.clientId && event.request.credentials !== 'omit')
    event.respondWith(answerRead(event.request, self.clients.get(event.clientId)))
  else if (event.request.mode === 'navigate' && isAppPage(url.pathname))
    event.respondWith(navigate(event))
  else if (url.pathname.startsWith(HASHED))
    event.respondWith(hashed(event))
})

self.addEventListener('message', (event) => {
  const source = event.source
  if (isRecord(event.data) && event.data.type === 'jush-file-frame') {
    const port = event.ports[0]
    if (port && source && 'id' in source && source.type === 'window'
      && (source.frameType === 'top-level' || source.frameType === 'auxiliary')
      && isAppPage(new URL(source.url).pathname))
      event.waitUntil(reserveFrame(source.id, port, event.data.url, event.data.name))
    return
  }
  const said = readPage(event.data)
  // A page is a client of the worker, the one source with an id.
  if (!said || !source || !('id' in source))
    return
  event.waitUntil(Promise.all([setClientBuild(source.id, Promise.resolve(said.build)), ran(said.build, said.files)]))
})

/** A fragment never goes to the server. Bind it to the whole URL, including
 * the device, version, and query, not to the last tab to ask for this file. */
const frames = new Map<string, (event: FetchEvent) => void>()

async function reserveFrame(id: string, port: MessagePort, href: unknown, name: unknown): Promise<void> {
  const url = typeof href === 'string' && URL.canParse(href) ? new URL(href) : null
  if (!url || url.origin !== self.location.origin || (name !== null && typeof name !== 'string')
    || fileFrame(url) !== (name === null ? 'pdf' : 'download')) {
    port.postMessage(null)
    port.close()
    return
  }
  const key = `#${crypto.randomUUID()}`
  const address = url.href + key
  const claimed = Promise.withResolvers<void>()
  const release = () => {
    clearTimeout(timer)
    frames.delete(address)
    claimed.resolve()
  }
  // A pane can close before its frame opens. This wait is for navigation
  // alone, not for any part of the file to arrive.
  const timer = setTimeout(() => {
    release()
    port.close()
  }, DIRECT_CONNECT_MS)
  frames.set(address, (event) => {
    release()
    // A slow peer, then the relay, can take longer for their headers
    // than either path's idle wait. The page needs to know we still
    // own this navigation, not the progress of the body.
    const waiting = () => port.postMessage('waiting')
    waiting()
    const timer = setInterval(waiting, TRANSFER_IDLE_MS / 2)
    const answer = frameAnswer(event.request, url, id, name).catch(frameFailure)
    event.respondWith(answer)
    event.waitUntil(Promise.all([answer, event.handled]).then(
      ([response]) => port.postMessage(response.ok),
      () => port.postMessage(false),
    ).finally(() => {
      clearInterval(timer)
      port.close()
    }))
  })
  port.postMessage(key)
  return claimed.promise
}

// Firefox can retry a navigation outside the worker on Response.error()
// or rejection. An inert HTTP reply ends the navigation exactly once.
function frameFailure(): Response {
  return new Response(null, { status: 502, headers: {
    'content-type': 'text/plain', 'cache-control': 'no-store', 'x-content-type-options': 'nosniff',
    'content-security-policy': "default-src 'none'; sandbox",
  } })
}

/** The download link normally supplies an attachment's name. A frame
 * needs it in the response instead. Never display an unexpected document. */
async function frameAnswer(request: Request, url: URL, id: string, name: string | null): Promise<Response> {
  const read = new Request(url, {
    mode: 'same-origin', redirect: 'error', headers: request.headers, credentials: request.credentials,
    signal: request.signal, cache: request.cache,
  })
  const response = await answerRead(read, self.clients.get(id), name !== null)
  const headers = new Headers(response.headers)
  const expected = name === null ? headers.get('content-type') === 'application/pdf'
    : /^attachment(?:;|$)/i.test(headers.get('content-disposition') ?? '')
  if (!response.ok || !expected) {
    void response.body?.cancel().catch(() => {})
    return frameFailure()
  }
  if (!name || !blobRoute(url.pathname))
    return response
  for (const [key, value] of Object.entries(mediaHeaders(null, true, name.toWellFormed())))
    headers.set(key, value)
  return new Response(response.body, { status: response.status, statusText: response.statusText, headers })
}

self.addEventListener('push', (event) => {
  event.waitUntil(showPush(event.data))
})

self.addEventListener('notificationclick', (event) => {
  event.notification.close()
  const conversationId = conversationOf(event.notification.data)
  if (conversationId)
    event.waitUntil(openConversation(conversationId))
})

/** Shows the push `data` carries; one that does not read still shows, as every push must. */
async function showPush(data: PushMessageData | null): Promise<void> {
  let message: unknown = null
  try {
    message = data?.json() ?? null
  } catch (error) {
    await tellPages('push.unreadable', { where: 'json', error_class: error instanceof Error ? error.name : typeof error })
  }
  const told: Promise<void>[] = []
  const shown = await pushedNotification(message, words, (event, fields) => told.push(tellPages(event, fields)))
  await Promise.all(told)
  await self.registration.showNotification(shown.title, shown.options)
}

/** Tells the open pages of a failure, for them to write in the log (`WORKER_LOG`). */
async function tellPages(event: string, fields: Record<string, string | number>): Promise<void> {
  for (const page of await self.clients.matchAll({ type: 'window', includeUncontrolled: true })) {
    page.postMessage({ type: WORKER_LOG, event, fields })
  }
}

/** The words the page left; none before it left any, or when they do not read. */
async function words(): Promise<NotificationWords | null> {
  const kept = await (await caches.open(WORDS_CACHE)).match(WORDS_KEY)
  if (!kept)
    return null
  const parsed = notificationWordsSchema.safeParse(await kept.json().catch(() => null))
  return parsed.success ? parsed.data : null
}

/** The conversation a notification's data names. */
function conversationOf(data: unknown): string | null {
  return isRecord(data) && typeof data.conversationId === 'string' ? data.conversationId : null
}

/**
 * Opens the conversation in a page of the product: the focused one, else
 * one that is visible, else any open one, brought forward, which opens it
 * as a click of its own would; else a new one.
 */
async function openConversation(conversationId: string): Promise<void> {
  const page = productPage(await self.clients.matchAll({ type: 'window', includeUncontrolled: true }))
  if (!page) {
    await self.clients.openWindow(`/chat/${encodeURIComponent(conversationId)}`)
    return
  }
  page.postMessage({ type: OPEN_CONVERSATION, conversationId })
  await page.focus()
}

/**
 * Whether a navigation to `path` is one of the app's pages, which the
 * backend answers with `index.html`: an extensionless path outside the API,
 * a share's page and the published files. What a user published is never the
 * app's page: kept as one, it would run with the app's origin.
 */
function isAppPage(path: string): boolean {
  if (path.startsWith('/api/') || path.startsWith('/s/') || path.startsWith('/p/'))
    return false
  return !/\.[^/]*$/.test(path)
}

/**
 * A navigation of the app: the network's answer, whose page the worker
 * keeps under its build; only when the network fails, the page of the build
 * that last ran.
 */
async function navigate(event: FetchEvent): Promise<Response> {
  const settled = Promise.withResolvers<string | null>()
  if (event.resultingClientId)
    event.waitUntil(setClientBuild(event.resultingClientId, settled.promise))
  let response: Response
  try {
    response = await fetch(event.request)
  } catch (error) {
    settled.resolve(null)
    const page = await lastPage()
    if (page)
      return page
    throw error
  }
  const isPage = response.ok && (response.headers.get('content-type') ?? '').startsWith('text/html')
  if (!isPage) {
    settled.resolve(null)
    // A proxy in front of the backend that says it is away, as Cloudflare
    // does while a server restarts, fails the navigation as no network does.
    if (PROXY_AWAY.has(response.status))
      return (await lastPage()) ?? response
    return response
  }
  const kept = response.clone()
  event.waitUntil(keepPage(kept).then(settled.resolve, () => settled.resolve(null)))
  return response
}

/**
 * Keeps `response`, a page of the app, under the build it names, or only
 * when it names `only`; answers the build it kept it under.
 */
async function keepPage(response: Response, only?: string): Promise<string | null> {
  const text = await response.text()
  const build = BUILD_META.exec(text)?.[1] ?? null
  if (!build || (only !== undefined && build !== only))
    return null
  const cache = await caches.open(BUILD_CACHE + build)
  await cache.put(PAGE_KEY, new Response(text, { headers: { 'content-type': 'text/html' } }))
  return build
}

/** The page of the build that last ran, if the worker keeps one. */
async function lastPage(): Promise<Response | null> {
  for (const name of await caches.keys()) {
    if (!name.startsWith(BUILD_CACHE))
      continue
    const cache = await caches.open(name)
    if (await cache.match(RAN_KEY))
      return (await cache.match(PAGE_KEY)) ?? null
  }
  return null
}

/**
 * A hashed file of a build, which never changes: from the cache when a
 * build keeps it, else from the network, kept under the build of the page
 * that fetched it.
 */
async function hashed(event: FetchEvent): Promise<Response> {
  const kept = await caches.match(event.request)
  if (kept)
    return kept
  const response = await fetch(event.request)
  if (response.status === 200) {
    const copy = response.clone()
    event.waitUntil(keepFile(event.clientId, event.request, copy))
  }
  return response
}

async function keepFile(clientId: string, request: Request, response: Response): Promise<void> {
  const build = await clientBuild(clientId)
  if (!build)
    return
  const cache = await caches.open(BUILD_CACHE + build)
  await cache.put(request, response)
}

/**
 * A page of `build` ran: it is the build a failed navigation is answered
 * with, every other build's cache goes, and the files the page fetched
 * before the worker answered its requests are kept, with its page.
 */
async function ran(build: string, files: string[]): Promise<void> {
  const name = BUILD_CACHE + build
  // The builds of pages that are gone are no one's any more.
  const open = new Set((await self.clients.matchAll({ includeUncontrolled: true })).map((client) => `/${client.id}`))
  const clients = await caches.open(CLIENTS)
  for (const kept of await clients.keys()) {
    const key = new URL(kept.url).pathname
    if (!open.has(key))
      await clients.delete(key)
  }
  // The caches of before the product took the name Jush are no one's either;
  // this goes with the other migrations when the history starts again.
  for (const other of await caches.keys()) {
    if ((other.startsWith(BUILD_CACHE) && other !== name) || other.startsWith('demi-'))
      await caches.delete(other)
  }
  const cache = await caches.open(name)
  await cache.put(RAN_KEY, new Response(null, { status: 204 }))
  if (!(await cache.match(PAGE_KEY))) {
    // The page came before the worker answered its navigation: the
    // backend's page now is kept if it is still of this build.
    // A page the network cannot give now is kept by the next navigation.
    const response = await fetch(PAGE_KEY, { headers: { accept: 'text/html' } }).catch(() => null)
    if (response?.ok)
      await keepPage(response, build)
  }
  for (const file of files) {
    if (await cache.match(file))
      continue
    // A file the network cannot give now is kept when a page fetches it next.
    const response = await fetch(file).catch(() => null)
    if (response?.status === 200)
      await cache.put(file, response)
  }
}

/** A page's word that it runs `build`, with the hashed files it fetched so far; none for another message. */
function readPage(value: unknown): { build: string; files: string[] } | null {
  if (!isRecord(value) || value.type !== 'jush-page' || typeof value.build !== 'string' || !Array.isArray(value.files))
    return null
  const files: string[] = []
  for (const file of value.files) {
    if (typeof file !== 'string' || !file.startsWith(HASHED))
      return null
    files.push(file)
  }
  return { build: value.build, files }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null
}
