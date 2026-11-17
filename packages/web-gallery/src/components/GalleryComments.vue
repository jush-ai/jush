<script setup lang="ts">
import { computed, nextTick, onMounted, ref } from 'vue'
import type { MessageComment, UserContentBlock } from '@jush-agent/protocol'
import { showToast } from '@jush-agent/web-ui/infra/toast'
import { galleryMessageFiles } from '../fixtures/written-files'
import ChatSession from '@jush-agent/web-ui/agent/ChatSession.vue'
import WaitingComments from '@jush-agent/web-ui/agent/comments/WaitingComments.vue'
import { anchorOfText, ownTextOf, pictureAnchor, picturesOf } from '@jush-agent/web-ui/agent/comments/anchors'
import { quoteContext } from '@jush-agent/web-ui/agent/comments/match-quote'
import { inReadingOrder, sentComments as commentsOf, type EditedComments, type ReplyCommenting, type WaitingComment } from '@jush-agent/web-ui/agent/comments/comments'
import { useMessageFiles } from '@jush-agent/web-ui/markdown/message-files'
import { fileIntent } from '@jush-agent/web-ui/plugins/intents'
import {
  COMMENTED_REPLY_ID,
  REPLY_PICTURE,
  REPLY_PICTURE_SOURCE,
  TWO_COMMENTS,
  WIDGET_SEED_COMMENTS,
  commentedConversation,
  widgetCommentedConversation,
} from '../fixtures/comments'
import { GALLERY_DEVICE } from '../fixtures/devices'
import { galleryConversationFiles } from '../fixtures/message-files'
import { PROJECT_ROOT, createGalleryProject } from '../fixtures/project'
import { gallerySessionWork } from '../fixtures/session-work'
import { galleryFiles, useGalleryWork } from '../fixtures/work'
import { productWould } from '../product-would'
import { useTurnFlow, type SentMessage } from '../turn-flow'
import GalleryComposer from './GalleryComposer.vue'

/**
 * Comments on a reply's words, live: the user selects text in the reply,
 * writes one in the comment field and presses Return. The comment marks the text,
 * its box stands under the line the text ends on, and it waits in the
 * composer's pill, whose click steps through the comments and whose × removes them.
 *
 * - Send sends them with what is typed, the bubble showing each quoted text
 *   and its comment, and the reply keeps their marks and boxes, dimmer.
 * - Command-Return in the comment field sends a message holding that comment
 *   alone, leaving the pill and the typed text as they are, steering while a
 *   turn runs.
 * - A picture of the reply takes a comment from its menu (right-click), which
 *   opens the same field; the picture is then outlined yellow with the box
 *   under it, and the bubble shows a small copy of it as the quote.
 *
 * - A Markdown document the windows preview takes comments as the reply does,
 *   in the same draft and pill: its box stands under its line in the
 *   document, the pill opens the document to show it, and the bubble names
 *   the document over its run of comments. Sent, a comment leaves the
 *   document; an edit of its message shows it there again, with Delete.
 *
 * - A widget in a reply takes comments as the reply does, in the same draft
 *   and pill: only the yellow highlight is painted inside the widget frame,
 *   the standard box stands beneath the widget card, and the bubble names
 *   the widget over its run of comments.
 *
 * - A widget a Markdown document draws from its `jush-widget` block takes
 *   comments as a reply's widget does, its box beneath the widget card in the
 *   document, and the pill steps through the document's words and then the
 *   widget's.
 *
 * - A document that changed after its comments were made: a comment whose
 *   offsets now hold the same word elsewhere stands on its own words, which
 *   the text around them names, and one whose words the document no longer
 *   holds stands at the document's start, saying so.
 *
 * `seed` pins a state: two waiting comments, two sent with a message, the
 * two sent while an edit of their message is open, a comment on the
 * picture, waiting or sent, a comment on the reply and one on a document
 * open in Files, waiting, sent, or sent while an edit of their message is
 * open, a comment on the reply and one on a widget in the reply, waiting or
 * sent, a comment on a document's words and one on the widget it draws,
 * waiting, or two waiting on a document that changed since. Comments stay in
 * the specimen, where the product keeps them in the conversation's draft.
 */
