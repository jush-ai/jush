<script setup lang="ts">
import { keptComputed } from '../../infra/keep-same'
import { computed, effectScope, onBeforeUnmount, ref, shallowRef, watch } from 'vue'
import { MessageCircleQuestionMark, MessageSquarePlus } from '@lucide/vue'
import type { CommentOn, DocumentBlock, MediaSource } from '@jush-agent/protocol'
import type { ReplyBlockCommenting, ReplyBlockMark } from '../../plugins/page'
import { REPLY_BLOCK_ATTRIBUTE, REPLY_BLOCK_ID_ATTRIBUTE } from '../../markdown/reply-block'
import { SOURCE_BLOCK_ATTRIBUTE, SOURCE_BLOCK_NUMBER_ATTRIBUTE, SOURCE_BLOCK_TITLE_ATTRIBUTE } from '../../markdown/document'
import { useCopy } from '../../composables/useCopy'
import { usePhone } from '../../ui/phone'
import { selectedText, type ContextMenuEntry, type ResolvedSelection, type SelectionFieldActions } from '../../ui/context-menu'
import { chooseWay, openPictureField, reportBlockPress, reportBlockSelection } from './selection-field'
import { t } from '../locales/text'
import { reportError } from '../../infra/errors'
import { anchorOf, ownTextOf, pictureAnchor, pictureOf, pictureQuote, rangeOf, type TextAnchor } from './anchors'
import { contextHolds, matchQuote } from './match-quote'
import { pictureSource, useKeepPicture } from './pictures'
import { documentBlockOf, onDocumentBlock, onReply, onReplyBlock, sameDocument, type CommentedText, type DraftMessage, type MarkedComment, type ReplyCommenting, type ShownComment, type WaitingComment } from './comments'
import { publishMarks, type MarkKind } from './highlights'
import { aroundPlaces, clearPlaces, createPlace, placeRemarks, PLACE_ATTRIBUTE, type Remark } from './lines'
import CommentItem from './CommentItem.vue'
import AskCard from './AskCard.vue'
import { cardContent, pageToRead, readKey, unanswered, type ReplyAsking } from './asks'
import { useComposerFocus } from '../composer-focus'
import { may } from '../page-operations'

/**
 * The comments and side questions on rendered text: a transcript's replies
 * (including plugin reply blocks such as widgets), or a Markdown document's
 * preview.
 *
 * - A comment's words are tinted and underlined yellow, a sent one dimmer, and
 *   its box stands under the line they end on, its text always shown.
 * - A comment on a reply block, or on a block a document draws from its
 *   source, paints its yellow highlight inside the block's frame through
 *   `blockCommenting` or `documentBlockCommenting` and stacks its standard
 *   box outside, directly beneath the block card.
 * - A side question's words are purple, and its card stands under their line,
 *   open or folded to its header.
 * - A comment or a side question on a picture outlines the picture in its
 *   color, its box or card under the picture's line.
 * - A comment finds its words again by its quote and the text around it once
 *   the text changed, as a document the agent edits does (`matchQuote`), and
 *   a comment on a block a document draws finds its block by the block's
 *   title. A document's comment that finds neither stands at the start of
 *   the document, its box saying what it quoted.
 *
 * Each box and card is teleported into a place of its own in the text
 * (`lines.ts`). The host finds the text each stands on (`textOf`): the list
 * finds a reply by its text block's id, so the places follow the rows it
 * draws as it scrolls, and a row it does not draw shows none.
 *
 * A phone takes no remark on a selection or a picture: it shows the ones made
 * elsewhere, including highlights inside reply blocks.
 */
const props = defineProps<{
  /** The element the text stands in, which this layer covers: the list's rows, or a document's page. */
  root: HTMLElement | null
  /** Whether a comment on `on` is this layer's to draw. */
  draws: (on: CommentOn) => boolean
  /** The rendered text, a `.markdown-body`, that `on` names within `root`; null while it is not drawn. */
  textOf: (on: CommentOn) => HTMLElement | null
  commenting: ReplyCommenting
  /**
   * The sent comments the host draws, which show dimmer and take no edit:
   * the list's every one, a document's only those an open edit of their
   * message can take out.
   */
  sent: readonly ShownComment[]
  /** The transcript's side questions; absent where the text takes none. */
  asking?: ReplyAsking
  /**
   * Tells the list that the reader changes the row holding an element, so the
   * row stays put while a comment's box or a side question's card opens in it
   * and what follows moves (`useBlockVirtualizer`).
   */
  holdForReader?: (element: Element, lineBottom: number) => void
  /** The pending reply-block comment reveal waiting to scroll inside its block. */
  revealedBlockComment?: { id: string; blockId: string; tag: string; replyBlockId: string; seq: number } | null
}>()

