/**
 * The pictures of a gallery's live view: a canvas painted at a steady rate
 * and encoded as a device's encoder would, in generations a view announces
 * to its page before their first frame.
 */
import { LIVE_VIDEO_CODEC } from '@jush-agent/protocol'
import { encodeVideo } from '@jush-agent/web-ui/live/frames'

/** How often a picture is painted and sent: a still one needs few frames. */
const FPS = 10

export class PaintedPictures {
  readonly canvas = document.createElement('canvas')
  private generation = 0
  private encoder: VideoEncoder | null = null
  private painting: ReturnType<typeof setInterval> | null = null
  private readonly started = performance.now()

  constructor(
    private readonly send: (frame: Uint8Array) => void,
    private readonly bitrate: number,
    /** The encoder failed, and the pictures stopped. */
    private readonly failed: () => void = () => {},
  ) {}

  /** The seconds since the view began, which a moving picture is painted by. */
  get seconds(): number {
    return (performance.now() - this.started) / 1000
  }

  /** Ends the running generation and starts the next, of pictures `width` × `height`; answers its number. */
  begin(width: number, height: number): number {
    this.stop()
    this.canvas.width = width
    this.canvas.height = height
    this.generation += 1
    return this.generation
  }

  /** Sends the generation's pictures as `source`'s, each as `paint` leaves the canvas. */
  run(source: string, paint: (context: CanvasRenderingContext2D) => void): void {
    const context = this.canvas.getContext('2d')
    if (!context) {
      return
    }
    const { width, height } = this.canvas
    const generation = this.generation
    let sequence = 0
    const encoder = new VideoEncoder({
      output: (chunk) => {
        if (generation !== this.generation) {
          return
        }
        sequence += 1
        const data = new Uint8Array(chunk.byteLength)
        chunk.copyTo(data)
        this.send(encodeVideo({
          source,
          generation,
          sequence,
          key: chunk.type === 'key',
          timestamp: chunk.timestamp,
          width,
          height,
          data,
        }))
      },
      error: () => {
        this.stop()
        this.failed()
      },
    })
    this.encoder = encoder
    encoder.configure({
      codec: LIVE_VIDEO_CODEC,
      width,
      height,
      framerate: FPS,
      bitrate: this.bitrate,
      latencyMode: 'realtime',
      hardwareAcceleration: 'prefer-software',
      avc: { format: 'annexb' },
    })
    let frames = 0
    this.painting = setInterval(() => {
      paint(context)
      const frame = new VideoFrame(this.canvas, { timestamp: Math.round(this.seconds * 1_000_000) })
      try {
        encoder.encode(frame, { keyFrame: frames % (FPS * 2) === 0 })
      } finally {
        frame.close()
        frames += 1
      }
    }, 1000 / FPS)
  }

  stop(): void {
    if (this.painting !== null) {
      clearInterval(this.painting)
      this.painting = null
    }
    if (this.encoder && this.encoder.state !== 'closed') {
      this.encoder.close()
    }
    this.encoder = null
  }
}
