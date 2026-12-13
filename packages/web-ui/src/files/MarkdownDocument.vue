<script setup lang="ts">
import { computed, onBeforeUnmount, ref, shallowRef, watch } from 'vue'
import { keptComputed } from '../infra/keep-same'
import {
  renderMarkdownDocument,
  SOURCE_BLOCK_ATTRIBUTE,
  SOURCE_BLOCK_ID_ATTRIBUTE,
  SOURCE_BLOCK_NUMBER_ATTRIBUTE,
  type DocumentPlace,
  type RenderedDocument,
  type SourceBlock,
} from '../markdown/document'
import { followMathWait } from '../markdown/math'
import { SOURCE_LINE_ATTRIBUTE, sourceLineAt } from '../markdown/source-lines'
import { markFound } from '../ui/found-highlight'
import { drawnScale, revealElement } from '../ui/reveal'
import { rangeOf } from '../agent/comments/anchors'
import { useDocumentImages } from './document-images'
import type { FileContents } from './types'
import { useMarkdownRenderVersion } from '../markdown/render-version'
import { useTheme } from '../theme/appTheme'
import { useContentScrollers } from '../composables/useContentScrollers'
import ScrollArea from '../ui/ScrollArea.vue'
import RegionStatus from '../ui/RegionStatus.vue'
import CodeBlockCopy from '../markdown/CodeBlockCopy.vue'
import { vContextMenu, type ContextMenuDeclaration } from '../ui/context-menu'
import CommentLayer from '../agent/comments/CommentLayer.vue'
import { sameDocument, shownComment, type CommentedText, type ShownComment } from '../agent/comments/comments'
import { PLACE_ATTRIBUTE } from '../agent/comments/lines'
import { useConversationComments, useDocumentOn } from '../agent/comments/document-comments'
import { SourceBlockScope, useSourceBlocks, type DrawnSourceBlock } from '../plugins/page'
import { REGION_WAIT_MS } from '../infra/region-wait'
import { pageLog } from '../infra/log'
import { errorFields } from '../infra/errors'
import { t } from './locales/text'

/**
 * A Markdown file rendered as a document. A link to a file asks the host to open
 * it, a `#` link scrolls the document to its heading or anchor, and a web link
 * opens in a new tab of the web browser.
 *
 * Opened at a line, it brings what shows the line into view and marks it for
 * a moment, as a code view marks its line: the block that starts on or before
 * it, and a code block's line itself (`source-lines.ts`). It does so when it
 * first shows the file and for each new line, not for a new text of the file.
 *
 * Its words take comments as a reply's do, where the conversation's page and
 * the document's host take them (`document-comments.ts`): a selection offers
 * Comment, and each comment's mark and box stand on the words it quotes until
 * a message takes it, which its bubble then keeps: a document the agent goes
 * on changing carries only what is still to be sent. A sent comment shows
 * again only while an open edit of its message can take it out, with Delete.
 *
 * A fenced block `jush-<tag>` of a tag a plugin's page draws, such as a
 * widget's page in `jush-widget`, is drawn in its place as the reply block
 * would be, from what the block holds; one its plugin does not draw shows as
 * its code. A document with such blocks shows once each is answered, with a
 * spinner after a moment, so nothing in it moves as they arrive; a new text of
 * it keeps each block it still has as it is, its page loaded. A block's words
 * take comments as a reply block's do, its box under the block.
 */
const props = defineProps<{
  text: string
  place: DocumentPlace
  /** The Device's files, which the document's images show as the device has them now. */
  contents?: FileContents
  /** Counts the times the document was read again; each time, the images that did not load try again. */
  reloads?: number
  /** The line of the source the document was opened at, from 1. */
  line?: number | null
}>()
const emit = defineEmits<{ open: [path: string] }>()

const renderVersion = useMarkdownRenderVersion()
const { theme } = useTheme()

// --- The blocks pages draw from the document's fenced blocks.

