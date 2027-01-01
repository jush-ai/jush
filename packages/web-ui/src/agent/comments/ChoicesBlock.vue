<script setup lang="ts">
import { computed, nextTick, ref } from 'vue'
import { Undo2, X } from '@lucide/vue'
import IconButton from '../../ui/IconButton.vue'
import Tooltip from '../../ui/Tooltip.vue'
import { t } from '../locales/text'
import { t as shared } from '../../locales/text'
import MessageSendField from '../message-editor/MessageSendField.vue'
import SentMessage from '../message-editor/SentMessage.vue'
import { useChoices, type AskedAnchor, type ChoicesField, type ChoicesState } from './choices'
import { saysSomething, type DraftMessage } from './comments'

/**
 * The replies a question offers, right under it, and Something Else, which the
 * page adds and which takes the user's own words (`choices.ts`).
 *
 * - A click says a reply, which lights; the others stay, and a click on one
 *   says it instead.
 * - With `multiple`, each click adds a reply to the answer or takes it out. No
 *   click says that it is the last, so the composer sends the answer, never
 *   the question.
 * - Something Else becomes a field. Its words belong to the answer as they are
 *   written, in place of the lit reply, or beside those lit with `multiple`.
 * - The button at the row's end ignores the question, which stays answerable;
 *   once it is answered, it takes the answer back.
 *
 * Nothing under the question moves: locked while the reply's turn runs, open,
 * answered, and sent, which takes no click.
 */
const props = defineProps<{
  blockId: string
  /** Its place among the reply's choices, from 1. */
  number: number
  options: readonly string[]
  multiple: boolean
  /** The question, read from the reply as an answer is made. */
  asked: () => AskedAnchor | null
}>()

const NOTHING: DraftMessage = { text: '', fileIds: [] }
const LOCKED: ChoicesState = { phase: 'locked', ignored: false, answer: null, content: null }

/** A reply's shape, which its bubble keeps. */
const REPLY = 'min-h-9 max-w-full cursor-default rounded-[18px] px-3.5 py-2 text-left leading-5 transition-colors duration-150 ease-out [overflow-wrap:anywhere] phone:min-h-11 phone:rounded-[22px] phone:py-3'
/** One that is lit, told from those beside it at a glance. */
const LIT = 'bg-[color-mix(in_oklab,var(--accent-fill)_14%,transparent)] text-fg-emphasis ring-1 ring-inset ring-accent-fill'

const choices = useChoices()
const place = computed(() => ({ blockId: props.blockId, number: props.number }))
const state = computed(() => choices?.state(place.value) ?? LOCKED)
const open = computed(() => state.value.phase === 'open')
const files = computed(() => choices?.files() ?? null)
const picked = computed(() => state.value.answer?.picked ?? [])
const writing = computed(() => (open.value ? choices?.writing(place.value) ?? null : null))
/** The answer's own words, unless the field holds them. */
const words = computed(() => {
  const answer = writing.value ? null : state.value.answer
  return answer && (answer.markdown !== '' || answer.attachments.length > 0) ? answer : null
})
/** What the button at the row's end does; null while it has nothing to do. */
const ending = computed(() => {
  if (!open.value)
    return null
  if (state.value.answer)
    return { icon: Undo2, label: shared('common.undo'), run: undo }
  if (writing.value)
    return { icon: X, label: shared('common.cancel'), run: closeField }
  return state.value.ignored ? null : { icon: X, label: t('choices.ignore'), run: () => choices?.ignore(place.value) }
})

/** The open field with `left`, until the question has an answer. */
const fieldWith = (left: DraftMessage): ChoicesField => ({ left, sends: !props.multiple })

function closeField(): void {
  choices?.showField(place.value, null)
}

/** Takes the answer back; the own words, which no click brings again, go back into the field. */
function undo(): void {
  const content = state.value.content
  choices?.takeBack(place.value, content && saysSomething(content) ? fieldWith(content) : null)
}

/** Makes `options` and the user's own words the answer; with neither, the question has none. */
function answer(options: readonly string[], content: DraftMessage, sends: boolean): void {
  if (options.length === 0 && !saysSomething(content)) {
    choices?.takeBack(place.value, writing.value ? fieldWith(content) : null)
    return
  }
  const asked = props.asked()
  if (asked)
    choices?.answer(place.value, asked, { picked: [...options], content }, sends)
}

