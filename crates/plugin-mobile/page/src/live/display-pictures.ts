/**
 * One display's pictures of a hinged foldable (`./HingedDevice.vue`), on a
 * stream of their own: its 3D view shows each display on its own face, lit
 * or not, as Xcode's Device Hub does, so the display the guest lights shows
 * the moment the guest draws on it.
 *
 * The stream carries the pictures alone: the device's own stream
 * (`./session.ts`) carries its state, its frame and the viewer's input. It
 * is looked at while a view of the device shows, sized to the face that
 * shows it, and it opens again as the device's own does.
 */
import { reactive } from 'vue'
import { PictureStream, type LiveConnection, type OpenUserStream } from '@jush-agent/plugin-sdk'
import {
  LIVE_CAPTURE_FAILED,
  LIVE_CAPTURE_UNAVAILABLE,
  liveModuleMessageSchema,
  liveViewerMessageSchema,
  type FoldDisplay,
  type LiveModuleMessage,
  type LiveViewerMessage,
} from '../generated/plugin'
import type { DeviceStream, DeviceWait, PicturelessReason } from './session'

export interface DisplayPicturesOptions {
  open: OpenUserStream
  platform: 'mac' | 'windows' | 'linux' | 'other'
  device: string
  display: FoldDisplay
  defect(message: string, error: unknown): void
  now?(): number
}

export interface DisplayPicturesState {
  connection: LiveConnection
  ended: string | null
  /** The pictures the canvas shows, once the first is painted. */
  look: { picture: DeviceStream } | null
  pictureless: PicturelessReason | null
  /** A display's stream has no frame, so none fails. */
  frameFailed: false
}

export class DisplayPictures {
  readonly state: DisplayPicturesState = reactive({
    connection: 'opening',
    ended: null,
    look: null,
    pictureless: null,
    frameFailed: false,
  })
  readonly stream: PictureStream<LiveModuleMessage, LiveViewerMessage, DeviceStream>

  constructor(options: DisplayPicturesOptions) {
    this.stream = new PictureStream(this.state, {
      view: 'mobile',
      open: options.open,
      module: liveModuleMessageSchema,
      viewer: liveViewerMessageSchema,
      hello: () => ({ type: 'hello', platform: options.platform, device: options.device, display: options.display }),
      received: (message) => this.receive(message),
      arrived: () => {
        this.state.pictureless = null
      },
      painted: (stream) => {
        this.state.look = { picture: stream }
      },
      ended: () => {
        this.state.pictureless = null
      },
      defect: options.defect,
      now: options.now,
    })
  }

  /** What a view of it waits for before its first picture; none once it shows one. */
  get waiting(): DeviceWait {
    if (this.state.look || this.state.pictureless) {
      return null
    }
    if (this.state.connection !== 'live') {
      return this.reconnecting ? 'reconnecting' : 'connecting'
    }
    return 'screen'
  }

  /** Whether the stream ended and opens again, its last picture still showing. */
  get reconnecting(): boolean {
    return this.stream.reconnecting
  }

  /** A display's stream has no frame to ask for again. */
  retryFrame(): void {}

  private receive(message: LiveModuleMessage): void {
    switch (message.type) {
      case 'state':
        this.stream.live()
        break
      case 'stream':
        this.stream.generation({
          generation: message.generation,
          width: message.width,
          height: message.height,
          pointsWidth: message.pointsWidth,
          pointsHeight: message.pointsHeight,
          orientation: message.orientation,
        })
        break
      case 'notice':
        if (message.code === LIVE_CAPTURE_FAILED || message.code === LIVE_CAPTURE_UNAVAILABLE) {
          this.state.pictureless = message.code
        }
        break
      // The device's own stream says the rest.
      default:
        break
    }
  }
}
