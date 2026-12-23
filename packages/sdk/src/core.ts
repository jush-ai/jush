/**
 * A core a program opened: its product state, followed on the
 * synchronization lane; its conversations, providers and devices, through its
 * routes; the program's plugins, on their lanes; and its routes and page
 * connection for the program's own server to forward a page's to.
 */
import { PageConnection, reconnectWait, SILENCE_MS, type ConnectionHost, type Lane } from '@jush-agent/conversation-client'
import {
  accountsSchema,
  activeAccountSchema,
  attachmentAnswerSchema,
  clientContentSchema,
  codeTakenSchema,
  conversationDetailSchema,
  conversationsSchema,
  coreStateSchema,
  createdConversationSchema,
  loginStartedSchema,
  providerAnswerSchema,
  providerCliSchema,
  providerDetailsSchema,
  providersSchema,
  quotaAnswerSchema,
  removedAccountSchema,
  schemaRefusal,
  syncEventSchema,
  testResultSchema,
  userPreferencesSchema,
  vendorCatalogSchema,
  withPart,
  type AccountLogin,
  type Accounts,
  type Block,
  type ClientContent,
  type ConversationDetail,
  type ConversationSummary,
  type CoreState,
  type CreateConversation,
  type CreateProvider,
  type InstallCli,
  type NewestVersion,
  type Preferences,
  type PreferencesPatch,
  type ProviderDetails,
  type ProviderDto,
  type ProviderPatch,
  type QuotaSnapshot,
  type SubscriptionLogin,
  type TestResult,
  type VendorCatalog,
} from '@jush-agent/protocol'
import { randomUUID } from 'node:crypto'
import { Conversation } from './conversation'
import { DeviceCalls, Devices, type DeviceHandlers } from './devices'
import { models, usage, type Models, type Usage } from './models'
import { commands, history, type CoreCommands, type CoreHistory } from './commands'
import { servePlugin, type Plugin } from './plugin'
import { portForwards, type CorePortForwards } from './port-forwards'
import type { Process } from './process'
import { CoreRoutes, JsonLines, query, segment } from './routes'
import {
  corePlugins,
  subagents,
  type CorePlugins,
  type Subagents,
} from './settings'
import { StreamSocket } from './socket'

/** A file the program holds, as `core.upload` takes it. */
export interface FileBytes {
  /** The file's name, without a path, such as `receipt.png`. */
  name: string
  bytes: Uint8Array | ArrayBuffer | Blob
  /**
   * Its media type, else a `Blob`'s own; an image, a video, a recording or a
   * PDF is recorded as its bytes show it whatever this says.
   */
  mediaType?: string
}

/** What a core is opened with. */
export interface CoreOpening {
  process: Process
  id: string
  dir: string
  /** The program's own plugins, which it serves on lanes. */
  plugins: readonly Plugin[]
  /** The version they are; none for their current one. */
  pluginVersion: string | undefined
  /** How the program starts and stops the core's devices; none when it does neither. */
  devices: DeviceHandlers | undefined
  /** The package's own runner, which `device.spawn()` starts with no command. */
  runner: () => string
}

export class Core {
  readonly id: string
  /** The directory the core's data is in. */
  readonly dir: string
  readonly conversations: Conversations
  readonly providers: Providers
  readonly devices: Devices
  readonly subagents: Subagents
  readonly plugins: CorePlugins
  readonly models: Models
  readonly usage: Usage
  readonly commands: CoreCommands
  /** Every conversation's history, searched at once. */
  readonly history: CoreHistory
  readonly portForwards: CorePortForwards
  private readonly routes: CoreRoutes
  private readonly connection: PageConnection
  /** The version the program's own plugins are; none for their current one. */
  private readonly pluginVersion: string | undefined
  // Read by `follow`, which opening the core awaits before it hands the core over.
  private stateRead!: CoreState
  private readonly stateListeners = new Set<(state: CoreState) => void>()
  private sync: Lane | null = null
  private closed = false
  /** Aborted as the program's use of the core ends, which ends its waits for a device. */
  private readonly ending = new AbortController()