const sources = useSourceBlocks()
const sourceTags = computed(() => new Set(sources.blocks.value.keys()))
/**
 * What each fenced block of a tag a page draws answered, by its tag and
 * source: the block it draws as, or null for one that shows as its code, as
 * one whose read failed does until the document's text changes. Only the
 * blocks of the renders the preview shows or would show are kept.
 */
const answers = shallowRef<ReadonlyMap<string, DrawnSourceBlock | null>>(new Map())
/** The blocks asked for that have not answered yet. */
const asking = new Set<string>()
/** The text of the document each block's read failed in. */
const failedIn = new Map<string, string>()
const sourceKey = (block: { tag: string, source: string }) => `${block.tag}\n${block.source}`

const rendered = computed(() => {
  // The highlighter or KaTeX arriving, or the theme changing, renders the code and math anew.
  void renderVersion.value
  const answered = answers.value
  // The theme also picks the images made for it.
  return renderMarkdownDocument(props.text, props.place, theme.value, {
    tags: sourceTags.value,
    drawn: (tag, source) => {
      const drawn = answered.get(sourceKey({ tag, source }))
      return drawn ? { id: drawn.id, title: sources.blocks.value.get(tag)?.block.title?.(drawn.facts) ?? null } : null
    },
  })
})

/** The block `block`'s source draws as; null for one its plugin does not draw, or whose read in `text` failed. */
async function readSource(block: SourceBlock, text: string): Promise<DrawnSourceBlock | null> {
  const page = sources.blocks.value.get(block.tag)?.page
  if (!page)
    return null
  try {
    return await sources.read(page.plugin, block.tag, block.source)
  } catch (error) {
    pageLog.warn('source_block.read_failed', { tag: block.tag, ...errorFields(error) })
    failedIn.set(sourceKey(block), text)
    return null
  }
}

/**
 * Asks for `blocks` together and keeps what they answer, letting go of the
 * answers of blocks no render the preview shows or would show has.
 */
async function ask(blocks: readonly SourceBlock[]): Promise<void> {
  const text = props.text
  for (const block of blocks) {
    asking.add(sourceKey(block))
    failedIn.delete(sourceKey(block))
  }
  const read = await Promise.all(blocks.map(async (block) => [sourceKey(block), await readSource(block, text)] as const))
  for (const [key] of read)
    asking.delete(key)
  const held = new Set([...rendered.value.sourceBlocks, ...shown.value?.sourceBlocks ?? []].map(sourceKey))
  answers.value = new Map([...answers.value, ...read].filter(([key]) => held.has(key)))
  for (const key of [...failedIn.keys(), ...generations.value.keys()]) {
    if (!held.has(key)) {
      failedIn.delete(key)
      forget(key)
    }
  }
}

// The blocks a render finds that have no answer are asked for together, and
// the document shows them once all have answered; one whose read failed is
// asked again once the document's text changes.
watch(() => rendered.value.sourceBlocks, (found) => {
  const fresh = new Map<string, SourceBlock>()
  for (const block of found) {
    const key = sourceKey(block)
    const failed = failedIn.get(key)
    if (!asking.has(key) && (!answers.value.has(key) || (failed !== undefined && failed !== props.text)))
      fresh.set(key, block)
  }
  if (fresh.size > 0)
    void ask([...fresh.values()])
}, { immediate: true })

/** Whether a block the latest render found waits for its answer. */
const waiting = computed(() => rendered.value.sourceBlocks.some((block) => !answers.value.has(sourceKey(block))))

/**
 * How many times each block, by its source, was asked for again after its
 * frame found its document gone, as when the backend started again: its
 * component is mounted anew each time, and its frame loads the document the
 * backend holds again.
 */
const generations = shallowRef<ReadonlyMap<string, number>>(new Map())
function forget(key: string): void {
  if (generations.value.has(key))
    generations.value = new Map([...generations.value].filter(([each]) => each !== key))
}
/**
 * The blocks asked for again since the document's text changed: each once,
 * so a document the backend cannot serve shows its block as unavailable
 * rather than asking without end.
 */
