import { ref } from 'vue'
import type { ConversationClient, TranscriptRead } from '@jush-ai/conversation-client'
import { createConversationClient } from '@jush-ai/web-ui/transport/conversation-lane'
import {
  applyTranscriptPatches,
  heldEdge,
  resetTranscript,
  type ClientSessionEvent,
} from '@jush-ai/web-ui/transport/protocol'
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
  retryTimer?: ReturnType<typeof setTimeout>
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

const RECONNECT_DELAY_MS = 1_500

/**
 * Streams independent subagent conversations into a parent conversation's
 * `subagents` records for the Agents window.
 *
 * Running subagents open their own `/lanes/conversation/<childId>` lane so
 * tokens, tool calls, terminals, context usage, and cache charts stream live.
 * Finished subagents perform a single REST transcript read with no WebSocket.
 */
export function createSubagentLanes(
  parent: Conversation,
  deps: SubagentLaneDeps,
): SubagentLanesController {
  const streams = new Map<string, ChildStream>()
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
      if (!stream.controller.signal.aborted && !deps.signal.aborted && agent.phase === 'running') {
        pageLog.info('subagent_lane.disconnected', { error: event.error.message }, childId)
        scheduleReconnect(childId, stream)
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
    if (stream.retryTimer !== undefined) {
      clearTimeout(stream.retryTimer)
    }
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

  function scheduleReconnect(childId: string, stream: ChildStream): void {
    if (stream.retryTimer !== undefined) {
      return
    }
    stream.retryTimer = setTimeout(() => {
      stream.retryTimer = undefined
      if (streams.get(childId) !== stream || stream.controller.signal.aborted || deps.signal.aborted) {
        return
      }
      const agent = findAgent(childId)
      if (!agent || agent.phase !== 'running') {
        return
      }
      void openLiveClient(childId, stream)
    }, RECONNECT_DELAY_MS)
  }

  async function openLiveClient(childId: string, stream: ChildStream): Promise<void> {
    const client = stream.client
    const agent = findAgent(childId)
    if (!client || !agent || stream.controller.signal.aborted || deps.signal.aborted) {
      return
    }
    try {
      await client.open({
        root: childId,
        held: () => {
          const current = findAgent(childId)
          return current ? heldEdge(current.history) : undefined
        },
        signal: stream.controller.signal,
      })
      if (streams.get(childId) === stream) {
        stream.caughtUp = true
        bump()
      }
    } catch (error) {
      if (streams.get(childId) === stream && !stream.controller.signal.aborted && !deps.signal.aborted) {
        const failure = error instanceof Error ? error : new Error(String(error))
        pageLog.info('subagent_lane.open_failed', { error: failure.message }, childId)
        client.disconnect(failure)
        const current = findAgent(childId)
        if (current?.phase === 'running') {
          scheduleReconnect(childId, stream)
        } else {
          stream.caughtUp = true
          bump()
        }
      }
    }
  }

  function startLive(childId: string, round: number): void {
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
    }
    streams.set(childId, stream)
    client.subscribe((event) => {
      if (streams.get(childId) === stream) {
        applyChildEvent(childId, event, stream)
      }
    })
    void openLiveClient(childId, stream)
  }

  function startRestRead(childId: string, round: number): void {
    stopStream(childId)
    const controller = new AbortController()
    const stream: ChildStream = {
      mode: 'rest',
      round,
      controller,
      caughtUp: false,
    }
    streams.set(childId, stream)
    void (async () => {
      try {
        const page = await deps.readTranscript(childId, controller.signal, false)
        if (streams.get(childId) !== stream || controller.signal.aborted || deps.signal.aborted) {
          return
        }
        const agent = findAgent(childId)
        if (!agent) {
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
      } catch {
        // Do not mark a failed REST read as caught up; schedule a retry while
        // the child remains wanted, and drop from `streams` if it failed so
        // subsequent syncs can also retry cleanly.
        if (streams.get(childId) === stream && !controller.signal.aborted && !deps.signal.aborted) {
          stream.retryTimer = setTimeout(() => {
            stream.retryTimer = undefined
            if (streams.get(childId) !== stream || controller.signal.aborted || deps.signal.aborted) {
              return
            }
            const current = findAgent(childId)
            if (current && current.phase !== 'running') {
              startRestRead(childId, current.round)
            } else {
              streams.delete(childId)
              bump()
            }
          }, RECONNECT_DELAY_MS)
          bump()
        }
      }
    })()
  }

  function sync(wanted: readonly string[]): void {
    if (deps.signal.aborted) {
      return
    }
    const wantedSet = new Set(wanted)
    for (const childId of [...streams.keys()]) {
      if (!wantedSet.has(childId)) {
        stopStream(childId)
      }
    }
    for (const childId of wanted) {
      const agent = findAgent(childId)
      if (!agent) {
        continue
      }
      const existing = streams.get(childId)
      if (agent.phase === 'running') {
        if (existing?.mode !== 'live') {
          startLive(childId, agent.round)
        } else {
          existing.round = agent.round
        }
      } else if (!existing || existing.mode === 'live' || existing.round !== agent.round) {
        // Ended subagent (or a new completed round): close live lane if any and read final transcript.
        startRestRead(childId, agent.round)
      }
    }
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
