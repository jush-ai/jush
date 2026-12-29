import { withAdded } from '@jush-ai/web-ui/infra/keep-same'
import { shallowReactive, toRaw } from 'vue'
import {
  EMPTY_TRANSCRIPT,
  applyTranscriptPatches,
  resetTranscript,
  type ClientSessionEvent,
} from '@jush-ai/web-ui/transport/protocol'
import type { AgentEntry, ConversationAttachment, ReplyBlockFacts, Version } from '@jush-ai/protocol'
import { boundedHistory, latestBlocks } from '@jush-ai/web-ui/agent/history'
import type { Conversation, SideRecord } from '../state/types'
import { settleSent, sideRecord } from './side-records'
import { conversationRun } from '@jush-ai/web-ui/agent/conversation-status'
import { isCompactionDivider } from '@jush-ai/web-ui/agent/visible-blocks'
import { followFrame, isTerminalRunning } from '@jush-ai/web-ui/agent/terminals'
import type { SubagentConversationSummary } from '../api/generated/web-api'

/** Map agent events to the product's child and terminal presentation records. */
export function updateLiveStatus(conversation: Conversation): void {
  const run = conversation.resuming
    ? 'active'
    : conversationRun(conversation.phase, conversation.subagents, conversation.terminals)
  if (run) {
    conversation.status = run
    return
  }
  // A compaction's divider, and the context after it, end no turn: the status
  // stays the turn's before it, as the backend's does.
  const last = latestBlocks(conversation.history)
    .findLast((block) => !isCompactionDivider(block) && block.type !== 'context' && block.type !== 'reasoning_update')
  conversation.status =
    conversation.lastError || last?.type === 'error'
      ? 'error'
      : last?.type === 'abort'
        ? 'aborted'
        : conversation.history.length
          ? 'done'
          : 'idle'
}

/**
 * Takes the conversation's agents as `entries` say them at `version`, as
 * they arrived at `receivedAt`: `whole` when they are every agent, as a read
 * of the conversation lists them, so an agent they leave out is gone. Each
 * record keeps what the page holds of its transcript; the root's entry is the
 * runtime's, but for its cost.
 */
export function takeAgents(
  conversation: Conversation,
  entries: readonly AgentEntry[],
  version: Version,
  receivedAt: number,
  whole: boolean,
): void {
  const sides = new Map(conversation.sides.map((side) => [side.id, side]))
  let listedSides = whole ? conversation.sides.filter((side) => !side.listed) : [...conversation.sides]
  for (const entry of entries) {
    const role = entry.role
    if (role.kind === 'root') {
      conversation.cost = entry.cost
    } else if (role.kind === 'subagent') {
      // Subagents are independent conversations synced via metadata.subagents.
      continue
    } else if (entry.deleted) {
      // The user deleted the side question: every page that holds it drops it.
      listedSides = listedSides.filter((each) => each.id !== entry.id)
    } else {
      const { kind: _kind, ...side } = role
      const held = sides.get(entry.id) ?? sideRecord({ id: entry.id, ...side })
      held.listed = true
      // A fold on its way stays as the user chose it.
      held.record = { id: entry.id, ...side, folded: held.folding ? held.folding.intent : side.folded }
      held.sessionPhase = entry.phase
      held.pendingCalls = entry.pendingCalls
      held.waitingSince = entry.waitedMs === null ? null : receivedAt - entry.waitedMs
      settleSent(held)
      if (!listedSides.includes(held)) {
        listedSides.push(held)
      }
    }
  }
  conversation.sides = listedSides
  conversation.agentsHeld = version
}

/** A sidebar update can have overtaken a cached detail. */
export function privateRole(conversation: Conversation) {
  const role = conversation.metadata.shown.value?.role
  return role?.kind === 'subagent' && role.revision >= conversation.roleRevision ? role : null
}

/**
 * Synchronizes `conversation.subagents` from `ConversationMetadata.subagents`,
 * preserving each existing record's transcript, live activity, and failures.
 */
