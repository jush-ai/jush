<script setup lang="ts">
import { computed, ref } from 'vue'
import { ArrowUp } from '@lucide/vue'
import { IconButton, ScrollArea, TextInput, Tooltip, useFollowEnd, usePage } from '@jush-ai/plugin-sdk'
import type { TaskSession } from './session'
import type { Speaker } from '../generated/plugin'
import { t } from '../locales/text'

/**
 * What was written in a task, the newest in sight, and the field that tells
 * Skydive something. A task that stopped goes on with what it is told. Beside
 * the picture it has the tab's height; below it, a height of its own.
 */
const props = defineProps<{
  id: string
  session: TaskSession
}>()

const { errors } = usePage()
const task = computed(() => props.session.state.task)
const lines = computed(() => task.value?.lines ?? [])

const TONES: Record<Speaker, string> = { agent: 'text-fg-subtle', user: 'text-fg-subtle', skydive: 'text-on-accent' }

const area = ref<InstanceType<typeof ScrollArea>>()
const written = ref<HTMLElement>()
useFollowEnd(computed(() => area.value?.el), written, () => true)

const message = ref('')
const sending = ref(false)
const ready = computed(() => message.value.trim() !== '' && !sending.value && !props.session.state.gone)

async function send(): Promise<void> {
  if (!ready.value) {
    return
  }
  const text = message.value.trim()
  message.value = ''
  sending.value = true
  try {
    await props.session.api.send(props.id, text)
  } catch (error) {
    // It comes back, to send again, in front of what was written since.
    message.value = `${text} ${message.value}`.trim()
    errors.report(t('failures.send'), error)
  } finally {
    sending.value = false
  }
}
</script>

<template>
  <div class="flex flex-none flex-col border-t border-line @2xl:min-h-0 @2xl:border-l @2xl:border-t-0">
    <ScrollArea ref="area" class="h-36 @2xl:h-auto @2xl:min-h-0 @2xl:flex-1" viewport-class="px-3 py-2">
      <div ref="written" class="flex flex-col gap-2 text-chrome leading-5">
        <div v-for="(line, index) in lines" :key="index">
          <div class="text-detail" :class="TONES[line.by]">{{ t(`speakers.${line.by}`) }}</div>
          <div class="whitespace-pre-wrap break-words text-fg">{{ line.text }}</div>
        </div>
        <div v-if="task?.failure" role="alert">
          <div class="text-detail text-on-danger">{{ t('state.failed') }}</div>
          <!-- The device's words, which follow a colon where the agent reads them. -->
          <div class="whitespace-pre-wrap break-words text-fg first-letter:uppercase">{{ task.failure }}</div>
        </div>
      </div>
    </ScrollArea>
    <form class="m-2 mt-0 flex items-center gap-1 rounded-[18px] bg-surface-raised py-1 pl-3 pr-1 ring-1 ring-line focus-within:ring-line-focus" @submit.prevent="send">
      <TextInput v-model="message" bare class="min-w-0 flex-1" :placeholder="t('message')" :aria-label="t('message')" />
      <Tooltip :content="t('send')">
        <IconButton :icon="ArrowUp" type="submit" circle :variant="ready ? 'accent' : 'ghost'" :disabled="!ready" :aria-label="t('send')" @mousedown.prevent />
      </Tooltip>
    </form>
  </div>
</template>
