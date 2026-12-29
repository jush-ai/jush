/**
 * One task's window on the page: its `skydive` stream, which brings the
 * picture Skydive gets, where Skydive last acted, and the task as it is.
 *
 * The store keeps it while the window's tab is open, so a return to the tab
 * shows its last picture and texts at once.
 */
import { reactive, ref, watch, type Ref } from 'vue'
import {
  PictureStream,
  pageVisibility,
  picturesSupported,
  type LiveActivity,
  type LiveConnection,
  type PageContext,
} from '@jush-agent/plugin-sdk'
import {
  liveModuleMessageSchema,
  liveViewerMessageSchema,
  type LiveModuleMessage,
  type LiveViewerMessage,
  type Task,
} from '../generated/plugin'
import type { SkydiveApi } from '../tasks'

/** How often the stream's silence and stalls are looked at. */
const TICK_MS = 250

/** What the gallery gives in place of the document's own. */
export interface TaskSessionSupport {
  /** Whether this web browser shows live pictures. */
  pictures?: () => Promise<boolean>
}

/** A generation of the picture, as the device announced it. */
export interface TaskPicture {
  generation: number
  /** The picture's own size, which the marks' points are in. */
  pictureWidth: number
  pictureHeight: number
}

export interface TaskSessionState {
  connection: LiveConnection
  ended: string | null
  /** The task, once its device said it. */
  task: Task | null
  /** How far this page's clock runs ahead of the device's, in milliseconds. */
  ahead: number
  activity: LiveActivity
  /** The pictures the canvas shows, once the first is painted. */
  picture: TaskPicture | null
  /** Whether the device could not code the picture. */
  failed: boolean
  /** Whether the device has no such task any more. */
  gone: boolean
}

export class TaskSession {
  readonly state: TaskSessionState = reactive({
    connection: 'opening',
    ended: null,
    task: null,
    ahead: 0,
    activity: { active: false },
    picture: null,
    failed: false,
    gone: false,
  })
  readonly stream: PictureStream<LiveModuleMessage, LiveViewerMessage, TaskPicture>
  /** Whether this web browser shows live pictures; none until it said. */
  readonly pictures: Ref<boolean | null> = ref(null)
  private readonly ticking: ReturnType<typeof setInterval>

  /** Made in an effect scope of its own, which ends with it. */
  constructor(id: string, readonly api: SkydiveApi, errors: PageContext['errors'], support: TaskSessionSupport) {
    const defect = (message: string, error: unknown) => errors.defect(message, error)
    this.stream = new PictureStream(this.state, {
      view: 'skydive',
      open: api.stream,
      module: liveModuleMessageSchema,
      viewer: liveViewerMessageSchema,
      hello: () => ({ type: 'hello', task: id }),
      received: (message) => this.receive(message),
      arrived: () => {
        this.state.failed = false
      },
      painted: (stream) => {
        this.state.picture = stream
      },
      ended: () => {
        this.state.failed = false
      },
      defect,
    })
    void (support.pictures ?? (() => picturesSupported(defect)))().then((supported) => {
      this.pictures.value = supported
      // The texts show without the pictures.
      this.stream.enable()
    })
    this.ticking = setInterval(() => this.stream.tick(), TICK_MS)
    watch(pageVisibility, (visibility) => this.stream.visibility(visibility !== 'hidden'), { immediate: true })
  }

  close(): void {
    clearInterval(this.ticking)
    this.stream.close()
  }

  private receive(message: LiveModuleMessage): void {
    switch (message.type) {
      case 'task':
        this.stream.live()
        this.state.task = message.task
        this.state.ahead = Date.now() - message.now
        break
      case 'stream':
        this.stream.generation({
          generation: message.generation,
          pictureWidth: message.pictureWidth,
          pictureHeight: message.pictureHeight,
        })
        break
      case 'activity':
        this.state.activity = message.activity
        break
      case 'notice':
        this.state.failed = true
        break
      case 'gone':
        this.state.gone = true
        this.close()
        break
      case 'heartbeat':
        break
    }
  }
}
