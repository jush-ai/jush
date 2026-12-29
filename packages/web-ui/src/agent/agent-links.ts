import { inject, provide, type InjectionKey } from 'vue'
import type { SubagentLink } from '@jush-agent/conversation-client'
import type { PoolOutcome } from '../sidebar/types'
import { agentName, type AgentRun, type SubagentPhase, type SubagentRecord } from './subagents'
import { t } from './locales/text'

/** The subset of a run needed by agent marks, links, and Board cells. */
export type MessageAgentRun = Pick<AgentRun, 'phase' | 'sessionPhase' | 'startedAt' | 'endedAt'> & {
  id: string
  round?: number
}

/**
 * An agent a message links as `agent:<number>`: a subagent or project pool
 * worker with its description and run state, or the conversation's own agent,
 * number 0, which has no round of its own here.
 */
export interface MessageAgent {
  number: number
  description: string
  run: MessageAgentRun | null
}

/** One project pool worker resolved for `agent:<number>` links and Board cells. */
export interface PoolAgentView {
  /** Only a live worker can be stopped. History has no current round. */
  round?: number
  number: number
  conversationId: string
  title: string
  profile?: string
  running: boolean
  working: boolean
  outcome?: PoolOutcome
  startedAt: string
  endedAt?: string
}

/**
 * What the messages below know of the conversation's agents, and how a link
 * opens one.
 */
export interface MessageAgents {
  /**
   * The agent numbered `number`; null for a number the conversation does not
   * have.
   */
  find(number: number): MessageAgent | null
  /** A click on the link of agent `number`. */
  open(number: number): void
  /** Stop the assignment the menu showed, not another one with the same number. */
  stop?(id: string, round: number): void
}

/**
 * The agent a link's target names, such as 4 for `agent:4`; null for any other
 * target.
 */
export function linkedAgent(target: string): number | null {
  const number = /^agent:(0|[1-9]\d*)$/.exec(target.trim())?.[1]
  return number === undefined ? null : Number(number)
}

/**
 * The agents of a conversation that a message's links find: its own agent, 0,
 * and its subagents by their numbers.
 */
export function findAgent(agents: readonly SubagentLink[], number: number): MessageAgent | null {
  if (number === 0)
    return { number: 0, description: t('subagents.mainAgent'), run: null }
  const agent = agents.find((candidate) => candidate.number === number)
  return agent ? { number, description: agentName(agent.name, number), run: agent } : null
}

/** Resolves `agent:<number>` against a project's Worker Pool members. */
export function findPoolAgent(agents: readonly PoolAgentView[], number: number): MessageAgent | null {
  if (number === 0)
    return { number: 0, description: t('subagents.mainAgent'), run: null }
  const entry = agents.find((candidate) => candidate.number === number)
  if (!entry)
    return null
  const phase: SubagentPhase = entry.running
    ? 'running'
    : entry.outcome === 'error'
      ? 'error'
      : entry.outcome === 'aborted'
        ? 'aborted'
        : 'completed'
  return {
    number,
    description: entry.title,
    run: {
      id: entry.conversationId,
      round: entry.round,
      phase,
      sessionPhase: entry.working ? 'running' : 'idle',
      startedAt: entry.startedAt,
      ...(entry.endedAt ? { endedAt: entry.endedAt } : {}),
    },
  }
}

/**
 * What the Agents window shows: whether it is open, and the agent's tab it is
 * on.
 */
export interface AgentsWindow {
  open: boolean
  activeId: string | null
}

/**
 * The Agents window after a click on the link of agent `number`: on that
 * agent's tab, a finished one as Completed picks it, and as it is when it shows
 * that tab already. For agent 0 the window is closed, which brings the
 * conversation's own transcript into view.
 *
 * Null when the conversation has no such agent, which changes nothing.
 */
export function agentLinkWindow(
  shown: AgentsWindow,
  agents: readonly SubagentRecord[],
  number: number,
): AgentsWindow | null {
  if (number === 0)
    return { open: false, activeId: shown.activeId }
  const agent = agents.find((candidate) => candidate.number === number)
  if (!agent)
    return null
  return { open: true, activeId: agent.id }
}

/** The words a link's tip names its agent's state with. */
export function agentPhaseWords(phase: SubagentPhase): string {
  return t(`subagents.phase.${phase}`)
}

const messageAgentsKey: InjectionKey<() => MessageAgents | undefined> = Symbol('message-agents')

/**
 * Gives the messages below the conversation's agents, read at each render, so a
 * link follows them.
 */
export function provideMessageAgents(agents: () => MessageAgents | undefined): void {
  provide(messageAgentsKey, agents)
}

/**
 * The conversation's agents, or none outside one, where a link shows its text
 * alone.
 */
export function useMessageAgents(): () => MessageAgents | undefined {
  return inject(messageAgentsKey, () => undefined)
}
