/**
 * A program's plugin (`crates/plugin-interface/src/lib.rs`): its manifest,
 * which `definePlugin` builds from a plain object, and its handlers, which
 * answer the requests each core sends on the plugin's lane of the core's
 * connection, in the messages of `crates/plugin-interface/src/wire.rs`.
 *
 * ```text
 * core                                       program
 *   { request: 7, call: { type: "command", invocation } } ---->  run(input, call)
 *     (or, on a lane opened later, the same with resent: true)
 *        <---- { request: 7, port: 1, message: { type: "rpc", request: stdout } }
 *   { request: 7, port: 1, answer: { type: "rpc", ... } } ---->
 *        <---- { request: 7, reply: { type: "exit", code: 0 } }
 * ```
 */
import { z } from 'zod'
import {
  hostMessageSchema,
  replySchema,
  type Commands,
  type ContextBlockKind,
  type ConversationTarget,
  type Group,
  type HostMessage,
  type Leaf,
  type Manifest,
  type MediumFacts,
  type Node,
  type Placement,
  type PluginError,
  type PluginMessage,
  type ShellDevice,
  type SubagentOffer,
  type PortAnswer,
  type PortMessage,
  type PortRequest,
  type PortResponse,
  type Reply,
  type Request as PluginRequest,
  type RpcInvocation,
  schemaRefusal,
} from '@jush-agent/protocol'
import { decodeApart, encodeApart } from './apart'

/** A command group, as `GroupBuilder` declares one. */
export interface GroupDefinition {
  summary: string
  details?: string
  /** Its sentence of the capability index, such as `Posts to the chat.` */
  index?: string
  commands: Record<string, GroupDefinition | LeafDefinition<z.ZodType>>
}

/** A command the plugin runs itself, as `LeafBuilder` declares an `rpc` leaf. */
export interface LeafDefinition<Input extends z.ZodType> {
  summary: string
  /** Its arguments, whose JSON Schema is the leaf's input; each field's `describe` is its description. */
  input?: Input
  /** The fields given by their place, in order. */
  positionals?: string[]
  positionalOptions?: string[]
  /** The field the standard input fills, and when it is read. */
  stdin?: string | { field: string; unless: string[] } | { field: string; with: string[] }
  /** The field that takes every word after the others. */
  rest?: string
  /** What its standard output holds. */
  output?: string
  /** The JSON its `--json` writes, as a schema. */
  jsonOutput?: z.ZodType
  /** What a failure leaves. */
  failure?: string
  /** Whether it hands its job a medium. */
  media?: boolean
  runningHint?: string
  /** Runs the command; its exit status is what it returns, 0 when it returns none. */
  run(input: z.output<Input>, call: CommandCall): Promise<number | void> | number | void
}

/** The leaf of `definition`, its input inferred. */
export function leaf<Input extends z.ZodType>(definition: LeafDefinition<Input>): LeafDefinition<Input> {
  return definition
}