const props = defineProps<{
  seed: 'waiting' | 'sent' | 'sent-editing' | 'picture-waiting' | 'picture-sent' | 'document-waiting' | 'document-sent' | 'document-sent-editing' | 'document-widget' | 'document-changed' | 'widget-waiting' | 'widget-sent'
}>()

const onWidget = props.seed === 'widget-waiting' || props.seed === 'widget-sent'
const flow = useTurnFlow({
  id: `comments-${props.seed}`,
  title: onWidget ? 'Q3 weekly orders' : 'Slow uploads',
  cwd: PROJECT_ROOT,
  blocks: onWidget ? widgetCommentedConversation() : commentedConversation(),
})
const session = flow.state
const messageFiles = useMessageFiles()

// --- A document's comments: the plan opens in Files, in the conversation's windows.

const onDocument = props.seed === 'document-waiting' || props.seed === 'document-sent' || props.seed === 'document-sent-editing' || props.seed === 'document-widget' || props.seed === 'document-changed'
/** The plan the agent wrote, which the document seeds comment on. */
const ROLLOUT = `${PROJECT_ROOT}/docs/rollout.md`
const DOCUMENT_COMMENT = {
  quote: 'then 10% of users in week two',
  text: '10% is too much at once: start at 1%.',
}
/**
 * The comments of the plan that changed since they were made: one on the
 * last `path` of the plan, and one on a sentence the plan no longer holds.
 */
const MOVED_COMMENT = {
  quote: 'path',
  text: 'Even after the flag has been off for an hour?',
}
const LOST_COMMENT = {
  quote: 'pause the rollout over weekends',
  prefix: 'The flag stays on, but we ',
  suffix: ' so that nobody is paged.',
  text: 'Say who turns it back on on Monday.',
}
/** The report whose `jush-widget` block draws the weekly orders, which the widget seed comments on. */
const WEEKLY_ORDERS = `${PROJECT_ROOT}/docs/weekly-orders.md`
const REPORT_COMMENT = {
  quote: 'the gap to last year widened',
  text: 'Say by how much.',
}
const project = onDocument ? createGalleryProject() : null
const work = project ? useGalleryWork(null, { files: galleryFiles(project) }) : null
/** The windows the document opens in, beside the conversation. */
const sessionWork = work ? gallerySessionWork(work) : null
/** The conversation's files: a link, a pill's comment or a bubble's document opens in the windows. */
const documentFiles = project && work
  ? galleryConversationFiles(project.source, (target) => work.openIn(fileIntent(target)), () => productWould('Open the Commit in the Change View'))
  : null
const waiting = ref<WaitingComment[]>([])
/**
 * The comments an open edit of the sent message holds, which the product's
 * composer opens with its Edit: each box takes Delete where Sent stood, and
 * Delete takes its comment out of the edit, and its box goes.
 */
const editing = ref<(Pick<EditedComments, 'comments' | 'remove'> & { sentWith: string }) | null>(null)
const edited = computed<EditedComments | null>(() => {
  const open = editing.value
  if (!open)
    return null
  // The message's block once the transcript holds it, as the product's edit
  // names the message it opened: the one that sent its first comment, whatever
  // the reader sends after it.
  const message = session.blocks.find((block) => commentsOf(block).some((comment) => comment.id === open.sentWith))
  return message ? { blockId: message.id, comments: open.comments, remove: open.remove } : null
})

/** Opens an edit of the message that sent `comments`, as the product's Edit would. */
function openEdit(comments: readonly MessageComment[]): void {
  const first = comments[0]
  if (!first)
    return
  editing.value = {
    sentWith: first.id,
    comments,
    remove: (id) => {
      if (editing.value)
        editing.value = { ...editing.value, comments: editing.value.comments.filter((comment) => comment.id !== id) }
    },
  }
}

