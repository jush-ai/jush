/**
 * A core's devices: what the program says of each, its runner, its files
 * and the scripts it runs there; and the starts and stops the core asks of
 * the program, on the lane the program opens for them.
 */
import { spawn, type ChildProcess } from 'node:child_process'
import { join } from 'node:path'
import type { Readable, Writable } from 'node:stream'
import {
  deviceAnswerSchema,
  deviceCallSchema,
  deviceExecResultSchema,
  devicesSchema,
  deviceTokenAnswerSchema,
  schemaRefusal,
  type DeviceCall,
  type DeviceCallAnswer,
  type DeviceDto,
  type DeviceExec,
  type ProgramDevices,
  type StorageRules,
  type UpdateDevice,
} from '@jush-agent/protocol'
import { deviceFiles, type DeviceFiles } from './files'
import type { Process } from './process'
import { segment, type CoreRoutes } from './routes'

/** How a program starts the devices of its cores, stops them, and how long Jush's files stay on them. */
export interface DeviceHandlers {
  /**
   * Brings `device`, which work needs and no runner serves: starts its
   * machine when it is stopped, or a new one, and its runner. The work goes
   * on once this resolved and a runner serves the device; it waits as for
   * any device that is away when none does, and fails with the error's
   * message when this throws. A conversation's work that needs the device
   * meanwhile waits for the same call; the program's own `exec` and `files`
   * run once a runner serves the device, so this may set the machine up with
   * them. The core asks again when it restarted before the answer, and so may
   * ask for a machine that starts already.
   */
  start?(device: Device): Promise<void> | void
  /**
   * Stops `device`, on which no command ran and no conversation worked for
   * `stopAfter`. Work that needs the device meanwhile waits for this, and
   * then `start` is called.
   */
  stop?(device: Device): Promise<void> | void
  /** How long nobody uses a device before `stop` is called, in milliseconds. */
  stopAfter?: number
  /**
   * When the files Jush keeps on the devices are removed: `temporary` what the
   * agents put in their scratch directories, `cache` the conversations' browser
   * profiles and recordings. Without it, a file goes after 30 days without
   * use, and the oldest go first while a device holds more than 20 GB of
   * `temporary` or 10 GB of `cache`.
   */
  storage?: StorageRules
}

/** What the program declares to its process of `handlers`. */
export function declaredDevices({ start, stop, stopAfter, storage }: DeviceHandlers): ProgramDevices {
  if ((stop === undefined) !== (stopAfter === undefined)) {
    throw new Error('`devices.stop` and `devices.stopAfter` are given together')
  }
  return {
    start: start !== undefined,
    ...(stopAfter === undefined ? {} : { stopAfter: Math.ceil(stopAfter) }),
    ...(storage === undefined ? {} : { storage }),
  }
}

/** The part of a lane a core's device calls take: messages, sent and received. */
export interface DeviceLane {
  send(data: string): void
  addEventListener(type: 'message', listener: (event: MessageEvent) => void): void
}

/** The starts and stops of one core's devices, across the lanes its calls come on. */
export class DeviceCalls {
  /** The handler that runs for each device: a call for the same joins it. */
  private readonly running = new Map<string, { type: DeviceCall['type']; done: Promise<void> }>()

  constructor(private readonly handlers: DeviceHandlers, private readonly devices: Devices) {}

  /** Answers the calls `lane` brings; `failed` hears a message that does not read. */
  serve(lane: DeviceLane, failed: (error: Error) => void): void {
    lane.addEventListener('message', (event) => {
      const parsed = deviceCallSchema.safeParse(JSON.parse(event.data as string))
      if (!parsed.success) {
        failed(new Error(schemaRefusal(parsed.error)))
        return
      }
      const { call } = parsed.data
      const answer = (error?: string) => lane.send(JSON.stringify({ call, ...(error === undefined ? {} : { error }) } satisfies DeviceCallAnswer))
      this.run(parsed.data).then(
        () => answer(),
        (error: unknown) => answer(error instanceof Error ? error.message : String(error)),
      )
    })
  }