/** A plugin as a program defines it. */
export interface PluginDefinition {
  id: string
  /** Its name in settings, in title style. */
  name: string
  /** What it does for the user, in one sentence that names its command. */
  description: string
  /**
   * Its command groups, by name; each says its sentence of the capability
   * index, and `placement: 'root'` makes it a command of the shell, run by
   * its own name, where it is a group under `jush` without.
   */
  commands?: Record<string, GroupDefinition & { index: string; placement?: Placement }>
  /**
   * The context block it adds before a request of an agent: a text the agent
   * reads from then on, or nothing to add none. `seen` holds the plugin's
   * blocks the agent has already, oldest first.
   */
  context?(request: Extract<PluginRequest, { type: 'context' }>, port: PluginPort): Promise<string | ContextText | undefined>
  /**
   * How a request sends those blocks:
   *
   * - `role`: who speaks in them, `product` unless it says `user` or
   *   `developer`.
   * - `whole`: a long text is sent whole; without it, its start and its end
   *   are.
   * - `place`: where they go among a request's new blocks, `agent` unless it
   *   says `shared`, before those of one agent, or `turn`, after them.
   */
  contextBlock?: ContextBlockKind
  /**
   * Searches a conversation's project directory, on its primary device: what
   * it found, which each `context` request carries as `project`, and the
   * files and directories to watch. It is called again once one of them
   * changes.
   */
  projectSearch?(request: Extract<PluginRequest, { type: 'project_search' }>, port: PluginPort): Promise<SearchReply>
  /**
   * Searches the directory an agent works in, on the device it works on, as
   * `projectSearch` does a project's; the agent's `context` requests carry
   * what it found as `workingDirectory`. `projectDirectory` is the project's
   * own directory while `directory` is a linked worktree of its repository.
   */
  workingDirectorySearch?(
    request: Extract<PluginRequest, { type: 'working_directory_search' }>,
    port: PluginPort,
  ): Promise<SearchReply>
  /**
   * The subagents the agents of a conversation can start, whatever commands
   * its `commands` names; nothing to leave them to the next plugin that has
   * `subagents`, and to `subagents.settings(core)` after the last. It is called when an
   * agent starts a subagent or lists its profiles, and before each request,
   * which tells the agent whether it can start any. An error it throws fails
   * the start, and so do plugins that take longer than 10 seconds together.
   */
  subagents?(
    request: Extract<PluginRequest, { type: 'subagents' }>,
    port: PluginPort,
  ): Promise<SubagentOffer | void> | SubagentOffer | void
  /**
   * A conversation was created, before it takes its first message: `options`
   * is what `pluginOptions` of the creation says to this plugin, and
   * `startedBy` the conversation whose agent created it. An error it throws
   * fails the creation, which leaves no conversation.
   */
  onConversationCreated?(request: Extract<PluginRequest, { type: 'conversation_created' }>, port: PluginPort): Promise<void>
  onConversationDeleted?(request: Extract<PluginRequest, { type: 'conversation_deleted' }>, port: PluginPort): Promise<void>
  onConversationForked?(request: Extract<PluginRequest, { type: 'conversation_forked' }>, port: PluginPort): Promise<void>
  /**
   * A conversation works in another directory from now on, `directory` on
   * `device`, such as after `conversation.update`; it worked in
   * `fromDirectory` on `fromDevice` until then.
   */
  onConversationMoved?(request: Extract<PluginRequest, { type: 'conversation_moved' }>, port: PluginPort): Promise<void>
  /**
   * Without `saved`, the conversation started or stopped running. With
   * `saved`, an end is now on disk, even if another turn has started.
   * `askedTurn` accompanies the confirmation when the user asked for a reply.
   * The next confirmation for this conversation waits for this call to return.
   */
  onConversationRunning?(request: Extract<PluginRequest, { type: 'conversation_running' }>, port: PluginPort): Promise<void>
  /**
   * Called once each time a core opens, for work the plugin does
   * while the core runs, such as a timer: `port.signal` aborts as the core
   * closes.
   */
  opened?(request: Extract<PluginRequest, { type: 'opened' }>, port: PluginPort): Promise<void>
  /**
   * Called before a command of an agent runs, a `jush` command or a
   * plugin's: `{ refuse: reason }` refuses it, and the agent reads the reason
   * as the command's failure; returning nothing lets it run. An error it
   * throws refuses the command with the error's message, and so does no
   * answer within 10 seconds.
   */
  beforeCommand?(
    request: Extract<PluginRequest, { type: 'before_command' }>,
    port: PluginPort,
  ): Promise<CommandRefusal | void> | CommandRefusal | void
  /**
   * Called before work starts in a conversation, wherever it comes from, a
   * page, the program or a plugin: a message, a stopped turn that goes on, a
   * failed one tried again, a compaction or a side question. `{ refuse:
   * reason }` refuses it, and whoever starts it reads the reason; returning
   * nothing lets it start. An error it throws refuses with the error's
   * message, and so does no answer within 10 seconds. What the conversation
   * does of its own while it works, such as going on after a command ended,
   * is not asked about.
   */
  beforeRun?(
    request: Extract<PluginRequest, { type: 'before_run' }>,
    port: PluginPort,
  ): Promise<RunRefusal | void> | RunRefusal | void
  /**
   * Whether an agent of `conversation` may read the history of `other`,
   * another conversation of the core. While a plugin has it, `jush history`
   * takes `--conversation <id>`, and each use asks, also about an ID that no
   * conversation has; one plugin that answers true is enough. False, an error
   * and no answer within 10 seconds let the agent read what it reads for a
   * conversation that does not exist.
   */
  readableHistory?(
    request: Extract<PluginRequest, { type: 'readable_history' }>,
    port: PluginPort,
  ): Promise<boolean> | boolean
  /**
   * Where a `shell` call that names the device `name` runs. The agents'
   * `shell` tool has the field `device` while a plugin has it. It answers a
   * device of the core, starting in `directory` there or in its home for
   * none, `{ refuse: reason }`, which the agent reads as the call's failure,
   * or nothing, which leaves the call to the next plugin; a call no plugin
   * answers is refused. An error it throws refuses the call with the error's
   * message, and so does no answer within 10 seconds.
   */
  shellDevice?(
    request: Extract<PluginRequest, { type: 'shell_device' }>,
    port: PluginPort,
  ): Promise<ShellDevice | void> | ShellDevice | void
  /** Every user has it on, and no one can turn it off. */
  fixed?: boolean
}

