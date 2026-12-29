/**
 * The tasks an agent handed to Skydive, without a runner
 * (`crates/plugin-skydive/page/src/index.ts`).
 *
 * - The gallery's plugin, which opens a task's `skydive` tab as the task
 *   starts, closes it as the task ends, and stops a task whose tab is closed,
 *   as the product does.
 * - A live view per task, which draws the screen the task works on, a web page
 *   or a phone, fills its form in step by step as Skydive would, and speaks the
 *   `skydive` protocol.
 */
import { LIVE_CONTROL_FRAME, type LiveActivity } from '@jush-agent/protocol'
import {
  LIVE_PICTURE_FAILED,
  sendInputSchema,
  stopInputSchema,
  taskTabDataSchema,
  type LiveModuleMessage,
  type LiveViewerMessage,
  type Task,
} from '@jush-agent/plugin-skydive'
import { encodeControl } from '@jush-agent/web-ui/live/frames'
import { PluginCallError } from '@jush-agent/web-ui/plugins/page'
import type { OpenUserStream, UserStreamHandlers } from '@jush-agent/web-ui/plugins/streams'
import type { WorkTab } from '@jush-agent/web-ui/agent/work-tabs'
import { productWould } from '../product-would'
import { GALLERY_DEVICE } from './devices'
import { PaintedPictures } from './painted-pictures'
import type { GalleryPlugin } from './plugins'
import type { GalleryWorkRecord } from './work-record'

/** How long Skydive takes for one step of the form. */
const STEP_MS = 1500
/** How long the gallery's runner takes to restart. */
const RESTART_MS = 4000
/** The screens a task works on, each in its own pixels, and where the form lies on it at which scale. */
const SCREENS = {
  page: { name: 'Browser t', width: 1280, height: 800, form: { x: 0, y: 0, scale: 1 } },
  phone: { name: 'Demo iPhone m', width: 780, height: 1688, form: { x: -94, y: 138, scale: 1.3 } },
} as const
type ScreenKind = keyof typeof SCREENS
const decoder = new TextDecoder()

/** The form's fields, and what Skydive enters. */
const FIELDS = [
  { label: 'Name', value: 'Alex Kim', y: 196 },
  { label: 'Street', value: '12 Harbor Street', y: 292 },
  { label: 'City', value: 'Springfield', y: 388 },
] as const
const ORDER = { x: 120, y: 500, width: 180, height: 48 }
/** The steps before Skydive asks: each field. The step after them places the order. */
const FILLED = FIELDS.length

const TASK = 'Fill in the delivery form: Alex Kim, 12 Harbor Street, Springfield. Ask before you place the order.'
const QUESTION = 'The delivery form is filled in, and the total is $24.00. Shall I place the order?'
const PLACED = 'The order is placed. The page says “Order 4711 is on its way.”'
/** How the device words a connection that broke. */
const FAILURE = 'the connection to Skydive failed: the peer stopped answering'
/** How the device words a task its restart cut off. */
const CUT_OFF = 'Jush restarted on this device while it worked'

/** A task the gallery's device has. */
interface GalleryTask {
  task: Task
  screen: ScreenKind
  /** How many of the form's steps are done. */
  steps: number
  activity: LiveActivity
  /** The next step, while the task works. */
  working: ReturnType<typeof setTimeout> | null
}

export interface GallerySkydive {
  plugin: GalleryPlugin
  /** The work tab of a task its user closed: the task stops, as `jush skydive stop` does. */
  removed(tab: WorkTab): void
  /** The agent hands Skydive a task on `screen` with `jush skydive run`: its tab joins the Skydive window. */
  agentRuns(screen: ScreenKind): void
  /** The agent tells the last task something while it works, as `jush skydive send` does. */
  agentTells(): void
  /** The last task's connection breaks. */
  fails(): void
  /** The device cannot code the pictures of the views that show. */
  pictureFails(): void
  /** The runner restarts: every stream ends and cannot open again for a few seconds. */
  runnerRestarts(): void
}

