<script setup lang="ts">
import { nextTick, reactive, ref } from 'vue'
import AssistantTextBlock from '@jush-agent/web-ui/agent/blocks/AssistantTextBlock.vue'
import SchedulesButton from '@jush-agent/web-ui/schedules/SchedulesButton.vue'
import Button from '@jush-agent/web-ui/ui/Button.vue'
import { useGalleryBoardState } from '../fixtures/board'
import { gallerySchedules, switched } from '../fixtures/schedules'
import GalleryOwnWindows from './GalleryOwnWindows.vue'

/**
 * The Task Board window opened from the taskbar's rightmost system button,
 * beside Agents, Running, Services, and Schedules. Controls simulate `jush
 * board` updates from the lead and subagents: live `elapsed` timers tick
 * together, `subagent` cells jump to that subagent's tab in Agents, and empty
 * and paused states keep the schema visible.
 */
const {
  agents,
  terminals,
  enabled,
  sort,
  board,
  simulateUpdate,
  addRow,
  clearRows,
  reset: resetBoard,
  abortAgent,
  abortAllAgents,
  abortTerminal,
} = useGalleryBoardState()
const schedules = reactive(gallerySchedules())
const windows = ref<InstanceType<typeof GalleryOwnWindows> | null>(null)

const createdAt = new Date(Date.now() - 45_000).toISOString()
const replyContent = `All workers are running in parallel. Track live status below or open the Task Board from the bottom-left taskbar:

<board />`

function reset(): void {
  resetBoard()
  void nextTick(() => windows.value?.show('board'))
}

function removeSchedule(id: string): void {
  const at = schedules.findIndex((schedule) => schedule.id === id)
  if (at >= 0) {
    schedules.splice(at, 1)
  }
}

function pauseSchedule(id: string, paused: boolean): void {
  const at = schedules.findIndex((schedule) => schedule.id === id)
  if (at >= 0) {
    schedules.splice(at, 1, switched(schedules[at]!, paused))
  }
}
</script>

<template>
  <div class="flex flex-col gap-3">
    <div class="flex flex-wrap gap-2">
      <Button variant="ghost" size="sm" :disabled="!enabled" @click="simulateUpdate">Simulate Agent Update</Button>
      <Button variant="ghost" size="sm" :disabled="!enabled" @click="addRow">Add Row</Button>
      <Button variant="ghost" size="sm" :disabled="!enabled" @click="clearRows">Empty Board</Button>
      <Button variant="ghost" size="sm" @click="enabled = !enabled">
        {{ enabled ? 'Pause Workflow' : 'Resume Workflow' }}
      </Button>
      <Button variant="ghost" size="sm" @click="reset">Reset</Button>
    </div>
    <div data-region class="gallery-frame h-[32rem] w-full overflow-hidden bg-surface">
      <GalleryOwnWindows
        ref="windows"
        :agents="agents"
        :terminals="terminals"
        :board="board"
        shows="board"
        @abort="abortAllAgents"
        @abort-agent="abortAgent"
        @abort-terminal="abortTerminal"
        @sort-board="(by) => (sort = by)"
      >
        <div class="flex h-full flex-col justify-end p-3">
          <AssistantTextBlock
            :content="replyContent"
            :created-at="createdAt"
          />
        </div>
        <template #system>
          <SchedulesButton :schedules="schedules" @pause="pauseSchedule" @delete="removeSchedule" />
        </template>
      </GalleryOwnWindows>
    </div>
  </div>
</template>