/** The comments' files, as the conversation's are in the product. */
const page = galleryMessageFiles()

/** The comments as a sent message holds them, once their files are uploaded; a toast says why when one is not. */
async function sentComments(comments: readonly WaitingComment[]): Promise<MessageComment[] | null> {
  try {
    return await Promise.all(comments.map(async ({ content, ...comment }) => ({ ...comment, content: await page.content(content) })))
  } catch (error) {
    showToast({ title: error instanceof Error ? error.message : String(error), tone: 'danger' })
    return null
  }
}

const commenting: ReplyCommenting = {
  get waiting() {
    return waiting.value
  },
  get edited() {
    return edited.value
  },
  files: page.files,
  add: (comment) => (waiting.value = [...waiting.value, comment]),
  edit: (id, content) => (waiting.value = waiting.value.map((each) => (each.id === id ? { ...each, content } : each))),
  move: (id, on) => (waiting.value = waiting.value.map((each) => (each.id === id ? { ...each, on } : each))),
  remove: (id) => (waiting.value = waiting.value.filter((each) => each.id !== id)),
  // A message holding this comment alone, which steers a running turn, as the product's composer would send it.
  sendNow: async (comment) => {
    const sent = await sentComments([comment])
    if (!sent)
      return
    const running = session.phase === 'running' || flow.startingTurn.value
    ;(running ? flow.steer : flow.turn)([], { text: '', attachments: [] }, sent)
  },
}

const ordered = computed(() => inReadingOrder(waiting.value, session.blocks))

/**
 * Send, Steer and Queue each carry the waiting comments, which leave the
 * pill, as the product's composer sends them, once their files are uploaded.
 */
function carrying(go: (content: UserContentBlock[], message: SentMessage, comments: MessageComment[]) => void) {
  return (content: UserContentBlock[], message: SentMessage): void => {
    const carried = ordered.value
    waiting.value = []
    void sentComments(carried).then((sent) => {
      if (sent)
        go(content, message, sent)
      else
        waiting.value = [...carried, ...waiting.value]
    })
  }
}
const send = carrying(flow.turn)
const steer = carrying(flow.steer)
const queue = carrying(flow.queue)

/**
 * The rendered plan in the seed's windows, once its preview shows `quote`, as
 * the file's read takes the fixture's latency.
 */
function renderedPlan(quote: string): Promise<HTMLElement> {
  const seedRoot = document.querySelector<HTMLElement>(`[data-comments-seed="${props.seed}"]`)
  const find = () => {
    const article = seedRoot?.querySelector<HTMLElement>('article.markdown-document') ?? null
    return article?.textContent?.includes(quote) ? article : null
  }
  return new Promise((resolve) => {
    const found = find()
    if (found || !seedRoot) {
      if (found)
        resolve(found)
      return
    }
    const watcher = new MutationObserver(() => {
      const article = find()
      if (article) {
        watcher.disconnect()
        resolve(article)
      }
    })
    watcher.observe(seedRoot, { childList: true, subtree: true, characterData: true })
  })
}

/**
 * A comment on the reply's first quote and one on the plan's words, as the
 * conversation reads them: the reply's first.
 */
async function documentSeed(reply: HTMLElement): Promise<void> {
  if (props.seed === 'document-widget') {
    await widgetDocumentSeed()
    return
  }
  if (props.seed === 'document-changed') {
    await changedDocumentSeed()
    return
  }
  work?.openIn({ intent: 'file', payload: { path: ROLLOUT } })
  const plan = await renderedPlan(DOCUMENT_COMMENT.quote)
  const first = TWO_COMMENTS[0]
  const onReply = first ? anchorOfText(reply, first.quote) : null
  const onPlan = anchorOfText(plan, DOCUMENT_COMMENT.quote)
  if (!first || !onReply || !onPlan)
    return
  const anchors = [
    { id: `${props.seed}-reply`, on: { kind: 'reply' as const, blockId: COMMENTED_REPLY_ID }, ...onReply, at: onReply.start, quote: first.quote, text: first.text },
    { id: `${props.seed}-plan`, on: { kind: 'file' as const, device: GALLERY_DEVICE, path: ROLLOUT }, ...onPlan, at: onPlan.start, quote: DOCUMENT_COMMENT.quote, text: DOCUMENT_COMMENT.text },
  ]
  if (props.seed === 'document-waiting') {
    waiting.value = anchors.map(({ text, ...anchor }) => ({ ...anchor, content: { text, fileIds: [] } }))
    return
  }
  const comments = anchors.map(({ text, ...anchor }): MessageComment => ({ ...anchor, content: [{ type: 'text', text }] }))
  flow.turn([{ type: 'text', text: 'Update the plan with these.' }], { text: 'Update the plan with these.', attachments: [] }, comments)
  if (props.seed === 'document-sent-editing')
    openEdit(comments)
}