const askedAgain = new Set<string>()
watch(() => props.text, () => askedAgain.clear())
/** A drawn block's frame telling the page its document could not be served (`blocks.rs`). */
function onFrameMessage(event: MessageEvent): void {
  if (event.data?.replyBlock !== 'unavailable')
    return
  const block = drawnBlocks.value.find((each) => [...each.place.querySelectorAll('iframe')].some((frame) => frame.contentWindow === event.source))
  if (!block || askedAgain.has(block.source))
    return
  askedAgain.add(block.source)
  void ask([block.found]).then(() => {
    generations.value = new Map([...generations.value, [block.source, (generations.value.get(block.source) ?? 0) + 1]])
  })
}
window.addEventListener('message', onFrameMessage)
onBeforeUnmount(() => window.removeEventListener('message', onFrameMessage))

const scrollArea = ref<InstanceType<typeof ScrollArea>>()
const root = computed(() => scrollArea.value?.el)
useContentScrollers(root)

// --- Comments on the document's words.

const conversationComments = useConversationComments()
const documentOn = useDocumentOn()
/** The page the article and its comments stand in. */
const page = ref<HTMLElement | null>(null)
const article = ref<HTMLElement | null>(null)
/** What the document's comments stand on; null where it takes none. */
const on = computed(() => documentOn(props.place.path))
const comments = computed(() => (on.value ? conversationComments() : null))
/** The sent comments the document draws: those an open edit holds while it can take them out. */
const editable = keptComputed<ShownComment[]>(() => {
  const edited = comments.value?.commenting.edited
  return edited?.remove ? edited.comments.map(shownComment) : []
})
const layer = ref<InstanceType<typeof CommentLayer>>()

/** The article as the text comments stand on; none while it takes none. */
function commented(): CommentedText | null {
  return on.value && article.value ? { on: on.value, text: article.value } : null
}

/** A document is no reply being written: its tools are never waiting. */
const written = () => false

/**
 * Whether the reader is writing on the document: words of it selected, which
 * the comment field stands for, or the editor of a comment's box in it
 * focused. The document keeps the text it shows until they are done, so a
 * change of the file, as the agent writing it, neither closes the field nor
 * takes away what they typed; the new text shows then.
 */
const writing = ref(false)
function readWriting(): void {
  const at = article.value
  const selection = window.getSelection()
  const selected = !!selection && !selection.isCollapsed && selection.rangeCount > 0
    && !!at?.contains(selection.getRangeAt(0).commonAncestorContainer)
  writing.value = on.value !== null && !!at && (selected || at.contains(document.activeElement))
}
// Focus moves after `focusout`: read where it went once it is there.
const readSoon = () => requestAnimationFrame(readWriting)
document.addEventListener('selectionchange', readWriting)
document.addEventListener('focusin', readSoon)
document.addEventListener('focusout', readSoon)
onBeforeUnmount(() => {
  document.removeEventListener('selectionchange', readWriting)
  document.removeEventListener('focusin', readSoon)
  document.removeEventListener('focusout', readSoon)
})
/**
 * The render the article shows, of the file it is of: the latest, unless the
 * reader is writing on it or its blocks wait for their answers.
 */
const lastShown = shallowRef<{ path: string, render: RenderedDocument } | null>(
  waiting.value ? null : { path: props.place.path, render: rendered.value },
)
watch([rendered, writing, waiting], ([latest, held, blocked]) => {
  if (!held && !blocked)
    lastShown.value = { path: props.place.path, render: latest }
})
/** The render the article shows; none before the file's first is ready, another file's never. */
const shown = computed(() => (lastShown.value?.path === props.place.path ? lastShown.value.render : null))
const shownHtml = computed(() => shown.value?.html ?? '')

