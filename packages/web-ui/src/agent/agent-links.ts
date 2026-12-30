import { inject, provide, type InjectionKey } from 'vue'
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
  conversationId?: string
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
  startedAt?: string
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
  find(number: number, conversationId?: string): MessageAgent | null
  /** A click on the link of agent `number`. */
  open(number: number, conversationId?: string): void
  /** Stop the assignment the menu showed, not another one with the same number. */
  stop(id: string, round: number): void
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
 * A new Board cell names the conversation even after a transfer. Older
 * cells and links have only a number, which can collide after a merge.
 */
export function findAgent(
  agents: readonly SubagentRecord[],
  number: number,
  conversationId?: string,
  pool: readonly PoolAgentView[] = [],
): MessageAgent | null {
  if (!conversationId && number === 0) {
    return { number, description: t('subagents.mainAgent'), run: null }
  }
  const children = agents.filter((item) => conversationId ? item.id === conversationId : item.number === number)
  const workers = pool.filter((item) => conversationId ? item.conversationId === conversationId : item.number === number)
  if (children.length + workers.length !== 1) {
    return conversationId && number !== 0 ? { number, conversationId, description: agentName('', number), run: null } : null
  }
  const child = children[0]
  if (child) {
    return { number: child.number, description: agentName(child.name, child.number), run: child }
  }
  const entry = workers[0]!
  return {
    number: entry.number,
    description: agentName(entry.title, entry.number),
    run: {
      id: entry.conversationId,
      round: entry.round,
      phase: entry.running ? 'running' : entry.outcome ?? 'available',
      sessionPhase: entry.working ? 'running' : 'idle',
      startedAt: entry.startedAt,
      endedAt: entry.endedAt,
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
  conversationId?: string,
): AgentsWindow | null {
  if (number === 0 && !conversationId)
    return { open: false, activeId: shown.activeId }
  const agent = findAgent(agents, number, conversationId)
  return agent?.run ? { open: true, activeId: agent.run.id } : null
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
