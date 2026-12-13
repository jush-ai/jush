<script setup lang="ts">
/**
 * A widget's page, filling the box it is in: a frame sandboxed with
 * `HTML_SANDBOX`, an opaque origin, which loads the widget's document as a
 * page of its own, served by the backend (`crates/backend-http/src/blocks.rs`),
 * so the policy of the page around it never reaches its scripts. The reply's
 * block shows a widget through it, as does a widget's share.
 *
 * - The page draws in the reply's appearance (`./look.ts`); a change of the
 *   appearance draws it again.
 * - Until its page has loaded, the frame is hidden, since the page's styles
 *   are made by a script it loads and its markup would show first without
 *   them, and the box shows a spinner once loading takes longer than
 *   `SPINNER_AFTER_MS`.
 * - It emits `height` with each height the page reports for its content and
 *   the size of the viewport it measured it in, and `unavailable` when the
 *   route could not serve the document, as the page it answered then says
 *   (`{ replyBlock: "unavailable" }`).
 * - `picture()` asks the page for a PNG of what the frame shows now, which
 *   the page draws itself (`crates/plugin-widget/plugin/src/bootstrap.js`):
 *   the frame's parent cannot read an opaque origin.
 * - When `comments` is passed, it forwards text selections, with the text
 *   around them, and pointer presses from an interacted frame to the shell
 *   and sends comment marks and reveal requests back into the frame for
 *   inline yellow highlights. The frame asks it where the marks' words
 *   stand in each text it shows (`find`), and it finds them as the shell
 *   finds its own text's (`matchQuote`), by the quote and context it holds
 *   itself: the frame's page runs the widget's own scripts, which may say
 *   anything.
 */
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { HTML_SANDBOX, IndeterminateSpinner, QUOTE_CONTEXT, matchQuote, usePage, type ReplyBlockCommenting } from '@jush-ai/plugin-sdk'
import { useLook } from './look'
import { t } from './locales/text'

const props = defineProps<{ id: string, title: string, comments?: ReplyBlockCommenting }>()
const emit = defineEmits<{ height: [height: number, viewport: { width: number, height: number }], unavailable: [] }>()
const page = usePage()

/**
 * How long a widget loads before its box shows a spinner: a page that loads
 * sooner shows none, so nothing flashes.
 */
const SPINNER_AFTER_MS = 300

const source = computed(() => page.plugin.blockDocument('widget', props.id))
const look = useLook()
/**
 * The frame's name, which its bootstrap reads before the page loads: the
 * appearance, and how many characters around a selection a comment keeps.
 */
const name = computed(() => JSON.stringify({ ...JSON.parse(look.value), context: QUOTE_CONTEXT }))
const frame = ref<HTMLIFrameElement>()
/** Whether the frame's page has loaded, for the page the frame shows now. */
const loaded = ref(false)
/**
 * How long the page may take to draw its picture. A page that never answers
 * would leave the copy waiting with no word: Chrome pauses the animation
 * frames of a cross-origin frame scrolled out of view, which html-to-image
 * waits on to copy a canvas, and its library may not load at all.
 */
const PICTURE_TIMEOUT_MS = 10_000

/** The pictures asked for and not answered yet, by their request's number. */
const asked = new Map<number, { resolve: (picture: Blob) => void, reject: (error: Error) => void }>()
let lastRequest = 0
function dropAsked(): void {
  for (const waiting of asked.values())
    waiting.reject(new Error(t('picture.notLoaded')))
  asked.clear()
}
/** Whether loading has taken long enough to show the spinner. */
const slow = ref(false)
let slowTimer: ReturnType<typeof setTimeout> | undefined
/** Whether this frame currently owns an active selection reported to the shell. */
let ownsSelection = false
/** Whether a primary pointer press from this frame is currently down. */
let pressingFrame = false

function clearOwnedSelection(): void {
  if (ownsSelection) {
    ownsSelection = false
    props.comments?.select(null)
  }
  if (pressingFrame) {
    pressingFrame = false
    props.comments?.pointer(false)
  }
}

watch(() => [props.id, look.value] as const, () => {
  // The page drawn again answers no picture the last one was asked for, nor
  // keeps a selection from before the reload.
  dropAsked()
  clearOwnedSelection()
  loaded.value = false
  slow.value = false
  clearTimeout(slowTimer)
  slowTimer = setTimeout(() => { slow.value = true }, SPINNER_AFTER_MS)
}, { immediate: true })

/** Sends the widget's comment marks to the frame so it paints its highlights. */
function postMarks(): void {
  const target = frame.value?.contentWindow
  if (!target || !loaded.value)
    return
  const marks = props.comments?.marks.value ?? []
  target.postMessage({ widget: 'marks', marks: marks.map((mark) => ({ ...mark })) }, '*')
}

/**
 * Finds in `text`, the frame's text as it shows now, the words of each of
 * the marks `asked` names, with where each stood (`hint`), and answers
 * where each stands, or null, as the frame's text holds it.
 */
function find(text: string, asked: unknown[]): void {
  const marks = new Map((props.comments?.marks.value ?? []).map((mark) => [mark.id, mark]))
  const hints = new Map<string, number>()
  for (const each of asked) {
    const { id, hint } = (typeof each === 'object' && each !== null ? each : {}) as Record<string, unknown>
    if (typeof id === 'string' && marks.has(id) && typeof hint === 'number')
      hints.set(id, hint)
  }
  const found = [...hints].map(([id, hint]) => {
    const { quote, prefix, suffix } = marks.get(id)!
    return { id, at: matchQuote(text, quote, { prefix, suffix, hint }) }
  })
  frame.value?.contentWindow?.postMessage({ widget: 'found', text, found }, '*')
}

