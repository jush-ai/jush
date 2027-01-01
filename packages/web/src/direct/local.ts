/** The optional HTTP leg of an original picture read. The current peer
 * names the only possible destination. Its channel authenticates one
 * checked window at a time; neither a URL nor a key goes to the worker. */
import { watch } from 'vue'
import { z } from 'zod'
import { BLOB_CHECK, BLOB_SEALED, PROBE_LOST_MS } from '@jush-ai/protocol'
import { blobOpenedSchema, type BlobCopy, type BlobDelivery, type BlobRead } from '../api/generated/web-api'
import type { DirectRoute } from '.'
import { bytesToEnd } from './operations'
import { ChannelRefused, ChannelStalled, openOn, type DirectPeer } from './peer'
import { exactBytes, windowEnd, windowRange } from './window'

let permission: PermissionStatus | undefined
let asked = false

/** The combined permission and loopback can both still be `prompt` after
 * the user refused this one. Don't use either for a local fetch. */
export async function watchLocalPermission(permissions: Permissions, allowed: () => void): Promise<boolean> {
  try {
    permission = await permissions.query({ name: 'local-network' } as unknown as PermissionDescriptor)
    permission.addEventListener('change', () => {
      if (permission?.state === 'granted')
        allowed()
    })
    return true
  } catch {
    return false
  }
}

const ipv4 = z.ipv4()
function privateAddress(address: string | null): address is string {
  if (!address || !ipv4.safeParse(address).success)
    return false
  const [a, b] = address.split('.').map(Number)
  return a === 10 || (a === 172 && b! >= 16 && b! <= 31) || (a === 192 && b === 168)
}

/** A browser can hide its own host address with mDNS. Never resolve that
 * name. The runner checks the actual source IP on TCP as well as ICE. */
function selected(ice: RTCIceTransport) {
  if (ice.state !== 'connected' && ice.state !== 'completed')
    return
  const pair = ice.getSelectedCandidatePair?.()
  if (!pair)
    return
  const { local, remote } = pair
  if (local.type !== 'host' || remote.type !== 'host' || local.protocol !== 'udp' || remote.protocol !== 'udp'
    || !local.port || !remote.port || !privateAddress(remote.address)
    || !(local.address?.endsWith('.local') || privateAddress(local.address)))
    return
  const host = `${remote.address}:${remote.port}`
  return { host, binding: `${host}:${local.port}` }
}

type Original = Extract<BlobRead, { kind: 'original' }>
interface Window {
  peer: DirectPeer
  route: DirectRoute
  copy: BlobCopy & { read: Original }
}

/** A prepared window has a channel but no HTTP request until pulled.
 * Its binding is watched past the channel's close: the runner can finish
 * the channel as soon as it accepts the GET, before decryption ends. */
class Preparation {
  private readonly stop = new AbortController()
  private expired = false
  readonly signal: AbortSignal
  readonly ready: ReturnType<Preparation['open']>

  constructor(
    readonly source: Window,
    private ice: RTCIceTransport,
    private pair: NonNullable<ReturnType<typeof selected>>,
    readonly protocol: typeof BLOB_CHECK | typeof BLOB_SEALED,
    signal: AbortSignal,
  ) {
    this.signal = AbortSignal.any([signal, this.stop.signal])
    const options = { signal: this.signal }
    ice.addEventListener('selectedcandidatepairchange', this.close, options)
    ice.addEventListener('statechange', this.check, options)
    permission?.addEventListener('change', this.check, options)
    const unwatch = watch(() => this.current(), this.check, { flush: 'sync' })
    this.signal.addEventListener('abort', unwatch, { once: true })
    this.ready = this.open()
    // A pull may never come. The caller still observes a refusal if it does.
    void this.ready.catch(this.close)
  }

  private current(): boolean {
    const { route, peer } = this.source
    return route.current() && route.device.current() === peer && peer.ice === this.ice
      && selected(this.ice)?.binding === this.pair.binding
      && (this.protocol === BLOB_CHECK || permission?.state === 'granted')
  }

