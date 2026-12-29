/**
 * A conversation of a core, driven as the web app drives one: a
 * `ConversationClient` on the conversation's lane, which reads with the
 * core's routes, holds the root's transcript with the one patch applier, and
 * sends what the program asks.
 *
 * `run(input)` sends a message and waits for the turn it starts to end, as
 * the Codex SDK's `thread.run`; `events()` is what an agent of the
 * conversation holds and then does, as an async iterator.
 */
import {
  addPage,
  applyTranscriptPatches,
  ConversationClient,
  createConversationClient,
  EMPTY_TRANSCRIPT,
  heldBlocks,
  reconnectWait,
  resetTranscript,
  SessionError,
  subagentLink,
  transcriptEvents,
  windowOf,
  type ClientSessionEvent,
  type HeldTranscript,
  type StopResult,
  type TranscriptRead,
  type TranscriptWindow,
} from '@jush-agent/conversation-client'
import {
  conversationDetailSchema,
  conversationFrameSchema,
  conversationUpdateSchema,
  forkAnswerSchema,
  messageResultsSchema,
  pluginStateAnswerSchema,
  recentCostSchema,
  transcriptPageSchema,
  turnStateSchema,
  type Block,
  type ConversationDetail,
  type ConversationMetadata,
  type ConversationPatch,
  type ConversationUpdate,
  type CostWindow,
  type MessageResults,
  type PluginStateAnswer,
  type RecentCost,
  type TurnOutcome,
  type TurnState,
} from '@jush-agent/protocol'
import { randomUUID } from 'node:crypto'
import { isDeepStrictEqual } from 'node:util'
import { z } from 'zod'
import { isAbout, joined, plainEvent, type ConversationEvent } from './events'
import { conversationFiles, type ConversationFiles } from './files'
import { conversationHistory, type ConversationHistory } from './history'
import { content, type Input, type MessageOptions } from './input'
import { JushError, query, segment, type CoreRoutes } from './routes'
import { sideQuestions, type SideQuestions } from './side-questions'

/** A plugin's part of one conversation: its state, and its methods about it. */
export interface ConversationPlugins {
  state(plugin: string): Promise<PluginStateAnswer>
  /** Calls the plugin's method `method` about the conversation, on `device`, another one the conversation reached, when named. */
  call(plugin: string, method: string, input?: unknown, options?: { device?: string }): Promise<unknown>
}

/** The block that ended a turn, and how. */
interface TurnEnd {
  end: string
  outcome: TurnOutcome
}

/** A turn that ended: how, the blocks it wrote after its message, and their text. */
export interface Turn {
  /** The turn's id, its message's, which `fork({ before })` names it by. */
  id: string
  outcome: TurnOutcome
  blocks: Block[]
  text: string
}

/**
 * Where a fork's history ends, one of the two: `through` a completed text of
 * the main agent, by its block's id, or `before` a turn of it, by the id of
 * the message that started it. `id` is the new conversation's.
 */
export type ForkOptions =
  | { through: string; before?: undefined; id?: string }
  | { before: string; through?: undefined; id?: string }

/**
 * Whether the core refused to open a conversation that cannot run now: no
 * model is chosen for it, or its provider was removed. What it holds is read
 * all the same.
 */
function cannotRun(error: unknown): boolean {
  return error instanceof SessionError && (error.code === 'model_not_selected' || error.code === 'provider_not_found')
}

let readRoutes: (conversation: Conversation) => CoreRoutes
let follow: (conversation: Conversation, node: string, left: AbortSignal) => AsyncGenerator<ConversationEvent, void, undefined>

/** An installed plugin reads the lane's current metadata and opens another conversation by id. */
export let viewOf: (conversation: Conversation) => {
  metadata: ConversationMetadata | null
  open(id: string): Conversation
}

/** Leaving an idle event loop has to wake its pending step before calling `return`. */
export function eventsOf(
  resolve: (signal: AbortSignal) => Conversation | Promise<Conversation>,
  node?: string,
): AsyncGenerator<ConversationEvent, void, undefined> {
  const left = new AbortController()
  const events = (async function* () {
    const conversation = await resolve(left.signal)
    if (!left.signal.aborted) {
      yield* follow(conversation, node ?? conversation.id, left.signal)
    }
  })()
  const leave = events.return.bind(events)
  events.return = (value) => {
    left.abort()
    return leave(value)
  }
  return events
}