const emit = defineEmits<{
  /** A reply block handled reveal `seq`; the host clears it so it never replays. */
  consumeReveal: [seq: number]
}>()

const phone = usePhone()
const composer = useComposerFocus()

/**
 * The block each comment on a block a document draws stands in now, by the
 * comment's id: its number among the document's blocks of its tag, null for
 * a comment that finds none (`documentBlockPlace`). Read as the layer
 * measures the text; a comment not read yet stands in no block.
 */
const blockNumbers = shallowRef<ReadonlyMap<string, number | null>>(new Map())
/** The ids of the document's comments whose words or block it no longer holds, which stand at its start. */
const lost = shallowRef<ReadonlySet<string>>(new Set())

/** Each comment's box shows its message: a sent one's content, a waiting one's text and files. */
const marked = keptComputed<MarkedComment[]>(() => {
  const items: MarkedComment[] = [
    ...props.sent.filter((comment) => props.draws(comment.on)).map((comment) => ({ ...comment, sent: true })),
    ...props.commenting.waiting.filter((comment) => props.draws(comment.on)).map(({ content, ...comment }) => ({
      ...comment,
      sent: false,
      markdown: content.text,
      attachments: props.commenting.files.capsules(content.fileIds),
    })),
  ]
  // Keep comments stacked under the same block in reading order so the
  // boxes match the order the composer's pill steps through them.
  const ordered: MarkedComment[] = []
  const byBlock = new Map<string, MarkedComment[]>()
  for (const item of items) {
    const key = blockKey(item)
    if (key === null) {
      ordered.push(item)
      continue
    }
    const group = byBlock.get(key)
    if (group)
      group.push(item)
    else
      byBlock.set(key, [item])
  }
  for (const group of byBlock.values()) {
    group.sort((a, b) => a.at - b.at || (a.sent === b.sent ? 0 : a.sent ? -1 : 1))
    ordered.push(...group)
  }
  return ordered
})

/**
 * What a comment or a side question stands on: words, with the text around
 * them where it kept it, or a picture by its place.
 */
type Placed = { id: string; on: CommentOn; quote: string; prefix?: string; suffix?: string; picture?: unknown } & TextAnchor

/** A side question as what it stands on: always a reply's words or picture. */
function questionPlaced(question: ReplyAsking['questions'][number]): Placed {
  return { ...question, on: onReply(question.blockId) }
}

/**
 * Whether a comment on `on` stands in a block, which paints its marks in its
 * own frame: a reply block, or a block a document draws from its source.
 */
function inBlock(on: CommentOn): boolean {
  return on.kind === 'reply_block' || documentBlockOf(on) !== null
}

/**
 * The block `item` stands in (`inBlock`), as it stands in the document now
 * for a document's (`blockNumbers`), by a key of its own; null for a comment
 * on the text's words or pictures.
 */
function blockKey(item: Pick<Placed, 'id' | 'on'>): string | null {
  const { on } = item
  if (on.kind === 'reply_block')
    return `reply:${on.blockId}:${on.tag}:${on.id}`
  const block = documentBlockOf(on)
  return block ? `document:${block.tag}:${blockNumbers.value.get(item.id) ?? null}` : null
}

/** Whether `on` is a document's, whose comments stand at its start when their words are gone. */
function onDocument(on: CommentOn): boolean {
  return on.kind === 'file' || on.kind === 'attachment'
}

/**
 * The place in a document's text `at` of the block a comment on `block`
 * stands in: of the blocks of its tag, the one whose title is the comment's,
 * the nearest to its number, as after the agent added a block before it;
 * else the one of its number when that one has no title of its own, which its
 * number names. Null when the document holds neither.
 */
