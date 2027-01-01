<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import type { MessageComment, UserContentBlock } from '@jush-ai/protocol'
import ChatSession from '@jush-ai/web-ui/agent/ChatSession.vue'
import CountPill from '@jush-ai/web-ui/agent/comments/CountPill.vue'
import { openChoices, type ReplyChoosing, type UnansweredChoices } from '@jush-ai/web-ui/agent/comments/choices'
import { inReadingOrder, isAnswer, type ReplyCommenting, type WaitingComment } from '@jush-ai/web-ui/agent/comments/comments'
import { useMessageFiles } from '@jush-ai/web-ui/markdown/message-files'
import { ASKING_REPLY_ID, askingConversation } from '../fixtures/choices'
import { PROJECT_ROOT } from '../fixtures/project'
import { galleryMessageFiles } from '../fixtures/written-files'
import { useTurnFlow, type SentMessage } from '../turn-flow'
import GalleryComposer from './GalleryComposer.vue'

/**
 * Questions with choices, live: the to-dos' pill steps through the open ones,
 * and the last answer sends them all, unless a comment or a draft waits beside
 * them.
 *
 * `locked` shows the reply while its turn still runs; `sent` shows it after a
 * message answered its first question, its second ignored.
 */
const props = defineProps<{ seed: 'open' | 'locked' | 'sent' }>()

const flow = useTurnFlow({ id: `choices-${props.seed}`, title: 'Ledger rework', cwd: PROJECT_ROOT, blocks: askingConversation() })
const session = flow.state
const messageFiles = useMessageFiles()
const page = galleryMessageFiles()

const composer = ref<InstanceType<typeof GalleryComposer>>()
const waiting = ref<WaitingComment[]>([])
const unanswered = ref<UnansweredChoices[]>(props.seed === 'locked'
  ? []
  : [1, 2, 3].map((number) => ({ blockId: ASKING_REPLY_ID, number, ignored: props.seed === 'sent' && number === 2 })))
const open = computed(() => openChoices(unanswered.value, [...waiting.value, ...sentAnswers.value]))
const sentAnswers = ref<MessageComment[]>([])
const answers = computed(() => inReadingOrder(waiting.value.filter(isAnswer), session.blocks))
const comments = computed(() => inReadingOrder(waiting.value.filter((each) => !isAnswer(each)), session.blocks))

const commenting: ReplyCommenting = {
  get waiting() {
    return waiting.value
  },
  files: page.files,
  add: (comment) => (waiting.value = [...waiting.value, comment]),
  edit: (id, content) => (waiting.value = waiting.value.map((each) => (each.id === id ? { ...each, content } : each))),
  move: (id, on) => (waiting.value = waiting.value.map((each) => (each.id === id ? { ...each, on } : each))),
  remove: (id) => (waiting.value = waiting.value.filter((each) => each.id !== id)),
}

const choosing: ReplyChoosing = {
  get unanswered() {
    return unanswered.value
  },
  get open() {
    return open.value
  },
  answer: (answer, waits) => {
    waiting.value = [...waiting.value.filter((each) => each.id !== answer.id), answer]
    if (!waits && !composer.value?.holdsDraft() && comments.value.length === 0 && open.value.length === 0)
      void (session.phase === 'running' ? steer : send)([], { text: '', attachments: [] })
  },
  ignore: ({ number }) => (unanswered.value = unanswered.value.map((each) => (each.number === number ? { ...each, ignored: true } : each))),
}

async function carrying(go: typeof flow.turn, content: UserContentBlock[], message: SentMessage): Promise<void> {
  const carried = inReadingOrder(waiting.value, session.blocks)
  waiting.value = []
  const sent = await Promise.all(carried.map(async ({ content: written, ...comment }) => ({ ...comment, content: await page.content(written) })))
  sentAnswers.value = [...sentAnswers.value, ...sent.filter(isAnswer)]
  go(content, message, sent)
}
const send = (content: UserContentBlock[], message: SentMessage) => carrying(flow.turn, content, message)
const steer = (content: UserContentBlock[], message: SentMessage) => carrying(flow.steer, content, message)
const queue = (content: UserContentBlock[], message: SentMessage) => carrying(flow.queue, content, message)

if (props.seed === 'sent') {
  const answer: MessageComment = {
    id: 'choices-sent',
    on: { kind: 'choices', blockId: ASKING_REPLY_ID, number: 1 },
    start: 0,
    end: 1,
    at: 0,
    quote: '1. The old CSV export. Nothing calls it now that the new one covers every column. Should I delete it?',
    picked: ['Yes, delete it'],
    content: [],
  }
  sentAnswers.value = [answer]
  watch(() => session.load, () => flow.turn([], { text: '', attachments: [] }, [answer]), { immediate: true, once: true })
}
</script>

<template>
  <div :data-choices-seed="seed" class="flex h-full">
    <ChatSession @show-subagent="() => {}"
      :conversation="session"
      :files="messageFiles()"
      :commenting="commenting"
      :choosing="choosing"
      has-provider
      @rename="session.title = $event"
      @save-scroll="(_id, state) => (session.scroll = state)"
      @retry="flow.resume()"
    >
      <template #composer>
        <GalleryComposer
          ref="composer"
          :running="session.phase === 'running' || flow.startingTurn.value"
          :flow="flow"
          @send="send"
          @steer="steer"
          @queue="queue"
          @stop="flow.stop"
          @compact="flow.compact"
        >
          <template v-if="answers.length + comments.length > 0" #carried>
            <CountPill v-if="comments.length > 0" kind="comments" :places="comments" @clear="waiting = answers" />
            <CountPill v-if="answers.length > 0" kind="answers" :places="answers" @clear="waiting = comments" />
          </template>
        </GalleryComposer>
      </template>
    </ChatSession>
  </div>
</template>