/** Whether the first render has waited for its blocks longer than a moment, when a spinner shows in its place. */
const slow = ref(false)
watch(() => shown.value === null, (none, _before, onCleanup) => {
  slow.value = false
  if (!none)
    return
  const timer = setTimeout(() => {
    slow.value = true
  }, REGION_WAIT_MS)
  onCleanup(() => clearTimeout(timer))
}, { immediate: true })

/** Comment on the words selected; nothing more while the document takes no comments. */
const menu: ContextMenuDeclaration = {
  entries: () => [],
  text: true,
  selectionEntries: (selected) => {
    const text = commented()
    return text && layer.value ? layer.value.selectionTools(text, selected, written) : []
  },
  selectionField: (selected) => {
    const text = commented()
    return text && layer.value ? layer.value.selectionField(text, selected, written) : null
  },
}

/** A drawn block's place as its render made it: its tag, its number and its source's ID. */
const placeKey = (place: Element) => [SOURCE_BLOCK_ATTRIBUTE, SOURCE_BLOCK_NUMBER_ATTRIBUTE, SOURCE_BLOCK_ID_ATTRIBUTE]
  .map((name) => place.getAttribute(name)).join(':')

/**
 * Shows `html` in `at` in place of what it shows: every node of it new, but
 * each drawn block's place that the new render has too, which stays where it
 * stands with its component's page, since a frame moved or put back in the
 * document loads its page again. A block nested in a list or a quote is drawn
 * anew.
 */
function show(at: HTMLElement, html: string): void {
  const template = document.createElement('template')
  template.innerHTML = html
  const fresh = [...template.content.childNodes]
  const old = new Map<string, { place: Element, index: number }>()
  ;[...at.children].forEach((place, index) => {
    if (place.hasAttribute(SOURCE_BLOCK_ATTRIBUTE))
      old.set(placeKey(place), { place, index })
  })
  // The places kept, in the order they stand, so none moves.
  const kept = new Map<Node, Element>()
  let after = -1
  for (const node of fresh) {
    const was = node instanceof Element && node.hasAttribute(SOURCE_BLOCK_ATTRIBUTE) ? old.get(placeKey(node)) : undefined
    if (was && was.index > after) {
      kept.set(node, was.place)
      after = was.index
    }
  }
  const staying = new Set<Node>(kept.values())
  for (const node of [...at.childNodes]) {
    if (!staying.has(node))
      node.remove()
  }
  let next = at.firstChild
  for (const node of fresh) {
    const place = kept.get(node)
    if (place) {
      // The place keeps its page, and takes the line the new text puts it on.
      const line = (node as Element).getAttribute(SOURCE_LINE_ATTRIBUTE)
      if (line === null)
        place.removeAttribute(SOURCE_LINE_ATTRIBUTE)
      else
        place.setAttribute(SOURCE_LINE_ATTRIBUTE, line)
      next = place.nextSibling
    } else {
      at.insertBefore(node, next)
    }
  }
}

/**
 * The line the document shows, from when it is asked for until the reader
 * moves the document or the file's text changes. Images, drawn blocks and
 * formulas that take their room above it, a render that draws its nodes
 * anew, and a window put away and shown again leave it where it was
 * brought, as a browser keeps a page's fragment in view while the page
 * loads. `marked` says whether its mark has played, and `mark` is what
 * the mark plays on while it does.
 */
let held: { line: number, marked: boolean, mark: HTMLElement | null } | null = null

// The render in the article, each code block's Copy, as a message's has, in
// the frame the renderer gives it, and each drawn block's place.
const codeBlocks = shallowRef<HTMLElement[]>([])
const blockPlaces = shallowRef<HTMLElement[]>([])
watch([shownHtml, article], ([html, at]) => {
  if (at) {
    show(at, html)
    followMathWait(at)
    settle()
  }
  codeBlocks.value = [...at?.querySelectorAll<HTMLElement>('.code-block') ?? []]
  blockPlaces.value = [...at?.querySelectorAll<HTMLElement>(`[${SOURCE_BLOCK_ATTRIBUTE}]`) ?? []]
}, { immediate: true, flush: 'post' })

