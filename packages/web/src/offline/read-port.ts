/** One request to the page, one reply at a time. A missing or suspended
 * page must not strand the worker. Progress extends the wait but never
 * creates another outstanding pull. */
import { DIRECT_CONNECT_MS, TRANSFER_IDLE_MS } from '@jush-ai/protocol'
import { z } from 'zod'
import type { ReadProof } from '../api/generated/web-api'
import { relayReason, type RelayReason } from '../direct/traffic'

export interface Sender {
  url: string
  postMessage(message: unknown, transfer: MessagePort[]): void
}

export interface Resume {
  device: string
  proof: ReadProof
}

export class ReadFailed extends Error {
  constructor(readonly reason: RelayReason) {
    super(`The read could not continue: ${reason}`)
  }
}

const head = z.object({
  status: z.union([z.literal(200), z.literal(206), z.literal(304), z.literal(416)]),
  headers: z.record(z.string(), z.string()),
})
const first = z.discriminatedUnion('type', [
  z.object({ type: z.literal('network'), reason: relayReason.optional(), device: z.string().optional() }),
  head.extend({ type: z.literal('answer'), body: z.boolean() }),
  head.extend({ type: z.literal('window'), bytes: z.instanceof(Uint8Array), cached: z.boolean() }),
])

export interface Answer {
  response: Response
  /** Only a blob can return less than the span its headers describe. */
  window?: Uint8Array<ArrayBuffer>
  cached?: boolean
}

class Port {
  private readonly port: MessagePort
  private waiting?: PromiseWithResolvers<unknown>
  private timer?: ReturnType<typeof setTimeout>
  private ended?: ReadFailed
  private limit = DIRECT_CONNECT_MS

  constructor(private signal: AbortSignal, client: Sender, message: unknown) {
    signal.throwIfAborted()
    const { port1, port2 } = new MessageChannel()
    this.port = port1
    port1.onmessage = ({ data }) => {
      if (data?.type === 'progress') {
        if (this.waiting)
          this.reset(this.limit)
        return
      }
      if (data?.type === 'failed')
        return this.close(relayReason.safeParse(data.reason).data ?? 'failed')
      clearTimeout(this.timer)
      if (!this.waiting)
        return this.close('failed')
      this.waiting.resolve(data)
      this.waiting = undefined
    }
    port1.onmessageerror = () => this.close('failed')
    signal.addEventListener('abort', this.cancel, { once: true })
    try {
      client.postMessage(message, [port2])
    } catch {
      this.close('unavailable')
    }
  }

  private reset(ms: number): void {
    clearTimeout(this.timer)
    this.timer = setTimeout(() => this.close('stalled'), ms)
  }

  private cancel = () => this.close('failed')

  close(reason: RelayReason = 'none'): void {
    if (this.ended)
      return
    clearTimeout(this.timer)
    this.signal.removeEventListener('abort', this.cancel)
    this.port.postMessage({ type: 'cancel' })
    this.port.close()
    this.ended = new ReadFailed(reason)
    this.waiting?.reject(this.ended)
    this.waiting = undefined
  }

  next(pull = false, limit = DIRECT_CONNECT_MS): Promise<unknown> {
    if (this.ended)
      return Promise.reject(this.ended)
    this.limit = limit
    this.reset(limit)
    this.waiting = Promise.withResolvers()
    if (pull)
      this.port.postMessage({ type: 'pull' })
    return this.waiting.promise
  }
}

export async function pageRead(
  client: Sender, request: Request, range: string | null, signal: AbortSignal, resume?: Resume, device?: string,
): Promise<Answer | { reason: RelayReason; device?: string }> {
  const port = new Port(signal, client, {
    type: 'jush-direct-raw', transfer: true, cachedWindows: true, url: request.url, range, resume, device, head: request.method === 'HEAD',
    ifNoneMatch: resume ? null : request.headers.get('if-none-match'),
  })
  try {
    const answer = first.parse(await port.next(false, resume ? TRANSFER_IDLE_MS : DIRECT_CONNECT_MS))
    signal.throwIfAborted()
    if (answer.type === 'network') {
      port.close()
      return { reason: answer.reason ?? 'unsupported', device: answer.device }
    }
    const { status, headers } = answer
    if (answer.type === 'window') {
      port.close()
      if (!answer.bytes.length || !(answer.bytes.buffer instanceof ArrayBuffer))
        throw new ReadFailed('failed')
      const window = new Uint8Array(answer.bytes.buffer, answer.bytes.byteOffset, answer.bytes.byteLength)
      return { response: new Response(null, { status, headers }), window, cached: answer.cached }
    }
    if (!answer.body) {
      port.close()
      return { response: new Response(null, { status, headers }) }
    }
    if (!headers['x-jush-read-size'])
      throw new ReadFailed('unsupported')
    const body = new ReadableStream<Uint8Array>({
      async pull(controller) {
        const data = await port.next(true)
        if (data && typeof data === 'object' && 'type' in data) {
          if (data.type === 'bytes' && 'bytes' in data && data.bytes instanceof Uint8Array && data.bytes.length) {
            controller.enqueue(data.bytes)
            return
          }
          if (data.type === 'end') {
            port.close()
            controller.close()
            return
          }
        }
        port.close('failed')
        throw new ReadFailed('failed')
      },
      cancel: () => port.close(),
    }, { highWaterMark: 0 })
    return { response: new Response(body, { status, headers }) }
  } catch (error) {
    port.close()
    signal.throwIfAborted()
    return { reason: error instanceof ReadFailed ? error.reason : 'failed' }
  }
}

/** Wake just the outstanding network read. Racing a shared promise on
 * every chunk would keep all its callbacks until the peer finally opens. */
export class Offer {
  private port?: MessagePort
  private wake?: () => void
  private ready = false

  get offered(): boolean {
    if (!this.port && !this.ready)
      this.listen()
    return this.ready
  }

  constructor(private client: Sender, private url: string, private device?: string, private peers?: string) {
    this.listen()
  }

  /** Wait for another choice, not the very offer that just failed. */
  following(): Offer | undefined {
    return this.peers ? new Offer(this.client, this.url, this.device, this.peers) : undefined
  }

  private listen(): void {
    const { port1, port2 } = new MessageChannel()
    this.port = port1
    port1.onmessage = ({ data }) => {
      if (this.port !== port1)
        return
      this.close()
      if (data?.type === 'expired') {
        // No outstanding pull: let a paused or abandoned body go idle.
        if (this.wake)
          this.listen()
      } else if (data?.type === 'ready') {
        this.peers = data.peers
        this.ready = true
        this.wake?.()
      }
    }
    try {
      this.client.postMessage({ type: 'jush-follow-read', url: this.url, device: this.device, after: this.peers }, [port2])
    } catch {
      this.close()
    }
  }

  close(): void {
    this.port?.postMessage({ type: 'cancel' })
    this.port?.close()
    this.port = undefined
  }

  async until<T>(read: Promise<T>): Promise<T | 'ready'> {
    if (this.offered) {
      // The caller can abandon this read after switching, even if it
      // already rejected before the offer was delivered.
      void read.catch(() => {})
      return 'ready'
    }
    const offered = Promise.withResolvers<'ready'>()
    this.wake = () => offered.resolve('ready')
    try {
      return await Promise.race([read, offered.promise])
    } finally {
      this.wake = undefined
    }
  }
}