/** A context block's text, with what a page is told of it. */
export interface ContextText {
  text: string
  /** What the page reads of the block in `contextFacts`, by the plugin's id; the agent never does. */
  facts?: Extract<Reply, { type: 'context' }>['facts']
}

/** What a search found, and what to watch. */
export type SearchReply = Extract<Reply, { type: 'search' }>

/** Why a command does not run, as its agent reads it. */
export interface CommandRefusal {
  refuse: string
}

/** Why work does not start in a conversation, as whoever starts it reads it. */
export interface RunRefusal {
  refuse: string
}

/** A plugin: its manifest, and the definition that answers its requests. */
export interface Plugin {
  readonly manifest: Manifest
  readonly definition: PluginDefinition
}

/** A plugin Jush builds in, by its id: `@jush-agent/sdk/plugins` has each. */
export interface BuiltInPlugin {
  readonly builtIn: string
}

/** The plugin `definition` defines. */
export function definePlugin(definition: PluginDefinition): Plugin {
  const commands: Commands[] = Object.entries(definition.commands ?? {}).map(([name, group]) => ({
    placement: group.placement ?? 'jush',
    tree: groupNode(name, group),
    calls: [],
  }))
  const manifest: Manifest = {
    id: definition.id,
    name: definition.name,
    description: definition.description,
    commands,
    features: [],
    ...(definition.context === undefined ? {} : { context: definition.contextBlock ?? {} }),
    projectSearch: definition.projectSearch !== undefined,
    ...(definition.workingDirectorySearch === undefined ? {} : { workingDirectorySearch: true }),
    conversations: definition.onConversationCreated !== undefined
      || definition.onConversationDeleted !== undefined
      || definition.onConversationForked !== undefined
      || definition.onConversationMoved !== undefined,
    running: definition.onConversationRunning !== undefined,
    streams: [],
    fixed: definition.fixed === true,
    opened: definition.opened !== undefined,
    // Only when it is defined: a process of a release before it refuses a
    // plugin that asks for it, and serves the others.
    ...(definition.beforeCommand === undefined ? {} : { beforeCommand: true }),
    ...(definition.beforeRun === undefined ? {} : { beforeRun: true }),
    ...(definition.subagents === undefined ? {} : { subagents: true }),
    ...(definition.readableHistory === undefined ? {} : { readableHistory: true }),
    ...(definition.shellDevice === undefined ? {} : { shellDevice: true }),
  }
  return { manifest, definition }
}

