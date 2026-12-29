/** A weak version is useful for vetoing a move, not authorizing one.
 * Keep receipts only for the delivered prefix, then pin the original
 * interval and check the bytes of every resumed window. */
import { READ_BLOCK_BYTES, UPLOAD_CHUNK_BYTES } from '@jush-ai/protocol'
import { rangeAnswer, rangeBytes, rangeHeaders, rangeStatus } from '../direct/raw'
import { ReadFailed, type Resume } from './read-port'

export interface Span {
  offset: number
  length: number
  size: number
}

/** Do not accept 200 for a part even if the lengths happen to agree.
 * Raw relay responses are deliberately chunked, not Content-Length. */
export function span(response: Response, range: string | null, file: boolean): Span | null {
  const { status, headers } = response
  const length = headers.get('content-length')
  const size = Number(file ? headers.get('x-jush-read-size') : status === 206 ? headers.get('content-range')?.split('/')[1] : length)
  if (!Number.isSafeInteger(size) || size < 1 || (headers.get('content-encoding') ?? 'identity') !== 'identity')
    return null
  const part = rangeAnswer(range, size)
  const bytes = rangeBytes(part)
  if (!bytes || status !== rangeStatus(part) || (length !== null && bytes.length !== Number(length))
    || (rangeHeaders(part)['content-range'] ?? null) !== headers.get('content-range'))
    return null
  return { ...bytes, size }
}

const hash = async (bytes: Uint8Array<ArrayBuffer>) => new Uint8Array(await crypto.subtle.digest('SHA-256', bytes))
const digest = (value: string | null): value is string => !!value && /^[0-9a-f]{64}$/.test(value)

function identity(headers: Headers) {
  const device = headers.get('x-jush-read-device')
  const stamp = headers.get('x-jush-read-stamp')
  const epoch = headers.get('x-jush-read-at')?.match(/^(.+)\.\d+$/)?.[1]
  const version = headers.get('etag')
  return device && digest(stamp) && epoch && version ? { device, stamp, epoch, version } : null
}

/** One partial block and 32 bytes per completed block. As on the runner,
 * a larger receipt than one window cannot be used for a move. */
export class Receipt {
  private partial = new Uint8Array(0)
  private used = 0
  private blocks: Uint8Array<ArrayBuffer>[] = []
  private pinned: string | null = null

  private constructor(private part: Span, private file: NonNullable<ReturnType<typeof identity>>) {}

  static of(response: Response, part: Span): Receipt | null {
    const file = identity(response.headers)
    if (!file || !globalThis.crypto?.subtle || Math.ceil(part.length / READ_BLOCK_BYTES) * 32 > UPLOAD_CHUNK_BYTES)
      return null
    return new Receipt(part, file)
  }

  get device(): string { return this.file.device }

  async add(bytes: Uint8Array): Promise<void> {
    if (this.pinned)
      return
    if (!this.partial.length)
      this.partial = new Uint8Array(Math.min(this.part.length, READ_BLOCK_BYTES))
    for (let at = 0; at < bytes.length;) {
      const n = Math.min(this.partial.length - this.used, bytes.length - at)
      this.partial.set(bytes.subarray(at, at + n), this.used)
      this.used += n
      at += n
      if (this.used === READ_BLOCK_BYTES) {
        this.blocks.push(await hash(this.partial))
        this.used = 0
      }
    }
  }

  async proof(): Promise<Resume> {
    const { device, stamp } = this.file
    const { offset: start, length } = this.part
    const end = start + length
    if (this.pinned)
      return { device, proof: { stamp, start, end, check: { kind: 'interval', hash: this.pinned } } }
    const bytes = new Uint8Array((this.blocks.length + Number(this.used > 0)) * 32)
    this.blocks.forEach((block, i) => bytes.set(block, i * 32))
    if (this.used)
      bytes.set(await hash(this.partial.subarray(0, this.used)), this.blocks.length * 32)
    return { device, proof: { stamp, start, end, check: { kind: 'prefix', hash: (await hash(bytes)).toHex() } } }
  }

  /** Don't let a failed optional upgrade commit a new identity. */
  async check(response: Response, bytes: Uint8Array<ArrayBuffer>): Promise<void> {
    const now = identity(response.headers)
    const interval = response.headers.get('x-jush-read-digest')
    const window = response.headers.get('x-jush-read-window')
    if (!now || now.device !== this.device || now.stamp !== this.file.stamp || now.epoch !== this.file.epoch
      || now.version !== this.file.version || !digest(interval) || (this.pinned && interval !== this.pinned)
      || !digest(window) || (await hash(bytes)).toHex() !== window)
      throw new ReadFailed('changed')
    this.pinned = interval
    this.blocks = []
    this.partial = new Uint8Array(0)
    this.used = 0
  }
}