/** The routes `conversation` calls, which a built-in plugin's methods on one call too (`plugins.ts`). */
export function routesOf(conversation: Conversation): CoreRoutes {
  return readRoutes(conversation)
}

export class Conversation {
  static {
    readRoutes = (conversation) => conversation.routes
    viewOf = (conversation) => ({
      metadata: conversation.metadata,
      open: (id) => conversation.registry.open(id),
    })
    follow = (conversation, node, left) => conversation.follow(node, left)
  }

  private client: ConversationClient | null = null
  private opening: Promise<ConversationClient> | null = null
  /** The root's transcript, as the lane keeps it. */
  private transcript: HeldTranscript = EMPTY_TRANSCRIPT
  private metadata: ConversationMetadata | null = null
  private readonly listeners = new Set<(event: ClientSessionEvent) => void>()
  /** How many loops of `events()` read each side question, whose transcript the lane follows while one does. */
  private readonly followed = new Map<string, number>()
  /** What waits for a change of the transcript or the metadata, and fails once the conversation closes. */
  private readonly waiters = new Set<{ changed: () => void; closed: () => void }>()
  /** Whether the lane is being opened again after it dropped. */
  private reopening = false
  /** Whether the lane dropped again while it was being opened again. */
  private droppedAgain = false

  /** Any agent's transcript by pages, and the turns and commands it names. */
  readonly history: ConversationHistory
  readonly sideQuestions: SideQuestions
  /** The files of the conversation's devices. */
  readonly files: ConversationFiles
  readonly plugins: ConversationPlugins

  constructor(
    readonly id: string,
    private readonly routes: CoreRoutes,
    /** The core's conversations, which give one for each id and forget a deleted one. */
    private readonly registry: { open(id: string): Conversation; removed(id: string): void },
  ) {
    this.history = conversationHistory(routes, id)
    this.sideQuestions = sideQuestions(routes, id, (side) => eventsOf(() => this, side))
    this.files = conversationFiles(routes, id)
    const plugin = (name: string) => `/conversations/${segment(id)}/plugins/${segment(name)}`
    this.plugins = {
      state: (name) => routes.json('GET', `${plugin(name)}/state`, pluginStateAnswerSchema),
      call: (name, method, input = {}, options = {}) => routes.json(
        'POST',
        `${plugin(name)}/calls/${segment(method)}${query({ device: options.device })}`,
        z.unknown(),
        input,
      ),
    }
  }

  /** Opens the conversation's lane, once; each action opens it first. */
  open(): Promise<ConversationClient> {
    this.opening ??= this.connect().catch((error: unknown) => {
      // The next action opens it anew.
      this.opening = null
      throw error
    })
    return this.opening
  }

  private async connect(): Promise<ConversationClient> {
    const path = `/conversations/${segment(this.id)}`
    const client = createConversationClient(this.routes.connection, this.id, {
      reader: {
        conversation: async (signal) => {
          const detail = await this.routes.json('GET', path, conversationDetailSchema, undefined, signal)
          this.takeMetadata(detail.metadata)
          return { agents: detail.agents, entries: detail.entries, tags: { metadata: detail.metadataTag } }
        },
        transcript: (node, signal) => this.latestPage(node, signal),
      },
      conversationFrame: (frame) => {
        const parsed = conversationFrameSchema.safeParse(frame)
        if (!parsed.success) {
          return null
        }
        const data = parsed.data
        if (data.type === 'conversation') {
          return { apply: () => this.takeMetadata(data.metadata), tagged: { value: 'metadata', tag: data.etag } }
        }
        return { apply: () => {} }
      },
    })
    const leave = client.subscribe((event) => this.receive(event))
    this.client = client
    try {
      await client.open({ root: this.id })
    } catch (error) {
      // Its end is no lane that dropped, which opens again.
      leave()
      client.dispose()
      if (this.client === client) {
        this.client = null
      }
      throw error
    }
    // The side questions of loops that began while the conversation could not run.
    for (const { id } of client.agentEntries()) {
      if (this.followed.has(id)) {
        void client.followNode(id)
      }
    }
    return client
  }

