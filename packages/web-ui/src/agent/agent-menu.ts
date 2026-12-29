import { CircleStop, Copy, SquareArrowOutUpRight } from '@lucide/vue'
import type { ContextMenuEntry, ContextMenuGroup } from '../ui/context-menu'
import { copyId } from '../infra/copy-id'
import { t as ui } from '../ui/locales/text'
import type { MessageAgent } from './agent-links'
import { t } from './locales/text'

/** Capture both values now. The page updates the same record on reuse. */
export function stopAssignment(id: string, round: number, stop: (id: string, round: number) => void): Pick<ContextMenuEntry, 'target' | 'run'> {
  return { target: `${id}:${round}`, run: () => stop(id, round) }
}

/**
 * An agent's menu, declared once.
 *
 * - A link to the agent offers Open, which acts as clicking the link does, then
 *   Stop Agent, where the page can stop one, which only an agent that runs
 *   takes, and Copy Agent ID, the number the `jush agent` commands take.
 * - Its tab in the Agents window offers the same without Open, and adds Close
 *   Tab.
 */
export function agentMenu(
  agent: Pick<MessageAgent, 'number' | 'run'>,
  actions: { open?: () => void; stop?: (id: string, round: number) => void },
): ContextMenuGroup[] {
  const run = agent.run
  const stop = actions.stop && run?.phase === 'running' && run.round !== undefined
    ? stopAssignment(run.id, run.round, actions.stop)
    : { disabled: true }
  return [
    ...(actions.open ? [[{ icon: SquareArrowOutUpRight, label: ui('contextMenu.open'), run: actions.open }]] : []),
    [
      ...(actions.stop ? [{ icon: CircleStop, label: t('subagents.stopAgent'), ...stop }] : []),
      { icon: Copy, label: t('subagents.copyId'), run: () => copyId(String(agent.number)) },
    ],
  ]
}
