import { computed, h, nextTick, ref, shallowReactive, watch, type ComputedRef, type WritableComputedRef } from 'vue'
import { Bot, CircleStop, X } from '@lucide/vue'
import type { ContextMenuGroup } from '../ui/context-menu'
import { ICON_PX } from '../ui/icon-metrics'
import type { OwnWindow } from '../windows/SessionWindows.vue'
import { t as windowsText } from '../windows/locales/text'
import AgentMark from './AgentMark.vue'
import { agentMenu } from './agent-menu'
import { may } from './page-operations'
import { agentName, isSubagentRunning, subagentStatus, subagentTabs, type SubagentRecord } from './subagents'
import { t } from './locales/text'
import type { ChatSessionState } from './types'

// A minimized window still has a selected tab, even though the page no
// longer follows its transcript. Keep only the reader's choice, never the
// fallback to the first running child.
const choices = shallowReactive(new WeakMap<ChatSessionState, string | null>())

/**
 * A conversation's Agents window: a tab for each running child, and the
 * finished one it shows (`activeId`). A finished child's tab closes, a running
 * one's stays until the child is stopped. Its count is the running children's,
 * and its dot shows while one runs, breathing while a model of one works. It
 * is used once the conversation has a child.
 *
 * With any tab, one is selected, as in a web browser: the child picked while
 * its tab stays, else the first tab, so the window never stands on no tab.
 */
export function useAgentsWindow(
  agents: () => readonly SubagentRecord[],
  actions: { stop: (id: string) => void; stopAll: () => void },
  conversation?: () => ChatSessionState,
  live?: () => boolean,
): { activeId: WritableComputedRef<string | null>; window: ComputedRef<OwnWindow> } {
  const picked = conversation ? computed({
    get: () => choices.get(conversation()) ?? null,
    set: (id: string | null) => { choices.set(conversation(), id) },
  }) : ref<string | null>(null)
  // The initial roster can arrive after the window, or in the render that
  // finishes opening the session. Only later tabs are new work.
  const liveTabs = ref(live?.() ?? true)
  if (live)
    watch(live, (ready) => { liveTabs.value = ready }, { flush: 'post' })
  const replacing = ref(false)
  const tabs = computed(() => subagentTabs(agents(), picked.value))
  const activeId = computed<string | null>({
    get: () => (tabs.value.some((tab) => tab.id === picked.value) ? picked.value : tabs.value[0]?.id ?? null),
    set: (id) => {
      if (id === picked.value)
        return
      picked.value = id
      // Choosing a tab can replace or hide the finished one. Neither is
      // opening or closing a tab, which has its own motion.
      if (id !== null) {
        replacing.value = true
        void nextTick(() => { replacing.value = false })
      }
    },
  })

  function close(id: string): void {
    picked.value = tabs.value.filter((tab) => tab.id !== id).at(-1)?.id ?? null
  }

  /** An agent's tab: its agent's menu, a link's less Open, then Close Tab once the agent is done. */
  function tabMenu(id: string): () => ContextMenuGroup[] {
    return () => {
      const agent = tabs.value.find((each) => each.id === id)
      if (!agent) {
        return []
      }
      return [
        ...agentMenu({ number: agent.number, running: agent.phase === 'running' }, { stop: () => actions.stop(id) }),
        [{ icon: X, label: t('subagents.closeTab'), disabled: agent.phase === 'running', run: () => close(id) }],
      ]
    }
  }

  const window = computed<OwnWindow>(() => {
    const running = agents().filter((agent) => isSubagentRunning(agent.phase))
    const working = running.some((agent) => subagentStatus(agent) === 'active')
    return {
      id: 'agents',
      icon: Bot,
      name: windowsText('names.agents'),
      count: running.length,
      used: agents().length > 0,
      dot: running.length === 0 ? undefined : working ? 'breathing' : 'steady',
      anchors: true,
      stillTabs: !liveTabs.value || replacing.value,
      tabs: tabs.value.map((agent) => ({
        id: agent.id,
        title: agentName(agent.name, agent.number),
        mark: { render: () => h(AgentMark, { run: agent, size: ICON_PX.markIn28 }) },
        closable: agent.phase !== 'running',
        menu: tabMenu(agent.id),
      })),
      current: activeId.value,
      // What acts on every agent.
      menu: () => may('stop') ? [[{ icon: CircleStop, label: t('subagents.stopAll'), disabled: running.length === 0, run: actions.stopAll }]] : [],
      select: (tab) => {
        activeId.value = tab
      },
      closeTab: close,
    }
  })
  return { activeId, window }
}
