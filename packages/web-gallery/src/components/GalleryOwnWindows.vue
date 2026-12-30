<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { WINDOW_SCOPE } from '@jush-ai/web-ui/ui/window-stack'
import { agentLinkWindow, findAgent, provideMessageAgents } from '@jush-ai/web-ui/agent/agent-links'
import SubagentHistoryMenu from '@jush-ai/web-ui/agent/SubagentHistoryMenu.vue'
import CommandHistoryMenu from '@jush-ai/web-ui/agent/CommandHistoryMenu.vue'
import SubagentPanel from '@jush-ai/web-ui/agent/SubagentPanel.vue'
import TerminalPanel from '@jush-ai/web-ui/agent/TerminalPanel.vue'
import { useAgentsWindow } from '@jush-ai/web-ui/agent/agents-window'
import { useCommandWindows } from '@jush-ai/web-ui/agent/command-windows'
import BoardPanel from '@jush-ai/web-ui/board/BoardPanel.vue'
import { provideMessageBoard } from '@jush-ai/web-ui/board/board-context'
import { useBoardWindow } from '@jush-ai/web-ui/board/board-window'
import type { BoardSort, ConversationBoard } from '@jush-ai/web-ui/board/types'
import type { TranscriptReveal } from '@jush-ai/web-ui/agent/history'
import type { RequestOutputReading } from '@jush-ai/conversation-client'
import type { SubagentRecord } from '@jush-ai/web-ui/agent/subagents'
import type { TerminalRecord } from '@jush-ai/web-ui/agent/terminals'
import type { SetTerminalService } from '@jush-ai/web-ui/agent/live-calls'
import { changeCommandKind } from '../product-would'
import type { SessionDevice } from '@jush-ai/web-ui/windows/device-tags'
import type { CostShown } from '@jush-ai/web-ui/agent/context-cost'
import SessionWindows from '@jush-ai/web-ui/windows/SessionWindows.vue'
import { useWindowStage } from '@jush-ai/web-ui/windows/stage'
import { useAgentContext } from '../agent-context'
import { GALLERY_DEVICE } from '../fixtures/devices'

/** The devices the specimens' conversation reaches: the gallery's own. */
const DEVICES: readonly SessionDevice[] = [{ id: GALLERY_DEVICE, name: 'alex-mbp', primary: true, offline: false }]

/**
 * The product's Agents, Running and Services windows over a specimen's
 * children and commands, with the taskbar and its system buttons, over what
 * the default slot holds, as the product's stand over the conversation.
 *
 * `open` and `activeId` are the Agents window's: a receipt or a link sets
 * them as the product's session does, and the window's own Close and tabs set
 * them back. `shows` opens Running or Services as the specimen comes. With
 * `fill`, a window that opens fills the area, for a specimen of the window
 * alone. An ended command among `terminals` that the page knows from the
 * conversation's list asks for its output (`readOutput`) as it first shows.
 * The conversation runs on the gallery's own device alone; a command on
 * another device tags each command's tab with its device.
 */
const props = withDefaults(defineProps<{
  agents?: readonly SubagentRecord[]
  terminals?: readonly TerminalRecord[]
  setTerminalService?: SetTerminalService
  board?: ConversationBoard | null
  reveal?: TranscriptReveal | null
  streamed?: boolean
  catchingUp?: (id: string) => boolean
  readLatest?: (id: string) => Promise<void>
  agentCost?: (id: string) => CostShown | null
  output?: (id: string) => RequestOutputReading | null
  shows?: 'running' | 'services' | 'board'
  fill?: boolean
}>(), { agents: () => [], terminals: () => [] })
const emit = defineEmits<{
  abort: []
  abortAgent: [id: string]
  abortTerminal: [id: string]
  sortBoard: [sort: BoardSort | null]
  readOutput: [id: string]
  revealed: []
}>()
const open = defineModel<boolean>('open', { default: false })
const activeId = defineModel<string | null>('activeId', { default: null })

defineSlots<{
  default?(): unknown
  /** The system area's menus after its buttons, such as Schedules. */
  system?(): unknown
}>()