function documentBlockPlace(at: HTMLElement, block: DocumentBlock): Element | null {
  const places = [...at.querySelectorAll(`[${SOURCE_BLOCK_ATTRIBUTE}="${CSS.escape(block.tag)}"]`)]
  const number = (place: Element) => Number(place.getAttribute(SOURCE_BLOCK_NUMBER_ATTRIBUTE))
  let titled: Element | null = null
  for (const place of places) {
    if (place.getAttribute(SOURCE_BLOCK_TITLE_ATTRIBUTE) === block.title
      && (!titled || Math.abs(number(place) - block.number) < Math.abs(number(titled) - block.number)))
      titled = place
  }
  if (titled)
    return titled
  const numbered = places.find((place) => number(place) === block.number)
  return numbered && !numbered.hasAttribute(SOURCE_BLOCK_TITLE_ATTRIBUTE) ? numbered : null
}

/** The element, in the text `at`, of the block a comment on `on` stands in; null for one on the text itself, or a block the text does not hold. */
function blockElement(at: HTMLElement, on: CommentOn): Element | null {
  if (on.kind === 'reply_block')
    return at.querySelector(`[${REPLY_BLOCK_ATTRIBUTE}="${CSS.escape(on.tag)}"][${REPLY_BLOCK_ID_ATTRIBUTE}="${CSS.escape(on.id)}"]`)
  const block = documentBlockOf(on)
  return block ? documentBlockPlace(at, block) : null
}

/**
 * The live range of `item` as its text renders now: its words, or the picture
 * or block it names, whole.
 */
function liveRange(item: Omit<Placed, 'id'>): Range | null {
  const at = props.textOf(item.on)
  if (!at)
    return null
  if (inBlock(item.on)) {
    const block = blockElement(at, item.on)
    if (!block)
      return null
    const range = document.createRange()
    range.selectNode(block)
    return range
  }
  if (!item.picture)
    return rangeOf(at, item)
  const image = pictureOf(at, item, item.quote)
  if (!image)
    return null
  const range = document.createRange()
  range.selectNode(image)
  return range
}

/**
 * The own text of each text read during one measure, by its element: placing
 * splits and joins the text's nodes, but leaves its characters as they are.
 */
const ownTexts = new Map<HTMLElement, string>()

function ownText(at: HTMLElement): string {
  let text = ownTexts.get(at)
  if (text === undefined) {
    text = ownTextOf(at)
    ownTexts.set(at, text)
  }
  return text
}

/**
 * Where each comment's words were found again in a text, by the comment's id,
 * with the own text they were found in: a text that did not change is not
 * searched again, as each measure would.
 */
const foundIn = new WeakMap<HTMLElement, { text: string, anchors: Map<string, TextAnchor | null> }>()

/** Where `item`'s words stand in the text `at`, which changed since it was made (`matchQuote`); null for words it no longer holds. */
function foundAgain(at: HTMLElement, item: Placed): TextAnchor | null {
  const text = ownText(at)
  let found = foundIn.get(at)
  if (found?.text !== text) {
    found = { text, anchors: new Map() }
    foundIn.set(at, found)
  }
  if (!found.anchors.has(item.id))
    found.anchors.set(item.id, matchQuote(text, item.quote, { prefix: item.prefix, suffix: item.suffix, hint: item.start }))
  return found.anchors.get(item.id) ?? null
}

/**
 * `item`'s live range while the text still holds what it quotes: its words,
 * read as the page reads a selection's (`selectedText`), with the text kept
 * around them, or its picture or block, which `liveRange` checks. Words
 * that no longer stand at their offsets, as in a document changed above
 * them, are found again by their quote and the text around them
 * (`foundAgain`).
 */
function heldRange(item: Placed): Range | null {
  const range = liveRange(item)
  if (inBlock(item.on) || item.picture)
    return range
  const at = props.textOf(item.on)
  if (!at)
    return null
  if (range && selectedText(range) === item.quote && contextHolds(ownText(at), item, item))
    return range
  const found = foundAgain(at, item)
  return found ? rangeOf(at, found) : null
}

// --- What the page's one comment field does for a selection or a picture of the text.

const keepPicture = useKeepPicture()

/** Whether the text `on` names takes side questions: a reply's, where the host takes them and the page may ask. */
function asks(on: CommentOn): boolean {
  return !!props.asking && on.kind === 'reply' && may('ask')
}

/** What a remark on the text `on` names can be: a comment while the page may send, a side question where it asks. */
function ways(on: CommentOn): ('comment' | 'ask')[] {
  return [...(may('send') ? ['comment' as const] : []), ...(asks(on) ? ['ask' as const] : [])]
}

/**
 * Comment, and Ask on a reply, for `selected`, the text's own words the page's
 * selection takes as the page read it (`readSelection`), in `text`: the
 * comment quotes them, as Copy copies them. They are disabled while a reply is
 * still being written, read where the tool is drawn, so they turn enabled as
 * the reply ends under a selection that stays. None for a selection outside
 * the rendered text.
 */