export function syncSubagents(
  conversation: Conversation,
  summaries: readonly SubagentConversationSummary[],
): void {
  const existing = new Map(conversation.subagents.map((agent) => [agent.id, agent]))
  const next: Conversation['subagents'] = []
  for (const summary of summaries) {
    const held = existing.get(summary.id)
    const fields = {
      id: summary.id,
      lifetime: summary.lifetime,
      number: summary.number,
      parent: summary.spawnerId,
      name: summary.description,
      onPath: summary.onPath,
      profile: summary.profile,
      profileUnavailable: summary.profileUnavailable ?? false,
      model: summary.model,
      round: summary.round,
      forkedFrom: summary.forkedFrom,
      phase: summary.state,
      startedAt: summary.startedAt,
      endedAt: summary.endedAt ?? undefined,
      cwd: summary.cwd,
      device: summary.device,
      deviceId: summary.deviceId ?? null,
      sessionPhase: summary.sessionPhase,
      cost: summary.cost,
      firstCallAt: summary.firstCallAt,
      workflowId: summary.workflowId ?? null,
    }
    if (held?.lifetime === summary.lifetime) {
      Object.assign(held, fields)
      if (summary.context !== null) {
        held.contextUsage = summary.context
      }
      if (summary.state !== 'running') {
        held.pendingCalls = []
        held.waitingSince = null
      }
      next.push(held)
    } else {
      if (held) {
        delete conversation.subagentReplyBlocks[held.id]
        delete conversation.charts[held.id]
      }
      next.push({
        ...fields,
        pendingCalls: [],
        waitingSince: null,
        contextUsage: summary.context,
        history: EMPTY_TRANSCRIPT,
        shownAt: null,
        failures: {},
      })
    }
  }
  conversation.subagents = next
  updateLiveStatus(conversation)
}

/** A lookup by bytes lives exactly as long as the descriptions it indexes.
 * A user's sends can give several numbers to the same attachment. */
const byBlob = new WeakMap<Conversation['attachmentDescriptions'], Map<string, Set<string>>>()
const through = shallowReactive(new WeakMap<Conversation['attachmentDescriptions'], number>())

export function copiesThrough(descriptions: Conversation['attachmentDescriptions'] | undefined): number | undefined {
  return descriptions && through.get(toRaw(descriptions))
}

export function descriptionsOf(descriptions: Conversation['attachmentDescriptions'], blob: string): ConversationAttachment[] {
  const held = toRaw(descriptions)
  const ids = byBlob.get(held)?.get(blob)
  return ids ? Array.from(ids, (id) => held[id]).filter((entry) => entry?.blob === blob) as ConversationAttachment[] : []
}

/**
 * Holds `attachments`, the descriptions of attachments of the conversation,
 * as a frame or a page brings them. A description the backend sends that
 * differs from the one held replaces it, as a size the backend learned
 * after the page kept the description does; an equal one leaves it. Those
 * of this web browser's copy of the conversation, `fromCopy`, are older
 * than any the backend sent, and only fill what the page lacks.
 */
export function describeAttachments(
  holder: Pick<Conversation, 'attachmentDescriptions'>,
  attachments: readonly ConversationAttachment[],
  progress?: { baseline?: number, through?: number, fromCopy?: boolean },
): void {
  // The raw map's checks, so descriptions stay plain objects the offline copy can keep.
  const held = toRaw(holder.attachmentDescriptions)
  const fromCopy = progress?.fromCopy
  // A page read knows only the attachments it names. It can establish
  // the baseline, but only a lane's catch-up can advance an existing one.
  const next = progress?.through ?? through.get(held) ?? progress?.baseline
  if (next !== undefined)
    through.set(held, next)
  for (const attachment of attachments) {
    const before = held[attachment.id]
    if (!before || (!fromCopy && JSON.stringify(before) !== JSON.stringify(attachment))) {
      // A late history read can predate a new copy the live lane sent.
      if (before?.blob === attachment.blob && (before.copies?.length ?? 0) > (attachment.copies?.length ?? 0))
        continue
      holder.attachmentDescriptions[attachment.id] = attachment
      let index = byBlob.get(held)
      if (!index)
        byBlob.set(held, index = new Map())
      if (before && before.blob !== attachment.blob)
        index.get(before.blob)?.delete(before.id)
      let ids = index.get(attachment.blob)
      if (!ids)
        index.set(attachment.blob, ids = new Set())
      ids.add(attachment.id)
    }
  }
}