  /** The latest page of the transcript of the agent whose node is `node`. */
  private async latestPage(node: string, signal?: AbortSignal): Promise<TranscriptRead> {
    const path = `/conversations/${segment(this.id)}/agents/${segment(node)}/transcript${query({ latest: true })}`
    const page = await this.routes.json('GET', path, transcriptPageSchema, undefined, signal)
    if (!page.version) {
      throw new Error('The latest page names no version of its transcript')
    }
    return { ...page, version: page.version }
  }

  private receive(event: ClientSessionEvent): void {
    switch (event.type) {
      // The lane dropped, as when the program's connection to the process
      // was made again, or another client closed the tree: it opens again,
      // as a page's view does, and the agents ran on meanwhile.
      case 'closed':
        // The tree took what the lane held of its agents with it: each one a
        // loop reads is read again.
        for (const node of this.followed.keys()) {
          this.client?.unfollowNode(node)
        }
        // The client releases the lane after delivering `closed`.
        break
      case 'disconnected':
        this.reopen()
        break
      case 'transcript_reset':
        if (event.node === this.id) {
          this.transcript = resetTranscript(this.transcript, event, event.asked)
        }
        break
      case 'transcript_patch':
        if (event.node === this.id) {
          this.transcript = applyTranscriptPatches(this.transcript, event.patches, performance.now(), event.version)
        }
        break
    }
    this.emit(event)
    this.changed()
  }

  /** Opens the lane of the client again until it opens, unless the program closes the conversation first. */
  private reopen(): void {
    const client = this.client
    if (client === null) {
      return
    }
    if (this.reopening) {
      // The lane dropped again while it opened: the opening goes round once
      // more, since what it read meanwhile settles without failing.
      this.droppedAgain = true
      return
    }
    this.reopening = true
    const opening = (async () => {
      try {
        for (let failures = 0; ; failures++) {
          try {
            this.droppedAgain = false
            await client.open({ root: this.id })
            for (const node of this.followed.keys()) {
              void client.followNode(node)
            }
            // What the core restored since is read before the next action.
            await client.reopened()
            if (!this.droppedAgain) {
              return client
            }
          } catch (error) {
            if (this.client !== client) {
              throw error
            }
            // A refusal can leave the lane connected but without a tree.
            client.disconnect()
            await new Promise((resolve) => setTimeout(resolve, reconnectWait(failures)))
          }
        }
      } finally {
        this.reopening = false
        // What waits judges the lane as it now holds the conversation.
        this.changed()
      }
    })()
    this.opening = opening
    opening.catch(() => {})
  }

  private takeMetadata(metadata: ConversationMetadata): void {
    this.metadata = metadata
    this.changed()
  }

  private changed(): void {
    for (const waiter of [...this.waiters]) {
      waiter.changed()
    }
  }

  private emit(event: ClientSessionEvent): void {
    for (const listener of [...this.listeners]) {
      listener(event)
    }
  }

  /** The root's blocks the conversation holds, oldest first. */
  get blocks(): Block[] {
    return heldBlocks(this.transcript)
  }

  /**
   * Sends a message; resolves once it is in the transcript or the queue.
   * The conversation takes it once however often it is sent under
   * `messageId`, which messages and steers share.
   */
  async send(input: Input, messageId: string = randomUUID(), options: MessageOptions = {}): Promise<void> {
    const client = await this.open()
    await client.submit(content(input), messageId, [], options)
  }

  /**
   * Changes what `patch` names of the conversation, as the app's settings
   * change it, and resolves with how each field went: one field can be
   * refused while the others apply.
   */
  async update(patch: ConversationPatch): Promise<ConversationUpdate> {
    return this.routes.json('PATCH', `/conversations/${segment(this.id)}`, conversationUpdateSchema, patch)
  }

  /** The conversation as the list shows it, with its metadata and its agents. */
  async get(): Promise<ConversationDetail> {
    const before = this.metadata
    const detail = await this.routes.json('GET', `/conversations/${segment(this.id)}`, conversationDetailSchema)
    // A lane update during the read already supplied a newer view.
    if (before === this.metadata && !this.client) {
      this.takeMetadata(detail.metadata)
    }
    return detail
  }

  /**
   * Frees what the conversation holds on its devices while it is at rest:
   * its open transfers end, its browser closes, its sign-ins included, and
   * its scratch files go, on a device that is away once it is back. The
   * history stays, and the next message goes on as usual. One that runs is
   * refused.
   */
  async release(): Promise<void> {
    await this.routes.send('POST', `/conversations/${segment(this.id)}/release`)
  }

