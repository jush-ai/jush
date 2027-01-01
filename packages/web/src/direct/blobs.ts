/**
 * The page's private blob reads. Only its current conversation's own
 * descriptions can identify a copy. They are hints: the binding, the peer
 * and the bytes all have to check out independently. No path goes to the
 * service worker or into a URL.
 */
import { toRaw } from 'vue'
import {
  blobPreviewSchema, MAX_SOURCE_BYTES, UPLOAD_CHUNK_BYTES, type AttachmentSourceDto, type BlobPreview, type ConversationAttachment,
} from '@jush-ai/protocol'
import { blobOpenedSchema, type BlobRead } from '../api/generated/web-api'
import { useSession } from '../auth/session'
import { descriptionsOf } from '../conversation/activity'
import { useConversations } from '../conversation/store'
import { useProduct } from '../state/product'
import { bindingOn, directOwner, directRouteOn, type DirectRoute } from '.'
import { bytesToEnd } from './operations'
import { ChannelFailed, failureReason, openOn, type DirectPeer } from './peer'
import type { RelayReason } from './traffic'
import { mediaHeaders, rangeAnswer, rangeBytes, rangeHeaders, rangeStatus } from './raw'
import { blobRoute } from './routes'
import { PictureRead } from './local'

interface Candidate {
  source: AttachmentSourceDto
  route: DirectRoute
  peer: DirectPeer
}

interface Snapshot {
  owner: string
  conversation: string
  blob: string
  size: number
  image: boolean
  paths: AttachmentSourceDto[]
}

interface Held {
  bytes: Uint8Array<ArrayBuffer>
  sourceSize?: string | null
}

/** A synthetic response doesn't enter the browser's HTTP cache. Keep a
 * few windows of complete originals and previews, never part of a movie.
 * The session object owns the cache, so a new account cannot inherit it. */
const kept = new WeakMap<object, Map<string, Held>>()
const CACHE_BYTES = 4 * UPLOAD_CHUNK_BYTES

// A large picture would evict every tile. Keep just its aligned windows
// separately, never arbitrary overlapping ranges or partial previews.
interface Picture {
  blob: string
  size: number
  windows: Map<number, Held>
}
const lastPicture = new WeakMap<object, Picture>()

function remember(cache: Map<string, Held>, key: string, value: Held): void {
  if (value.bytes.length > UPLOAD_CHUNK_BYTES)
    return
  cache.delete(key)
  cache.set(key, value)
  let bytes = 0
  for (const item of cache.values())
    bytes += item.bytes.length
  for (const [old, item] of cache) {
    if (bytes <= CACHE_BYTES)
      return
    cache.delete(old)
    bytes -= item.bytes.length
  }
}

function current(snapshot: Snapshot): boolean {
  return directOwner() === snapshot.owner
    && useProduct().activeConversationId === snapshot.conversation
}

function locate(blob: string, owner: string): Snapshot | null {
  const product = useProduct()
  const item = useConversations().items.find((entry) => entry.id === product.activeConversationId)
  if (!item || item.archived)
    return null
  const paths: AttachmentSourceDto[] = []
  const seen = new Set<string>()
  let size = 0
  let image = false
  const add = (description: ConversationAttachment) => {
    size = description.size
    image ||= description.mediaType.startsWith('image/')
    const sources = [...(description.copies ?? [])]
    if (description.source)
      sources.push(description.source)
    for (const source of sources) {
      const key = `${source.device}\0${source.path}`
      if (!seen.has(key)) {
        seen.add(key)
        paths.push(source)
      }
    }
  }
  for (const description of descriptionsOf(item.attachmentDescriptions, blob))
    add(description)
  for (const child of item.subagents) {
    const descriptions = item.subagentAttachments[child.id]
    if (descriptions) {
      for (const description of descriptionsOf(descriptions, blob))
        add(description)
    }
  }
  return paths.length && size > 0 ? { owner, conversation: item.id, blob, size, image, paths } : null
}