function selectionTools(text: CommentedText, selected: ResolvedSelection, streaming: () => boolean): ContextMenuEntry[] {
  // A phone takes no remark on a selection or a picture.
  if (phone.value)
    return []
  const anchor = anchorOf(text.text, selected.range)
  if (!anchor)
    return []
  // Read where the tool is drawn: it turns enabled as the reply ends under a
  // selection that stays.
  const tool = (kind: 'comment' | 'ask') => ({
    icon: kind === 'comment' ? MessageSquarePlus : MessageCircleQuestionMark,
    label: kind === 'comment' ? t('comments.comment') : t('ask.ask'),
    get disabled() {
      return streaming()
    },
    disabledReason: t('comments.waitReply'),
    run: () => chooseWay(kind),
  })
  return ways(text.on).map(tool)
}

/**
 * Comment and Ask for the picture `image` of a reply's `text`: each opens the
 * page's one comment field on the picture. They are disabled while the reply
 * is being written, as for its words. None for a picture the reply does not
 * hold, as one in a side question's card.
 */
function pictureTools(text: CommentedText, image: HTMLImageElement, streaming: () => boolean): ContextMenuEntry[] {
  // A phone takes no remark on a selection or a picture.
  if (phone.value)
    return []
  const anchor = pictureAnchor(text.text, image)
  if (!anchor)
    return []
  const actions = fieldActions(text.on, anchor, pictureQuote(image), null, streaming, true)
  const tool = (kind: 'comment' | 'ask') => ({
    icon: kind === 'comment' ? MessageSquarePlus : MessageCircleQuestionMark,
    label: kind === 'comment' ? t('comments.comment') : t('ask.ask'),
    get disabled() {
      return streaming()
    },
    disabledReason: t('comments.waitReply'),
    run: () => openPictureField({ image, actions, way: kind }),
  })
  return ways(text.on).map(tool)
}

/**
 * What the page's one comment field does for the words or the picture `anchor`
 * names in the text `on` names, which `quote` quotes, with the text `context`
 * around the words, which a comment keeps:
 *
 * - Comment waits with the other comments, and the composer takes the focus
 *   once the field has closed, so Return sends them.
 * - Ask asks a side question, on a reply where the host takes them.
 * - Send sends the comment alone now, where the host can.
 *
 * A picture goes as where its bytes are, which for a picture of the web the page
 * keeps first; a failure says why and leaves the field open with its words.
 */
function fieldActions(
  on: CommentOn,
  anchor: TextAnchor & { at: number },
  quote: string,
  context: { prefix: string, suffix: string } | null,
  streaming: () => boolean,
  picture = false,
): SelectionFieldActions {
  const placed = { on, start: anchor.start, end: anchor.end, quote }
  const withPicture = (kind: 'comment' | 'ask', make: (kept: { picture?: MediaSource }) => void): void | Promise<void> => {
    if (!picture)
      return make({})
    return (async () => {
      try {
        const at = props.textOf(on)
        const image = at ? pictureOf(at, anchor, quote) : null
        if (!image)
          throw new Error('The picture is no longer in the reply.')
        make({ picture: await pictureSource(image, keepPicture) })
      } catch (error) {
        reportError(t(kind === 'ask' ? 'ask.pictureFailed' : 'comments.pictureFailed'), error, {
          site: kind === 'ask' ? 'ask.pictureFailed' : 'comments.pictureFailed',
          userVisible: true,
        })
        throw error
      }
    })()
  }
  const comment = (content: DraftMessage, kept: { picture?: MediaSource }): WaitingComment =>
    ({ id: crypto.randomUUID(), ...placed, ...context, at: anchor.at, ...kept, content })
  // The field floats outside the list, which sees none of its acts: a box or a
  // card it opens is the reader's change of the text, which keeps the line it
  // stands under where it was, even at the list's end (`holdForReader`).
  const holdLine = (): void => {
    const range = liveRange({ ...placed, picture: picture || undefined })
    const end = range?.endContainer
    const element = end instanceof Element ? end : end?.parentElement
    if (range && element)
      props.holdForReader?.(element, range.getBoundingClientRect().bottom)
  }
  const { sendNow } = props.commenting
  return {
    files: props.commenting.files,
    comment: (written) => withPicture('comment', (kept) => {
      holdLine()
      props.commenting.add(comment(written, kept))
    }),
    commented: () => composer.focus(),
    ask: on.kind === 'reply' && asks(on)
      ? (written) => withPicture('ask', (kept) => {
        holdLine()
        props.asking?.ask({ id: crypto.randomUUID(), blockId: on.blockId, start: placed.start, end: placed.end, quote, ...kept, question: written })
      })
      : undefined,
    send: sendNow ? (written) => withPicture('comment', (kept) => sendNow(comment(written, kept))) : undefined,
    get unavailable() {
      return streaming() ? t('comments.waitReply') : null
    },
  }
}