  /**
   * Runs the handler of `call`: joins the one that runs already for its
   * device, as when the lane closed before the answer and the core asks
   * again; a start waits for a stop under way, and a stop for a start.
   */
  private run({ type, device }: DeviceCall): Promise<void> {
    const before = this.running.get(device)
    if (before?.type === type) {
      return before.done
    }
    const { handlers } = this
    const done = (async () => {
      await before?.done.catch(() => {})
      // Another program of the process may have declared what this one lacks.
      // A device it does not start is away, and one it does not stop runs on.
      if (type === 'start') {
        await handlers.start?.(this.devices.of(device))
      } else if (handlers.stop === undefined) {
        throw new Error('This program stops no devices')
      } else {
        await handlers.stop(this.devices.of(device))
      }
    })()
    const running = { type, done }
    this.running.set(device, running)
    const over = () => {
      if (this.running.get(device) === running) {
        this.running.delete(device)
      }
    }
    done.then(over, over)
    return done
  }
}

/** Where and how `device.exec` runs a script. */
export interface ExecOptions {
  /** The directory it starts in; the home directory the device's runner reported by default. */
  cwd?: string
  /** The variables it starts with, above the device's own environment. */
  env?: Record<string, string>
  /** What it reads on its standard input, which then ends. */
  stdin?: string
  /** How many milliseconds it may run before it is stopped on the device; 0, the default, or `Infinity` for no limit. */
  timeout?: number
  /** Stops it; the run rejects with its reason, as a `fetch` does. */
  signal?: AbortSignal
}

/** How a script `device.exec` ran exited, and what it printed, read as UTF-8. */
export interface ExecResult {
  /** Its exit status, as the agent's shell reports one. */
  exitCode: number
  stdout: string
  stderr: string
  /** The bytes missing from `stdout` and `stderr`: a device keeps 16 MiB of a script's output and leaves out the middle of more, and a read of it that failed keeps only its first and newest bytes. */
  leftOutBytes: number
}

/** What a core's devices reach it with. */
export interface DeviceReach {
  readonly routes: CoreRoutes
  readonly process: Process
  /** The package's own runner, which `device.spawn()` starts with no command. */
  readonly runner: () => string
  /** The core's directory, which holds the state of the package's own runners. */
  readonly dir: string
  /** Resolves once the core's product state shows the device `id` online. */
  readonly shown: (id: string, signal: AbortSignal) => Promise<void>
  /** Aborted once the program closed the core. */
  readonly ended: AbortSignal
}

/**
 * A device of the core: the machine the program knows by its id, whose
 * runner it brings. The core makes its record as the program first uses it.
 */
export class Device {
  constructor(readonly id: string, private readonly reach: DeviceReach) {}

  private get path(): string {
    return `/devices/${segment(this.id)}`
  }

  /**
   * Carries the device's channel on `stream`, a runner's standard output and
   * input, both ways; resolves once a runner serves the device, so work can
   * run on it, and `ended` once either end closed. It fails when the channel
   * ends before.
   */
  async connect(stream: { readable: Readable; writable: Writable }): Promise<{ ended: Promise<void> }> {
    const channel = await this.reach.process.connect(this.reach.routes.path(`${this.path}/runner`), 'h2c')
    stream.readable.pipe(channel)
    channel.pipe(stream.writable)
    const over = new AbortController()
    const ended = new Promise<void>((resolve) => {
      channel.once('close', resolve)
      stream.readable.once('close', () => {
        channel.close()
        resolve()
      })
    })
    void ended.then(() => over.abort(new Error(`The channel of the device ${this.id} ended before its runner served it`)))
    try {
      await this.online({ signal: over.signal })
    } catch (error) {
      channel.close()
      throw error
    }
    return { ended }
  }

  /**
   * Starts `command`, a `jush-runner run --stdio --home <dir>` and whatever
   * reaches it, such as `docker exec -i box jush-runner run --stdio --home
   * /var/lib/jush/<device>`, and connects its standard output and input; the
   * runner of each device keeps its state in a directory of its own. With no
   * command, the package's own runner runs on the program's machine, its
   * state in the core's directory. Resolves once the runner serves the
   * device, as `connect` does; a command that exits before is stopped and fails it.
   */
  async spawn(command?: readonly string[]): Promise<ChildProcess> {
    const [executable, ...args] = command ?? [this.reach.runner(), 'run', '--stdio', '--home', join(this.reach.dir, 'devices', this.id)]
    if (executable === undefined) {
      throw new Error('The command is empty')
    }
    const child = spawn(executable, args, { stdio: ['pipe', 'pipe', 'inherit'] })
    // A command that cannot start, as one that is missing, fails the spawn;
    // a later error is the program's, as Node's own `spawn` leaves it.
    await new Promise<void>((resolve, reject) => {
      child.once('spawn', () => {
        child.off('error', reject)
        resolve()
      })
      child.once('error', reject)
    })
    let connected: { ended: Promise<void> }
    try {
      connected = await this.connect({ readable: child.stdout!, writable: child.stdin! })
    } catch (error) {
      child.kill()
      throw error
    }
    // The runner ends with its channel.
    void connected.ended.then(() => child.stdin?.end())
    return child
  }

