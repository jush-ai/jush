<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, shallowRef, watch } from 'vue'
import { renderMarkdownDocument, type DocumentPlace } from '../markdown/document'
import { followMathWait } from '../markdown/math'
import { useDocumentImages } from './document-images'
import type { FileContents } from './types'
import { useMarkdownRenderVersion } from '../markdown/render-version'
import { useTheme } from '../theme/appTheme'
import { useContentScrollers } from '../composables/useContentScrollers'
import ScrollArea from '../ui/ScrollArea.vue'
import CodeBlockCopy from '../markdown/CodeBlockCopy.vue'
import { vContextMenu, type ContextMenuDeclaration } from '../ui/context-menu'
import CommentLayer from '../agent/comments/CommentLayer.vue'
import { sameOn, type CommentedText } from '../agent/comments/comments'
import { PLACE_ATTRIBUTE } from '../agent/comments/lines'
import { useConversationComments, useDocumentOn } from '../agent/comments/document-comments'

/**
 * A Markdown file rendered as a document. A link to a file asks the host to open
 * it, a `#` link scrolls the document to its heading or anchor, and a web link
 * opens in a new tab of the web browser.
 *
 * Its words take comments as a reply's do, where the conversation's page and
 * the document's host take them (`document-comments.ts`): a selection offers
 * Comment, and each comment's mark and box stand on the words it quotes.
 */
const props = defineProps<{
  text: string
  place: DocumentPlace
  /** The Device's files, which the document's images show as the device has them now. */
  contents?: FileContents
  /** Counts the times the document was read again; each time, the images that did not load try again. */
  reloads?: number
}>()
const emit = defineEmits<{ open: [path: string] }>()

const renderVersion = useMarkdownRenderVersion()
const { theme } = useTheme()
const rendered = computed(() => {
  // The highlighter or KaTeX arriving, or the theme changing, renders the code and math anew.
  void renderVersion.value
  // The theme also picks the images made for it.
  return renderMarkdownDocument(props.text, props.place, theme.value)
})
const html = computed(() => rendered.value.html)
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
/** The rendered text the article shows: the latest, unless the reader is writing on it. */
const shownHtml = ref(html.value)
watch([html, writing], ([latest, held]) => {
  if (!held)
    shownHtml.value = latest
})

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

// Each code block's Copy, as a message's has, in the frame the renderer gives it.
const codeBlocks = shallowRef<HTMLElement[]>([])
watch(shownHtml, async () => {
  await nextTick()
  const body = root.value?.querySelector('.markdown-body')
  if (body)
    followMathWait(body)
  codeBlocks.value = [...root.value?.querySelectorAll<HTMLElement>('.code-block') ?? []]
}, { immediate: true, flush: 'post' })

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
  <ScrollArea ref="scrollArea" class="h-full bg-surface" @click="follow">
    <div ref="page" class="relative">
      <!-- eslint-disable-next-line vue/no-v-html -- sanitized by the document renderer -->
      <article
        ref="article"
        v-context-menu="menu"
        class="markdown-body markdown-document select-text px-8 py-6 text-conversation text-fg-body"
        @error.capture="onDocumentImageError"
        v-html="shownHtml"
      />
      <CommentLayer
        v-if="on && comments"
        ref="layer"
        :root="page"
        :draws="(each) => !!on && sameOn(each, on)"
        :text-of="(each) => (on && sameOn(each, on) ? article : null)"
        :commenting="comments.commenting"
        :sent="comments.sent"
      />
    </div>
  </ScrollArea>
  <Teleport v-for="(block, index) in codeBlocks" :key="index" :to="block">
    <CodeBlockCopy :block="block" />
  </Teleport>
</template>
