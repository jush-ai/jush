<script setup lang="ts">
import { computed, ref } from 'vue'
import AppSidebar from '@jush-ai/web-ui/sidebar/AppSidebar.vue'
import PoolSwitchDialog from '@jush-ai/web-ui/sidebar/PoolSwitchDialog.vue'
import type { SidebarConversation, SidebarPoolHistoryEntry, SidebarProject } from '@jush-ai/web-ui/sidebar/types'
import { appOverlayStore } from '@jush-ai/web-ui/overlay/appOverlay'
import Button from '@jush-ai/web-ui/ui/Button.vue'
import { GALLERY_MARKS } from '../fixtures/device-marks'
import { demoAccount } from '../sidebar/sidebar-data'
import { ago } from '../fixtures/time'
import { productWould } from '../product-would'

const PROJECT_ID = 'p-aurora'
const WORKFLOW_ID = 'build-pool'
const projectDevice = { kind: 'paired', name: 'alex-mbp', state: 'online', mark: GALLERY_MARKS.mac } as const

function workerTarget(number: number): Pick<SidebarConversation, 'projectId' | 'device'> {
  switch (number % 3) {
    case 0: return { projectId: null, device: { kind: 'cloud' } }
    case 1: return {
      projectId: null,
      device: { kind: 'paired', name: 'build-box', state: 'online', mark: GALLERY_MARKS.ubuntu },
    }
    default: return { projectId: PROJECT_ID, device: projectDevice }
  }
}

function initialConversations(): SidebarConversation[] {
  return [
    {
      id: 'pool-top-coord',
      title: 'Feature coordinator',
      updatedAt: ago(120_000),
      status: 'idle',
      projectId: PROJECT_ID,
      pinned: true,
      unread: null,
    },
    {
      id: 'pool-top-release',
      title: 'Release checklist',
      updatedAt: ago(600_000),
      status: 'idle',
      projectId: PROJECT_ID,
      pinned: false,
      unread: null,
    },
    {
      id: 'pool-w-6',
      title: 'Check texture imports',
      updatedAt: ago(40_000),
      status: 'idle',
      ...workerTarget(6),
      pinned: false,
      unread: null,
      pool: { projectId: PROJECT_ID, workflowId: WORKFLOW_ID, number: 6, profile: 'tester' },
    },
    {
      id: 'pool-w-5',
      title: 'Refactor shader cache keys',
      updatedAt: ago(25_000),
      status: 'active',
      ...workerTarget(5),
      pinned: false,
      unread: null,
      pool: {
        round: 1,
        projectId: PROJECT_ID,
        workflowId: WORKFLOW_ID,
        number: 5,
        profile: 'implementer',
      },
    },
    {
      id: 'pool-w-4',
      title: 'Audit frame allocator bounds',
      updatedAt: ago(55_000),
      status: 'awaiting_commands',
      ...workerTarget(4),
      pinned: false,
      unread: null,
      pool: {
        round: 1,
        projectId: PROJECT_ID,
        workflowId: WORKFLOW_ID,
        number: 4,
        profile: 'reviewer',
      },
    },
  ]
}

function initialHistory(): SidebarPoolHistoryEntry[] {
  return [
    {
      conversationId: 'pool-w-3',
      number: 3,
      title: 'Fix frame pacing regression',
      profile: 'implementer',
      startedAt: ago(540_000),
      endedAt: ago(380_000),
      outcome: 'completed',
    },
    {
      conversationId: 'pool-w-2',
      number: 2,
      title: 'Run Vulkan validation sweep',
      profile: 'reviewer',
      startedAt: ago(900_000),
      endedAt: ago(790_000),
      outcome: 'error',
      error: 'Validation layer exited with status 1',
    },
    {
      conversationId: 'pool-w-1',
      number: 1,
      title: 'Benchmark texture upload queue',
      profile: 'implementer',
      startedAt: ago(1_400_000),
      endedAt: ago(1_240_000),
      outcome: 'aborted',
    },
  ]
}

const poolEnabled = ref(true)
const nextWorker = ref(7)
const conversations = ref<SidebarConversation[]>(initialConversations())
const history = ref<SidebarPoolHistoryEntry[]>(initialHistory())
const activeId = ref<string | null>('pool-top-coord')
const openedFinished = ref<SidebarConversation | null>(null)
const leaveOpen = ref(false)

const runningWorkers = computed(() =>
  conversations.value.filter((item) => item.pool?.round !== undefined && !item.pool.endedAt),
)

const projects = computed<SidebarProject[]>(() => [
  {
    id: PROJECT_ID,
    name: 'aurora-engine',
    path: '/Users/alex/Projects/aurora-engine',
    targetKind: 'device',
    device: projectDevice,
    savedScope: 'conversation',
    savedCount: 0,
    ...(poolEnabled.value
      ? {
          pool: {
            workflowId: WORKFLOW_ID,
            workflowName: 'Build Pool',
            runningCount: runningWorkers.value.length,
            working: runningWorkers.value.some((item) => item.status === 'active'),
            historyCount: history.value.length,
          },
        }
      : {}),
  },
])

const shownConversations = computed<SidebarConversation[]>(() => {
  if (openedFinished.value && activeId.value === openedFinished.value.id) {
    return [...conversations.value, openedFinished.value]
  }
  return conversations.value
})