  /** Deletes the conversation, with its history and its files. */
  async remove(): Promise<void> {
    await this.routes.send('DELETE', `/conversations/${segment(this.id)}`)
    this.close()
    this.registry.removed(this.id)
  }

  /**
   * A new conversation holding this one's history through the completed text
   * `through`, or everything before the turn `before`, which the message of
   * that id started; under `id`, made unless named, which a retry repeats.
   */
  async fork(options: ForkOptions): Promise<Conversation> {
    const answer = await this.routes.json('POST', `/conversations/${segment(this.id)}/fork`, forkAnswerSchema, {
      id: options.id ?? randomUUID(),
      blockId: options.through,
      beforeTurn: options.before,
    })
    return this.registry.open(answer.conversation.id)
  }

  /** The conversation's messages that match `text`. */
  search(text: string): Promise<MessageResults> {
    return this.routes.json('GET', `/conversations/${segment(this.id)}/search${query({ q: text })}`, messageResultsSchema)
  }

  /** What the calls of the last hour or day cost, by agent. */
  cost(window: CostWindow): Promise<RecentCost> {
    return this.routes.json('GET', `/conversations/${segment(this.id)}/cost/recent${query({ window })}`, recentCostSchema)
  }

  /**
   * Steers the running turn with `input`; resolves once the turn took it.
   * The conversation takes it once however often it is sent under
   * `steerId`, which messages and steers share.
   */
  async steer(input: Input, steerId: string = randomUUID(), options: MessageOptions = {}): Promise<void> {
    const client = await this.open()
    await client.steer(content(input), steerId, [], options)
  }

  /**
   * Returns the draft at once. When present, `saveConfirmed` resolves to
   * true once this stop is saved. A lost confirmation also resolves to
   * false. Don't repeat Stop: it could stop the next turn.
   */
  async abort(): Promise<StopResult> {
    return (await this.open()).abort()
  }

  async retry(): Promise<void> {
    return (await this.open()).retry()
  }

  async resume(): Promise<void> {
    return (await this.open()).resume()
  }

  async compact(): Promise<void> {
    return (await this.open()).compact()
  }

  /**
   * Sends `input`, and answers the turn it starts once the turn ended: once
   * the conversation's last ended turn is its own, as a turn the root
   * resumes ends anew. When the lane's view cannot tell, as after its
   * connection dropped while the turn ended, it asks the conversation where
   * the turn stands, again at each view that cannot tell. It reads the
   * transcript back to the message when the turn ended past what the lane
   * holds. It fails when the message left the queue without running, as an
   * abort's clearing of the queue removes it.
   */
  async run(input: Input, options: MessageOptions = {}): Promise<Turn> {
    const messageId = randomUUID()
    let sent = false
    // How the turn ended, as the conversation last answered when asked.
    let answered: TurnEnd | null = null
    // The view the conversation was asked about last: each view asks once.
    let asked: string | null = null
    // Whether a page before the turn's end is being read.
    let reading = false
    // The reads in a row that failed, whose backoff the next one waits.
    let failures = 0
    let waiter = { changed: () => {}, closed: () => {} }
    const ended = new Promise<Turn>((resolve, reject) => {
      // What a read brings is taken while the run still waits.
      const again = () => {
        if (this.waiters.has(waiter)) {
          waiter.changed()
        }
      }
      // A read that failed, as across a drop, is made again after the
      // backoff, since an idle conversation may change no more.
      const later = () => {
        failures += 1
        setTimeout(again, reconnectWait(failures))
      }
      const ask = (view: string) => {
        asked = view
        this.turnState(messageId).then(
          (state) => {
            // A later view asked again, and its answer counts.
            if (asked !== view) {
              return
            }
            if (state === null) {
              this.waiters.delete(waiter)
              reject(new Error('The message left the queue without running'))
            } else if (state.state === 'ended') {
              failures = 0
              answered = { end: state.end, outcome: state.outcome }
              again()
            } else {
              // The view, idle without the message, and the answer disagree
              // for a moment, as while a restored root takes its queue back:
              // the same view asks again after the backoff.
              asked = null
              later()
            }
          },
          () => {
            if (asked === view) {
              asked = null
              later()
            }
          },
        )
      }
      const readBefore = (window: TranscriptWindow) => {
        reading = true
        this.readBefore(window).then(
          () => {
            reading = false
            failures = 0
            again()
          },
          () => {
            reading = false
            later()
          },
        )
      }
      waiter = {
        changed: () => {
          const last = this.metadata?.lastTurn
          const end = last?.turnId === messageId ? { end: last.id, outcome: last.outcome } : answered
          if (end) {
            const turn = this.turnOf(messageId, end)
            if (turn) {
              this.waiters.delete(waiter)
              resolve(turn)
              return
            }
            const short = this.shortOf(messageId, end)
            if (short && !reading) {
              readBefore(short)
            }
          }
          const view = sent ? this.unaccounted(messageId) : null
          if (view !== null && view !== asked) {
            ask(view)
          }
        },
        closed: () => reject(new Error('The conversation was closed before its turn ended')),
      }
    })
    // Its failure is the caller's once the message is sent, and nobody's
    // when the send fails, as a close while it sends fails both.
    ended.catch(() => {})
    this.waiters.add(waiter)
    try {
      await this.send(input, messageId, options)
    } catch (error) {
      // A message never sent starts no turn to wait for.
      this.waiters.delete(waiter)
      throw error
    }
    sent = true
    waiter.changed()
    return ended
  }