  constructor(opening: CoreOpening, private readonly closing: () => Promise<void>) {
    this.id = opening.id
    this.dir = opening.dir
    this.connection = new PageConnection(processConnection(opening.process, `/cores/${segment(opening.id)}/api/connect`))
    this.pluginVersion = opening.pluginVersion
    this.connection.start()
    this.routes = new CoreRoutes(opening.process, opening.id, this.connection)
    this.conversations = new Conversations(this.routes)
    this.providers = new Providers(this.routes)
    this.devices = new Devices({
      routes: this.routes,
      process: opening.process,
      runner: opening.runner,
      dir: opening.dir,
      shown: (id, signal) => this.shown(id, signal),
      ended: this.ending.signal,
    })
    this.subagents = subagents(this.routes)
    this.plugins = corePlugins(this.routes)
    this.models = models(this.routes)
    this.usage = usage(this.routes)
    this.commands = commands(this.routes)
    this.history = history(this.routes)
    this.portForwards = portForwards(this.routes)
    for (const plugin of opening.plugins) {
      this.servePlugin(plugin)
    }
    if (opening.devices !== undefined) {
      this.serveDevices(new DeviceCalls(opening.devices, this.devices))
    }
  }

  /** Reads the core's product state and follows it from then on. */
  async follow(): Promise<void> {
    this.stateRead = await this.routes.json('GET', '/state', coreStateSchema)
    this.openSync()
  }

  /** The core's product state, as the synchronization lane last left it. */
  get state(): CoreState {
    return this.stateRead
  }

  /** Calls `listener` with the product state at each change of it; answers what stops it. */
  on(_event: 'state', listener: (state: CoreState) => void): () => void {
    this.stateListeners.add(listener)
    return () => this.stateListeners.delete(listener)
  }

  /**
   * Keeps `file` as an upload of the core's, as the web app's composer does,
   * and answers the block a message, a steer or a run sends it in.
   */
  async upload(file: FileBytes): Promise<Extract<ClientContent, { type: 'upload' }>> {
    // A name the block refuses, such as one with a path, fails before the bytes go.
    const named = clientContentSchema.safeParse({ type: 'upload', ref: 'unsent', fileName: file.name })
    if (!named.success) {
      throw new Error(`${JSON.stringify(file.name)} is not a file's name: ${schemaRefusal(named.error)}`)
    }
    const type = file.mediaType || (file.bytes instanceof Blob ? file.bytes.type : '')
    const query = new URLSearchParams({ name: file.name })
    const { attachment } = await this.routes.json('POST', `/attachments?${query}`, attachmentAnswerSchema, new Blob([file.bytes], { type }))
    return { type: 'upload', ref: attachment.id, fileName: file.name }
  }

  /** The bytes of the blob `sha256`, such as a medium a block names. */
  blob(sha256: string): Promise<Uint8Array> {
    return this.routes.bytes('GET', `/blobs/${segment(sha256)}`)
  }

  /**
   * Changes what `patch` names of the core's preferences, and answers them,
   * such as `commandLocale`, the time zone and languages its commands and
   * browsers run in.
   */
  async updatePreferences(patch: PreferencesPatch): Promise<Preferences> {
    return (await this.routes.json('PATCH', '/settings/preferences', userPreferencesSchema, patch)).preferences
  }

  /** Closes the core, for every program: its lanes end, and the process closes it. */
  async close(): Promise<void> {
    if (this.closed) {
      return
    }
    this.disconnect()
    await this.closing()
  }

  /** Ends the program's lanes to the core, which stays open. */
  disconnect(): void {
    this.closed = true
    this.ending.abort(new Error('The core was closed before a runner served the device'))
    this.conversations.closeAll()
    this.connection.end()
  }