/**
 * Two comments waiting on the plan that changed after they were made. The
 * first was made on the plan's last `path` before the agent wrote the
 * sentences before it: its offsets now hold the plan's first `path`, and the
 * text it kept around its words names the last. The second quotes a
 * sentence the agent has since taken out.
 */
async function changedDocumentSeed(): Promise<void> {
  work?.openIn({ intent: 'file', payload: { path: ROLLOUT } })
  const plan = await renderedPlan(MOVED_COMMENT.quote)
  const text = ownTextOf(plan)
  const { quote } = MOVED_COMMENT
  const first = text.indexOf(quote)
  const last = text.lastIndexOf(quote)
  if (first < 0)
    return
  const on = { kind: 'file' as const, device: GALLERY_DEVICE, path: ROLLOUT }
  waiting.value = [
    {
      id: `${props.seed}-moved`,
      on,
      start: first,
      end: first + quote.length,
      at: first,
      quote,
      ...quoteContext(text, last, last + quote.length),
      content: { text: MOVED_COMMENT.text, fileIds: [] },
    },
    {
      id: `${props.seed}-lost`,
      on,
      start: 0,
      end: LOST_COMMENT.quote.length,
      at: 0,
      quote: LOST_COMMENT.quote,
      prefix: LOST_COMMENT.prefix,
      suffix: LOST_COMMENT.suffix,
      content: { text: LOST_COMMENT.text, fileIds: [] },
    },
  ]
}

/**
 * A comment on the report's words and one on the words of the widget it
 * draws, waiting, as the conversation reads them: the report's own first.
 */
async function widgetDocumentSeed(): Promise<void> {
  work?.openIn({ intent: 'file', payload: { path: WEEKLY_ORDERS } })
  const report = await renderedPlan(REPORT_COMMENT.quote)
  const onReport = anchorOfText(report, REPORT_COMMENT.quote)
  if (!onReport)
    return
  const widget = WIDGET_SEED_COMMENTS.widget
  const on = { kind: 'file' as const, device: GALLERY_DEVICE, path: WEEKLY_ORDERS }
  waiting.value = [
    { id: `${props.seed}-report`, on, ...onReport, at: onReport.start, quote: REPORT_COMMENT.quote, content: { text: REPORT_COMMENT.text, fileIds: [] } },
    {
      id: `${props.seed}-widget`,
      on: { ...on, block: { tag: widget.tag, number: 1, title: widget.title } },
      start: widget.start,
      end: widget.end,
      at: widget.start,
      quote: widget.quote,
      content: { text: widget.text, fileIds: [] },
    },
  ]
}

