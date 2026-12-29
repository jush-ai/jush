/**
 * What `conversation.events()` tells of one agent: the client's events that
 * are about it, each as plain JSON, and where a loop that joins takes up what
 * an earlier loop already follows.
 */
import { transcriptEvents, type ClientSessionEvent, type SubagentLink, type TranscriptRead } from '@jush-agent/conversation-client'
import type { Version } from '@jush-agent/protocol'

/**
 * What `events()` yields: plain JSON, which a program's server passes on to
 * its page as it is.
 */
export type ConversationEvent =
  | Exclude<ClientSessionEvent, { type: 'disconnected' }>
  /** The targets of agent links, not nodes of this conversation's lane. */
  | { type: 'subagents'; agents: SubagentLink[] }
  /** The connection to the core ended, and why; the conversation connects again by itself. */
  | { type: 'disconnected'; message: string }

/** `event` as plain JSON. */
export function plainEvent(event: ClientSessionEvent): ConversationEvent {
  return event.type === 'disconnected' ? { type: event.type, message: event.error.message } : event
}

/**
 * Whether `event` is about the agent `node` of the conversation `root`: its
 * own transcript, commands and requests, and every agent's entry, which names
 * the side questions a transcript shows. What waits for the main agent, and the
 * answers to what was asked of it, are the main agent's.
 */
export function isAbout(event: ClientSessionEvent, node: string, root: string): boolean {
  switch (event.type) {
    case 'transcript_reset':
    case 'transcript_patch':
    case 'shell_output':
    case 'request_output':
    case 'cache_chart':
      return event.node === node
    case 'agents':
    case 'agent':
    case 'opened':
    case 'closed':
    case 'disconnected':
      return true
    default:
      return node === root
  }
}

/**
 * What a loop that joins the follow of `node` starts with: `read`, the
 * agent's latest page, then of `told`, the events since the loop began, those
 * the page does not hold yet. `from` is the version the client held as the
 * page was asked for. A page the client itself read meanwhile, as it does
 * once its lane is back, is the start in the place of `read`.
 *
 * A patch the page holds is one of the page's epoch up to its revision, or,
 * where the page is of another epoch, one of the epoch the client was in: the
 * agent's session began or ended between the two, and the client reads the
 * transcript again, as a `transcript_reset`, before it follows the new one.
 */
export function joined(node: string, read: TranscriptRead, from: Version, told: readonly ClientSessionEvent[]): {
  start: ClientSessionEvent[]
  /** Whether the page holds `event`, for the events still to come. */
  holds: (event: ClientSessionEvent) => boolean
} {
  let again = false
  const holds = (event: ClientSessionEvent): boolean => {
    again ||= event.type === 'transcript_reset'
    if (again || event.type !== 'transcript_patch') {
      return false
    }
    return event.version.epoch === read.version.epoch
      ? event.version.revision <= read.version.revision
      : event.version.epoch === from.epoch
  }
  // The agents, which the loop began with, stay first.
  const agents = told.findIndex((event) => event.type === 'agents') + 1
  const own = told.map((event) => event.type).lastIndexOf('transcript_reset')
  if (own >= 0) {
    // What came before it, but the transcript's own, stands.
    const before = told.slice(agents, own).filter((event) => !('node' in event))
    return { start: [...told.slice(0, agents), ...before, ...told.slice(own)], holds: () => false }
  }
  return {
    start: [...told.slice(0, agents), ...transcriptEvents(node, read), ...told.slice(agents).filter((event) => !holds(event))],
    holds,
  }
}