export function gallerySkydive(work: GalleryWorkRecord): GallerySkydive {
  const tasks = new Map<string, GalleryTask>()
  const views = new Set<TaskView>()
  let windows = 0
  /** While the runner restarts, no stream opens. */
  let restartingUntil = 0

  function find(id: string): GalleryTask {
    const found = tasks.get(id)
    if (!found) {
      throw new PluginCallError('task_not_found', `no task ${id}`, { type: 'status', status: '409 Conflict' })
    }
    return found
  }

  function changed(each: GalleryTask): void {
    for (const view of views) {
      view.changed(each)
    }
  }

  /** The last task handed over. */
  function last(): GalleryTask | undefined {
    return [...tasks.values()].at(-1)
  }

  function tabId(task: Task): string {
    return `skydive-${GALLERY_DEVICE}-${task.id}-${task.window}`
  }

  /** `each`'s connection starts, and its window opens. */
  function start(each: GalleryTask): void {
    each.task.state = 'working'
    each.task.startedAt = Date.now()
    delete each.task.endedAt
    delete each.task.failure
    windows += 1
    each.task.window = windows
    work.apply({
      type: 'create',
      tab: {
        id: tabId(each.task),
        kind: 'skydive',
        device: GALLERY_DEVICE,
        data: { task: each.task.id, surface: each.task.surface },
      },
    })
    each.working = setTimeout(() => step(each), STEP_MS)
    changed(each)
  }

  /** `each`'s connection ends, and its window closes unless its user closed it. */
  function end(each: GalleryTask, state: 'stopped' | 'failed'): void {
    if (each.working !== null) {
      clearTimeout(each.working)
      each.working = null
    }
    each.task.state = state
    each.task.endedAt = Date.now()
    each.activity = { ...each.activity, active: false }
    changed(each)
    if (each.task.window !== undefined) {
      const id = tabId(each.task)
      delete each.task.window
      work.apply({ type: 'remove', id })
    }
  }

  /** Skydive enters the next field, or places the order; what it writes ends the connection. */
  function step(each: GalleryTask): void {
    const field = FIELDS[each.steps]
    each.steps += 1
    const { form } = SCREENS[each.screen]
    const point = field ? { x: 320, y: field.y + 22 } : { x: ORDER.x + ORDER.width / 2, y: ORDER.y + ORDER.height / 2 }
    each.activity = { active: true, point: { x: form.x + point.x * form.scale, y: form.y + point.y * form.scale } }
    changed(each)
    if (each.steps < FILLED) {
      each.working = setTimeout(() => step(each), STEP_MS)
      return
    }
    each.working = setTimeout(() => {
      each.task.lines.push({ by: 'skydive', text: each.steps === FILLED ? QUESTION : PLACED })
      end(each, 'stopped')
    }, STEP_MS)
  }

  /** Someone tells `each` something: one that stopped goes on. */
  function tell(each: GalleryTask, by: 'agent' | 'user', text: string): void {
    each.task.lines.push({ by, text })
    if (each.working === null) {
      // A form that was sent is a new one.
      each.steps = each.steps > FILLED ? 0 : each.steps
      start(each)
    } else {
      changed(each)
    }
  }

  async function call(method: string, params: object): Promise<unknown> {
    switch (method) {
      case 'send': {
        const { id, text } = sendInputSchema.parse(params)
        const each = find(id)
        tell(each, 'user', text)
        return structuredClone(each.task)
      }
      case 'stop': {
        const each = find(stopInputSchema.parse(params).id)
        if (each.working !== null) {
          end(each, 'stopped')
        }
        return structuredClone(each.task)
      }
    }
    throw new PluginCallError('unknown_plugin_method', `Skydive has no method ${method}`, { type: 'status', status: '404 Not Found' })
  }

  const stream: OpenUserStream = (handlers) => {
    const view = new TaskView(handlers, (id) => tasks.get(id))
    if (performance.now() < restartingUntil) {
      setTimeout(() => view.dropped('the runner is restarting'), 0)
    }
    views.add(view)
    return {
      send: (bytes) => view.receive(bytes),
      watched: () => {},
      close: () => {
        views.delete(view)
        view.stop()
      },
    }
  }

  return {
    plugin: { call, streams: { skydive: stream } },
    removed: (tab) => {
      const each = tasks.get(taskTabDataSchema.safeParse(tab.data).data?.task ?? '')
      if (!each) {
        return
      }
      delete each.task.window
      if (each.working !== null) {
        end(each, 'stopped')
      }
    },
    agentRuns: (screen) => {
      const number = tasks.size + 1
      const each: GalleryTask = {
        task: {
          id: `sd${number}`,
          surface: `${SCREENS[screen].name}${number}`,
          state: 'working',
          startedAt: Date.now(),
          lines: [{ by: 'agent', text: TASK }],
        },
        screen,
        steps: 0,
        activity: { active: false },
        working: null,
      }
      tasks.set(each.task.id, each)
      start(each)
    },
    agentTells: () => {
      const each = last()
      if (!each) {
        productWould('The agent has handed Skydive no task to tell something.')
        return
      }
      tell(each, 'agent', 'The street number is 12, not 21.')
    },
    fails: () => {
      const each = last()
      if (each?.task.state !== 'working') {
        productWould('Skydive works on no task whose connection could break.')
        return
      }
      each.task.failure = FAILURE
      end(each, 'failed')
    },
    pictureFails: () => {
      const looked = [...views].filter((view) => view.looked)
      if (looked.length === 0) {
        productWould('No task’s window shows to lose its picture.')
        return
      }
      for (const view of looked) {
        view.pictureFails()
      }
    },
    runnerRestarts: () => {
      if (views.size === 0) {
        productWould('No task’s window is open to lose its connection.')
        return
      }
      restartingUntil = performance.now() + RESTART_MS
      for (const view of [...views]) {
        view.dropped('the runner restarted')
      }
      // The tasks were cut off, which shows once the runner is back.
      for (const each of tasks.values()) {
        if (each.working !== null) {
          clearTimeout(each.working)
          each.working = setTimeout(() => {
            each.task.failure = CUT_OFF
            end(each, 'failed')
          }, RESTART_MS)
        }
      }
    },
  }
}