function* candidates(snapshot: Snapshot, preview: BlobPreview | null, reason?: (why: RelayReason) => void): Generator<Candidate> {
  const { conversation, size } = snapshot
  for (const source of snapshot.paths) {
    if (!current(snapshot))
      return
    const route = directRouteOn(conversation, source.device)
    const peer = route?.device.current()
    if (!route || !peer) {
      reason?.(route?.device.relayReason() ?? 'unavailable')
      continue
    }
    const canRead = () => {
      const device = bindingOn(conversation, source.device)?.device
      return current(snapshot) && route.current() && device && device.route !== 'server'
        && (!device.restricted || (!preview && size <= UPLOAD_CHUNK_BYTES))
    }
    if (canRead())
      yield { source, peer, route: { ...route, current: () => !!canRead() } }
    else
      reason?.('policy')
  }
}

/** Reactive: an original on the relay can move when a usable copy appears.
 * Never send the path or a list of the account's devices to the worker. */
export function copyPeers(blob: string): Set<DirectPeer> {
  const owner = directOwner()
  const snapshot = owner && locate(blob, owner)
  return new Set(snapshot ? Array.from(candidates(snapshot, null), ({ peer }) => peer) : [])
}

/** Only a full cache hit can replace a worker pull. */
function pictureWindow(session: object, blob: string, offset: number, length: number): Held | undefined {
  const picture = lastPicture.get(session)
  if (picture?.blob !== blob)
    return
  const start = offset - offset % UPLOAD_CHUNK_BYTES
  const held = picture.windows.get(start)
  if (held && offset - start + Math.min(length, UPLOAD_CHUNK_BYTES) <= held.bytes.length)
    return held
}

async function readCopy(
  snapshot: Snapshot, candidate: Candidate, read: BlobRead, signal: AbortSignal, progress: (() => void) | undefined,
  picture: PictureRead | undefined, session: object, end: number,
): Promise<Held> {
  const { source, route, peer } = candidate
  const { blob, size } = snapshot
  const copy = { path: source.path, blob, size, read }
  if (read.kind === 'original' && size > UPLOAD_CHUNK_BYTES && snapshot.image) {
    const local = picture ?? new PictureRead(false)
    const bytes = await local.read({ peer, route, copy: { ...copy, read } }, signal, progress, end,
      (next) => !!pictureWindow(session, blob, next.offset, next.length), !!picture)
    signal.throwIfAborted()
    if (!route.current() || route.device.current() !== peer)
      throw new DOMException('The device changed.', 'AbortError')
    if (bytes)
      return { bytes }
  }
  const channel = await openOn(peer, route, { op: 'blob', ...route.scope, copy }, blobOpenedSchema, true, signal)
  try {
    const opened = await channel.answer()
    if (read.kind === 'original' && opened.length !== read.length)
      throw new ChannelFailed('The copy has the wrong length')
    // Never allocate a decoder's arbitrary reported size. Even an
    // uncompressed 4096-square RGBA preview fits in 64 MiB.
    if (read.kind === 'preview' && opened.length > 64 * 1024 * 1024)
      throw new ChannelFailed('The preview exceeds its decoded dimensions')
    const bytes = await bytesToEnd(() => channel.next(), opened.length, progress)
    if (read.kind === 'original' && bytes.length === size) {
      const digest = new Uint8Array(await crypto.subtle.digest('SHA-256', bytes)).toHex()
      if (digest !== blob)
        throw new Error('The copy differs from the snapshot')
    }
    signal.throwIfAborted()
    if (!route.current() || route.device.current() !== peer)
      throw new DOMException('The device changed.', 'AbortError')
    return { bytes, sourceSize: opened.sourceSize }
  } finally {
    channel.close()
  }
}

/** The server's query validation. Unknown presets and incorrect types stay
 * with it, including the distinction between no preset and an empty one. */
function presetOf(url: URL): BlobPreview | null | undefined {
  if (!url.searchParams.has('thumb'))
    return null
  const preset = blobPreviewSchema.safeParse(url.searchParams.get('thumb'))
  if (!preset.success)
    return undefined
  const type = (url.searchParams.get('type') ?? 'image/*').split(';', 1)[0]!.trim().toLowerCase()
  const allowed = preset.data === 'waveform' ? type.startsWith('audio/')
    : type.startsWith('video/') || (type.startsWith('image/') && type !== 'image/svg+xml')
  return allowed ? preset.data : undefined
}

/** A complete derived answer, a checked original, or the next window of
 * one. The worker asks for the next offset only when its consumer pulls. */
export interface BlobWindow {
  status: number
  headers: Record<string, string>
  bytes: Uint8Array<ArrayBuffer>
  cached: boolean
  next?: string
}