// --- The line the document was opened at.

// Each file, and each new line of it, is shown at its line.
watch([() => props.place.path, () => props.line], ([, line]) => {
  held = line ? { line, marked: false, mark: null } : null
  settle()
}, { immediate: true, flush: 'post' })
// A new text of the file leaves the reader where they are.
watch([() => props.text, () => props.place.path], (_now, [, path]) => {
  if (path === props.place.path)
    held = null
})
// The document's size changes as it settles, and as its window shows again.
const settling = new ResizeObserver(() => settle())
watch(article, (at, before) => {
  if (before)
    settling.unobserve(before)
  if (at)
    settling.observe(at)
})
onBeforeUnmount(() => settling.disconnect())

/** Shows line `line` again and marks it, as a second link to it asks. */
function revealLine(line: number): void {
  held = { line, marked: false, mark: null }
  settle()
}

/** The reader moves the document: the line it shows is theirs to leave. */
function letGo(): void {
  held = null
}

/**
 * Brings the held line into view, once the document is drawn: the block that
 * starts on or before it, or the document's start when none does, a closed
 * `<details>` around it opened, as a browser's find opens one. It is marked
 * the first time, and again when a render drew anew what its mark played on.
 */
function settle(): void {
  const at = article.value
  const scroller = root.value
  if (!held || !at || !scroller || shown.value === null || at.getClientRects().length === 0)
    return
  const found = sourceLineAt(at, held.line)
  if (!found) {
    scroller.scrollTop = 0
    held.marked = true
    return
  }
  for (let details = found.element.closest('details'); details; details = details.parentElement?.closest('details') ?? null)
    details.open = true
  const target = found.codeLine === null ? found.element : codeLineBox(found.element, found.codeLine)
  const line = target === found.element ? null : target
  if (held.marked && (held.mark === null || held.mark.isConnected)) {
    revealElement(target)
    line?.remove()
    return
  }
  const shownLine = held
  shownLine.marked = true
  shownLine.mark = target
  markFound(target)
  target.addEventListener('animationend', (event) => {
    if (event.animationName !== 'found-highlight')
      return
    line?.remove()
    if (shownLine.mark === target)
      shownLine.mark = null
  })
}

/**
 * A box over line `index` of a code block's code, from 0, across the block,
 * as tall as a line of the code, which brings that line into view and takes
 * its mark.
 */
function codeLineBox(code: HTMLElement, index: number): HTMLElement {
  const block = code.closest<HTMLElement>('.code-block') ?? code
  const text = code.textContent ?? ''
  let start = 0
  for (let skipped = 0; skipped < index; skipped++)
    start = text.indexOf('\n', start) + 1
  // The line's first character, or its line break when it is empty.
  const glyph = rangeOf(code, { start, end: start + 1 })?.getBoundingClientRect()
  const height = Number.parseFloat(getComputedStyle(code).lineHeight)
  const scale = drawnScale(block)
  const below = glyph
    ? (glyph.top + glyph.height / 2 - block.getBoundingClientRect().top) / scale
    : (code.getBoundingClientRect().top - block.getBoundingClientRect().top) / scale + height * (index + 0.5)
  const box = document.createElement('div')
  box.style.cssText = `position: absolute; inset-inline: 0; top: ${below - height / 2}px; height: ${height}px; pointer-events: none`
  block.append(box)
  return box
}

defineExpose({ revealLine })

/**
 * Each drawn block in its place: its page's component, with the ID and the
 * facts its source answered, its place among the document's blocks of its
 * tag, and its commenting bridge where the document takes comments.
 */