/** Sends a pending reveal to the frame once loaded, and consumes it so it never replays. */
function flushReveal(): void {
  const revealed = props.comments?.revealed.value
  const target = frame.value?.contentWindow
  if (!revealed || !target || !loaded.value)
    return
  target.postMessage({ widget: 'reveal', id: revealed.id }, '*')
  props.comments?.consumeReveal(revealed.seq)
}

function onLoad(): void {
  loaded.value = true
  postMarks()
  flushReveal()
}

watch(() => props.comments?.marks.value, () => postMarks(), { deep: true })
watch([loaded, () => props.comments?.revealed.value], () => flushReveal(), { immediate: true })

/**
 * Whether the user is genuinely interacting with this frame, preventing a
 * background or untrusted sandboxed widget from forging pointer or selection
 * events to disrupt host selections or steal focus.
 */
function interacted(): boolean {
  const iframe = frame.value
  return !!iframe && (document.activeElement === iframe || iframe.matches(':hover'))
}

/** A PNG of what the frame shows now, as its page draws it. */
function picture(): Promise<Blob> {
  const page = frame.value?.contentWindow
  if (!page || !loaded.value)
    return Promise.reject(new Error(t('picture.notLoaded')))
  const request = ++lastRequest
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      asked.delete(request)
      reject(new Error(t('picture.timedOut')))
    }, PICTURE_TIMEOUT_MS)
    asked.set(request, {
      resolve: (picture) => { clearTimeout(timer); resolve(picture) },
      reject: (error) => { clearTimeout(timer); reject(error) },
    })
    page.postMessage({ widget: 'picture', request }, '*')
  })
}
defineExpose({ picture })

function onMessage(event: MessageEvent): void {
  if (event.source !== frame.value?.contentWindow)
    return
  if (event.data?.widget === 'picture') {
    const waiting = asked.get(event.data.request)
    asked.delete(event.data.request)
    if (event.data.picture instanceof Blob)
      waiting?.resolve(event.data.picture)
    else
      waiting?.reject(new Error(String(event.data.error)))
  } else if (event.data?.replyBlock === 'unavailable')
    emit('unavailable')
  else if (
    event.data?.widget === 'height'
    && typeof event.data.height === 'number'
    && typeof event.data.width === 'number'
    && typeof event.data.viewport === 'number'
  )
    emit('height', event.data.height, { width: event.data.width, height: event.data.viewport })
  else if (event.data?.widget === 'find' && typeof event.data.text === 'string' && Array.isArray(event.data.marks) && props.comments)
    find(event.data.text, event.data.marks)
  else if (event.data?.widget === 'pointer' && typeof event.data.down === 'boolean' && props.comments) {
    if (event.data.down) {
      if (!interacted())
        return
      pressingFrame = true
      props.comments.pointer(true)
    } else if (pressingFrame) {
      pressingFrame = false
      props.comments.pointer(false)
    }
  } else if (event.data?.widget === 'selection' && props.comments) {
    const sel = event.data.selection
    if (sel === null) {
      if (ownsSelection) {
        ownsSelection = false
        props.comments.select(null)
      }
      return
    }
    if (!ownsSelection && !pressingFrame && !interacted())
      return
    const rect = sel?.rect
    const iframe = frame.value
    if (
      !iframe
      || typeof sel?.start !== 'number'
      || typeof sel?.end !== 'number'
      || sel.end <= sel.start
      || typeof sel?.quote !== 'string'
      || sel.quote.length === 0
      || typeof sel?.prefix !== 'string'
      || typeof sel?.suffix !== 'string'
      || typeof rect?.left !== 'number'
      || typeof rect?.top !== 'number'
      || typeof rect?.width !== 'number'
      || typeof rect?.height !== 'number'
    )
      return
    const local = { left: rect.left, top: rect.top, width: rect.width, height: rect.height }
    ownsSelection = true
    props.comments.select({
      start: sel.start,
      end: sel.end,
      quote: sel.quote,
      // As much as a comment keeps, whatever the frame's page sent.
      prefix: sel.prefix.slice(-QUOTE_CONTEXT),
      suffix: sel.suffix.slice(0, QUOTE_CONTEXT),
      title: props.title,
      element: iframe,
      pressing: event.data.pressing === true,
      clear: () => {
        ownsSelection = false
        frame.value?.contentWindow?.postMessage({ widget: 'clearSelection' }, '*')
      },
      rect: () => {
        const box = iframe.getBoundingClientRect()
        const left = box.left + Math.max(0, Math.min(box.width, local.left))
        const right = box.left + Math.max(0, Math.min(box.width, local.left + local.width))
        const top = box.top + Math.max(0, Math.min(box.height, local.top))
        const bottom = box.top + Math.max(0, Math.min(box.height, local.top + local.height))
        return new DOMRect(left, top, Math.max(0, right - left), Math.max(0, bottom - top))
      },
    })
  }
}
onMounted(() => addEventListener('message', onMessage))
onBeforeUnmount(() => {
  clearTimeout(slowTimer)
  removeEventListener('message', onMessage)
  dropAsked()
  clearOwnedSelection()
})
</script>

<template>
  <iframe
    ref="frame"
    :key="look"
    :name="name"
    :src="source"
    :sandbox="HTML_SANDBOX"
    :title="title"
    class="block size-full border-0 bg-transparent transition-opacity duration-200"
    :class="loaded ? 'opacity-100' : 'opacity-0'"
    @load="onLoad"
  />
  <div
    class="pointer-events-none absolute inset-0 flex items-center justify-center text-fg-muted transition-opacity duration-200"
    :class="!loaded && slow ? 'opacity-100' : 'opacity-0'"
    aria-hidden="true"
  >
    <IndeterminateSpinner :size="18" />
  </div>
</template>