  /**
   * The lane's view of the conversation when it leaves the turn of the sent
   * message `messageId` unaccounted for: the root idle, and the message
   * neither queued, nor starting, nor the last ended turn's, as when the
   * turn ended unseen or the message left the queue. Null when the view
   * accounts for it, or cannot tell yet: while the lane opens again, or
   * before it holds both the agents and the root's transcript current, as
   * after a drop.
   */
  private unaccounted(messageId: string): string | null {
    const client = this.client
    const agents = client?.heldAgents()
    if (this.reopening || !client || !agents || !client.heldVersion(this.id)) {
      return null
    }
    const root = client.agentEntries().find((agent) => agent.role.kind === 'root')
    const phase = root?.phase ?? 'idle'
    const last = this.metadata?.lastTurn ?? null
    const accounted = (phase !== 'idle' && phase !== 'compacting_idle')
      || root?.queue.some((message) => message.id === messageId)
      || root?.starting?.id === messageId
      || last?.turnId === messageId
    return accounted ? null : JSON.stringify([agents, client.transcriptVersion(this.id), last?.id ?? null])
  }

  /** Where the turn `messageId` stands, as the conversation answers; null when it holds no turn of it. */
  private async turnState(messageId: string): Promise<TurnState | null> {
    const path = `/conversations/${segment(this.id)}/turns/${segment(messageId)}`
    try {
      return await this.routes.json('GET', path, turnStateSchema)
    } catch (error) {
      if (error instanceof JushError && error.code === 'turn_not_found') {
        return null
      }
      throw error
    }
  }

  /** The turn `messageId` started, which ended at `ending`; null until one window of the transcript holds both ends. */
  private turnOf(messageId: string, ending: TurnEnd): Turn | null {
    const blocks = windowOf(this.transcript, ending.end)?.blocks ?? []
    const at = blocks.findIndex((block) => block.type === 'user' && block.turnId === messageId)
    const end = blocks.findIndex((block) => block.id === ending.end)
    if (at < 0 || end <= at) {
      return null
    }
    const after = blocks.slice(at + 1, end + 1)
    const text = after.flatMap((block) => (block.type === 'text' ? [block.text] : [])).join('\n\n')
    return { id: messageId, outcome: ending.outcome, blocks: after, text }
  }

  /**
   * The window of the root's transcript that holds the turn's end `ending`
   * but not the message `messageId` that started it, when the transcript
   * goes on before it; null otherwise.
   */
  private shortOf(messageId: string, ending: TurnEnd): TranscriptWindow | null {
    const window = windowOf(this.transcript, ending.end)
    const started = window?.blocks.some((block) => block.type === 'user' && block.turnId === messageId)
    return window && window.start > 0 && !started ? window : null
  }

