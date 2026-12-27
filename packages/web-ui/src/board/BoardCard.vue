<script setup lang="ts">
import { computed } from 'vue'
import { ArrowUpRight, SquareKanban } from '@lucide/vue'
import IconButton from '../ui/IconButton.vue'
import Tooltip from '../ui/Tooltip.vue'
import { ICON_PX } from '../ui/icon-metrics'
import { KEEPS_WINDOWS } from '../ui/window-stack'
import BoardPanel from './BoardPanel.vue'
import { useMessageBoard } from './board-context'
import { t } from './locales/text'

/**
 * A live Task Board card embedded directly in an assistant reply via `<board />`.
 *
 * Reuses `BoardPanel` as the single table renderer so sorting, live `elapsed`
 * timers, clickable `subagent` links, and cell context menus behave identically
 * to the Task Board window. When the conversation has no board (or on a shared
 * read-only page), shows a quiet unavailable card instead of raw HTML.
 */
const readBoard = useMessageBoard()

const context = computed(() => readBoard())
const board = computed(() => context.value?.board ?? null)
const title = computed(() => board.value?.title ?? t('name'))

function openWindow(): void {
  context.value?.open?.()
}
</script>

<template>
  <div
    class="overflow-hidden rounded-xl border border-line bg-surface select-none"
    data-board-card-body
  >
    <div class="flex h-9 items-center gap-1.5 border-b border-line-subtle ps-3 pe-1.5">
      <SquareKanban :size="ICON_PX.in28" class="shrink-0 text-fg-muted" aria-hidden="true" />
      <span class="min-w-0 flex-1 truncate text-detail font-medium text-fg-muted">{{ title }}</span>
      <Tooltip v-if="board && context?.open" :content="t('openWindow')">
        <IconButton
          :icon="ArrowUpRight"
          size="sm"
          variant="ghost"
          :aria-label="t('openWindow')"
          v-bind="{ [KEEPS_WINDOWS]: '' }"
          @click="openWindow"
        />
      </Tooltip>
    </div>
    <BoardPanel v-if="board" :board="board" embedded @sort="(sort) => context?.sort(sort)" />
    <div v-else class="px-4 py-5 text-center text-detail text-fg-subtle">
      {{ t('unavailable') }}
    </div>
  </div>
</template>
