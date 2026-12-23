/**
 * What a `<jush-transcript>` was shown: the events of one agent, folded as
 * the web app folds them, with the same patch applier.
 */
import { computed, shallowReactive } from 'vue'
import {
  addPage,
  applyTranscriptPatches,
  EMPTY_TRANSCRIPT,
  heldBlocks,
  heldEdge,
  resetTranscript,
  withWholeBlock,
  type HeldTranscript,
} from '@jush-agent/conversation-client'
import type { AgentEntry, ConversationAttachment, PendingSteer, ProviderFailureFacts, QueuedMessage, ReplyBlockFacts, TranscriptPage } from '@jush-agent/protocol'
import type { ConversationEvent, ConversationHistory } from '@jush-agent/sdk'
import type { AgentActivity } from '@jush-agent/web-ui/agent/agent-activity'
import { pageBeside, shownWindow } from '@jush-agent/web-ui/agent/history'
import { subagentEntryFields, type SubagentRecord } from '@jush-agent/web-ui/agent/subagents'
import { followFrame, isTerminalRunning, type TerminalRecord } from '@jush-agent/web-ui/agent/terminals'
import { AT_REST } from '@jush-agent/web-ui/agent/agent-activity'

/** What the pages and the patches of a transcript name beside its blocks. */
interface Named {
  failures?: Record<string, ProviderFailureFacts>
  attachments?: readonly ConversationAttachment[]
  replyBlocks?: readonly ReplyBlockFacts[]
}

/** An agent's entry, and when it was shown, by this page's clock. */
interface ShownAgent {
  entry: AgentEntry
  at: number
}

/** The state before any event, and after another agent's take its place. */
function nothing() {
  return {
    /** The agent shown, whose page came last; null before any did. */
    node: null as string | null,
    history: EMPTY_TRANSCRIPT as HeldTranscript,
    failures: {} as Record<string, ProviderFailureFacts>,
    attachments: {} as Record<string, ConversationAttachment>,
    /** The facts of the reply blocks, by `tag:id`. */
    replyBlocks: {} as Record<string, unknown>,
    /** The summary size of each compaction marker's boundary. */
    summaries: {} as Record<string, number>,
    terminals: [] as readonly TerminalRecord[],
    readingBefore: false,
  }
}

export class ShownTranscript {
  readonly state = shallowReactive({
    ...nothing(),
    agents: [] as readonly ShownAgent[],
    queue: [] as readonly QueuedMessage[],
    pendingSteers: [] as readonly PendingSteer[],
    starting: null as QueuedMessage | null,
  })

  private readonly agent = computed(() => this.state.agents.find(({ entry }) => entry.id === this.state.node))

  /** The subagent shown; null for the main agent's transcript. */
  readonly subagent = computed(() => this.agent.value?.entry.role.kind === 'root' ? null : this.state.node)

  /** What the agent does now; at rest once a subagent ended. */
  readonly phase = computed(() => {
    const entry = this.agent.value?.entry
    return !entry || (entry.role.kind === 'subagent' && entry.role.state !== 'running') ? 'idle' : entry.phase
  })

  /** Whether Jush goes on by itself with a turn a restart interrupted. */
  readonly resuming = computed(() => this.agent.value?.entry.resuming === true)

  readonly activity = computed<AgentActivity>(() => {
    const agent = this.agent.value
    return agent
      ? {
          pendingCalls: agent.entry.pendingCalls,
          waitingSince: agent.entry.waitedMs === null ? null : agent.at - agent.entry.waitedMs,
          actionSent: false,
        }
      : AT_REST
  })

  readonly subagents = computed<SubagentRecord[]>(() => this.state.agents.flatMap(({ entry, at }) => entry.role.kind === 'subagent'
    ? [{ ...subagentEntryFields(entry, entry.role, at), history: EMPTY_TRANSCRIPT, shownAt: null, failures: {} }]
    : []))