  private openSync(): void {
    if (this.closed) {
      return
    }
    const lane = this.connection.openLane({ kind: 'sync' }, 'synchronization channel')
    this.sync = lane
    lane.addEventListener('open', () => {
      const version = this.stateRead.version
      lane.send(JSON.stringify({ type: 'open', follows: version ? [{ value: 'state', holds: { kind: 'version', version } }] : [] }))
    })
    lane.addEventListener('message', (message) => {
      const parsed = syncEventSchema.safeParse(JSON.parse(message.data as string))
      if (!parsed.success) {
        process.emitWarning(schemaRefusal(parsed.error))
        return
      }
      const event = parsed.data
      switch (event.type) {
        case 'synced':
          this.setState({ ...this.stateRead, version: event.version })
          return
        case 'stale':
          // The core stopped following the state as it said so: the lane
          // follows it again from the state read, as a page does. A read
          // that fails leaves the state as it was, and the lane opens again,
          // whose open is told again that it is stale, unless the core
          // closed, as a close fails the read.
          this.routes.json('GET', '/state', coreStateSchema).then(
            (state) => {
              this.setState(state)
              if (this.sync === lane && state.version) {
                lane.send(JSON.stringify({ type: 'follow', value: 'state', holds: { kind: 'version', version: state.version } }))
              }
            },
            () => lane.close(),
          )
          return
        case 'update':
          return
      }
      this.setState(withPart(this.stateRead, event))
    })
    lane.addEventListener('close', () => {
      if (this.sync === lane && !this.closed && lane.refusal === null) {
        this.openSync()
      }
    })
  }

  private setState(state: CoreState): void {
    this.stateRead = state
    for (const listener of [...this.stateListeners]) {
      listener(state)
    }
  }

  /** Resolves once the product state shows the device `id` online; fails as `signal` aborts. */
  private shown(id: string, signal: AbortSignal): Promise<void> {
    const isOnline = (state: CoreState) => state.devices.some((device) => device.id === id && device.state === 'online')
    return new Promise<void>((resolve, reject) => {
      if (isOnline(this.stateRead)) {
        resolve()
        return
      }
      const over = () => {
        this.stateListeners.delete(listener)
        signal.removeEventListener('abort', aborted)
      }
      const listener = (state: CoreState) => {
        if (isOnline(state)) {
          over()
          resolve()
        }
      }
      const aborted = () => {
        over()
        reject(signal.reason)
      }
      this.stateListeners.add(listener)
      signal.addEventListener('abort', aborted)
      if (signal.aborted) {
        aborted()
      }
    })
  }

  private serveDevices(calls: DeviceCalls): void {
    if (this.closed) {
      return
    }
    const lane = this.connection.openLane({ kind: 'devices' }, 'lane of the devices')
    calls.serve(lane, (error) => process.emitWarning(error))
    lane.addEventListener('close', () => {
      if (lane.refusal !== null) {
        process.emitWarning(`The core refused the lane of the devices: ${lane.refusal.error.message}`)
      } else if (!this.closed) {
        this.serveDevices(calls)
      }
    })
  }

  private servePlugin(plugin: Plugin): void {
    if (this.closed) {
      return
    }
    const lane = this.connection.openLane(
      { kind: 'plugin', plugin: plugin.manifest.id, version: this.pluginVersion },
      `plugin lane of ${plugin.manifest.id}`,
    )
    servePlugin(plugin, lane, (error) => process.emitWarning(error))
    lane.addEventListener('close', () => {
      if (lane.refusal !== null) {
        process.emitWarning(`The core refused the lane of the plugin ${plugin.manifest.id}: ${lane.refusal.error.message}`)
      } else if (!this.closed) {
        this.servePlugin(plugin)
      }
    })
  }
}

/** A socket a program's server accepted, as a WebSocket of the platform's. */
export interface AcceptedSocket {
  binaryType: string
  send(data: string | ArrayBuffer | Uint8Array): void
  close(code?: number, reason?: string): void
  addEventListener(type: 'message', listener: (event: { data: unknown }) => void): void
  addEventListener(type: 'close', listener: () => void): void
}