function isGroup(node: GroupDefinition | LeafDefinition<z.ZodType>): node is GroupDefinition {
  return 'commands' in node
}

function groupNode(name: string, group: GroupDefinition): Group {
  return {
    name,
    summary: group.summary,
    ...(group.index === undefined ? {} : { indexEntry: group.index }),
    ...(group.details === undefined ? {} : { details: group.details }),
    subcommands: Object.entries(group.commands).map(([child, node]): Node =>
      isGroup(node) ? groupNode(child, node) : leafNode(child, node)),
  }
}

/**
 * A JSON Schema of `schema`, as a leaf declares its input or output. An
 * input's object without a catchall refuses unknown fields, as a command
 * refuses an unknown option, where zod's input schema would let them pass.
 */
function jsonSchema(schema: z.ZodType, io: 'input' | 'output'): Record<string, z.core.JSONSchema.JSONSchema> {
  const { $schema: _, ...document } = z.toJSONSchema(schema, {
    io,
    override: ({ zodSchema, jsonSchema }) => {
      const def = zodSchema._zod.def
      if (def.type === 'object' && def.catchall === undefined) {
        jsonSchema.additionalProperties = false
      }
    },
  }) as Record<string, z.core.JSONSchema.JSONSchema>
  return document
}

function leafNode(name: string, leaf: LeafDefinition<z.ZodType>): Leaf {
  const stdin = leaf.stdin
  const output = leaf.output !== undefined || leaf.jsonOutput !== undefined
    ? {
        ...(leaf.output === undefined ? {} : { description: leaf.output }),
        ...(leaf.jsonOutput === undefined ? {} : { json: jsonSchema(leaf.jsonOutput, 'output') }),
      }
    : undefined
  return {
    name,
    summary: leaf.summary,
    kind: 'rpc',
    ...(leaf.input === undefined ? {} : { input: jsonSchema(leaf.input, 'input') }),
    ...(leaf.positionals === undefined ? {} : { positionals: leaf.positionals }),
    ...(leaf.positionalOptions === undefined ? {} : { positionalOptions: leaf.positionalOptions }),
    ...(stdin === undefined ? {} : typeof stdin === 'string'
      ? { stdinField: stdin }
      : 'unless' in stdin
        ? { stdinField: stdin.field, stdinRead: { unless: stdin.unless } }
        : { stdinField: stdin.field, stdinRead: { with: stdin.with } }),
    ...(leaf.rest === undefined ? {} : { restField: leaf.rest }),
    ...(output === undefined ? {} : { output }),
    ...(leaf.failure === undefined ? {} : { failure: leaf.failure }),
    ...(leaf.media ? { media: true } : {}),
    ...(leaf.runningHint === undefined ? {} : { runningHint: leaf.runningHint }),
  } as Leaf
}

/** The leaf `path` names under the plugin's groups. */
function leafAt(definition: PluginDefinition, path: readonly string[]): LeafDefinition<z.ZodType> | undefined {
  const [first, ...rest] = path
  let node: GroupDefinition | LeafDefinition<z.ZodType> | undefined = first === undefined ? undefined : definition.commands?.[first]
  for (const name of rest) {
    node = node !== undefined && isGroup(node) ? node.commands[name] : undefined
  }
  return node !== undefined && !isGroup(node) ? node : undefined
}

/** A port operation the core refused, in its words. */
export class PortFailure extends Error {
  constructor(message: string, readonly refusal?: unknown) {
    super(message)
    this.name = 'PortFailure'
  }
}

