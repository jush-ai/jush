<script setup lang="ts">
import { computed } from 'vue'
import { CircleCheck, CircleQuestionMark, MessageCircleMore, X } from '@lucide/vue'
import IconButton from '../../ui/IconButton.vue'
import Tooltip from '../../ui/Tooltip.vue'
import { ICON_PX } from '../../ui/icon-metrics'
import { t } from '../locales/text'
import { useCommentRevealer, type CommentPlace } from './comments'

/**
 * A count of things in the conversation, a round-ended pill as tall as the
 * composer's own buttons:
 *
 * - `comments`: the comments waiting in the draft, *2 Comments*, in the
 *   composer, which sends them.
 * - `answers`: the answers waiting there, *1 Answer*.
 * - `todos`: the questions that wait for the user's pick, *3 To-Dos*, among the
 *   chips over the composer, since no message sends them.
 *
 * A click on the pill brings the next one into view and marks it, in the order
 * the conversation reads them, from the first again after the last, as a find
 * bar's Return steps through its matches. The ghost × removes what the draft
 * holds; a question has its own ×, so the to-dos' pill has none.
 */
const props = defineProps<{
  kind: 'comments' | 'answers' | 'todos'
  /** What it counts, in the order the conversation reads them. */
  places: readonly CommentPlace[]
  /** They cannot be changed, as an edit's while it is sent: the pill has no ×. */
  readonly?: boolean
}>()

const emit = defineEmits<{
  clear: []
}>()

const reveal = useCommentRevealer()
/** The one the pill showed last; the next click shows the one after it. */
let shown: { id: string; index: number } | null = null

const looks = computed(() => {
  const count = props.places.length
  switch (props.kind) {
    case 'comments':
      return {
        icon: MessageCircleMore,
        ink: 'text-[var(--comment-ink)]',
        label: t('comments.count', { count }, count),
        next: t('comments.next'),
        remove: t('comments.remove', {}, count),
      }
    case 'answers':
      return {
        icon: CircleCheck,
        ink: 'text-accent-fill',
        label: t('choices.answers', { count }, count),
        next: t('choices.nextAnswer'),
        remove: t('choices.removeAnswers', {}, count),
      }
    case 'todos':
      return {
        icon: CircleQuestionMark,
        ink: 'text-on-attention',
        label: t('choices.todos', { count }, count),
        next: t('choices.nextTodo'),
        remove: null,
      }
  }
})
const removable = computed(() => looks.value.remove !== null && !props.readonly)

function next(): void {
  const at = props.places.findIndex((place) => place.id === shown?.id)
  // One that went, as a question just answered, leaves its place to the next.
  const index = at >= 0 ? at + 1 : shown && props.kind === 'todos' ? shown.index : 0
  const place = props.places[index % props.places.length]
  if (!place)
    return
  shown = { id: place.id, index: index % props.places.length }
  reveal?.(place)
}
</script>

<template>
  <span :data-count-pill="kind" class="btn-solid inline-flex h-chip select-none items-center rounded-full text-chrome text-fg-body">
    <Tooltip :content="looks.next">
      <button
        type="button"
        class="inline-flex h-full items-center gap-1.5 rounded-l-full pl-2.5 hover:text-fg-emphasis"
        :class="removable ? 'pr-1.5' : 'rounded-r-full pr-2.5'"
        @mousedown.prevent
        @click="next"
      >
        <component :is="looks.icon" :size="ICON_PX.in24" :class="looks.ink" aria-hidden="true" />
        {{ looks.label }}
      </button>
    </Tooltip>
    <Tooltip v-if="removable && looks.remove" :content="looks.remove">
      <IconButton
        :icon="X"
        size="xs"
        variant="ghost"
        class="mr-1"
        :aria-label="looks.remove"
        @mousedown.prevent
        @click="emit('clear')"
      />
    </Tooltip>
  </span>
</template>