  /**
   * Resolves once a runner serves the device, at once while one does: how a
   * `start` whose machine's runner dials the process waits for it. Rejects
   * with the reason of `signal`, such as `AbortSignal.timeout(60_000)`, and
   * once the core is closed.
   */
  async online(options: { signal?: AbortSignal } = {}): Promise<void> {
    const { ended } = this.reach
    const signal = options.signal === undefined ? ended : AbortSignal.any([options.signal, ended])
    await this.reach.routes.send('GET', `${this.path}/online`, undefined, signal)
    await this.reach.shown(this.id, signal)
  }

  /**
   * Makes the token with which the device's runner dials the process, given
   * to it as `JUSH_DEVICE_TOKEN`. The one before opens nothing from then on,
   * and a runner connected with it loses its connection.
   */
  async token(): Promise<string> {
    return (await this.reach.routes.json('POST', `${this.path}/token`, deviceTokenAnswerSchema)).token
  }

  /**
   * Sets what `patch` names: the device's `name`, `about`, a sentence that
   * its agents read beside its system, null for none, and `route`, whether
   * bytes between it and another device may go direct.
   */
  async update(patch: UpdateDevice): Promise<DeviceDto> {
    return (await this.reach.routes.json('PATCH', this.path, deviceAnswerSchema, patch)).device
  }

  /**
   * Tells `text` to the agents of each conversation that reaches the device,
   * before their next request, such as that its files are new.
   */
  async announce(text: string): Promise<void> {
    await this.reach.routes.send('POST', `${this.path}/announcements`, { text })
  }

  /**
   * Runs `script` on the device, outside any conversation, as the agent's
   * shell runs a command, and resolves once it exited, whatever its status.
   * Rejects with a `JushError` when it has no status: `device_offline`, when
   * it never ran; `command_timed_out`, when it ran past `timeout` and was
   * stopped (`SIGTERM`, then `SIGKILL` 5 seconds later), with what it printed
   * in `body.output`; `device_lost`, when the device lost it or its input was
   * cut; `backend_closing`, when the core closed while it ran, whose device
   * stops it when it connects again.
   */
  async exec(script: string, options: ExecOptions = {}): Promise<ExecResult> {
    const { timeout, signal, ...where } = options
    // 0 is no limit, as Node's `child_process` reads it, and so is any
    // number that is not finite. The backend takes whole milliseconds, so a
    // fraction rounds up.
    const limited = timeout !== undefined && timeout !== 0 && Number.isFinite(timeout)
    const body: DeviceExec = { script, ...where, ...(limited ? { timeoutMs: Math.ceil(timeout) } : {}) }
    const ran = await this.reach.routes.json('POST', `${this.path}/exec`, deviceExecResultSchema, body, signal)
    return { exitCode: ran.exitCode, ...ran.output }
  }

  /**
   * Removes the device from the core: its token opens nothing from then on,
   * the commands running on it are lost, and the commands of a conversation
   * whose target it is fail until `update({ target })` names another. A
   * runner connected to it exits and removes its `--home`, or only its own
   * files there when `--home` is the home directory, holds it, or is a
   * filesystem's root, such as a volume's mount point.
   */
  async remove(): Promise<void> {
    await this.reach.routes.send('DELETE', this.path)
  }

  /** The device's files, by absolute paths. */
  get files(): DeviceFiles {
    return deviceFiles(this.reach.routes, this.id)
  }
}

export class Devices {
  constructor(private readonly reach: DeviceReach) {}

  /** The core's devices, as the product state lists them. */
  async list(): Promise<DeviceDto[]> {
    return (await this.reach.routes.json('GET', '/devices', devicesSchema)).devices
  }

  /**
   * The device `id`, an id of the program's own for a machine, such as
   * `team-a`: letters, digits, `.`, `_` and `-`, the first a letter or a digit.
   */
  of(id: string): Device {
    return new Device(id, this.reach)
  }
}
