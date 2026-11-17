/**
 * A conversation of a core, driven as the web app drives one: a
 * `ConversationClient` on the conversation's lane, which reads with the
 * core's routes, holds the root's transcript with the one patch applier, and
 * sends what the program asks.
 *
 * `run(input)` sends a message and waits for the turn it starts to end, as
 * the Codex SDK's `thread.run`; `events()` is everything the conversation's
 * lane tells, as an async iterator, with a `credential_request` event for
 * each credential request the conversation's metadata adds.
 */
import {
  applyTranscriptPatches,
  ConversationClient,
  createConversationClient,
  EMPTY_TRANSCRIPT,
  heldBlocks,
  reconnectWait,
  resetTranscript,
  type ClientSessionEvent,
  type HeldTranscript,
} from '@jush-agent/conversation-client'
import {
  conversationDetailSchema,
  conversationFrameSchema,
  conversationUpdateSchema,
  subagentMessageAnswerSchema,
  transcriptPageSchema,
  type AbortResult,
  type AgentEntry,
  type Block,
  type ClientContent,
  type ConversationMetadata,
  type ConversationPatch,
  type ConversationUpdate,
  type CredentialRequest,
  type TurnOutcome,
} from '@jush-agent/protocol'
import { randomUUID } from 'node:crypto'
import type { CoreRoutes } from './routes'

/** What a program sends: text, or the content blocks a page sends. */
export type Input = string | ClientContent[]

/** A turn that ended: how, the blocks it wrote after its message, and their text. */
export interface Turn {
  outcome: TurnOutcome
  blocks: Block[]
  text: string
}

/**
 * A credential an agent of the conversation asks the user to save, whose
 * command waits for the answer, which the program may give.
 */
export interface PendingCredentialRequest {
  readonly request: CredentialRequest
  /** Saves the credential with each field's value by its name, kept as the request's `keep` says. */
  save(values: Record<string, string>): Promise<void>
  decline(): Promise<void>
}

/** What `events()` yields: the lane's events, and each new credential request. */
export type ConversationEvent =
  | ClientSessionEvent
  | { type: 'credential_request'; credentialRequest: PendingCredentialRequest }

export class Conversation {
  private client: ConversationClient | null = null
  private opening: Promise<ConversationClient> | null = null
  /** The root's transcript, as the lane keeps it. */
  private transcript: HeldTranscript = EMPTY_TRANSCRIPT
  private metadata: ConversationMetadata | null = null
  /** The credential requests told already. */
  private readonly told = new Set<string>()
  private readonly listeners = new Set<(event: ConversationEvent) => void>()
  /** What waits for a change of the transcript or the metadata, and fails once the conversation closes. */
  private readonly changes = new Set<{ changed: () => void; closed: () => void }>()
  /** Whether the lane is being opened again after it dropped. */
  private reopening = false
  /** Whether the lane dropped again while it was being opened again. */
  private droppedAgain = false