  private check = () => {
    if (!this.current())
      this.close()
  }

  close = () => this.stop.abort()

  private async open() {
    const { peer, route, copy } = this.source
    const channel = await openOn(peer, route, { op: 'blob', ...route.scope, copy }, blobOpenedSchema, true, this.signal, this.protocol)
    const opened = await channel.answer()
    if (opened.length !== copy.read.length)
      throw new Error('The copy has the wrong length')
    // The ticket's lease starts before the previous window finishes.
    // A close before the pull retires the ticket. After GET starts, the
    // same close is normal and mustn't interrupt the response body.
    if (opened.delivery?.kind === 'sealed')
      void channel.closed.then(() => { this.expired = true })
    return { channel, delivery: opened.delivery }
  }

  matches({ peer, route, copy }: Window): boolean {
    const previous = this.source
    // Match by request, not by success. A refused preparation is still
    // this pull's answer, not a reason to try the same transport twice.
    return !this.expired && previous.peer === peer && previous.route.deviceId === route.deviceId
      && previous.route.scope.conversation === route.scope.conversation && previous.copy.path === copy.path
      && previous.copy.blob === copy.blob && previous.copy.size === copy.size
      && previous.copy.read.offset === copy.read.offset && previous.copy.read.length === copy.read.length
  }

  private get(delivery: BlobDelivery, signal: AbortSignal): Promise<Response> {
    signal.throwIfAborted()
    if (!this.current() || delivery.binding !== this.pair.binding || !/^[a-f0-9]{32}$/.test(delivery.ticket))
      throw new Error('The local window is no longer available')
    const options = {
      targetAddressSpace: 'local', mode: 'cors', credentials: 'omit', referrerPolicy: 'no-referrer',
      redirect: 'error', cache: 'no-store', signal,
    } as const
    return fetch(`http://${this.pair.host}/${delivery.ticket}`, options)
  }

  async ask(delivery: BlobDelivery): Promise<void> {
    if (asked || delivery.kind !== 'check' || permission?.state !== 'prompt' || document.visibilityState !== 'visible')
      return
    const checking = this.get(delivery, this.signal)
    asked = true
    const response = await checking
    await response.body?.cancel()
  }

  async receive(delivery: Extract<BlobDelivery, { kind: 'sealed' }>, next: () => void, progress?: () => void) {
    if (this.protocol !== BLOB_SEALED || permission?.state !== 'granted')
      throw new Error('Local access was not granted')
    // The local probe must give the ordinary channel time to answer before
    // the worker gives up. A slow stream that is still advancing can finish.
    const idle = new AbortController()
    const signal = AbortSignal.any([this.signal, idle.signal])
    let timer = setTimeout(() => idle.abort(), PROBE_LOST_MS)
    try {
      const response = await this.get(delivery, signal)
      const length = this.source.copy.read.length + 16 // AES-GCM's 128-bit tag
      if (response.status !== 200 || !response.body || response.headers.get('content-length') !== String(length)
        || (response.headers.get('content-encoding') ?? 'identity') !== 'identity')
        throw new Error('The local response is not a sealed window')
      signal.throwIfAborted()
      next()
      const key = await crypto.subtle.importKey('raw', Uint8Array.fromBase64(delivery.key), 'AES-GCM', false, ['decrypt'])
      const iv = Uint8Array.fromBase64(delivery.nonce)
      if (key.algorithm.name !== 'AES-GCM' || (key.algorithm as AesKeyAlgorithm).length !== 256 || iv.length !== 12)
        throw new Error('Invalid window key or nonce')
      const bytes = await exactBytes(response.body, length, (reader) => reader.read(), () => {
        clearTimeout(timer)
        timer = setTimeout(() => idle.abort(), PROBE_LOST_MS)
        progress?.()
      })
      const body = await crypto.subtle.decrypt({ name: 'AES-GCM', iv }, key, bytes)
      signal.throwIfAborted()
      if (!this.current() || body.byteLength !== this.source.copy.read.length)
        throw new Error('The local window changed')
      return new Uint8Array(body)
    } finally {
      clearTimeout(timer)
      idle.abort()
    }
  }
}