  take(event: ConversationEvent): void {
    const { state } = this
    switch (event.type) {
      case 'agents':
        state.agents = event.agents.map((entry) => ({ entry, at: Date.now() }))
        break
      case 'agent': {
        const others = state.agents.filter(({ entry }) => entry.id !== event.agent.id)
        state.agents = event.agent.deleted ? others : [...others, { entry: event.agent, at: Date.now() }]
        break
      }
      case 'queue':
        state.queue = event.queue
        break
      case 'pending_steers':
        state.pendingSteers = event.pendingSteers
        break
      case 'starting':
        state.starting = event.starting
        break
      case 'transcript_reset': {
        if (event.node !== state.node) {
          Object.assign(state, nothing())
          state.node = event.node
        }
        // The older pages stay while the page finds the end of what is held
        // where it was, as after the page connected again: an edit before it
        // leaves another block there. The version says nothing of that, since
        // the agent's session counts anew each time it starts.
        const edge = heldEdge(state.history)
        const stands = edge !== undefined && event.blocks[edge.from - event.start]?.id === edge.edge
        state.history = resetTranscript(stands ? state.history : EMPTY_TRANSCRIPT, event, event.start)
        state.summaries = { ...state.summaries, ...Object.fromEntries(event.summaries.map(({ marker, summaryTokens }) => [marker, summaryTokens])) }
        // The page's running commands follow it.
        this.dropRunning()
        this.name(event)
        break
      }
      case 'transcript_patch':
        if (event.node === state.node) {
          this.name(event)
          state.history = applyTranscriptPatches(state.history, event.patches, performance.now(), event.version)
        }
        break
      case 'shell_output':
        if (event.node === state.node) {
          const held = state.terminals.find((terminal) => terminal.id === event.status.commandId)
          const now = followFrame(held, event.status, undefined, Date.now())
          state.terminals = held ? state.terminals.map((terminal) => terminal === held ? now : terminal) : [...state.terminals, now]
        }
        break
      // A command that still runs is told again once the lane is back.
      case 'closed':
      case 'disconnected':
        this.dropRunning()
        break
    }
  }

  /**
   * Reads the page before the oldest block held, once at a time; one that
   * failed, or that the transcript changed under, is read again at the next
   * ask.
   */
  async readBefore(history: Pick<ConversationHistory, 'transcript'>): Promise<void> {
    const { state } = this
    const { node } = state
    const oldest = () => pageBeside(state.history, shownWindow(state.history, null), 'before')
    const beside = oldest()
    if (node === null || beside === null || state.readingBefore) {
      return
    }
    state.readingBefore = true
    try {
      const page: TranscriptPage = await history.transcript(node, { before: beside.index, edge: beside.edge })
      if (state.node === node && oldest()?.index === beside.index && oldest()?.edge === beside.edge) {
        this.name(page)
        state.history = addPage(state.history, page, true)
        state.summaries = { ...state.summaries, ...Object.fromEntries(page.summaries.map(({ marker, summaryTokens }) => [marker, summaryTokens])) }
      }
    } finally {
      if (state.node === node) {
        state.readingBefore = false
      }
    }
  }

  /** Reads the block `id` whole, unless the events brought it whole meanwhile. */
  async readBlock(history: Pick<ConversationHistory, 'block'>, id: string): Promise<void> {
    const { state } = this
    const { node } = state
    if (node === null) {
      return
    }
    const { block, failures } = await history.block(node, id)
    if (state.node === node && heldBlocks(state.history).some((held) => held.id === id && held.light)) {
      state.failures = { ...state.failures, ...failures }
      state.history = withWholeBlock(state.history, block)
    }
  }

  private dropRunning(): void {
    this.state.terminals = this.state.terminals.filter((terminal) => !isTerminalRunning(terminal.phase))
  }

  private name({ failures, attachments = [], replyBlocks = [] }: Named): void {
    const { state } = this
    state.failures = { ...state.failures, ...failures }
    if (attachments.length > 0) {
      state.attachments = { ...state.attachments, ...Object.fromEntries(attachments.map((attachment) => [attachment.id, attachment])) }
    }
    const known = replyBlocks.filter((block) => block.facts !== null)
    if (known.length > 0) {
      state.replyBlocks = { ...state.replyBlocks, ...Object.fromEntries(known.map((block) => [`${block.tag}:${block.id}`, block.facts])) }
    }
  }
}