/** What a request asks of Jush through its port: any port message, answered. */
export interface PluginPort {
  /**
   * The request's number, which no other request of the process ever
   * takes: the plugin makes its work idempotent by it.
   */
  readonly request: number
  /**
   * The request went to a lane of the plugin before, which closed, as when
   * the program restarted: the same request, whose work the plugin may
   * have done or begun under its number.
   */
  readonly resent: boolean
  /** Asks `message` of Jush, as `PluginPort` in Rust does, and answers its answer. */
  ask(message: PortMessage): Promise<PortAnswer>
  /** Aborted once the request is stopped. */
  readonly signal: AbortSignal
}

/** A command's call: its invocation, its standard streams, and its port. */
export interface CommandCall extends PluginPort {
  readonly invocation: RpcInvocation
  /** Writes to the command's standard output; resolves once the caller read enough. */
  stdout(data: string | Uint8Array): Promise<void>
  stderr(data: string | Uint8Array): Promise<void>
  /** The next chunk of the standard input; null once it ended. */
  readStdin(): Promise<Uint8Array | null>
  /** Hands the command's job a medium, as a leaf that declares `media` may. */
  medium(facts: MediumFacts, bytes: Uint8Array): Promise<void>
  /**
   * Runs `script` on `device`, starting in `directory` there or in its home
   * for none, and answers its exit status. The script has the command's
   * standard output, and its standard input unless `stdin` is false; the
   * bytes go between the two devices, never through the plugin. It stops with
   * the command.
   */
  runOn(run: { device: string; directory?: string; script: string; stdin?: boolean }): Promise<number>
  /**
   * Moves the conversation to `target`, as `conversation.update({ target })`
   * does, or, with `agent`, that subagent alone. Answers the directory it
   * works in now; undefined when it worked there already.
   */
  move(move: { target: ConversationTarget; agent?: string }): Promise<string | undefined>
  /**
   * Takes `device` back from the conversation: what the conversation runs
   * there stops, but what a subagent that works there runs, and its browser
   * there closes. The files it wrote there stay.
   */
  leaveDevice(leave: { device: string }): Promise<void>
}

/** A request in flight: its port messages' answers, and its cancellation. */
interface Pending {
  answers: Map<number, { resolve: (answer: PortAnswer) => void; reject: (error: Error) => void }>
  nextPort: number
  stop: AbortController
  /** The request was answered: its port asks nothing more. */
  over: boolean
}

/** The part of a lane a plugin's lane takes: messages, sent and received. */
export interface PluginLane {
  binaryType: 'blob' | 'arraybuffer'
  send(data: string | ArrayBufferView): void
  addEventListener(type: 'message', listener: (event: MessageEvent) => void): void
  addEventListener(type: 'close', listener: () => void): void
}

/**
 * Answers the requests `lane` brings of `plugin`, until the lane closes;
 * `failed` hears a message that does not read, which ends nothing.
 */
export function servePlugin(plugin: Plugin, lane: PluginLane, failed: (error: Error) => void): void {
  lane.binaryType = 'arraybuffer'
  const pending = new Map<number, Pending>()
  const send = (message: PluginMessage) => {
    const encoded = encodeApart(message)
    lane.send(encoded)
  }
  lane.addEventListener('message', (event) => {
    let message: HostMessage
    try {
      const parsed = hostMessageSchema.safeParse(decodeApart(event.data as string | ArrayBuffer))
      if (!parsed.success) {
        throw new Error(schemaRefusal(parsed.error))
      }
      message = parsed.data
    } catch (error) {
      failed(error instanceof Error ? error : new Error(String(error)))
      return
    }
    if ('call' in message) {
      const request: Pending = { answers: new Map(), nextPort: 1, stop: new AbortController(), over: false }
      pending.set(message.request, request)
      const number = message.request
      void answer(plugin.definition, message.call, portOf(number, message.resent ?? false, request, send)).then(
        (reply) => {
          // A reply the core cannot read, as an exit status of 256, would
          // end the lane, and every request on it with it.
          const checked = replySchema.safeParse(reply)
          send(checked.success
            ? { request: number, reply }
            : { request: number, error: { type: 'failed', message: `The plugin's reply does not read: ${schemaRefusal(checked.error)}` } })
        },
        (error: unknown) => send({ request: number, error: pluginError(error) }),
      ).finally(() => {
        request.over = true
        pending.delete(number)
        for (const waiting of request.answers.values()) {
          waiting.reject(new PortFailure('The request is over'))
        }
      })
      return
    }
    const request = pending.get(message.request)
    if ('cancel' in message) {
      request?.stop.abort(new Error('The request was stopped'))
      return
    }
    const waiting = request?.answers.get(message.port)
    request?.answers.delete(message.port)
    if ('answer' in message) {
      waiting?.resolve(message.answer)
    } else {
      waiting?.reject(new PortFailure(message.error))
    }
  })
  lane.addEventListener('close', () => {
    for (const request of pending.values()) {
      request.stop.abort(new Error('The plugin\'s lane ended'))
      for (const waiting of request.answers.values()) {
        waiting.reject(new PortFailure('The plugin\'s lane ended'))
      }
    }
    pending.clear()
  })
}

