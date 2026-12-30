<script setup lang="ts">
import { formatAge, formatMoment, ScrollArea, Tooltip, TruncatedText } from '@jush-ai/plugin-sdk'
import { useNow } from '@vueuse/core'
import { t } from './locales/text'
import type { SkillVersion } from './types'

/**
 * The versions of a saved skill, newest first, drawn as the Changes window
 * draws a branch's commits (`packages/web-ui/src/files/CommitList.vue`).
 *
 * - Each is one row: its number, its note, and how long ago it was saved.
 * - A row's tooltip holds the whole note, who saved it and when.
 * - A click selects a row, as the arrows do on the row after or before.
 */
const props = defineProps<{
  versions: readonly SkillVersion[]
  /** The number of the row selected. */
  selected: number | null
}>()

const emit = defineEmits<{ select: [number: number] }>()

const now = useNow({ interval: 60_000 })

function step(by: 1 | -1): void {
  const at = props.versions.findIndex((version) => version.number === props.selected)
  const next = props.versions[Math.min(props.versions.length - 1, Math.max(0, at + by))]
  if (next && next.number !== props.selected) {
    emit('select', next.number)
  }
}

function onKeydown(event: KeyboardEvent): void {
  if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
    event.preventDefault()
    step(event.key === 'ArrowDown' ? 1 : -1)
  }
}
</script>

<template>
  <ScrollArea class="h-full min-h-0 bg-surface-editor" viewport-class="p-1">
    <div
      role="listbox"
      :aria-label="t('history.versions')"
      tabindex="0"
      class="flex min-h-full flex-col gap-px outline-none"
      @keydown="onKeydown"
    >
      <Tooltip
        v-for="version in versions"
        :key="version.number"
        placement="left"
        class="block"
      >
        <div
          role="option"
          :aria-selected="selected === version.number"
          class="flex h-7 shrink-0 cursor-default select-none items-center gap-2 rounded-md px-2 text-chrome transition-colors duration-200 ease-out phone:h-11 phone:text-[16px]"
          :class="selected === version.number ? 'bg-active text-fg-emphasis' : 'text-fg-body hover:bg-hover'"
          @click="emit('select', version.number)"
        >
          <span class="shrink-0 tabular-nums text-fg-subtle">{{ version.number }}</span>
          <TruncatedText class="min-w-0 flex-1" :text="version.note" />
          <span class="shrink-0 text-fg-subtle">{{ formatAge(version.savedAt, now) }}</span>
        </div>
        <template #overlay>
          <div class="flex max-w-96 flex-col gap-1.5">
            <div class="whitespace-pre-wrap break-words">{{ version.note }}</div>
            <div class="text-fg-subtle">{{ t(`history.by.${version.by}`) }} · {{ formatMoment(version.savedAt) }}</div>
          </div>
        </template>
      </Tooltip>
    </div>
  </ScrollArea>
</template>