/** The page connection's host for a core of the process. */
function processConnection(process: Process, path: string): ConnectionHost {
  return {
    open: () => new StreamSocket(process.connect(path, 'websocket', { 'sec-websocket-version': '13' })),
    watch: (broken) => {
      let timer = setTimeout(broken, SILENCE_MS)
      return {
        heard: () => {
          clearTimeout(timer)
          timer = setTimeout(broken, SILENCE_MS)
        },
        ponged: () => {},
        stop: () => clearTimeout(timer),
      }
    },
    wait: (failures, _restarting, connect) => {
      const timer = setTimeout(connect, reconnectWait(failures))
      return { cancel: () => clearTimeout(timer) }
    },
    reached: () => {},
    failedToOpen: () => {},
    changed: () => {},
    log: { info: () => {}, warn: () => {} },
  }
}

/** What a new conversation is created with: the web API's; without an id, a new one. */
export type ConversationOptions = Omit<CreateConversation, 'id'> & Partial<Pick<CreateConversation, 'id'>> & {
  /**
   * The history its main agent starts with, as it had it before: transcript
   * blocks in the form `history.block` answers, oldest first, sent as they
   * are read. The agent reads them as its own earlier history.
   */
  history?: Iterable<Block> | AsyncIterable<Block>
}

export class Conversations {
  /** Each conversation the program drives, one for each id. */
  private readonly opened = new Map<string, Conversation>()

  constructor(private readonly routes: CoreRoutes) {}

  /** Creates a conversation, or answers the one that has the id already. */
  async create(options: ConversationOptions): Promise<Conversation> {
    const { history, ...fields } = options
    const body: CreateConversation = { ...fields, id: fields.id ?? randomUUID() }
    const sent = history === undefined ? body : new JsonLines(withHistory(body, history))
    const created = await this.routes.json('POST', '/conversations', createdConversationSchema, sent)
    return this.open(created.conversation.id)
  }

  /** Every conversation of the core, the one last active first: where each works, its model and how it stands. */
  async list(): Promise<ConversationSummary[]> {
    return (await this.routes.json('GET', '/conversations', conversationsSchema)).conversations
  }

  /** The conversation `id` as the list has it, with its metadata and its agents. */
  get(id: string): Promise<ConversationDetail> {
    return this.open(id).get()
  }

  /** Deletes the conversation `id`, with its history and its files. */
  remove(id: string): Promise<void> {
    return this.open(id).remove()
  }

  /** The conversation `id`, whose lane opens at its first use. */
  open(id: string): Conversation {
    let conversation = this.opened.get(id)
    if (conversation === undefined) {
      conversation = new Conversation(id, this.routes, {
        open: (other) => this.open(other),
        removed: (gone) => this.opened.delete(gone),
      })
      this.opened.set(id, conversation)
    }
    return conversation
  }

  /** Closes every conversation, as the core closes. */
  closeAll(): void {
    for (const conversation of this.opened.values()) {
      conversation.close()
    }
    this.opened.clear()
  }
}

/** The lines of a creation with a history: the request, then each block, as it is read. */
async function* withHistory(request: CreateConversation, history: Iterable<Block> | AsyncIterable<Block>): AsyncGenerator<unknown> {
  yield request
  yield* history
}

/** A sign-in to a subscription, which finishes as its user confirms it; its stages are the product state's `logins`. */
export interface SignIn {
  readonly id: string
  /** Hands the sign-in the code its user pasted. */
  submitCode(code: string): Promise<void>
  cancel(): Promise<void>
}

/** The accounts of a provider entry. */
export interface ProviderAccounts {
  list(): Promise<Accounts>
  /** Makes `credentialId` the active account. */
  activate(credentialId: string): Promise<void>
  /** Orders the accounts, each once. */
  order(credentialIds: string[]): Promise<void>
  remove(credentialId: string): Promise<void>
  /** Signs in another account, or one of them again. An entry whose CLI signs in needs `device`, as `core.providers.signIn` does. */
  signIn(login?: AccountLogin): Promise<SignIn>
}

export class Providers {
  constructor(private readonly routes: CoreRoutes) {}

