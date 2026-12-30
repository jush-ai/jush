<script setup lang="ts">
import { computed, ref } from 'vue'
import Button from '@jush-ai/web-ui/ui/Button.vue'
import { workSubagent } from '../fixtures/subagents'
import ChatSession from '@jush-ai/web-ui/agent/ChatSession.vue'
import type { PoolAgentView } from '@jush-ai/web-ui/agent/agent-links'
import type { BoardSort, ConversationBoard } from '@jush-ai/web-ui/board/types'
import { useMessageFiles } from '@jush-ai/web-ui/markdown/message-files'
import DeviceMenu from '@jush-ai/web-ui/targets/DeviceMenu.vue'
import type { MenuDevice } from '@jush-ai/web-ui/targets/types'
import type { Block } from '@jush-ai/protocol'
import { demoModel, inRequests } from '../fixtures/blocks'
import { GALLERY_MARKS } from '../fixtures/device-marks'
import { PROJECT_ROOT } from '../fixtures/project'
import { GALLERY_BOARD_COLUMNS, galleryBoardRows } from '../fixtures/board'
import { ago } from '../fixtures/time'
import { useTurnFlow } from '../turn-flow'
import { productWould } from '../product-would'
import GalleryComposer from './GalleryComposer.vue'

const DEVICE: MenuDevice = { id: 'alex-mbp', name: 'alex-mbp', state: 'online', kind: 'device', mark: GALLERY_MARKS.mac }

const available = {
  ...workSubagent(),
  id: '3a82550f-a126-4b5a-8578-ee3075ef3f55',
  parent: 'pool-worker-4',
  phase: 'available' as const,
  round: undefined,
  startedAt: undefined,
  sessionPhase: 'idle' as const,
  contextUsage: null,
}
const role = ref<'private' | 'shared' | 'independent'>('private')
const workers = ref<PoolAgentView[]>([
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

const poolAgents = computed<PoolAgentView[]>(() => role.value === 'shared'
  ? [...workers.value, {
      number: available.number,
      conversationId: available.id,
      title: available.name,
      profile: 'research',
      running: false,
      working: false,
    }]
  : workers.value)
const sort = ref<BoardSort | null>(null)
const board = computed<ConversationBoard>(() => ({
  enabled: true,
  title: 'Project Board',
  columns: GALLERY_BOARD_COLUMNS,
  rows: [{
    key: 'suite-paths',
    updatedAt: ago(45_000),
    cells: {
      agent: { type: 'subagent', number: available.number, conversationId: available.id },
      item: { type: 'string', value: 'Review the old test paths' },
    },
  }, ...galleryBoardRows()],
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
      `The [cookie parser](agent:1) and [logout review](agent:2) are underway. I also added the [test path review](agent:${available.id}) to the board.\n\n<board />`,
  },
])

const flow = useTurnFlow({
  id: 'pool-worker-4',
  title: 'Refresh test helper docs',
  cwd: PROJECT_ROOT,
  subagents: [available],
  blocks,
})
const session = flow.state
const messageFiles = useMessageFiles()

function move(next: typeof role.value): void {
  role.value = next
  session.subagents = next === 'private' ? [available] : []
}

function openConversation(id: string): void {
  const worker = poolAgents.value.find((candidate) => candidate.conversationId === id)
  productWould(worker ? `Open Pool Worker “${worker.title}”` : `Open Conversation “${available.name}”`)
}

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
  <div class="mb-3 flex flex-wrap gap-2">
    <Button size="sm" variant="ghost" :disabled="role === 'private'" @click="move('private')">Make Private</Button>
    <Button size="sm" variant="ghost" :disabled="role === 'shared'" @click="move('shared')">Move to Worker Pool</Button>
    <Button size="sm" variant="ghost" :disabled="role === 'independent'" @click="move('independent')">Make Independent</Button>
  </div>
  <div data-region class="gallery-frame flex h-[34rem] w-full overflow-hidden bg-surface">
    <ChatSession
      :conversation="session"
      :files="messageFiles()"
      :board="board"
      :pool-mode="true"
      :pool-member="{ projectId: 'p-aurora', workflowId: 'build-pool', number: 4, round: 1, profile: 'implementer' }"
      :pool-agents="poolAgents"
      :linked-title="(id) => id === available.id ? available.name : undefined"
      :listed="{ pinned: false }"
      has-provider
      @show-subagent="() => {}"
      @open-conversation="(at) => openConversation(at.conversationId)"
      @abort-subagent="flow.abortSubagent"
      @abort-subagents="flow.abortSubagents"
      @abort-pool-worker="stopWorker"
      @sort-board="(by) => (sort = by)"
      @find-pool-worker="(number) => productWould(`Look Up Worker #${number}`)"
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