/**
 * What the page's one comment field does for `selected`, the text's own words
 * the page's selection takes, in `text` (`fieldActions`). None for a
 * selection outside the rendered text.
 */
function selectionField(text: CommentedText, selected: ResolvedSelection, streaming: () => boolean): SelectionFieldActions | null {
  if (phone.value)
    return null
  const anchor = anchorOf(text.text, selected.range)
  if (!anchor)
    return null
  const { start, end, context } = anchor
  return fieldActions(text.on, { start, end, at: start }, selected.text, context, streaming)
}

let quotedToCopy: string | undefined
const { copy: copyQuoted } = useCopy(() => quotedToCopy)

const blockScope = effectScope()
const blockBridges = new Map<string, { source: symbol; commenting: ReplyBlockCommenting; streaming: () => boolean }>()

/**
 * Returns the cached commenting bridge for the `index`-th reply block
 * `(blockId, tag, id)` in this layer (`bridge`).
 */
function blockCommenting(
  blockId: string,
  tag: string,
  id: string,
  index: number,
  streaming: () => boolean,
): ReplyBlockCommenting {
  return bridge(`reply:${blockId}:${tag}:${id}:${index}`, {
    stands: ({ on }) => on.kind === 'reply_block' && on.blockId === blockId && on.tag === tag && on.id === id,
    on: (title) => onReplyBlock(blockId, tag, id, title),
    revealed: () => {
      const target = props.revealedBlockComment
      if (!target || target.blockId !== blockId || target.tag !== tag || target.replyBlockId !== id)
        return null
      return { id: target.id, seq: target.seq }
    },
  }, streaming)
}

/**
 * Returns the cached commenting bridge for the block a document draws from
 * its source, the `number`-th of `tag` in the document `on` names
 * (`bridge`): the comments that stand in it now (`blockNumbers`). The pill
 * shows its comments' boxes under the block, with no reveal inside its frame.
 */
function documentBlockCommenting(on: CommentOn, tag: string, number: number): ReplyBlockCommenting {
  return bridge(`document:${JSON.stringify(on)}:${tag}:${number}`, {
    stands: (comment) => sameDocument(comment.on, on) && documentBlockOf(comment.on)?.tag === tag && blockNumbers.value.get(comment.id) === number,
    on: (title) => onDocumentBlock(on, { tag, number, title }),
    revealed: () => null,
  }, () => false)
}

/**
 * The commenting bridge `key` names for a block in this layer: the marks of
 * the comments that `stands` says stand in it, and a selection in it, which
 * comments on `on` of the block's title. It is made once inside `blockScope`
 * so re-renders never churn props or leak computed watchers. Always returned
 * on a phone too so existing comments still paint their marks inside the
 * block, while ignoring new selections there.
 */
function bridge(
  key: string,
  block: {
    stands: (comment: MarkedComment) => boolean
    on: (title: string) => CommentOn
    revealed: () => { id: string; seq: number } | null
  },
  streaming: () => boolean,
): ReplyBlockCommenting {
  const existing = blockBridges.get(key)
  if (existing) {
    existing.streaming = streaming
    return existing.commenting
  }
  const source = Symbol(key)
  const entry = { source, streaming, commenting: null as unknown as ReplyBlockCommenting }
  blockScope.run(() => {
    const marks = computed<readonly ReplyBlockMark[]>(() =>
      marked.value
        .filter((comment) => block.stands(comment))
        .map((comment) => ({
          id: comment.id,
          start: comment.start,
          end: comment.end,
          quote: comment.quote,
          prefix: comment.prefix ?? '',
          suffix: comment.suffix ?? '',
          sent: comment.sent,
        })),
    )
    const revealed = computed(block.revealed)
    entry.commenting = {
      marks,
      revealed,
      consumeReveal: (seq) => emit('consumeReveal', seq),
      pointer: (down) => {
        if (!phone.value)
          reportBlockPress(source, down)
      },
      select: (selection) => {
        if (!selection || phone.value) {
          reportBlockSelection(source, null)
          return
        }
        const on = block.on(selection.title)
        const base = fieldActions(
          on,
          { start: selection.start, end: selection.end, at: selection.start },
          selection.quote,
          { prefix: selection.prefix, suffix: selection.suffix },
          () => entry.streaming(),
        )
        reportBlockSelection(source, {
          source,
          start: selection.start,
          end: selection.end,
          rect: selection.rect,
          element: selection.element,
          pressing: selection.pressing,
          clear: selection.clear,
          actions: {
            ...base,
            copy: () => {
              quotedToCopy = selection.quote
              void copyQuoted()
            },
          },
        })
      },
    }
  })
  blockBridges.set(key, entry)
  return entry.commenting
}