// The seed's comments are found by the words they quote once the reply has rendered.
onMounted(async () => {
  await nextTick()
  await new Promise((done) => requestAnimationFrame(done))
  const root = document.querySelector<HTMLElement>(`[data-comments-seed="${props.seed}"] [data-reply-text="${COMMENTED_REPLY_ID}"] .markdown-body`)
  if (!root)
    return
  if (onDocument) {
    await documentSeed(root)
    return
  }
  if (onWidget) {
    const onReply = anchorOfText(root, WIDGET_SEED_COMMENTS.reply.quote)
    if (!onReply)
      return
    const w = WIDGET_SEED_COMMENTS.widget
    const anchors = [
      {
        id: `${props.seed}-reply`,
        on: { kind: 'reply' as const, blockId: COMMENTED_REPLY_ID },
        ...onReply,
        at: onReply.start,
        quote: WIDGET_SEED_COMMENTS.reply.quote,
        text: WIDGET_SEED_COMMENTS.reply.text,
      },
      {
        id: `${props.seed}-widget`,
        on: { kind: 'reply_block' as const, blockId: COMMENTED_REPLY_ID, tag: w.tag, id: w.id, title: w.title },
        start: w.start,
        end: w.end,
        at: w.start,
        quote: w.quote,
        text: w.text,
      },
    ]
    if (props.seed === 'widget-waiting') {
      waiting.value = anchors.map(({ text, ...anchor }) => ({ ...anchor, content: { text, fileIds: [] } }))
      return
    }
    const comments = anchors.map(({ text, ...anchor }): MessageComment => ({ ...anchor, content: [{ type: 'text', text }] }))
    flow.turn([{ type: 'text', text: 'Check both numbers.' }], { text: 'Check both numbers.', attachments: [] }, comments)
    return
  }
  if (props.seed === 'picture-waiting' || props.seed === 'picture-sent') {
    // Where the reply's first picture stands, as its menu's Comment reads it.
    const picture = picturesOf(root)[0]
    const anchor = picture ? pictureAnchor(root, picture) : null
    if (!anchor)
      return
    const comment = {
      id: `${props.seed}-picture`,
      on: { kind: 'reply' as const, blockId: COMMENTED_REPLY_ID },
      ...anchor,
      quote: REPLY_PICTURE.quote,
      picture: REPLY_PICTURE_SOURCE,
    }
    const text = 'Is this the 3G test or the Wi‑Fi one?'
    if (props.seed === 'picture-waiting')
      waiting.value = [{ ...comment, content: { text, fileIds: [] } }]
    else
      flow.turn([], { text: '', attachments: [] }, [{ ...comment, content: [{ type: 'text', text }] }])
    return
  }
  const anchors = TWO_COMMENTS.flatMap((each, index) => {
    const anchor = anchorOfText(root, each.quote)
    return anchor ? [{ id: `${props.seed}-${index}`, on: { kind: 'reply' as const, blockId: COMMENTED_REPLY_ID }, ...anchor, at: anchor.start, quote: each.quote, text: each.text }] : []
  })
  if (props.seed === 'waiting') {
    waiting.value = anchors.map(({ text, ...anchor }) => ({ ...anchor, content: { text, fileIds: [] } }))
    return
  }
  const comments = anchors.map(({ text, ...anchor }): MessageComment => ({ ...anchor, content: [{ type: 'text', text }] }))
  flow.turn([{ type: 'text', text: 'Otherwise go ahead.' }], { text: 'Otherwise go ahead.', attachments: [] }, inReadingOrder(comments, [COMMENTED_REPLY_ID]))
  if (props.seed === 'sent-editing')
    openEdit(comments)
})
</script>

<template>
  <div :data-comments-seed="seed" class="flex h-full">
    <ChatSession @show-subagent="() => {}"
      :conversation="session"
      :files="documentFiles ?? messageFiles()"
      :work="sessionWork ?? undefined"
      :commenting="commenting"
      has-provider
      @rename="session.title = $event"
      @save-scroll="(_id, state) => (session.scroll = state)"
      @retry="flow.resume()"
    >
      <template #composer>
        <GalleryComposer
          :running="session.phase === 'running' || flow.startingTurn.value"
          :flow="flow"
          @send="send"
          @steer="steer"
          @queue="queue"
          @stop="flow.stop"
          @compact="flow.compact"
        >
          <template v-if="ordered.length > 0" #carried>
            <WaitingComments :comments="ordered" @clear="waiting = []" />
          </template>
        </GalleryComposer>
      </template>
    </ChatSession>
  </div>
</template>