/**
 * Holds `blocks`, the facts of the plugins' reply blocks the conversation's
 * replies name, as a frame or a page brings them. Facts held already stand,
 * as the block's do; none held, a block named before it was made, give way
 * to its facts once they come.
 */
export function describeReplyBlocks(
  holder: Pick<Conversation, 'replyBlockFacts'>,
  blocks: readonly ReplyBlockFacts[],
): void {
  const held = toRaw(holder.replyBlockFacts)
  for (const block of blocks) {
    const key = replyBlockKey(block.tag, block.id)
    if (held[key] === undefined || held[key] === null) {
      holder.replyBlockFacts[key] = block.facts
    }
  }
}

/** The key of the reply block `id` of `tag` among a conversation's facts. */
export function replyBlockKey(tag: string, id: string): string {
  return `${tag}:${id}`
}

/** The record of the node `node` other than the root, whose messages it holds. */
function nodeRecord(conversation: Conversation, node: string): Conversation['subagents'][number] | SideRecord | undefined {
  return conversation.subagents.find((agent) => agent.id === node) ?? conversation.sides.find((side) => side.id === node)
}

export function applyConversationEvent(
  conversation: Conversation,
  event: ClientSessionEvent,
): void {
  if (event.type === 'agents') {
    // The client read every agent: one they leave out is gone.
    takeAgents(conversation, event.agents, event.version, event.receivedAt, true)
  } else if (event.type === 'agent') {
    // The client checked the version follows the one it holds, which came
    // with the agents it read.
    takeAgents(conversation, [event.agent], event.version, event.receivedAt, false)
  } else if (event.type === 'transcript_reset' || event.type === 'transcript_patch') {
    describeAttachments(conversation, event.attachments, event.type === 'transcript_reset' ? { baseline: event.copiesThrough } : undefined)
    describeReplyBlocks(conversation, event.replyBlocks)
    if (event.type === 'transcript_reset' && event.node === conversation.id) {
      // The root's page brings what its context card and its compaction
      // dividers tell; its messages are the runtime's.
      conversation.instructions = event.instructions
      conversation.summaries = withAdded(conversation.summaries, Object.fromEntries(event.summaries.map((summary) => [summary.marker, summary.summaryTokens])))
    }
    // The root's messages are the runtime's.
    const record = event.node === conversation.id ? undefined : nodeRecord(conversation, event.node)
    if (record) {
      record.history = boundedHistory(
        event.type === 'transcript_reset'
          ? resetTranscript(record.history, event, event.asked)
          : applyTranscriptPatches(record.history, event.patches, performance.now(), event.version),
        record,
      )
      record.failures = withAdded(record.failures, event.failures)
      if ('sent' in record) {
        settleSent(record)
      }
    }
  } else if (event.type === 'cache_chart') {
    // The node's chart whole, the backend's count of its agent's recent
    // calls, which its context card draws.
    conversation.charts[event.node] = event.chart
  } else if (event.type === 'opened') {
    // The open's snapshot brings every running command of the parent's own
    // tree (root + side questions). Keep running terminals belonging to
    // independent subagent conversations, which stream on their own lanes.
    conversation.terminals = conversation.terminals.filter(
      (terminal) => !isTerminalRunning(terminal.phase)
        || (terminal.subagentId !== undefined
          && conversation.subagents.some((agent) => agent.id === terminal.subagentId)),
    )
  } else if (event.type === 'shell_output') {
    // A command's live view, the same for every page that shows its node
    // (`crates/agent-server/src/server/tree/live.rs`): what it adds to the
    // output shown, under its call while the call runs and in the dock
    // after. The frame names the command by its call's title and script,
    // which its record keeps, so its tab needs no call the page holds.
    const { node, status } = event
    const current = conversation.terminals.find(
      (terminal) => terminal.id === status.commandId,
    )
    const record = followFrame(current, status, node === conversation.id ? undefined : node, Date.now())
    if (current) {
      Object.assign(current, record)
    } else {
      conversation.terminals.push(record)
    }
  }
  updateLiveStatus(conversation)
}