function selectConversation(id: string): void {
  const inHistory = history.value.find((entry) => entry.conversationId === id)
  if (inHistory && !conversations.value.some((item) => item.id === id)) {
    openedFinished.value = {
      id: inHistory.conversationId,
      title: inHistory.title,
      updatedAt: inHistory.endedAt,
      status: 'idle',
      ...workerTarget(inHistory.number),
      pinned: false,
      unread: null,
      pool: {
        round: 1,
        projectId: PROJECT_ID,
        workflowId: WORKFLOW_ID,
        number: inHistory.number,
        profile: inHistory.profile,
        endedAt: inHistory.endedAt,
        outcome: inHistory.outcome,
        error: inHistory.error,
      },
    }
  } else if (openedFinished.value && openedFinished.value.id !== id) {
    openedFinished.value = null
  }
  activeId.value = id
}

function spawnWorker(): void {
  if (!poolEnabled.value) {
    poolEnabled.value = true
  }
  const num = nextWorker.value++
  const profiles = ['implementer', 'reviewer', 'tester'] as const
  const titles = ['Optimize shadow cascade split', 'Verify shader reflection tests', 'Check asset pack checksums'] as const
  conversations.value = [
    ...conversations.value,
    {
      id: `pool-w-${num}`,
      title: titles[num % titles.length]!,
      updatedAt: new Date().toISOString(),
      status: 'active',
      ...workerTarget(num),
      pinned: false,
      unread: null,
      pool: {
        round: 1,
        projectId: PROJECT_ID,
        workflowId: WORKFLOW_ID,
        number: num,
        profile: profiles[num % profiles.length],
      },
    },
  ]
}

function finishWorker(id: string, outcome: 'completed' | 'aborted' = 'completed', round?: number): void {
  if (round !== undefined && conversations.value.find((row) => row.id === id)?.pool?.round !== round) return
  const target = conversations.value.find((item) => item.id === id && item.pool)
  if (target?.pool?.round === undefined) return
  const endedAt = new Date().toISOString()
  const finishedEntry: SidebarPoolHistoryEntry = {
    conversationId: target.id,
    number: target.pool.number,
    title: target.title ?? `Worker #${target.pool.number}`,
    profile: target.pool.profile,
    startedAt: target.updatedAt,
    endedAt,
    outcome,
  }
  history.value = [finishedEntry, ...history.value]
  conversations.value = conversations.value.filter((item) => item.id !== id)
  if (activeId.value === id) {
    openedFinished.value = {
      ...target,
      status: 'idle',
      pool: { ...target.pool, endedAt, outcome },
    }
  }
}

function finishFirstRunning(): void {
  const first = runningWorkers.value[0]
  if (first) {
    finishWorker(first.id, 'completed')
  }
}

function stopAll(): void {
  for (const worker of [...runningWorkers.value]) {
    finishWorker(worker.id, 'aborted')
  }
}

function confirmLeave(): void {
  stopAll()
  conversations.value = conversations.value.map((item) => item.pool ? { ...item, pool: undefined } : item)
  openedFinished.value = null
  poolEnabled.value = false
  leaveOpen.value = false
  productWould('Leave Worker Pool Mode and Restore Previous Workflows')
}

async function loadHistory(): Promise<SidebarPoolHistoryEntry[]> {
  return history.value
}

function reset(): void {
  poolEnabled.value = true
  nextWorker.value = 7
  conversations.value = initialConversations()
  history.value = initialHistory()
  openedFinished.value = null
  activeId.value = 'pool-top-coord'
  leaveOpen.value = false
}
</script>

<template>
  <div class="flex flex-col gap-3">
    <div class="flex flex-wrap gap-2">
      <Button variant="ghost" size="sm" @click="spawnWorker">Spawn Worker</Button>
      <Button variant="ghost" size="sm" :disabled="runningWorkers.length === 0" @click="finishFirstRunning">Finish One Worker</Button>
      <Button v-if="!poolEnabled" variant="ghost" size="sm" @click="poolEnabled = true">Re-enable Pool</Button>
      <Button variant="ghost" size="sm" @click="reset">Reset</Button>
    </div>
    <div class="gallery-frame flex h-[28rem] w-fit overflow-hidden">
      <AppSidebar
        :account="demoAccount"
        :projects="projects"
        :conversations="shownConversations"
        :active-id="activeId"
        :load-pool-history="loadHistory"
        @select="selectConversation"
        @glance="selectConversation"
        @create="(projectId) => productWould(projectId ? 'Start a New Conversation in aurora-engine' : 'Start a New Conversation')"
        @search="productWould('Open the Search Window')"
        @add-project="productWould('Add a Project')"
        @rename="(id, title) => { const item = conversations.find((c) => c.id === id); if (item) item.title = title }"
        @pin="(ids, pinned) => conversations.forEach((c) => { if (ids.includes(c.id)) c.pinned = pinned })"
        @archive="(ids) => { conversations = conversations.filter((c) => !ids.includes(c.id)) }"
        @delete="(ids) => { conversations = conversations.filter((c) => !ids.includes(c.id)); if (openedFinished && ids.includes(openedFinished.id)) openedFinished = null }"
        @stop-pool-worker="(_projectId, id, round) => finishWorker(id, 'aborted', round)"
        @stop-all-pool="stopAll"
        @leave-pool="leaveOpen = true"
        @open-settings="productWould('Open Settings')"
        @hand-off="productWould('Hand Off to Another Device')"
        @sign-out="productWould('Sign Out')"
      />
    </div>
    <PoolSwitchDialog
      :is-open="leaveOpen"
      :overlay-store="appOverlayStore"
      mode="leave"
      project-name="aurora-engine"
      current-workflow-name="Build Pool"
      :running-pool-count="runningWorkers.length"
      @close="leaveOpen = false"
      @confirm="confirmLeave"
    />
  </div>
</template>