defineExpose({ selectionTools, selectionField, pictureTools, blockCommenting, documentBlockCommenting })

/** The message of the waiting comment `id`, which its Edit opens; none for a sent one. */
/** Whether the comment `id` is one an open edit holds and can take out. */
function editedRemoves(id: string): boolean {
  const edited = props.commenting.edited
  return !!edited?.remove && edited.comments.some((comment) => comment.id === id)
}

function waitingMessage(id: string): DraftMessage | undefined {
  return props.commenting.waiting.find((comment) => comment.id === id)?.content
}

/**
 * Saves the edit of the waiting comment `id`, and the composer takes the
 * focus, as after a new comment, so Return sends the comments.
 */
function saveEdit(id: string, content: DraftMessage): void {
  props.commenting.edit(id, content)
  composer.focus()
}

// --- Each box's and card's place in its reply.

/** The place of each comment (`comment:<id>`) and side question (`ask:<id>`). */
const places = new Map<string, HTMLElement>()

function placeOf(key: string): HTMLElement {
  let place = places.get(key)
  if (!place) {
    place = createPlace()
    places.set(key, place)
  }
  return place
}

/** Lets go of the places whose comment or side question went. */
function prune(keys: ReadonlySet<string>): void {
  for (const [key, place] of places) {
    if (!keys.has(key)) {
      place.remove()
      places.delete(key)
    }
  }
}

// --- Side questions: each card under its line, open or folded to its header.

const questions = keptComputed(() => props.asking?.questions ?? [])
/** What each card's follow-up field holds. */
const replies = ref<Record<string, { message: DraftMessage }>>({})
/** The reads of the cards' transcripts asked for, each once (`readKey`). */
const asked = new Set<string>()

function replyOf(id: string): { message: DraftMessage } {
  return (replies.value[id] ??= { message: { text: '', fileIds: [] } })
}

// A follow-up's files stay with what it holds, also while its card is folded
// or out of view.
const replyHolder = (id: string) => `reply-${id}`
watch(() => Object.entries(replies.value).map(([id, reply]) => [id, reply.message.fileIds] as const), (now, before) => {
  for (const [id, ids] of now)
    props.commenting.files.hold(replyHolder(id), ids.length > 0 ? ids : null)
  for (const [id] of before ?? []) {
    if (!now.some(([held]) => held === id))
      props.commenting.files.hold(replyHolder(id), null)
  }
}, { deep: true })
onBeforeUnmount(() => {
  for (const id of Object.keys(replies.value))
    props.commenting.files.hold(replyHolder(id), null)
})

// Each card reads what it needs of its transcript, each first question and
// answer, a page at a time, each read asked once.
watch(questions, (shown) => {
  for (const question of shown) {
    const key = readKey(question)
    const page = pageToRead(question)
    if (key && page && !asked.has(key)) {
      asked.add(key)
      props.asking?.read(question.id, page)
    }
  }
}, { immediate: true })

// --- Layout: the places, the marks and the pictures' outlines.

const layer = ref<HTMLElement>()
/**
 * The outline of each picture a comment or a side question stands on, over the
 * list.
 */
const outlines = shallowRef<{ key: string; kind: MarkKind; top: number; left: number; width: number; height: number }[]>([])
const owner = Symbol('comment-layer')
/** The list's width the places were set at: another wraps the lines again. */
let placedWidth = 0

