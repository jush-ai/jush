/**
 * A program's Jush: the process its cores run in, which `Jush.start` starts
 * or `Jush.connect` connects to, with the program's plugins and addresses,
 * the cores it opens, and the calls from outside that the program's server
 * takes at its addresses and hands on.
 */
import { resolve } from 'node:path'
import {
  openedCoreSchema,
  signInAnswerSchema,
  type AddBuiltInPlugin,
  type ProgramAddresses,
  type SignInAnswer,
} from '@jush-agent/protocol'
import { binaries } from './binaries'
import { Core } from './core'
import { declaredDevices, type DeviceHandlers } from './devices'
import type { BuiltInPlugin, Plugin } from './plugin'
import { Process } from './process'
import { PROCESS_ORIGIN, refusal, segment } from './routes'

/** Whether `plugin` is one of Jush's, whose code the process runs. */
function isBuiltIn(plugin: BuiltInPlugin | Plugin): plugin is BuiltInPlugin {
  return 'builtIn' in plugin
}

/** What Jush starts with. */
export interface JushOptions {
  /**
   * The plugins the program's cores have: Jush's, from
   * `@jush-agent/sdk/plugins`, and the program's own. Without any, agents
   * have `jush agent`, `jush history` and `jush shell`.
   */
  plugins?: readonly (BuiltInPlugin | Plugin)[]
  /**
   * The version the program's own plugins are, such as `canary-1126`, which
   * the conversations that name it in `pluginVersions` run on; without it,
   * they are their current versions, which every other conversation runs on.
   * 1 to 64 letters, digits, `.`, `_` and `-`.
   */
  pluginVersion?: string
  /**
   * Where the program's server takes the calls from outside, as URI
   * templates whose `{name}`s Jush fills: a plugin's sign-in return.
   * Without it, a plugin's sign-in is refused.
   */
  addresses?: ProgramAddresses
  /**
   * How the program starts the devices of its cores as work needs them, and
   * stops them once nobody uses them, and how long Jush's files stay on them.
   * Without it, work on a device that no runner serves waits for one.
   */
  devices?: DeviceHandlers
}

/** How Jush connects to a process that runs on its own, `jush-core serve`. */
export interface JushConnection {
  /** Where the process listens, such as `http://127.0.0.1:4100`. */
  url: string
  /** The token the process was started with, `JUSH_CORE_TOKEN`. */
  token: string
  /**
   * The plugins the process's cores have besides those another program
   * added: Jush's, from `@jush-agent/sdk/plugins`, which stay until the
   * process ends, and the program's own, each of which replaces the one of
   * its id declared before, as the program's earlier run declared it.
   */
  plugins?: readonly (BuiltInPlugin | Plugin)[]
  /**
   * The version the program's own plugins are, such as `canary-1126`, which
   * the conversations that name it in `pluginVersions` run on; without it,
   * they are their current versions, which every other conversation runs on.
   * 1 to 64 letters, digits, `.`, `_` and `-`.
   */
  pluginVersion?: string
  /**
   * Where the program's server takes the calls from outside, in place of
   * the addresses declared before; without them, those another
   * connection declared stay.
   */
  addresses?: ProgramAddresses
  /**
   * How the program starts and stops the devices of the process's cores, and
   * how long Jush's files stay on them, in place of what was declared before;
   * without it, what another connection declared stays.
   */
  devices?: DeviceHandlers
}

/** The return of a plugin's sign-in, which the vendor sends the browser to. */
export interface SignInReturn {
  /** The core that started the sign-in, `core.id`. */
  core: string
  /** The plugin's id. */
  plugin: string
  /** The query of the address the browser came back to. */
  query: URLSearchParams | string | Record<string, string>
}

/** The plugins' sign-ins, as the program's server takes their returns. */
export interface JushPlugins {
  /**
   * Completes the sign-in the browser came back from to the program's
   * `signInReturn` address, and answers how it ended: `signedIn` to the
   * vendor, or `refused` and why. The server shows the browser the end.
   */
  completeSignIn(signIn: SignInReturn): Promise<SignInAnswer>
}

export class Jush {
  /** The plugins' sign-ins, as the program's server takes their returns. */
  readonly plugins: JushPlugins

  private readonly cores = new Map<string, Core>()

  private constructor(
    private readonly process: Process,
    /** Jush's plugins and the program's own, as the program listed them. */
    private readonly added: readonly (BuiltInPlugin | Plugin)[],
    /** The version the program's own plugins are; none for their current one. */
    private readonly pluginVersion: string | undefined,
    private readonly addresses: ProgramAddresses | undefined,
    private readonly devices: DeviceHandlers | undefined,
    /** The package's own runner, which a device spawns with no command. */
    private readonly runner: () => string,
    /** Whether the process is the program's own, which ends with it. */
    private readonly owned: boolean,
  ) {
    this.plugins = { completeSignIn: (signIn) => this.completeSignIn(signIn) }
  }

