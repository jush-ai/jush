/**
 * A live view's stream that brings pictures and takes no input
 * (`crates/live-view/src/lib.rs`): one display of a foldable on its face, or
 * the screen Skydive works on.
 *
 * - It is looked at while a view of it shows in a visible page; while it is
 *   not, it stays open and its module sends nothing.
 * - Its canvas is its own and outlives its views, so a view shown again has
 *   the last picture at once.
 * - Its module codes no more pixels than the views show.
 * - One that ended opens again (`./link.ts`), under its last picture.
 *
 * What its messages mean beside the pictures is its owner's, whose `state`
 * holds what the stream says of its connection.
 */
import type { z } from 'zod'
import type { OpenUserStream } from '../plugins/streams'
import { LiveFrameReader, encodeControl, type LiveRawFrame } from './frames'
import { LiveLink, type LiveFrames, type LiveLinkState } from './link'
import { CanvasPictures, type LivePictureStream } from './pictures'

export type LiveMessageFrame<M> = { kind: 'message'; message: M } | Extract<LiveRawFrame, { kind: 'video' }>

/** JSON is UTF-8, so a control message that is not is refused rather than repaired. */
const strictDecoder = new TextDecoder('utf-8', { fatal: true })

/** Reads a stream's frames: its pictures, and its messages as `schema` has them. */
export class LiveMessageFrames<M> implements LiveFrames<LiveMessageFrame<M>> {
  private readonly raw = new LiveFrameReader()

  constructor(private readonly schema: z.ZodType<M>) {}

  read(chunk: Uint8Array): LiveMessageFrame<M>[] {
    return this.raw.read(chunk).map((frame) => {
      if (frame.kind === 'video') {
        return frame
      }
      const parsed = this.schema.safeParse(JSON.parse(strictDecoder.decode(frame.payload)))
      if (!parsed.success) {
        throw new Error('the live stream sent a control message the protocol refuses', { cause: parsed.error })
      }
      return { kind: 'message', message: parsed.data }
    })
  }
}

/** What the page says on every such stream, beside its hello. */
type PictureViewerMessage =
  | { type: 'looked'; looked: boolean }
  | { type: 'keyframe'; generation: number }
  | { type: 'shown'; width: number; height: number }

export interface PictureStreamOptions<M, V extends { type: string }, S extends LivePictureStream> {
  /** What the view shows, such as `mobile`, which its lines in the page's log name. */
  view: string
  open: OpenUserStream
  /** What the module says and what the page says, as the source's protocol has them. */
  module: z.ZodType<M>
  viewer: z.ZodType<V>
  /** What the page says first on each stream. */
  hello(): V
  /** A message of the module's: its owner says which one the module answers with (`live`) and which announces pictures (`generation`). */
  received(message: M): void
  /** A frame came for the pictures the view shows. */
  arrived?(): void
  /** The canvas shows a picture of `stream`'s generation. */
  painted(stream: S): void
  /** The stream ended; it opens again. */
  ended?(): void
  defect(message: string, error: unknown): void
  now?(): number
}

export class PictureStream<M, V extends { type: string }, S extends LivePictureStream> {
  private readonly link: LiveLink<LiveMessageFrame<M>, S>
  private enabled = false
  private visible = true
  private readonly views = new Set<object>()
  /** Whether the module was told that the stream is looked at. */
  private looked = false
  /** The device pixels the views show the picture at, as they last measured them. */
  private size: { width: number; height: number } | null = null
  private canvasElement: HTMLCanvasElement | null = null
  private pictures: CanvasPictures<S> | null = null

  constructor(private readonly state: LiveLinkState, private readonly options: PictureStreamOptions<M, V, S>) {
    this.link = new LiveLink(state, {
      view: options.view,
      open: options.open,
      frames: () => new LiveMessageFrames(options.module),
      opened: () => {
        this.send(options.hello())
        if (this.looked) {
          this.look()
        }
      },
      received: (frame) => {
        if (frame.kind === 'message') {
          options.received(frame.message)
        } else if (this.link.show(frame.frame)) {
          options.arrived?.()
        }
      },
      ended: () => options.ended?.(),
      // The stream holds nothing of the viewer's.
      stalled: () => {},
      watching: () => true,
      keyframe: (stream) => this.send({ type: 'keyframe', generation: stream.generation }),
      defect: options.defect,
      now: options.now,
    })
    // A stream starts not looked at.
    this.link.watched(false)
  }

  /** The canvas its pictures paint on, made with its decoder when a view first asks. */
  get canvas(): HTMLCanvasElement {
    if (!this.canvasElement) {
      this.canvasElement = document.createElement('canvas')
      this.pictures = new CanvasPictures<S>(this.canvasElement, {
        shown: (stream) => {
          this.link.drawn()
          this.options.painted(stream)
        },
        lost: () => this.link.resync(),
      })
      this.link.attach(this.pictures)
    }
    return this.canvasElement
  }

  /** Whether the stream ended and opens again, its last picture still showing. */
  get reconnecting(): boolean {
    return this.state.connection === 'opening' && this.state.ended !== null
  }

  /** The module answered: the stream works. */
  live(): void {
    this.link.live()
  }

  /** Pictures of `stream`'s generation follow. */
  generation(stream: S): void {
    this.link.generation(stream)
  }

  /** This web browser shows the pictures: the stream opens. */
  enable(): void {
    if (this.enabled) {
      return
    }
    this.enabled = true
    this.link.start()
    this.update()
  }

  visibility(visible: boolean): void {
    this.visible = visible
    this.update()
  }

  /** `view` shows the pictures, or no longer does. */
  showIn(view: object, shown: boolean): void {
    if (shown) {
      this.views.add(view)
    } else {
      this.views.delete(view)
    }
    this.update()
  }

  /** The view shows the picture at `width` × `height` device pixels, which it needs no more than. */
  showsAt(width: number, height: number): void {
    const size = { width: Math.max(1, Math.round(width)), height: Math.max(1, Math.round(height)) }
    if (this.size && this.size.width === size.width && this.size.height === size.height) {
      return
    }
    this.size = size
    this.tellSize()
  }

  tick(): void {
    this.link.tick()
  }

  close(): void {
    this.link.close()
    this.pictures?.stop()
  }

  private update(): void {
    const looked = this.enabled && this.visible && this.views.size > 0
    if (looked === this.looked) {
      return
    }
    this.looked = looked
    const connected = this.link.connected
    this.link.watched(looked)
    if (connected && looked) {
      this.look()
    } else if (connected) {
      this.send({ type: 'looked', looked })
    }
  }

  private look(): void {
    this.send({ type: 'looked', looked: true })
    this.link.expectAnswer()
    this.tellSize()
  }

  private tellSize(): void {
    if (this.size && this.link.connected) {
      this.send({ type: 'shown', ...this.size })
    }
  }

  private send(message: V | PictureViewerMessage): void {
    const checked = this.options.viewer.safeParse(message)
    if (!checked.success) {
      this.options.defect(`The live view built an invalid ${message.type} message`, checked.error)
      return
    }
    this.link.send(encodeControl(checked.data))
  }
}
