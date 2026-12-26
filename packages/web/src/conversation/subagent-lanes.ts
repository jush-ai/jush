import { ref } from 'vue'
import type { ConversationClient, TranscriptRead } from '@jush-ai/conversation-client'
import { createConversationClient } from '@jush-ai/web-ui/transport/conversation-lane'
import {
  applyTranscriptPatches,
  heldEdge,
  resetTranscript,
  type ClientSessionEvent,
} from '@jush-ai/web-ui/transport/protocol'
import { waitToReconnect, type ReconnectWait } from '@jush-ai/web-ui/transport/liveness'
import { OPEN_TIMEOUT_MS } from '@jush-ai/web-ui/agent/conversation-runtime'
import { boundedHistory } from '@jush-ai/web-ui/agent/history'
import { followFrame, isTerminalRunning, parseScopedCommandId, scopedCommandId } from '@jush-ai/web-ui/agent/terminals'
import { withAdded } from '@jush-ai/web-ui/infra/keep-same'
import { pageLog } from '@jush-ai/web-ui/infra/log'
import type { AgentEntry, Version } from '@jush-ai/protocol'
import { conversationFrameSchema } from '../api/generated/web-api'
import type { Conversation } from '../state/types'
import { describeAttachments, describeReplyBlocks, updateLiveStatus } from './activity'

interface ChildStream {
  mode: 'live' | 'rest'
  round: number
  controller: AbortController
  client?: ConversationClient
  caughtUp: boolean
  /** The attempts that failed in a row, which the wait before the next grows with. */
  failures: number
  /** The wait before the next attempt; null while none waits. */
  retry: ReconnectWait | null
}

export interface SubagentLaneDeps {
  readDetail: (childId: string, signal: AbortSignal) => Promise<{
    agents: Version
    entries: AgentEntry[]
    tags: Record<string, string>
  }>
  readTranscript: (childId: string, signal: AbortSignal, first: boolean) => Promise<TranscriptRead>
  signal: AbortSignal
}

export interface SubagentLanesController {
  sync: (wanted: readonly string[]) => void
  caughtUp: (childId: string) => boolean
  compact: (childId: string) => Promise<void>
  abortTerminal: (childId: string, commandId: string) => boolean
  dispose: () => void
}

/**
 * Streams independent subagent conversations into a parent conversation's
 * `subagents` records for the Agents window.
 *
 * Running subagents open their own `/lanes/conversation/<childId>` lane so
 * tokens, tool calls, terminals, context usage, and cache charts stream live.
 * Finished subagents perform a single REST transcript read with no WebSocket.
 *
 * The subagents start one at a time, in the order they are wanted, so that a
 * conversation with many of them does not crowd the backend. One whose first
 * attempt failed, or was not answered in time, does not hold the next back: it
 * tries again after the page's reconnect waits. The subagent the window shows
 * starts at once.
 */