function measure(): void {
  const base = props.root?.getBoundingClientRect()
  if (!base)
    return
  if (base.width !== placedWidth) {
    clearPlaces(places.values())
    placedWidth = base.width
  }
  ownTexts.clear()
  readBlocks()
  const keys = new Set<string>()
  const remark = (key: string, item: Placed): Remark => {
    keys.add(key)
    return { place: placeOf(key), root: props.textOf(item.on), range: () => heldRange(item), lost: lost.value.has(item.id) }
  }
  const remarks = [
    ...marked.value.map((comment) => remark(`comment:${comment.id}`, comment)),
    ...questions.value.map((question) => remark(`ask:${question.id}`, questionPlaced(question))),
  ]
  prune(keys)
  placeRemarks(remarks)
  // Read once the places are set: placing split and joined the words' text.
  const ranges: Record<MarkKind, Range[]> = { 'comment': [], 'comment-sent': [], 'ask': [] }
  const nextOutlines: typeof outlines.value = []
  const outline = (key: string, kind: MarkKind, range: Range) => {
    const rect = range.getBoundingClientRect()
    nextOutlines.push({ key, kind, top: rect.top - base.top, left: rect.left - base.left, width: rect.width, height: rect.height })
  }
  for (const comment of marked.value) {
    // Blocks paint their own highlights inside their frame; only their boxes
    // stand in the text under the block.
    if (inBlock(comment.on))
      continue
    // A block that no longer holds the text or the picture it quotes shows no
    // mark, and no box.
    const range = heldRange(comment)
    if (!range)
      continue
    const kind = comment.sent ? 'comment-sent' : 'comment'
    if (comment.picture)
      outline(comment.id, kind, range)
    else
      ranges[kind].push(...aroundPlaces(range))
  }
  for (const question of questions.value) {
    const range = heldRange(questionPlaced(question))
    if (!range)
      continue
    if (question.picture)
      outline(question.id, 'ask', range)
    else
      ranges.ask.push(...aroundPlaces(range))
  }
  outlines.value = nextOutlines
  publishMarks(owner, ranges)
  ownTexts.clear()
}

/**
 * Reads where each comment on a document stands now: the block of each one
 * on a block the document draws (`blockNumbers`), and which ones the
 * document no longer holds the words or the block of (`lost`). Each is set
 * only when it changed, so a measure that finds them as they were redraws
 * nothing. A waiting comment whose block took another number takes it too
 * (`ReplyCommenting.move`), so the next change of the document starts from
 * where the block stands now.
 */
function readBlocks(): void {
  const numbers = new Map<string, number | null>()
  const gone = new Set<string>()
  const waiting = new Set(props.commenting?.waiting.map((comment) => comment.id))
  for (const comment of marked.value) {
    const at = onDocument(comment.on) ? props.textOf(comment.on) : null
    if (!at)
      continue
    const block = documentBlockOf(comment.on)
    if (block) {
      const place = documentBlockPlace(at, block)
      const number = place ? Number(place.getAttribute(SOURCE_BLOCK_NUMBER_ATTRIBUTE)) : null
      numbers.set(comment.id, number)
      if (number === null)
        gone.add(comment.id)
      else if (number !== block.number && waiting.has(comment.id))
        props.commenting?.move(comment.id, onDocumentBlock(comment.on, { ...block, number }))
    } else if (!comment.picture && !heldRange(comment))
      gone.add(comment.id)
  }
  const before = blockNumbers.value
  if (numbers.size !== before.size || [...numbers].some(([id, number]) => before.get(id) !== number))
    blockNumbers.value = numbers
  if (gone.size !== lost.value.size || [...gone].some((id) => !lost.value.has(id)))
    lost.value = gone
}

let frame = 0
function schedule(): void {
  if (frame === 0) {
    frame = requestAnimationFrame(() => {
      frame = 0
      measure()
    })
  }
}

/**
 * Copy of a selection that crosses a box or a card copies the text's words
 * alone, as the selection's menu does: the boxes stand in the text but are none
 * of it.
 */
function copyWords(event: ClipboardEvent): void {
  const selection = window.getSelection()
  if (!selection || selection.isCollapsed || selection.rangeCount === 0 || !event.clipboardData)
    return
  const range = selection.getRangeAt(0)
  const crossed = [...places.values()].filter((place) => place.isConnected && range.intersectsNode(place))
  if (crossed.length === 0 || crossed.some((place) => place.contains(range.commonAncestorContainer)))
    return
  const html = document.createElement('div')
  html.append(range.cloneContents())
  for (const place of html.querySelectorAll(`[${PLACE_ATTRIBUTE}]`))
    place.remove()
  event.clipboardData.setData('text/plain', selectedText(range))
  event.clipboardData.setData('text/html', html.innerHTML)
  event.preventDefault()
}