const agentContext = useAgentContext()
const agentsWindow = useAgentsWindow(() => props.agents, {
  stop: (id) => emit('abortAgent', id),
  stopAll: () => emit('abort'),
})
const commandWindows = useCommandWindows(() => props.terminals, (id) => emit('abortTerminal', id), () => DEVICES, {
  setService: () => props.setTerminalService ?? changeCommandKind,
  focused: (id) => stage.state.focused === id && showing(id),
  show,
  remove: (id) => stage.remove(id),
})
const boardWindow = useBoardWindow(() => props.board)
const ownWindows = computed(() => [
  agentsWindow.window.value,
  ...commandWindows.windows.value,
  ...(boardWindow.value ? [boardWindow.value] : []),
])
watch(activeId, (id) => {
  agentsWindow.activeId.value = id
}, { immediate: true })
watch(agentsWindow.activeId, (id) => {
  activeId.value = id
})

const stage = useWindowStage()
const area = ref<InstanceType<typeof SessionWindows> | null>(null)
function showing(id: string): boolean {
  const placed = stage.find(id)
  return placed !== undefined && placed.placement !== 'minimized'
}
function show(id: string): void {
  area.value?.show(id)
}
defineExpose({ show })
// With `fill`, a window fills the area the first time it opens.
const seen = new Set<string>()
watch(() => stage.state.windows.map((window) => window.id), (ids) => {
  for (const id of ids.filter((each) => !seen.has(each))) {
    seen.add(id)
    if (props.fill && stage.find(id)?.placement !== 'minimized') {
      stage.maximize(id)
    }
  }
})
function follow(shown: boolean): void {
  if (shown && !showing('agents')) {
    show('agents')
  } else if (!shown) {
    stage.minimize('agents')
  }
}
onMounted(() => {
  if (props.shows) {
    show(props.shows)
  }
  follow(open.value)
})
watch(open, follow)
watch(() => showing('agents'), (shown) => {
  open.value = shown
})
watch(
  () => props.board,
  (board) => {
    if (!board && stage.find('board')) {
      stage.remove('board')
    }
  },
  { immediate: true },
)
provideMessageBoard(() => ({
  board: props.board ?? null,
  sort: (sort) => emit('sortBoard', sort),
  open: props.board ? () => show('board') : undefined,
}))
provideMessageAgents(() => ({
  find: (number, id) => findAgent(props.agents, number, id),
  open: (number, id) => {
    const next = agentLinkWindow(
      { open: showing('agents'), activeId: agentsWindow.activeId.value },
      props.agents,
      number,
      id,
    )
    if (!next) {
      return
    }
    if (next.open) {
      agentsWindow.activeId.value = next.activeId
      show('agents')
    } else if (stage.find('agents')) {
      stage.minimize('agents')
    }
  },
  stop: (id) => emit('abortAgent', id),
}))
</script>

<template>
  <SessionWindows
    ref="area"
    :stage="stage"
    :own="ownWindows"
    :bottom="0"
    v-bind="{ [WINDOW_SCOPE]: '' }"
  >
    <slot />
    <TerminalPanel :screens="commandWindows.screens.value" @read="(command) => emit('readOutput', command)" />
    <template #own="{ id }">
      <SubagentPanel
        v-if="id === 'agents'"
        v-model:active-id="agentsWindow.activeId.value"
        :on-screen="showing('agents')"
        :agents="agents"
        :terminals="terminals"
        :reveal="reveal"
        :streamed="streamed"
        :catching-up="catchingUp"
        :read-latest="readLatest"
        :agent-cost="agentCost"
        :output="output"
        @revealed="emit('revealed')"
        v-bind="agentContext.panel"
      />
      <BoardPanel
        v-else-if="id === 'board' && board"
        :board="board"
        @sort="(sort) => emit('sortBoard', sort)"
      />
      <div
        v-else
        :ref="commandWindows.targets[id === 'running' ? 'command' : 'service']"
        class="h-full min-h-0"
      />
    </template>
    <template #trailing="{ id }">
      <SubagentHistoryMenu
        v-if="id === 'agents'"
        :agents="agents"
        :active-id="agentsWindow.activeId.value"
        @select="(agent) => (agentsWindow.activeId.value = agent)"
      />
      <CommandHistoryMenu
        v-else-if="id === 'running' || id === 'services'"
        :kind="id === 'running' ? 'command' : 'service'"
        :terminals="commandWindows.ended(id === 'running' ? 'command' : 'service')"
        :active-id="commandWindows.shown(id === 'running' ? 'command' : 'service')"
        @select="(command) => commandWindows.pick(id === 'running' ? 'command' : 'service', command)"
      />
    </template>
    <template #system>
      <slot name="system" />
    </template>
  </SessionWindows>
</template>