function pick(option: string): void {
  if (!open.value)
    return
  if (props.multiple) {
    answer(props.options.filter((each) => picked.value.includes(each) !== (each === option)), writing.value ?? state.value.content ?? NOTHING, false)
  } else if (picked.value.includes(option)) {
    undo()
  } else {
    // A change of an answer already given sends nothing.
    answer([option], NOTHING, !state.value.answer || writing.value !== null)
    closeField()
  }
}

/** The field changed. An event it emits as it closes changes nothing. */
function type(content: DraftMessage): void {
  if (writing.value)
    answer(props.multiple || !saysSomething(content) ? picked.value : [], content, false)
}

/** Return or the send button in the field: its words are finished. */
function finish(content: DraftMessage): void {
  answer(props.multiple ? picked.value : [], content, !props.multiple)
  closeField()
}

/** The user's own words were clicked: they come back into the field. */
function edit(event: Event): void {
  // A picture or a link in the bubble opens itself.
  const control = event.target instanceof Element ? event.target.closest('a, button, [role="button"]') : null
  if (!control || control === event.currentTarget)
    write()
}

/** The user opened the field here, and did not scroll back to an open one: it takes the focus. */
const opened = ref(false)
const field = ref<HTMLElement>()

function write(): void {
  if (!open.value)
    return
  choices?.showField(place.value, fieldWith(NOTHING))
  void showField()
}

async function showField(): Promise<void> {
  opened.value = true
  // It may stand on a line of its own, under the last in view.
  await nextTick()
  field.value?.scrollIntoView({ block: 'nearest' })
}
</script>

<template>
  <div
    role="group"
    :aria-label="t('choices.label')"
    :data-choices-phase="state.phase"
    :data-choices-number="number"
    class="flex flex-wrap items-start gap-2 text-conversation-secondary [--found-inset-x:-6px] [--found-radius:18px]"
    :class="state.ignored && !state.answer ? 'opacity-60' : ''"
  >
    <button
      v-for="(option, index) in options"
      :key="index"
      type="button"
      :aria-pressed="picked.includes(option)"
      :aria-disabled="!open || undefined"
      :class="[REPLY, picked.includes(option) ? LIT : open ? 'ring-1 ring-inset ring-line-strong hover:bg-hover' : 'text-fg-muted ring-1 ring-inset ring-line']"
      @click="pick(option)"
    >
      {{ option }}
    </button>
    <!-- The row's end stays beside what it follows, on a line of their own too. -->
    <div class="flex min-w-0 max-w-full items-start gap-2" :class="writing ? 'flex-1 basis-40' : ''">
      <!-- The user's own words hold files with controls of their own, so their bubble is no button. -->
      <div
        v-if="words"
        :role="open ? 'button' : undefined"
        :tabindex="open ? 0 : undefined"
        :class="[REPLY, LIT, 'min-w-0']"
        @click="edit"
        @keydown.enter.self="edit"
        @keydown.space.self.prevent="edit"
      >
        <SentMessage :markdown="words.markdown" :attachments="words.attachments" />
      </div>
      <!-- As high as a reply, and clear of the transcript's fade above the composer. -->
      <div v-else-if="writing && files" ref="field" class="-my-px min-w-0 max-w-md flex-1 scroll-mb-12">
        <MessageSendField
          :model-value="writing"
          :files="files"
          :placeholder="t('choices.otherPlaceholder')"
          :send-label="multiple ? undefined : t('ask.reply')"
          :autofocus="opened"
          cancelable
          @update:model-value="type"
          @send="finish"
          @cancel="closeField"
        />
      </div>
      <button
        v-else
        type="button"
        :aria-disabled="!open || undefined"
        :class="[REPLY, 'text-fg-muted', open ? 'hover:bg-hover' : '']"
        @click="write"
      >
        {{ t('choices.other') }}
      </button>
      <span class="flex h-9 shrink-0 items-center gap-1 phone:h-11">
        <Tooltip :content="ending?.label ?? ''" class="inline-flex" :class="ending ? '' : 'invisible'">
          <IconButton :icon="ending?.icon ?? X" variant="ghost" :aria-label="ending?.label" @click="ending?.run()" />
        </Tooltip>
      </span>
    </div>
  </div>
</template>