  /** Reads the page of the root's transcript before `window` into what the conversation holds. */
  private async readBefore(window: TranscriptWindow): Promise<void> {
    const root = segment(this.id)
    const edge = segment(window.blocks[0]!.id)
    const path = `/conversations/${root}/agents/${root}/transcript?before=${window.start}&edge=${edge}`
    const page = await this.routes.json('GET', path, transcriptPageSchema)
    this.transcript = addPage(this.transcript, page, true)
  }

  /**
   * What an agent holds now, the conversation's agents (`agents`) and its
   * transcript's latest page (`transcript_reset`), then each change, until
   * the loop that reads it stops or the conversation closes. Each loop starts anew, so
   * a page that joins late sees what an earlier one saw. A conversation that
   * cannot run now, since its provider was removed or no model is chosen,
   * tells what it holds, and its changes from the action that opens it.
   */
  events(): AsyncGenerator<ConversationEvent, void, undefined> {
    return eventsOf(() => this)
  }

  /** Follow the main agent or a side question until `left` aborts. */
  private async *follow(node: string, left: AbortSignal): AsyncGenerator<ConversationEvent, void, undefined> {
    let waiting = this.client?.agentsNow().filter((event) => isAbout(event, node, this.id)) ?? []
    let held: (event: ClientSessionEvent) => boolean = () => false
    let wake: (() => void) | null = null
    let closed = false
    let linked: ConversationMetadata['subagents']
    const listener = (event: ClientSessionEvent) => {
      if (isAbout(event, node, this.id) && !held(event)) {
        waiting.push(event)
        wake?.()
      }
    }
    const waiter = {
      changed: () => {
        if (linked !== this.metadata?.subagents) {
          wake?.()
        }
      },
      closed: () => {
        // What the conversation hears once it is opened again is a later loop's.
        this.listeners.delete(listener)
        closed = true
        wake?.()
      },
    }
    left.addEventListener('abort', () => wake?.())
    this.listeners.add(listener)
    this.waiters.add(waiter)
    if (node !== this.id) {
      this.followed.set(node, (this.followed.get(node) ?? 0) + 1)
    }
    try {
      const client = await this.open().catch((error: unknown) => {
        if (cannotRun(error)) {
          return null
        }
        throw error
      })
      // Without a lane, the agents the client read before it was refused.
      const agents = client?.agentEntries()
        ?? waiting.flatMap((event) => event.type === 'agents' ? event.agents : [])
      if (!agents.some((agent) => agent.id === node)) {
        throw new Error(`The conversation has no agent ${node}`)
      }
      if (!waiting.some((event) => event.type === 'transcript_reset')) {
        const from = client?.heldVersion(node)
        if (from === undefined) {
          waiting.push(...transcriptEvents(node, await this.latestPage(node)))
        } else if (from === null) {
          void client?.followNode(node)
        } else {
          // The lane follows the agent already, and told its page before
          // this loop began.
          const start = joined(node, await this.latestPage(node), from, waiting)
          waiting = start.start
          held = start.holds
        }
      }
      for (;;) {
        // An agents snapshot replaces the view, including its links. A
        // later metadata update can change a link without a transcript patch.
        if (waiting[0]?.type === 'agents') {
          linked = undefined
        } else if (linked !== this.metadata?.subagents) {
          const before = linked
          linked = this.metadata?.subagents
          const agents = linked?.map(subagentLink) ?? []
          // Usage and context updates don't change a link.
          if (!before || !linked || !isDeepStrictEqual(agents, before.map(subagentLink))) {
            yield { type: 'subagents', agents }
            continue
          }
        }
        const event = waiting.shift()
        if (event !== undefined) {
          yield plainEvent(event)
          continue
        }
        if (closed || left.aborted) {
          return
        }
        await new Promise<void>((resolve) => (wake = resolve))
        wake = null
      }
    } finally {
      this.listeners.delete(listener)
      this.waiters.delete(waiter)
      const others = (this.followed.get(node) ?? 1) - 1
      if (others > 0) {
        this.followed.set(node, others)
      } else if (this.followed.delete(node)) {
        this.client?.unfollowNode(node)
      }
    }
  }

  /**
   * Stops following the conversation: its lane closes, and a `run` that
   * waits fails. Its agents run on in the core; the next action opens the
   * lane again.
   */
  close(): void {
    const client = this.client
    this.client = null
    this.opening = null
    client?.dispose()
    for (const waiter of [...this.waiters]) {
      this.waiters.delete(waiter)
      waiter.closed()
    }
  }
}