/** One task's stream of its screen, as a `jush-skydive` resident serves it: it speaks only while it is looked at. */
class TaskView {
  looked = false
  private watching: string | null = null
  private readonly pictures = new PaintedPictures((frame) => this.handlers.data(frame), 2_000_000)
  private readonly heartbeat: ReturnType<typeof setInterval>

  constructor(
    private readonly handlers: UserStreamHandlers,
    private readonly find: (id: string) => GalleryTask | undefined,
  ) {
    this.heartbeat = setInterval(() => {
      if (this.looked) {
        this.send({ type: 'heartbeat' })
      }
    }, 250)
  }

  private send(value: LiveModuleMessage): void {
    this.handlers.data(encodeControl(value))
  }

  private task(): GalleryTask | undefined {
    return this.watching === null ? undefined : this.find(this.watching)
  }

  receive(bytes: Uint8Array): void {
    if (bytes.length < 5 || bytes[4] !== LIVE_CONTROL_FRAME) {
      return
    }
    const length = new DataView(bytes.buffer, bytes.byteOffset).getUint32(0)
    const value = JSON.parse(decoder.decode(bytes.subarray(5, 4 + length))) as LiveViewerMessage
    switch (value.type) {
      case 'hello':
        this.watching = value.task
        if (!this.task()) {
          this.send({ type: 'gone' })
          this.stop()
        }
        break
      case 'looked':
        this.looked = value.looked
        if (value.looked) {
          this.show()
        } else {
          this.pictures.stop()
        }
        break
      // The gallery draws its pictures at one size, whatever the window shows, and often has a key frame.
      case 'shown':
      case 'keyframe':
        break
    }
  }

  changed(each: GalleryTask): void {
    if (this.looked && this.task() === each) {
      this.send({ type: 'task', task: each.task, now: Date.now() })
      this.send({ type: 'activity', activity: each.activity })
    }
  }

  private show(): void {
    const each = this.task()
    if (!each) {
      return
    }
    const { width, height } = SCREENS[each.screen]
    this.changed(each)
    this.send({
      type: 'stream',
      generation: this.pictures.begin(width, height),
      width,
      height,
      pictureWidth: width,
      pictureHeight: height,
    })
    this.pictures.run(each.task.id, (context) => paint(context, each.screen, each.steps))
  }

  /** The device could not code the picture; it does again three seconds later. */
  pictureFails(): void {
    this.pictures.stop()
    this.send({ type: 'notice', code: LIVE_PICTURE_FAILED, message: 'the encoder failed' })
    setTimeout(() => {
      if (this.looked) {
        this.show()
      }
    }, 3000)
  }

  /** The connection ends, as a restarted runner's does: the page opens another when it can. */
  dropped(reason: string): void {
    this.stop()
    this.handlers.closed(reason)
  }

  stop(): void {
    this.looked = false
    clearInterval(this.heartbeat)
    this.pictures.stop()
  }
}

/** The screen a task works on after `steps` of it: a shop's delivery form, on a phone between its status bar and Home bar. */
function paint(context: CanvasRenderingContext2D, screen: ScreenKind, steps: number): void {
  const { width, height, form } = SCREENS[screen]
  context.fillStyle = '#ffffff'
  context.fillRect(0, 0, width, height)
  if (screen === 'phone') {
    context.fillStyle = '#0f172a'
    context.font = '600 34px system-ui, sans-serif'
    context.fillText('9:41', 90, 76)
    context.beginPath()
    context.roundRect(268, 32, 244, 66, 33)
    context.roundRect(636, 50, 56, 28, 8)
    context.roundRect(262, 1660, 256, 10, 5)
    context.fill()
  }
  context.save()
  context.translate(form.x, form.y)
  context.scale(form.scale, form.scale)
  context.fillStyle = '#0f172a'
  context.font = '600 32px system-ui, sans-serif'
  context.fillText('Delivery', 120, 112)
  FIELDS.forEach(({ label, value, y }, index) => {
    context.fillStyle = '#475569'
    context.font = '16px system-ui, sans-serif'
    context.fillText(label, 120, y - 12)
    context.strokeStyle = steps === index + 1 ? '#2563eb' : '#cbd5e1'
    context.lineWidth = 2
    context.strokeRect(120, y, 520, 44)
    if (steps > index) {
      context.fillStyle = '#0f172a'
      context.font = '18px system-ui, sans-serif'
      context.fillText(value, 136, y + 28)
    }
  })
  context.fillStyle = steps > FILLED ? '#94a3b8' : '#2563eb'
  context.fillRect(ORDER.x, ORDER.y, ORDER.width, ORDER.height)
  context.fillStyle = '#ffffff'
  context.font = '600 18px system-ui, sans-serif'
  context.fillText('Place order', ORDER.x + 40, ORDER.y + 30)
  context.fillStyle = '#0f172a'
  context.font = '18px system-ui, sans-serif'
  context.fillText(steps > FILLED ? 'Order 4711 is on its way.' : 'Total $24.00', 330, ORDER.y + 30)
  context.restore()
}