function prepare(source: Window, action: boolean, signal: AbortSignal): Preparation | undefined {
  const { peer } = source
  if (signal.aborted || !permission || window.top !== window || location.protocol !== 'https:'
    || !window.isSecureContext || !crypto.subtle || !('targetAddressSpace' in Request.prototype))
    return
  const ice = peer.ice
  const pair = ice && selected(ice)
  if (!ice || !pair)
    return
  if (permission.state === 'granted')
    return new Preparation(source, ice, pair, BLOB_SEALED, signal)
  if (action && !asked && permission.state === 'prompt')
    return new Preparation(source, ice, pair, BLOB_CHECK, signal)
}

/** The worker retains this response's port only while there's a next
 * window. It still owns the offset and must pull that exact range. */
export class PictureRead {
  private ahead?: Preparation
  // The runner can decline just this format, or the port can be busy for
  // just this read. Neither rules out the next picture on the same peer.
  private readonly fallback = new WeakSet<DirectPeer>()

  constructor(private action: boolean, private end?: number) {}

  get preferred(): Window | undefined { return this.ahead?.source }

  nextRange(offset: number): string | undefined {
    if (this.end && offset < this.end)
      return windowRange(offset, windowEnd(offset, this.end))
  }

  close(): void {
    this.ahead?.close()
    this.ahead = undefined
  }

  async read(
    source: Window, signal: AbortSignal, progress: (() => void) | undefined,
    responseEnd: number, cached: (read: Original) => boolean, continuous: boolean,
  ): Promise<Uint8Array<ArrayBuffer> | undefined> {
    const { peer, copy } = source
    const end = this.end = Math.min(copy.size, this.end ?? responseEnd)
    let part = this.ahead
    this.ahead = undefined
    if (!part?.matches(source)) {
      part?.close()
      part = this.fallback.has(peer) ? undefined : prepare(source, this.action, signal)
    }
    this.action = false
    if (!part)
      return
    const next = () => {
      const offset = copy.read.offset + copy.read.length
      if (!continuous || offset >= end)
        return
      const read: Original = { kind: 'original', offset, length: windowEnd(offset, end) - offset }
      if (cached(read))
        return
      this.ahead = prepare({ ...source, copy: { ...copy, read } }, false, signal)
    }
    try {
      const { channel, delivery } = await part.ready
      part.signal.throwIfAborted()
      if (!delivery || delivery.kind === 'check') {
        // Older runners ignore the protocol and answer on the same channel.
        if (!delivery)
          this.fallback.add(peer)
        else if (part.protocol === BLOB_CHECK)
          void part.ask(delivery).catch(() => {})
        return await bytesToEnd(() => channel.next(), copy.read.length, progress)
      }
      return await part.receive(delivery, next, progress)
    } catch (error) {
      this.close()
      signal.throwIfAborted()
      // WebRTC carries the request on both paths. A missing answer on
      // that channel isn't a failed HTTP fetch to retry on the same peer.
      if (error instanceof ChannelStalled)
        throw error
      // A full ciphertext queue says nothing about this pair's ability
      // to serve the next read. Use the ordinary channel for this pull.
      if (error instanceof ChannelRefused && error.code === 'busy')
        return undefined
      if (error instanceof ChannelRefused && error.code !== 'local_unavailable')
        throw error
      if (!source.route.current() || source.route.device.current() !== peer)
        throw new DOMException('The device changed.', 'AbortError')
      this.fallback.add(peer)
      // Only the consumer's pull may retry the failed offset on WebRTC.
      progress?.()
      return undefined
    } finally {
      part.close()
    }
  }
}