/** A change inside a box or a card, as an answer streaming, moves no words. */
function insidePlace(node: Node): boolean {
  const element = node instanceof Element ? node : node.parentElement
  return element?.closest(`[${PLACE_ATTRIBUTE}]`) != null
}

// The root comes and goes with its host: everything that follows it, its
// text's changes and sizes, is released with it.
watch(() => props.root, (root, _before, onCleanup) => {
  if (!root)
    return
  root.addEventListener('copy', copyWords)
  placedWidth = 0
  onCleanup(() => root.removeEventListener('copy', copyWords))
}, { immediate: true })

/** Whether a comment or a side question stands on the text, whose places follow the words. */
const placing = computed(() => marked.value.length > 0 || questions.value.length > 0)

// The words are followed only while something stands on them: a reply that
// streams with nothing to place is measured for nothing.
watch([() => props.root, placing], ([root, any], _before, onCleanup) => {
  if (!root || !any)
    return
  // This layer stands in the root too: its own changes move no reply.
  const mutations = new MutationObserver((records) => {
    if (records.some((record) => !layer.value?.contains(record.target) && !insidePlace(record.target)))
      schedule()
  })
  // A row the list moves changes its style; a reply that streams, its text.
  mutations.observe(root, { childList: true, subtree: true, characterData: true, attributes: true, attributeFilter: ['style'] })
  const sizes = new ResizeObserver(schedule)
  sizes.observe(root)
  schedule()
  onCleanup(() => {
    mutations.disconnect()
    sizes.disconnect()
  })
}, { immediate: true })

watch([marked, questions], schedule)

onBeforeUnmount(() => {
  cancelAnimationFrame(frame)
  blockScope.stop()
  for (const entry of blockBridges.values())
    reportBlockSelection(entry.source, null)
  blockBridges.clear()
  publishMarks(owner, null)
  for (const place of places.values())
    place.remove()
  places.clear()
})
</script>

<template>
  <!-- What stands over the text: the pictures' outlines. -->
  <div ref="layer" data-comment-layer class="pointer-events-none absolute inset-0 z-20">
    <div
      v-for="frame in outlines"
      :key="frame.key"
      :data-picture-outline="frame.kind"
      class="picture-outline absolute"
      :class="`picture-outline-${frame.kind}`"
      :style="{ top: `${frame.top}px`, left: `${frame.left}px`, width: `${frame.width}px`, height: `${frame.height}px` }"
    />
  </div>

  <!-- Each comment's box, under its line in the text. -->
  <Teleport v-for="comment in marked" :key="comment.id" :to="placeOf(`comment:${comment.id}`)">
    <CommentItem
      class="my-2"
      :data-comment-id="comment.id"
      :markdown="comment.markdown"
      :attachments="comment.attachments"
      :editing-message="waitingMessage(comment.id)"
      :files="commenting.files"
      :sent="comment.sent"
      :lost-quote="lost.has(comment.id) ? comment.quote : undefined"
      :deletable="editedRemoves(comment.id)"
      @save="saveEdit(comment.id, $event)"
      @delete="comment.sent ? commenting.edited?.remove?.(comment.id) : commenting.remove(comment.id)"
    />
  </Teleport>

  <!-- Each side question's card, under its line in the reply. -->
  <template v-if="asking">
    <Teleport v-for="question in questions" :key="question.id" :to="placeOf(`ask:${question.id}`)">
      <AskCard
        class="my-2"
        :folded="question.folded"
        :deletable="unanswered(question)"
        :title="question.title"
        :turns="cardContent(question).turns"
        :failure="cardContent(question).failure"
        :failure-facts="question.failures[cardContent(question).failure?.id ?? ''] ?? null"
        :reply="replyOf(question.id).message"
        :files="commenting.files"
        @update:reply="replyOf(question.id).message = $event"
        @ask="asking.followUp(question.id, $event)"
        @retry="asking.retry(question.id)"
        @stop="asking.stop(question.id)"
        @collapse="asking.fold(question.id, true)"
        @expand="asking.fold(question.id, false)"
        @delete="asking.remove(question.id)"
        @open-full="asking.openFull?.(question.id)"
      />
    </Teleport>
  </template>
</template>