export async function blobWindow(
  url: URL, range: string | null, signal: AbortSignal, progress?: () => void, reason?: (why: RelayReason) => void,
  windows?: PictureRead,
): Promise<BlobWindow | null> {
  const blob = blobRoute(url.pathname)
  const preset = presetOf(url)
  const user = useSession().user
  if (!blob || preset === undefined || !user || directOwner() !== user.id)
    return null
  const session = toRaw(user)
  let cache = kept.get(session)
  if (!cache)
    kept.set(session, cache = new Map())
  const key = `${blob}:${preset ?? ''}`
  let value = cache.get(key)
  let size = value?.bytes.length ?? 0
  let offset = 0
  const picture = !preset && lastPicture.get(session)
  if (picture && picture.blob === blob) {
    size = picture.size
    const part = rangeBytes(rangeAnswer(range, size))
    if (!part)
      return null
    offset = part.offset - part.offset % UPLOAD_CHUNK_BYTES
    value = pictureWindow(session, blob, part.offset, part.length)
  }
  if (value)
    windows?.close()
  const cached = !!value
  let retain = cached
  if (!value) {
    const snapshot = locate(blob, user.id)
    if (!snapshot)
      return null
    size = snapshot.size
    const part = rangeBytes(rangeAnswer(range, size))
    if (!preset && !part)
      return null
    const whole = size <= UPLOAD_CHUNK_BYTES
    offset = whole ? 0 : part?.offset ?? 0
    const read: BlobRead = preset ? { kind: 'preview', preset } : {
      kind: 'original', offset, length: whole ? size : Math.min(UPLOAD_CHUNK_BYTES, part!.length),
    }
    // A stale first path needn't displace a window already prepared on
    // another copy. Reorder only the live snapshot, never skip admission.
    const preferred = windows?.preferred
    if (preferred) {
      const index = snapshot.paths.findIndex(({ device, path }) =>
        device === preferred.route.deviceId && path === preferred.copy.path)
      if (index > 0)
        snapshot.paths.unshift(...snapshot.paths.splice(index, 1))
    }
    for (const candidate of candidates(snapshot, preset, reason)) {
      signal.throwIfAborted()
      try {
        value = await readCopy(snapshot, candidate, read, signal, progress, windows, session, part ? part.offset + part.length : size)
        break
      } catch (error) {
        windows?.close()
        signal.throwIfAborted()
        reason?.(failureReason(error))
        if (error instanceof ChannelFailed)
          candidate.route.device.failed(candidate.peer)
      }
    }
    if (!value || !current(snapshot))
      return null
    if (preset) {
      size = value.bytes.length
    } else if (!whole && snapshot.image && size <= MAX_SOURCE_BYTES && offset % UPLOAD_CHUNK_BYTES === 0
      && value.bytes.length === Math.min(UPLOAD_CHUNK_BYTES, size - offset)) {
      let last = lastPicture.get(session)
      if (last?.blob !== blob)
        lastPicture.set(session, last = { blob, size, windows: new Map() })
      last.windows.set(offset, value)
      retain = true
    }
  }
  if (size === value.bytes.length) {
    remember(cache, key, value)
    retain = true
  }
  const waveform = preset === 'waveform'
  const part = rangeAnswer(waveform ? null : range, size)
  const wanted = rangeBytes(part)
  if (!wanted)
    return null
  const headers: Record<string, string> = {
    'cache-control': 'private, max-age=31536000, immutable', vary: 'Cookie',
    'content-length': String(wanted.length),
    ...(waveform ? { 'content-type': 'application/json', 'x-content-type-options': 'nosniff' }
      : { ...mediaHeaders(preset ? 'image/webp' : url.searchParams.get('type')), ...rangeHeaders(part) }),
  }
  if (preset && !waveform && value.sourceSize && /^\d+x\d+$/.test(value.sourceSize))
    headers['x-jush-source-size'] = value.sourceSize
  // Transferring the buffer detaches it. Keep the checked bytes on the page.
  const start = wanted.offset - offset
  const bytes = retain ? value.bytes.slice(start, start + wanted.length) : value.bytes
  const next = windows?.nextRange(wanted.offset + bytes.length)
  return { status: rangeStatus(part), headers, bytes, cached, next }
}