const drawnBlocks = computed(() => blockPlaces.value.flatMap((place) => {
  const tag = place.getAttribute(SOURCE_BLOCK_ATTRIBUTE) ?? ''
  const number = Number(place.getAttribute(SOURCE_BLOCK_NUMBER_ATTRIBUTE))
  const found = shown.value?.sourceBlocks.find((block) => block.tag === tag && block.number === number)
  const source = found ? sourceKey(found) : ''
  const drawn = answers.value.get(source)
  const pageBlock = sources.blocks.value.get(tag)
  if (!found || !drawn || !pageBlock)
    return []
  const commented = on.value && layer.value ? layer.value.documentBlockCommenting(on.value, tag, number) : null
  return [{
    key: `${placeKey(place)}:${generations.value.get(source) ?? 0}`,
    place,
    found,
    source,
    page: pageBlock.page,
    component: pageBlock.block.component,
    props: { id: drawn.id, facts: drawn.facts, number, ...(commented ? { comments: commented } : {}) },
  }]
}))

function follow(event: MouseEvent): void {
  const link = event.target instanceof Element ? event.target.closest('a') : null
  // A comment's box stands in the document but is none of it: its links are its own.
  if (!link || !root.value?.contains(link) || link.closest(`[${PLACE_ATTRIBUTE}]`))
    return
  const href = link.getAttribute('href') ?? ''
  if (href.startsWith('#')) {
    event.preventDefault()
    // A heading's id, or an older document's `<a name>` anchor. Only the
    // document scrolls; the page around it stays where it is.
    const anchor = CSS.escape(href.slice(1))
    const target = root.value.querySelector(`[id="${anchor}"], a[name="${anchor}"]`)
    if (target) {
      const offset = target.getBoundingClientRect().top - root.value.getBoundingClientRect().top
      root.value.scrollTo({ top: root.value.scrollTop + offset })
    }
    return
  }
  if (link.hasAttribute('data-file-link')) {
    event.preventDefault()
    emit('open', href)
  }
}

const { onError: onImageError, reload } = useDocumentImages({
  root: () => root.value,
  html: () => shownHtml.value,
  deviceFiles: () => rendered.value.deviceFiles,
  contents: () => props.contents,
})
watch(() => props.reloads, reload)

/** An image of the document that did not load; one in a comment's box standing in it is the box's. */
function onDocumentImageError(event: Event): void {
  if (!(event.target instanceof Element && event.target.closest(`[${PLACE_ATTRIBUTE}]`)))
    onImageError(event)
}
</script>

<template>
  <!-- The page a reply reads on: the transcript's surface, so a document and a reply look alike. -->
  <ScrollArea
    ref="scrollArea"
    class="h-full bg-surface"
    @click="follow"
    @wheel.passive="letGo"
    @touchmove.passive="letGo"
    @keydown="letGo"
    @pointerdown="letGo"
  >
    <!-- Until the document's blocks have answered: nothing for a moment, then a spinner. -->
    <RegionStatus v-if="shown === null" class="h-full" :class="{ invisible: !slow }" status="loading" :label="t('reading')" />
    <div v-else ref="page" class="relative">
      <!-- The render, sanitized by the document renderer, is put in by `show`. -->
      <article
        ref="article"
        v-context-menu="menu"
        class="markdown-body markdown-document select-text px-8 py-6 text-conversation text-fg-body"
        @error.capture="onDocumentImageError"
      />
      <CommentLayer
        v-if="on && comments"
        ref="layer"
        :root="page"
        :draws="(each) => !!on && sameDocument(each, on)"
        :text-of="(each) => (on && sameDocument(each, on) ? article : null)"
        :commenting="comments.commenting"
        :sent="editable"
      />
    </div>
  </ScrollArea>
  <Teleport v-for="(block, index) in codeBlocks" :key="index" :to="block">
    <CodeBlockCopy :block="block" />
  </Teleport>
  <Teleport v-for="block in drawnBlocks" :key="block.key" :to="block.place">
    <SourceBlockScope :page="block.page" :component="block.component" :props="block.props" />
  </Teleport>
</template>