/** The port of the request `number`. */
function portOf(number: number, resent: boolean, request: Pending, send: (message: PluginMessage) => void): PluginPort {
  return {
    request: number,
    resent,
    signal: request.stop.signal,
    ask: (message) => new Promise<PortAnswer>((resolve, reject) => {
      if (request.over) {
        reject(new PortFailure('The request is over'))
        return
      }
      const port = request.nextPort
      request.nextPort += 1
      request.answers.set(port, { resolve, reject })
      send({ request: number, port, message })
    }),
  }
}

/** The command call of `invocation` on `port`. */
function commandCall(invocation: RpcInvocation, port: PluginPort): CommandCall {
  const rpc = async (request: PortRequest): Promise<PortResponse> => {
    const answer = await port.ask({ type: 'rpc', request })
    if (answer.type !== 'rpc') {
      throw new PortFailure(`The port answered ${answer.type} to an rpc operation`)
    }
    return answer.response
  }
  /** Asks `message`, whose answer is of `type`; a refusal throws, in the core's words. */
  const asked = async <Type extends PortAnswer['type']>(
    message: PortMessage,
    type: Type,
  ): Promise<Extract<PortAnswer, { type: Type }>> => {
    const answer = await port.ask(message)
    if (answer.type === 'refused') {
      const { refusal } = answer
      throw new PortFailure('message' in refusal ? refusal.message : `The core refused ${message.type}: ${refusal.type}`, refusal)
    }
    if (answer.type !== type) {
      throw new PortFailure(`The port answered ${answer.type} to ${message.type}`)
    }
    return answer as Extract<PortAnswer, { type: Type }>
  }
  const bytes = (data: string | Uint8Array): Uint8Array<ArrayBuffer> => typeof data === 'string'
    ? new TextEncoder().encode(data)
    : data.buffer instanceof ArrayBuffer
      ? (data as Uint8Array<ArrayBuffer>)
      : new Uint8Array(data)
  return {
    ...port,
    invocation,
    stdout: async (data) => void (await rpc({ type: 'stdout', bytes: bytes(data) })),
    stderr: async (data) => void (await rpc({ type: 'stderr', bytes: bytes(data) })),
    readStdin: async () => {
      const response = await rpc({ type: 'read_stdin' })
      return response.type === 'input' ? (response.bytes ?? null) : null
    },
    medium: async (facts, data) => void (await rpc({ type: 'medium', facts, bytes: bytes(data) })),
    runOn: async (run) => (await asked({ type: 'run_on', ...run }, 'exit')).code,
    move: async (move) => (await asked({ type: 'move', ...move }, 'moved')).directory ?? undefined,
    leaveDevice: async (leave) => void (await asked({ type: 'leave_device', ...leave }, 'done')),
  }
}

