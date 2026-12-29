<script setup lang="ts">
import AssistantTextBlock from '@jush-agent/web-ui/agent/blocks/AssistantTextBlock.vue'
import Button from '@jush-agent/web-ui/ui/Button.vue'
import { useGalleryBoardState } from '../fixtures/board'
import GalleryOwnWindows from './GalleryOwnWindows.vue'

/**
 * A Task Board embedded directly inside an assistant reply via `<board />`.
 * The card shares the same live board state as the Task Board window: timers
 * tick, columns sort, `subagent` cells open Agents, and the header action opens
 * the full Task Board window.
 */
const {
  agents,
  terminals,
  enabled,
  sort,
  board,
  simulateUpdate,
  clearRows,
  reset,
  abortAgent,
  abortAllAgents,
  abortTerminal,
} = useGalleryBoardState()

const createdAt = new Date(Date.now() - 30_000).toISOString()
const replyContent = `Workers are running in parallel. Live progress updates directly in this reply:

<board />

Click any subagent cell to inspect its live transcript, or use the top-right button to pop out the full window.`
</script>

<template>
  <div class="flex flex-col gap-3">
    <div class="flex flex-wrap gap-2">
      <Button variant="ghost" size="sm" :disabled="!enabled" @click="simulateUpdate">Simulate Agent Update</Button>
      <Button variant="ghost" size="sm" :disabled="!enabled" @click="clearRows">Empty Board</Button>
      <Button variant="ghost" size="sm" @click="enabled = !enabled">
        {{ enabled ? 'Pause Workflow' : 'Resume Workflow' }}
      </Button>
      <Button variant="ghost" size="sm" @click="reset">Reset</Button>
    </div>
    <div data-region class="gallery-frame h-[34rem] w-full overflow-hidden bg-surface">
      <GalleryOwnWindows
        :agents="agents"
        :terminals="terminals"
        :board="board"
        @abort="abortAllAgents"
        @abort-agent="abortAgent"
        @abort-terminal="abortTerminal"
        @sort-board="(by) => (sort = by)"
      >
        <div class="flex h-full flex-col justify-center px-6 py-4">
          <div class="mx-auto w-full max-w-[46rem]">
            <AssistantTextBlock :content="replyContent" :created-at="createdAt" />
          </div>
        </div>
      </GalleryOwnWindows>
    </div>
  </div>
</template>