  constructor(readonly id: string, private readonly routes: CoreRoutes) {}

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
    const path = `/conversations/${encodeURIComponent(this.id)}`
    const client = createConversationClient(this.routes.connection, this.id, {
      reader: {
        conversation: async (signal) => {
          const detail = await this.routes.json('GET', path, conversationDetailSchema, undefined, signal)
          this.takeMetadata(detail.metadata)
          return { agents: detail.agents, entries: detail.entries, tags: { metadata: detail.metadataTag } }
        },
        transcript: async (node, signal) => {
          const page = await this.routes.json('GET', `${path}/agents/${encodeURIComponent(node)}/transcript?latest=true`, transcriptPageSchema, undefined, signal)
          if (!page.version) {
            throw new Error('The latest page names no version of its transcript')
          }
          return { ...page, version: page.version }
        },
      },
      // The program follows the root and its agents as a page that shows
      // the conversation does: a read again after a stale version starts
      // at once.
      shows: (node) => node === null || node === this.id,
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
    client.subscribe((event) => this.receive(event))
    this.client = client
    try {
      await client.open({ root: this.id })
    } catch (error) {
      client.dispose()
      if (this.client === client) {
        this.client = null
      }
      throw error
    }
    return client
  }

  private receive(event: ClientSessionEvent): void {
    switch (event.type) {
      // The lane dropped, as when the program's connection to the process
      // was made again, or another client closed the tree: it opens again,
      // as a page's view does, and the agents ran on meanwhile.
      case 'closed':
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
            // What the core restored since is read before the next action.
            await client.reopened()
            if (!this.droppedAgain) {
              return client
            }
          } catch (error) {
            if (this.client !== client) {
              throw error
            }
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
    for (const request of metadata.credentialRequests.requests) {
      if (!this.told.has(request.id)) {
        this.told.add(request.id)
        this.emit({ type: 'credential_request', credentialRequest: this.credentialRequest(request) })
      }
    }
    this.changed()
  }

  private changed(): void {
    for (const change of [...this.changes]) {
      change.changed()
    }
  }

  private credentialRequest(request: CredentialRequest): PendingCredentialRequest {
    const answer = (body: unknown) => this.routes.send('POST', `/conversations/${encodeURIComponent(this.id)}/credential-requests/${encodeURIComponent(request.id)}`, body)
    return {
      request,
      save: (values) => answer({ answer: 'save', values }),
      decline: () => answer({ answer: 'decline' }),
    }
  }

  private emit(event: ConversationEvent): void {
    for (const listener of [...this.listeners]) {
      listener(event)
    }
  }

  /** The credential requests waiting for the user's answer. */
  get credentialRequests(): PendingCredentialRequest[] {
    return (this.metadata?.credentialRequests.requests ?? []).map((request) => this.credentialRequest(request))
  }

  /** The root's blocks the conversation holds, oldest first. */
  get blocks(): Block[] {
    return heldBlocks(this.transcript)
  }

  /**
   * The conversation's agents as its lane holds them: the root's entry,
   * whose id is the conversation's, each subagent's, whose id `sendToAgent`
   * takes, and each side question's. Empty until the lane opens.
   */
  get agents(): AgentEntry[] {
    return this.client?.agentEntries() ?? []
  }

  /**
   * Sends a message; resolves once it is in the transcript or the queue.
   * The conversation takes it once however often it is sent under
   * `messageId`, which messages and steers share.
   */
  async send(input: Input, messageId: string = randomUUID()): Promise<void> {
    const client = await this.open()
    await client.submit(content(input), messageId)
  }

  /**
   * Changes what `patch` names of the conversation, as the app's settings
   * change it, and resolves with how each field went: one field can be
   * refused while the others apply.
   */
  async update(patch: ConversationPatch): Promise<ConversationUpdate> {
    return this.routes.json('PATCH', `/conversations/${encodeURIComponent(this.id)}`, conversationUpdateSchema, patch)
  }

  /**
   * Sends `text` to the subagent `node`, the id of one of `agents` whose
   * role is a subagent's, which takes it once however often it is sent
   * under `messageId`: a live one as a steer, and an ended one is resumed
   * with it. Resolves with the message's id, the one made for it when
   * `messageId` is absent.
   */
  async sendToAgent(node: string, text: string, messageId?: string): Promise<string> {
    const path = `/conversations/${encodeURIComponent(this.id)}/agents/${encodeURIComponent(node)}/messages`
    const { id } = await this.routes.json('POST', path, subagentMessageAnswerSchema, { id: messageId, text })
    return id
  }

  /**
   * Steers the running turn with `input`; resolves once the turn took it.
   * The conversation takes it once however often it is sent under
   * `steerId`, which messages and steers share.
   */
  async steer(input: Input, steerId: string = randomUUID()): Promise<void> {
    const client = await this.open()
    await client.steer(content(input), steerId)
  }

  async abort(): Promise<AbortResult> {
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
   * the conversation's last ended turn is one whose ending block follows
   * the message, as a turn the root resumes ends anew. It fails when the
   * message leaves the queue without running, as an abort's clearing of
   * the queue removes it.
   */
  async run(input: Input): Promise<Turn> {
    const messageId = randomUUID()
    let sent = false
    let change = { changed: () => {}, closed: () => {} }
    const ended = new Promise<Turn>((resolve, reject) => {
      change = {
        changed: () => {
          const turn = this.turnOf(messageId)
          if (turn !== null) {
            this.changes.delete(change)
            resolve(turn)
          } else if (sent && this.leftUnrun(messageId)) {
            this.changes.delete(change)
            reject(new Error('The message left the queue without running'))
          }
        },
        closed: () => reject(new Error('The conversation was closed before its turn ended')),
      }
    })
    // Its failure is the caller's once the message is sent, and nobody's
    // when the send fails, as a close while it sends fails both.
    ended.catch(() => {})
    this.changes.add(change)
    try {
      await this.send(input, messageId)
    } catch (error) {
      // A message never sent starts no turn to wait for.
      this.changes.delete(change)
      throw error
    }
    sent = true
    change.changed()
    return ended
  }

  /**
   * Whether the message `messageId`, which was sent, will not run: the root
   * is idle, and the message is neither in the queue, nor starting a turn,
   * nor in the transcript. Nothing tells while the lane opens again, nor
   * until it holds both the agents and the root's transcript current: after
   * a drop, the agents can show the queue run before the transcript shows
   * the message.
   */
  private leftUnrun(messageId: string): boolean {
    const client = this.client
    if (this.reopening || !client?.heldAgents() || !client.holdsCurrent(this.id)) {
      return false
    }
    const root = this.agents.find((agent) => agent.role.kind === 'root')
    const phase = root?.phase ?? 'idle'
    return (phase === 'idle' || phase === 'compacting_idle')
      && !root?.queue.some((message) => message.id === messageId)
      && root?.starting?.id !== messageId
      && !this.blocks.some((block) => block.type === 'user' && block.turnId === messageId)
  }

  /** The turn `messageId` started, once it ended; null before. */
  private turnOf(messageId: string): Turn | null {
    const last = this.metadata?.lastTurn
    if (!last) {
      return null
    }
    const blocks = this.blocks
    const at = blocks.findIndex((block) => block.type === 'user' && block.turnId === messageId)
    const end = blocks.findIndex((block) => block.id === last.id)
    if (at < 0 || end <= at) {
      return null
    }
    const after = blocks.slice(at + 1, end + 1)
    const text = after.flatMap((block) => (block.type === 'text' ? [block.text] : [])).join('\n\n')
    return { outcome: last.outcome, blocks: after, text }
  }

  /**
   * Everything the conversation's lane tells from now on, until the loop
   * that reads it stops or the conversation closes.
   */
  async *events(): AsyncGenerator<ConversationEvent, void, undefined> {
    const waiting: ConversationEvent[] = []
    let wake: (() => void) | null = null
    let closed = false
    const listener = (event: ConversationEvent) => {
      waiting.push(event)
      wake?.()
    }
    const change = {
      changed: () => {},
      closed: () => {
        closed = true
        wake?.()
      },
    }
    this.listeners.add(listener)
    this.changes.add(change)
    try {
      await this.open()
      for (;;) {
        const event = waiting.shift()
        if (event !== undefined) {
          yield event
          continue
        }
        if (closed) {
          return
        }
        await new Promise<void>((resolve) => (wake = resolve))
        wake = null
      }
    } finally {
      this.listeners.delete(listener)
      this.changes.delete(change)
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
    for (const change of [...this.changes]) {
      this.changes.delete(change)
      change.closed()
    }
  }
}

function content(input: Input): ClientContent[] {
  return typeof input === 'string' ? [{ type: 'text', text: input }] : input
}
