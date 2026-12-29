<script setup lang="ts">
import { computed, ref } from 'vue'
import ChatSession from '@jush-agent/web-ui/agent/ChatSession.vue'
import type { PoolAgentView } from '@jush-agent/web-ui/agent/agent-links'
import type { BoardSort, ConversationBoard } from '@jush-agent/web-ui/board/types'
import { useMessageFiles } from '@jush-agent/web-ui/markdown/message-files'
import DeviceMenu from '@jush-agent/web-ui/targets/DeviceMenu.vue'
import type { MenuDevice } from '@jush-agent/web-ui/targets/types'
import type { Block } from '@jush-agent/protocol'
import { demoModel, inRequests } from '../fixtures/blocks'
import { GALLERY_MARKS } from '../fixtures/device-marks'
import { PROJECT_ROOT } from '../fixtures/project'
import { GALLERY_BOARD_COLUMNS, galleryBoardRows } from '../fixtures/board'
import { ago } from '../fixtures/time'
import { useTurnFlow } from '../turn-flow'
import { productWould } from '../product-would'
import GalleryComposer from './GalleryComposer.vue'

const DEVICE: MenuDevice = { id: 'alex-mbp', name: 'alex-mbp', state: 'online', kind: 'device', mark: GALLERY_MARKS.mac }

const poolAgents = ref<PoolAgentView[]>([
  {
    number: 1,
    conversationId: 'pool-worker-1',
    title: 'Update cookie parser',
    profile: 'implementer',
    round: 1,
    running: true,
    working: true,
    startedAt: ago(142_000),
  },
  {
    number: 2,
    conversationId: 'pool-worker-2',
    title: 'Verify logout redirect',
    profile: 'reviewer',
    round: 1,
    running: true,
    working: false,
    startedAt: ago(64_000),
  },
  {
    number: 4,
    conversationId: 'pool-worker-4',
    title: 'Refresh test helper docs',
    profile: 'implementer',
    running: false,
    working: false,
    outcome: 'completed',
    startedAt: ago(302_000),
    endedAt: ago(210_000),
  },
  {
    number: 6,
    conversationId: 'pool-worker-6',
    title: 'Start OAuth fixture server',
    profile: 'tester',
    round: 1,
    running: true,
    working: true,
    startedAt: ago(95_000),
  },
])

const sort = ref<BoardSort | null>(null)
const board = computed<ConversationBoard>(() => ({
  enabled: true,
  title: 'Project Board',
  columns: GALLERY_BOARD_COLUMNS,
  rows: galleryBoardRows(),
  sort: sort.value ?? undefined,
}))

const blocks: Block[] = inRequests([
  {
    type: 'user',
    id: 'pool-b1',
    turnId: 'pool-turn-1',
    createdAt: ago(150_000),
    model: demoModel,
    content: [{ type: 'text', text: 'Coordinate the parallel fixes and update the shared project board.' }],
    preamble: null,
  },
  {
    type: 'text',
    id: 'pool-b2',
    createdAt: ago(140_000),
    endedAt: ago(138_000),
    model: demoModel,
    text:
      'Spawned project pool workers [Cookie parser](agent:1) and [Logout review](agent:2). Notice there is no taskbar Agents window in pool mode—clicking any agent link or Board row opens that worker’s conversation directly:\n\n<board />',
  },
])

const flow = useTurnFlow({
  id: 'pool-worker-4',
  title: 'Refresh test helper docs',
  cwd: PROJECT_ROOT,
  blocks,
})
const session = flow.state
const messageFiles = useMessageFiles()

function stopWorker(conversationId: string, round: number): void {
  const target = poolAgents.value.find((agent) => agent.conversationId === conversationId && agent.round === round)
  if (!target) return
  target.running = false
  target.working = false
  target.outcome = 'aborted'
  target.endedAt = new Date().toISOString()
  productWould(`Stop Pool Worker #${target.number}`)
}
</script>

<template>
  <div data-region class="gallery-frame flex h-[34rem] w-full overflow-hidden bg-surface">
    <ChatSession
      :conversation="session"
      :files="messageFiles()"
      :board="board"
      :pool-mode="true"
      :pool-member="{ projectId: 'p-aurora', workflowId: 'build-pool', number: 4, round: 1, profile: 'implementer' }"
      :pool-agents="poolAgents"
      :listed="{ pinned: false }"
      has-provider
      @show-subagent="() => {}"
      @open-conversation="(at) => productWould(`Open Pool Worker Conversation ${at.conversationId}`)"
      @abort-pool-worker="stopWorker"
      @sort-board="(by) => (sort = by)"
      @find-pool-worker="() => {}"
      @rename="session.title = $event"
      @save-scroll="(_id, state) => (session.scroll = state)"
      @retry="flow.resume()"
    >
      <template #place>
        <DeviceMenu
          :primary-device="DEVICE"
          conversation-id="pool-worker-4"
          :attached-devices="[]"
          :devices="[]"
          @choose="productWould('Move the Conversation')"
          @detach="productWould('Detach the device')"
          @connect="productWould('Add Device')"
        />
      </template>
      <template #composer>
        <GalleryComposer
          :running="session.phase === 'running' || flow.startingTurn.value"
          :flow="flow"
          @send="flow.turn"
          @steer="flow.steer"
          @queue="flow.queue"
          @stop="flow.stop"
          @compact="flow.compact"
        />
      </template>
    </ChatSession>
  </div>
</template>