  async list(): Promise<ProviderDto[]> {
    return (await this.routes.json('GET', '/providers', providersSchema)).providers
  }

  async create(provider: CreateProvider): Promise<ProviderDto> {
    return (await this.routes.json('POST', '/providers', providerAnswerSchema, provider)).provider
  }

  async update(id: string, patch: ProviderPatch): Promise<ProviderDto> {
    return (await this.routes.json('PATCH', `/providers/${segment(id)}`, providerAnswerSchema, patch)).provider
  }

  async remove(id: string): Promise<void> {
    await this.routes.send('DELETE', `/providers/${segment(id)}`)
  }

  /** The vendors and subscriptions an entry can be made of, and the shapes of a compatible endpoint. */
  catalog(): Promise<VendorCatalog> {
    return this.routes.json('GET', '/providers/catalog', vendorCatalogSchema)
  }

  /** Orders the entries, each once. */
  order(providerIds: string[]): Promise<void> {
    return this.routes.send('PUT', '/providers/order', { providerIds })
  }

  /** The entry `id` as Settings shows it: its models, accounts and state. */
  status(id: string): Promise<ProviderDetails> {
    return this.routes.json('GET', `/providers/${segment(id)}/status`, providerDetailsSchema)
  }

  /** The quota of the entry's subscription, its active account's or `credentialId`'s, read now. */
  async quota(id: string, options: { credentialId?: string } = {}): Promise<QuotaSnapshot | null> {
    return (await this.routes.json('POST', `/providers/${segment(id)}/quota`, quotaAnswerSchema, options)).quota
  }

  /** Calls the entry's model, or `modelId`, once, with its active account or `credentialId`. */
  test(id: string, options: { modelId?: string; credentialId?: string } = {}): Promise<TestResult> {
    return this.routes.json('POST', `/providers/${segment(id)}/test`, testResultSchema, options)
  }

  /** The newest version of the command-line program the entry's subscription runs, read again with `refresh`. */
  async cli(id: string, options: { refresh?: boolean } = {}): Promise<NewestVersion> {
    return (await this.routes.json('GET', `/providers/${segment(id)}/cli${query({ refresh: options.refresh })}`, providerCliSchema)).newest
  }

  /**
   * Starts installing that program's newest version on `device`, or on the
   * active account's; the entry's status says when it is in place.
   */
  installCli(id: string, options: InstallCli = {}): Promise<void> {
    return this.routes.send('POST', `/providers/${segment(id)}/cli/install`, options)
  }

  accounts(id: string): ProviderAccounts {
    const path = `/providers/${segment(id)}/accounts`
    return {
      list: () => this.routes.json('GET', path, accountsSchema),
      activate: async (credentialId) => void (await this.routes.json('PUT', `${path}/active`, activeAccountSchema, { credentialId })),
      order: (credentialIds) => this.routes.send('PUT', `${path}/order`, { credentialIds }),
      remove: async (credentialId) => void (await this.routes.json('DELETE', `${path}/${segment(credentialId)}`, removedAccountSchema)),
      signIn: async (login) => this.signInOf((await this.routes.json('POST', `${path}/login`, loginStartedSchema, login)).login.id),
    }
  }

  /**
   * Signs in to a subscription, which makes its entry. One whose vendor has
   * Jush run its CLI, such as `claude-code`, needs `device`: the CLI is
   * installed there, and signs in and answers every request of the account
   * there. Whoever has a shell on that device can read the sign-in.
   */
  async signIn(login: SubscriptionLogin): Promise<SignIn> {
    return this.signInOf((await this.routes.json('POST', '/providers/subscription-login', loginStartedSchema, login)).login.id)
  }

  private signInOf(id: string): SignIn {
    const path = `/providers/subscription-login/${segment(id)}`
    return {
      id,
      submitCode: async (code) => void (await this.routes.json('POST', `${path}/code`, codeTakenSchema, { code })),
      cancel: () => this.routes.send('DELETE', path),
    }
  }
}
