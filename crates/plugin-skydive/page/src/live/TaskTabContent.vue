<script setup lang="ts">
import { computed } from 'vue'
import { Button, StatusDot, clock, useElapsedTime, usePage } from '@jush-agent/plugin-sdk'
import TaskPicture from './TaskPicture.vue'
import TaskTexts from './TaskTexts.vue'
import type { TaskSession } from './session'
import type { TaskState } from '../generated/plugin'
import { t } from '../locales/text'

/**
 * A task's tab: how it goes and for how long, the picture Skydive gets, what
 * was written, and the field that tells Skydive something. Every part keeps
 * its room in every state of the task.
 *
 * The texts stand beside the picture where the tab has the width for both, and
 * below it where it has not. The tab's width alone decides, never the
 * picture's shape: a phone turned during a task would move every part.
 */
const props = defineProps<{
  id: string
  session: TaskSession
  shown: boolean
}>()

const { errors } = usePage()
const task = computed(() => props.session.state.task)
const working = computed(() => task.value?.state === 'working')

/** The last connection's time, on this page's clock. */
const elapsed = useElapsedTime(
  () => (task.value ? task.value.startedAt + props.session.state.ahead : Number.NaN),
  () => working.value,
  () => (task.value?.endedAt === undefined ? null : task.value.endedAt + props.session.state.ahead),
)

const TONES = { working: 'accent', stopped: 'muted', failed: 'danger' } as const satisfies Record<TaskState, string>

async function stop(): Promise<void> {
  try {
    await props.session.api.stop(props.id)
  } catch (error) {
    errors.report(t('failures.stop'), error)
  }
}
</script>

<template>
  <div class="@container flex min-h-0 flex-1 flex-col">
    <div class="flex min-h-0 flex-1 flex-col @2xl:grid @2xl:grid-cols-[minmax(0,1fr)_20rem] @2xl:grid-rows-[auto_minmax(0,1fr)]">
      <div class="flex h-10 flex-none items-center gap-2 border-b border-line pl-3 pr-2 text-chrome @2xl:col-start-2 @2xl:row-start-1 @2xl:border-l">
        <template v-if="task">
          <StatusDot :tone="TONES[task.state]" :breathing="working" />
          <span role="status" class="text-fg">{{ t(`state.${task.state}`) }}</span>
          <span v-if="elapsed !== null" class="tabular-nums text-fg-subtle">{{ clock(Math.floor(elapsed / 1000)) }}</span>
        </template>
        <Button size="sm" class="ml-auto" :class="{ invisible: !working }" @click="stop">{{ t('stop') }}</Button>
      </div>
      <TaskPicture :session="session" :shown="shown" class="@2xl:col-start-1 @2xl:row-span-2 @2xl:row-start-1" />
      <TaskTexts :id="id" :session="session" class="@2xl:col-start-2 @2xl:row-start-2" />
    </div>
  </div>
</template>
