<script setup lang="ts">
import { ChevronDown } from '@lucide/vue'
import { ICON_PX } from '@jush-agent/web-ui/ui/icon-metrics'
import { usePhone } from '@jush-agent/web-ui/ui/phone'
import ConversationDot from './ConversationDot.vue'
import type { DotSource } from './conversation-dot'
import { t } from './locales/text'

/**
 * Show *N* More, which ends a list Recent Activity cut to its latest day
 * (`recentShown`): a row as tall as a conversation's, its chevron where a row's
 * dot stands and its words where a title does, in the faint color of what is
 * not a conversation, as T3 Code's Show more is.
 *
 * - `count` is what a click adds, the next day's conversations, so the row says
 *   what it does.
 * - While a conversation it hides has news, the row carries that dot after its
 *   words (`groupDot`), as a folded project's row does.
 */
defineProps<{
  count: number
  dot: DotSource | null
  /** The keyboard cursor is here. */
  focused: boolean
}>()

const emit = defineEmits<{
  click: []
}>()

const phone = usePhone()
</script>

<template>
  <div
    class="flex h-7 cursor-default select-none items-center gap-2 rounded-md pl-2.5 pr-1.5 text-chrome text-fg-muted transition-colors duration-200 ease-out hover:bg-hover hover:text-fg phone:h-11 phone:gap-3 phone:rounded-lg phone:pl-3 phone:pr-0.5 phone:text-[16px]"
    :class="focused ? 'focus-ring-shown' : ''"
    role="button"
    @click="emit('click')"
  >
    <span class="flex size-3.5 shrink-0 items-center justify-center phone:size-4">
      <ChevronDown :size="phone ? ICON_PX.in32 : ICON_PX.in24" />
    </span>
    <span class="flex min-w-0 items-center gap-1">
      <span class="truncate">{{ t('list.showMore', { count }) }}</span>
      <span v-if="dot" class="flex size-3.5 shrink-0 phone:size-4">
        <ConversationDot :conversation="dot" />
      </span>
    </span>
  </div>
</template>