  /** Starts a process of the program's own, with the program's plugins and addresses. */
  static async start(options: JushOptions = {}): Promise<Jush> {
    const found = binaries()
    const process = Process.start({ executable: found.core, release: found.release })
    return Jush.greeted(new Jush(
      process,
      options.plugins ?? [],
      options.pluginVersion,
      options.addresses,
      options.devices,
      () => found.runner,
      true,
    ))
  }

  /**
   * Connects to a process that runs on its own, and declares the program's
   * addresses, plugins and devices: the cores it holds, their conversations and
   * their turns went on while the program was away. A connection made
   * again, as after the process restarted, declares them again and opens
   * the program's cores again before anything else.
   */
  static async connect(connection: JushConnection): Promise<Jush> {
    const process = Process.connect({ url: connection.url, token: connection.token })
    // A program that spawns no device needs no executable of its own.
    return Jush.greeted(new Jush(
      process,
      connection.plugins ?? [],
      connection.pluginVersion,
      connection.addresses,
      connection.devices,
      () => binaries().runner,
      false,
    ))
  }

  /**
   * `jush` once it greeted its process; a greeting the process refused,
   * such as an address that is no template, ends the process the program
   * started, or the connection to one on its own.
   */
  private static async greeted(jush: Jush): Promise<Jush> {
    try {
      await jush.process.greet((fetch) => jush.greet(fetch))
    } catch (error) {
      await jush.process.close()
      throw error
    }
    return jush
  }

  /**
   * Opens the core in `dir`, creating it when `dir` is absent or empty, and
   * reads its product state, which it follows from then on. A core the
   * process holds already, as one the program's earlier run opened, is the
   * same core.
   */
  async open(dir: string): Promise<Core> {
    const path = resolve(dir)
    const response = await this.call('POST', '/cores', { dir: path })
    const { id } = openedCoreSchema.parse(await response.json())
    const opened = this.cores.get(id)
    if (opened !== undefined) {
      return opened
    }
    const own = this.added.filter((plugin): plugin is Plugin => !isBuiltIn(plugin))
    const core = new Core(
      { process: this.process, id, dir: path, plugins: own, pluginVersion: this.pluginVersion, devices: this.devices, runner: this.runner },
      async () => {
        this.cores.delete(id)
        await (await this.call('DELETE', `/cores/${segment(id)}`)).body?.cancel()
      },
    )
    this.cores.set(id, core)
    await core.follow()
    return core
  }

  /**
   * Ends the program's use of Jush: a process the program started closes
   * every core and exits; one on its own keeps its cores, which the
   * program's next run opens again.
   */
  async close(): Promise<void> {
    const cores = [...this.cores.values()]
    this.cores.clear()
    if (this.owned) {
      await Promise.all(cores.map((core) => core.close()))
    } else {
      for (const core of cores) {
        core.disconnect()
      }
    }
    await this.process.close()
  }

  private async completeSignIn(signIn: SignInReturn): Promise<SignInAnswer> {
    const query = new URLSearchParams(signIn.query).toString()
    const response = await this.call('POST', '/sign-ins', { core: signIn.core, plugin: signIn.plugin, query })
    return signInAnswerSchema.parse(await response.json())
  }

  /**
   * What each connection to the process begins with: the program's
   * addresses, plugins and what it does with devices, then its cores, which a
   * process that restarted holds no longer.
   */
  private async greet(fetch: (request: Request) => Promise<Response>): Promise<void> {
    if (this.addresses !== undefined) {
      const response = await this.call('PUT', '/addresses', this.addresses, fetch)
      await response.body?.cancel()
    }
    if (this.devices !== undefined) {
      const response = await this.call('PUT', '/devices', declaredDevices(this.devices), fetch)
      await response.body?.cancel()
    }
    // A process of a release before versions has no route of a version,
    // and refuses the declaration.
    const version = this.pluginVersion === undefined ? '' : `/versions/${segment(this.pluginVersion)}`
    for (const plugin of this.added) {
      const response = isBuiltIn(plugin)
        ? await this.call('PUT', `/plugins/${segment(plugin.builtIn)}`, { builtIn: true } satisfies AddBuiltInPlugin, fetch)
        : await this.call('PUT', `/plugins/${segment(plugin.manifest.id)}${version}`, plugin.manifest, fetch)
      await response.body?.cancel()
    }
    for (const core of this.cores.values()) {
      const response = await this.call('POST', '/cores', { dir: core.dir }, fetch)
      await response.body?.cancel()
    }
  }

  private async call(
    method: string,
    path: string,
    body?: unknown,
    fetch = (request: Request) => this.process.fetch(request),
  ): Promise<Response> {
    const response = await fetch(new Request(PROCESS_ORIGIN + path, {
      method,
      ...(body === undefined ? {} : { body: JSON.stringify(body), headers: { 'content-type': 'application/json' } }),
    }))
    if (!response.ok) {
      throw await refusal(response, `${method} ${path}`)
    }
    return response
  }
}