export function createSubagentLanes(
  parent: Conversation,
  deps: SubagentLaneDeps,
): SubagentLanesController {
  const streams = new Map<string, ChildStream>()
  /** The subagents the page wants, and those of them that wait to start. */
  let wantedNow = new Set<string>()
  const waiting: string[] = []
  let starting = false
  const version = ref(0)

  function bump(): void {
    version.value += 1
  }

  function findAgent(childId: string) {
    return parent.subagents.find((each) => each.id === childId)
  }

  function applyRootEntry(childId: string, entry: AgentEntry, receivedAt: number): void {
    const agent = findAgent(childId)
    if (!agent || entry.id !== childId) {
      return
    }
    agent.sessionPhase = entry.phase
    agent.pendingCalls = entry.pendingCalls
    agent.waitingSince = entry.waitedMs === null ? null : receivedAt - entry.waitedMs
    if (entry.context !== null) {
      agent.contextUsage = entry.context
    }
    agent.cost = entry.cost
  }

  function applyChildEvent(childId: string, event: ClientSessionEvent, stream: ChildStream): void {
    const agent = findAgent(childId)
    if (!agent) {
      return
    }
    if (event.type === 'agents') {
      const root = event.agents.find((entry) => entry.id === childId)
      if (root) {
        applyRootEntry(childId, root, event.receivedAt)
      }
    } else if (event.type === 'agent') {
      applyRootEntry(childId, event.agent, event.receivedAt)
    } else if (event.type === 'transcript_reset' || event.type === 'transcript_patch') {
      if (event.node !== childId) {
        return
      }
      const childAttachments = (parent.subagentAttachments[childId] ??= {})
      describeAttachments({ attachmentDescriptions: childAttachments }, event.attachments)
      const childReplyBlocks = (parent.subagentReplyBlocks[childId] ??= {})
      describeReplyBlocks({ replyBlockFacts: childReplyBlocks }, event.replyBlocks)
      agent.history = boundedHistory(
        event.type === 'transcript_reset'
          ? resetTranscript(agent.history, event, event.asked)
          : applyTranscriptPatches(agent.history, event.patches, performance.now(), event.version),
        agent,
      )
      agent.failures = withAdded(agent.failures, event.failures)
    } else if (event.type === 'cache_chart') {
      if (event.node === childId) {
        parent.charts[childId] = event.chart
      }
    } else if (event.type === 'request_output') {
      if (event.node === childId) {
        if (event.output) {
          parent.requestOutputs[childId] = event.output
        } else {
          delete parent.requestOutputs[childId]
        }
      }
    } else if (event.type === 'opened') {
      stream.caughtUp = true
      bump()
      parent.terminals = parent.terminals.filter(
        (terminal) => terminal.subagentId !== childId || !isTerminalRunning(terminal.phase),
      )
    } else if (event.type === 'shell_output') {
      const scopedId = scopedCommandId(event.status.commandId, childId)
      const current = parent.terminals.find((terminal) => terminal.id === scopedId)
      const record = followFrame(current, event.status, childId, Date.now(), scopedId)
      if (current) {
        Object.assign(current, record)
      } else {
        parent.terminals.push(record)
      }
    } else if (event.type === 'disconnected') {
      if (holds(childId, stream)) {
        pageLog.info('subagent_lane.disconnected', { error: event.error.message }, childId)
        tryAgain(childId, stream)
      }
    }
    updateLiveStatus(parent)
  }

  function stopStream(childId: string): void {
    const stream = streams.get(childId)
    if (!stream) {
      return
    }
    streams.delete(childId)
    stream.retry?.cancel()
    stream.controller.abort()
    stream.client?.dispose()
    delete parent.requestOutputs[childId]
    // Clear any running terminals left behind by this child stream so the
    // parent's live status cannot remain stuck in "awaiting commands".
    parent.terminals = parent.terminals.filter(
      (terminal) => terminal.subagentId !== childId || !isTerminalRunning(terminal.phase),
    )
    updateLiveStatus(parent)
  }

  /** Whether `stream` is still the one the subagent is followed by. */
  function holds(childId: string, stream: ChildStream): boolean {
    return streams.get(childId) === stream && !stream.controller.signal.aborted && !deps.signal.aborted
  }

  /** Attempts `stream` again after the page's wait for its failures in a row, unless a wait for it runs. */
  function tryAgain(childId: string, stream: ChildStream): void {
    if (stream.retry !== null || !holds(childId, stream)) {
      return
    }
    stream.failures += 1
    stream.retry = waitToReconnect(stream.failures, () => {
      stream.retry = null
      if (holds(childId, stream)) {
        void (stream.client ? openLive(childId, stream, stream.client) : readFinished(childId, stream))
      }
    })
  }

  /** One attempt to open a running subagent's lane; a failed one is tried again after a wait. */
  async function openLive(childId: string, stream: ChildStream, client: ConversationClient): Promise<void> {
    try {
      await client.open({
        root: childId,
        held: () => {
          const current = findAgent(childId)
          return current ? heldEdge(current.history) : undefined
        },
        signal: AbortSignal.any([stream.controller.signal, AbortSignal.timeout(OPEN_TIMEOUT_MS)]),
      })
      if (holds(childId, stream)) {
        stream.failures = 0
        stream.caughtUp = true
        bump()
      }
    } catch (error) {
      if (holds(childId, stream)) {
        const failure = error instanceof Error ? error : new Error(String(error))
        pageLog.info('subagent_lane.open_failed', { error: failure.message }, childId)
        client.disconnect(failure)
        tryAgain(childId, stream)
      }
    }
  }

  /** Follows a running subagent; resolves once its first attempt ended. */
  function startLive(childId: string, round: number): Promise<void> {
    stopStream(childId)
    const controller = new AbortController()
    const client = createConversationClient(childId, {
      reader: {
        conversation: (signal) => deps.readDetail(childId, signal),
        transcript: (_node, signal, options) => deps.readTranscript(childId, signal, options?.first === true),
      },
      logged: (event, fields) => pageLog.info(event, fields, childId),
      shows: () => parent.shownSubagent === childId,
      understands: ['metadata_changed'],
      // ConversationClient follows metadata, saved, and workflows on every open,
      // so child lanes receive conversation-level frames beside agent frames.
      // Accept and tag them instead of letting unknown frames drop the lane.
      conversationFrame: (frame: unknown) => {
        const parsed = conversationFrameSchema.safeParse(frame)
        if (!parsed.success) {
          return null
        }
        const data = parsed.data
        switch (data.type) {
          case 'conversation':
          case 'metadata_changed':
            return { apply: () => {}, tagged: { value: 'metadata', tag: data.etag } }
          case 'saved':
            return { apply: () => {}, tagged: { value: 'saved', tag: data.etag } }
          case 'workflows':
            return { apply: () => {}, tagged: { value: 'workflows', tag: data.etag } }
          case 'shares':
          case 'draft':
            return { apply: () => {} }
          case 'attachments':
            return {
              apply: () => {
                const childAttachments = (parent.subagentAttachments[childId] ??= {})
                describeAttachments({ attachmentDescriptions: childAttachments }, data.attachments)
              },
            }
        }
      },
    })
    const stream: ChildStream = {
      mode: 'live',
      round,
      controller,
      client,
      caughtUp: false,
      failures: 0,
      retry: null,
    }
    streams.set(childId, stream)
    client.subscribe((event) => {
      if (streams.get(childId) === stream) {
        applyChildEvent(childId, event, stream)
      }
    })
    return openLive(childId, stream, client)
  }

  /** Reads a finished subagent; resolves once its first attempt ended. */
  function startRest(childId: string, round: number): Promise<void> {
    stopStream(childId)
    const controller = new AbortController()
    const stream: ChildStream = {
      mode: 'rest',
      round,
      controller,
      caughtUp: false,
      failures: 0,
      retry: null,
    }
    streams.set(childId, stream)
    return readFinished(childId, stream)
  }

  /** One attempt to read a finished subagent's transcript; a failed one is tried again after a wait. */
  async function readFinished(childId: string, stream: ChildStream): Promise<void> {
    let page: TranscriptRead
    try {
      page = await deps.readTranscript(childId, stream.controller.signal, false)
    } catch {
      tryAgain(childId, stream)
      return
    }
    const agent = findAgent(childId)
    if (!agent || !holds(childId, stream)) {
      return
    }
    const childAttachments = (parent.subagentAttachments[childId] ??= {})
    describeAttachments({ attachmentDescriptions: childAttachments }, page.attachments ?? [])
    const childReplyBlocks = (parent.subagentReplyBlocks[childId] ??= {})
    describeReplyBlocks({ replyBlockFacts: childReplyBlocks }, page.replyBlocks ?? [])
    agent.history = boundedHistory(resetTranscript(agent.history, page), agent)
    agent.failures = withAdded(agent.failures, page.failures ?? {})
    if (page.cacheChart) {
      parent.charts[childId] = page.cacheChart
    }
    stream.caughtUp = true
    bump()
  }

  /**
   * Follows the subagent when it runs and reads it once when it ended, a new
   * round of it included, unless its stream does so already; resolves once
   * the first attempt ended.
   */
  async function start(childId: string): Promise<void> {
    const agent = findAgent(childId)
    if (!agent || !wantedNow.has(childId)) {
      return
    }
    const existing = streams.get(childId)
    if (agent.phase === 'running') {
      if (existing?.mode === 'live') {
        existing.round = agent.round
      } else {
        await startLive(childId, agent.round)
      }
    } else if (existing?.mode !== 'rest' || existing.round !== agent.round) {
      await startRest(childId, agent.round)
    }
  }

  /** Starts the waiting subagents, each once the one before it ended its first attempt. */
  async function startWaiting(): Promise<void> {
    if (starting) {
      return
    }
    starting = true
    try {
      for (let next = waiting.shift(); next !== undefined && !deps.signal.aborted; next = waiting.shift()) {
        await start(next)
      }
    } finally {
      starting = false
    }
  }

  function sync(wanted: readonly string[]): void {
    if (deps.signal.aborted) {
      return
    }
    wantedNow = new Set(wanted)
    for (const childId of [...streams.keys()]) {
      if (!wantedNow.has(childId)) {
        stopStream(childId)
      }
    }
    waiting.splice(0, waiting.length, ...wanted.filter((childId) => childId !== parent.shownSubagent))
    if (parent.shownSubagent !== null) {
      void start(parent.shownSubagent)
    }
    void startWaiting()
  }

  function caughtUp(childId: string): boolean {
    void version.value
    const stream = streams.get(childId)
    if (!stream) {
      const agent = findAgent(childId)
      return agent !== undefined && agent.phase !== 'running' && agent.history.windows.length > 0
    }
    if (stream.mode === 'live' && stream.client) {
      return stream.caughtUp && stream.client.holdsCurrent(childId)
    }
    return stream.caughtUp
  }

  async function compact(childId: string): Promise<void> {
    const stream = streams.get(childId)
    if (stream?.client) {
      await stream.client.compact()
    }
  }

  function abortTerminal(childId: string, id: string): boolean {
    const stream = streams.get(childId)
    if (!stream?.client) {
      return false
    }
    const { commandId } = parseScopedCommandId(id)
    stream.client.shellAbort(commandId)
    return true
  }

  function dispose(): void {
    for (const childId of [...streams.keys()]) {
      stopStream(childId)
    }
  }

  deps.signal.addEventListener('abort', dispose, { once: true })

  return {
    sync,
    caughtUp,
    compact,
    abortTerminal,
    dispose,
  }
}