/** The reply to `call`, by the definition's handler of it. */
async function answer(definition: PluginDefinition, call: PluginRequest, port: PluginPort): Promise<Reply> {
  switch (call.type) {
    case 'command': {
      const leaf = leafAt(definition, call.invocation.path)
      if (leaf === undefined) {
        throw usage(`No command ${call.invocation.path.join(' ')}`)
      }
      const parsed = (leaf.input ?? z.object({})).safeParse(call.invocation.args)
      if (!parsed.success) {
        throw usage(schemaRefusal(parsed.error))
      }
      const commandPort = commandCall(call.invocation, port)
      try {
        const code = await leaf.run(parsed.data, commandPort)
        return { type: 'exit', code: code ?? 0 }
      } catch (error) {
        if (error instanceof PortFailure) {
          throw error
        }
        await commandPort.stderr(`${error instanceof Error ? error.message : String(error)}\n`)
        return { type: 'exit', code: 1 }
      }
    }
    case 'context': {
      const block = await definition.context?.(call, port)
      return { type: 'context', ...(typeof block === 'string' ? { text: block } : block) }
    }
    case 'project_search':
      if (definition.projectSearch === undefined) {
        throw undeclared('a project search')
      }
      return await definition.projectSearch(call, port)
    case 'working_directory_search':
      if (definition.workingDirectorySearch === undefined) {
        throw undeclared('a working directory search')
      }
      return await definition.workingDirectorySearch(call, port)
    case 'subagents': {
      if (definition.subagents === undefined) {
        throw undeclared('subagents')
      }
      const offer = await definition.subagents(call, port)
      return { type: 'subagents', ...(offer ? { offer } : {}) }
    }
    case 'conversation_created':
      await definition.onConversationCreated?.(call, port)
      return { type: 'done' }
    case 'conversation_deleted':
      await definition.onConversationDeleted?.(call, port)
      return { type: 'done' }
    case 'conversation_forked':
      await definition.onConversationForked?.(call, port)
      return { type: 'done' }
    case 'conversation_moved':
      await definition.onConversationMoved?.(call, port)
      return { type: 'done' }
    case 'conversation_running':
      await definition.onConversationRunning?.(call, port)
      return { type: 'done' }
    case 'opened':
      await definition.opened?.(call, port)
      return { type: 'done' }
    case 'before_command': {
      if (definition.beforeCommand === undefined) {
        throw undeclared('check before a command')
      }
      const decision = await definition.beforeCommand(call, port)
      return { type: 'command_decision', ...(decision ? { refusal: decision.refuse } : {}) }
    }
    case 'before_run': {
      if (definition.beforeRun === undefined) {
        throw undeclared('check before a run')
      }
      const decision = await definition.beforeRun(call, port)
      return { type: 'run_decision', ...(decision ? { refusal: decision.refuse } : {}) }
    }
    case 'readable_history':
      if (definition.readableHistory === undefined) {
        throw undeclared('answer to whether a history may be read')
      }
      return { type: 'readable_history', readable: await definition.readableHistory(call, port) }
    case 'shell_device': {
      if (definition.shellDevice === undefined) {
        throw undeclared('answer to where a shell runs')
      }
      const device = await definition.shellDevice(call, port)
      return { type: 'shell_device', ...(device ? { answer: device } : {}) }
    }
    default:
      throw undeclared(call.type)
  }
}

class RequestFailure extends Error {
  constructor(readonly error: PluginError) {
    super('message' in error ? error.message : error.type)
  }
}

function usage(message: string): RequestFailure {
  return new RequestFailure({ type: 'usage', message })
}

function undeclared(what: string): RequestFailure {
  return new RequestFailure({ type: 'failed', message: `The plugin declares no ${what}` })
}

function pluginError(error: unknown): PluginError {
  if (error instanceof RequestFailure) {
    return error.error
  }
  return { type: 'failed', message: error instanceof Error ? error.message : String(error) }
}
