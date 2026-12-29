<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, shallowRef, watch } from 'vue'
import { ArrowLeft, ArrowRight, ClipboardPaste, Copy, Link, RotateCw, Scissors } from '@lucide/vue'
import { LIVE_CAPTURE_FAILED, LIVE_CAPTURE_STOPPED, type AppAnswer, type LiveTab } from '../generated/plugin'
import LiveControls from './LiveControls.vue'
import LiveDialog from './LiveDialog.vue'
import LiveAppDialog from './LiveAppDialog.vue'
import { CanvasPictures, ClickCount, LiveNote, Menu, MenuDivider, MenuItem, Popover, RegionStatus, keyInput, pointerInput, usePage, wheelInput } from '@jush-agent/plugin-sdk'
import { reasonSentence } from './tabs'
import { t } from '../locales/text'
import { stalled as waitsForDevice, type LiveSession, type LiveStream } from './session'
import type { KeptPicture } from './tabs'
import { viewerClipboard } from './clipboard'
import { clientPlatform, composingKey } from '@jush-agent/utils'
import { editingKey, inputMessage, localKey, shortcutKeys } from './input'
import { BLANK_PAGE, cursorAt, deviceSnap, panelRect, placePicture, tabPoint, type PanelSize } from './view'

/**
 * A tab of the conversation's browser, live: its pictures on a canvas, the
 * viewer's input on its way to the page, and the page's own native controls,
 * dialogs and the browser's menu over it. The view stays mounted while its
 * content is hidden and while no session is open, so its last picture shows at
 * once when the tab is shown again; as it unmounts, with its panel or its
 * conversation, it hands that picture on, and the next view of the tab starts
 * with it. The conversation's browser alone decides which tab a session
 * watches.
 */
const props = defineProps<{
  /** The page's view, while one is open. */
  session: LiveSession | null
  /** The tab as a view last reported it. */
  tab: LiveTab
  /** The tab's last picture an earlier view kept, which this one shows until its own. */
  kept: KeptPicture | null
  /** Whether the content is shown: only a shown view takes the session's pictures. */
  shown: boolean
  /** The panel's size, as its content measured it. */
  panel: PanelSize
  /** What moves the picture onto the screen's pixel grid. */
  snap: { x: number; y: number }
  /** What the browser's device is called, which a request to open an app offers. */
  device: string
}>()
const emit = defineEmits<{
  /** Back, Forward or Reload, chosen in the browser's menu. */
  history: [action: 'back' | 'forward' | 'reload']
  /** The view unmounts with a picture: the next view of the tab shows it. */
  keep: [picture: KeptPicture]
}>()
const { overlays, errors, links } = usePage()
const platform = clientPlatform(navigator)

const frame = ref<HTMLDivElement | null>(null)
const canvas = ref<HTMLCanvasElement | null>(null)
/** The viewer's keys, input method and clipboard go through this field. */
const bridge = ref<HTMLInputElement | null>(null)
/**
 * The generation of the picture the canvas shows: it places the picture and
 * maps input on it, never a viewport the tab list reports for a picture that
 * has not arrived. Before the first, the tab's.
 */
const picture = shallowRef<LiveStream | null>(null)
const generation = computed<LiveStream>(() => picture.value ?? {
  tab: props.tab.id,
  generation: 0,
  width: props.tab.viewport.width * props.tab.viewport.devicePixelRatio,
  height: props.tab.viewport.height * props.tab.viewport.devicePixelRatio,
  viewport: props.tab.viewport,
  scale: 1,
})
/**
 * Whether the picture is shown whole at a size the panel did not choose: while
 * a program operates the tab, and after it until a picture at another size
 * arrives, so that nothing moves in between.
 */
const whole = ref(props.tab.operated)
watch([() => props.tab.operated, () => generation.value.viewport], ([operated, viewport], [, before]) => {
  if (operated) {
    whole.value = true
  } else if (viewport.width !== before.width || viewport.height !== before.height) {
    whole.value = false
  }
})
const placement = computed(() => {
  const placed = placePicture(generation.value, props.panel, whole.value)
  return {
    ...placed,
    left: placed.left + deviceSnap(placed.left, devicePixelRatio) + props.snap.x,
    top: placed.top + deviceSnap(placed.top, devicePixelRatio) + props.snap.y,
  }
})
const state = computed(() => props.session?.state ?? null)

/**
 * How long a capture that failed and that the device captures again keeps
 * the last picture before the view says it cannot show the page. The device
 * starts the capture again by recreating its capture extension, which Chrome
 * starts within about a second; a failure that lasts longer is one the user
 * hears of.
 */
const RETRY_UNSAID_MS = 2000
/**
 * A capture that failed while the view showed a picture, within
 * `RETRY_UNSAID_MS` of its failure: one that failed again after the user
 * asked for it, or before any picture, has no picture to keep.
 */
const retrying = ref(false)
let retried: ReturnType<typeof setTimeout> | null = null
watch(() => state.value?.pictureless ?? null, (reason, was) => {
  if (retried !== null) {
    clearTimeout(retried)
    retried = null
  }
  retrying.value = reason === LIVE_CAPTURE_FAILED && was === null
  if (retrying.value) {
    retried = setTimeout(() => {
      retried = null
      retrying.value = false
    }, RETRY_UNSAID_MS)
  }
})
onBeforeUnmount(() => {
  if (retried !== null) {
    clearTimeout(retried)
  }
})
/** Why the view shows no picture, said in its place; none while the last picture stands. */
const pictureless = computed(() => (retrying.value ? null : state.value?.pictureless ?? null))
/**
 * Whether this view shows the tab the session watches: only it draws the
 * page's native controls, dialog and the browser's menu. A hidden content's
 * view stays mounted with its last picture, and would otherwise draw them a
 * second time, out of sight, where a dialog's keys or a control's choice
 * could land.
 */
const watching = computed(() => props.shown && state.value?.watched === props.tab.id)
/** Nothing arrives, or the view is connecting again after it ended: the last picture stays under a quiet note. */
const stalled = computed(() => waitsForDevice(state.value))
/** The pointer in the tab, while it is over the picture. */
const pointer = shallowRef<{ x: number; y: number } | null>(null)
/** The cursor the page shows under the pointer, resolved here from the page's cursor regions. */
const cursor = computed(() => {
  const at = pointer.value
  if (!at || !state.value) {
    return 'default'
  }
  return cursorAt(at, state.value.regions, state.value.cursor.cursor)
})

/**
 * Whether the canvas painted a picture: until then the view shows the blank
 * page the tab showed before it, so the page's first picture replaces it
 * with nothing between them.
 */
const painted = ref(false)
let pictures: CanvasPictures<LiveStream> | null = null
let ticking: ReturnType<typeof setInterval> | null = null
let move: { x: number; y: number; event: PointerEvent } | null = null
/** The frame that sends the hover move held, asked for when one is held. */
let moving: number | null = null
let composing = false
let committed: string | undefined
const clicks = new ClickCount()

function point(event: { clientX: number; clientY: number }): { x: number; y: number } {
  const bounds = frame.value?.getBoundingClientRect()
  const inside = { x: event.clientX - (bounds?.left ?? 0), y: event.clientY - (bounds?.top ?? 0) }
  return tabPoint(inside, generation.value.viewport, placement.value)
}

function flushMove(): void {
  if (move) {
    // The event itself: a DOM event's fields are getters on its prototype, so a spread copy has none of them.
    props.session?.input(inputMessage(props.tab.id, pointerInput('move', move, move.event)))
    move = null
  }
}

function pointerDown(event: PointerEvent): void {
  event.preventDefault()
  const bounds = frame.value?.getBoundingClientRect()
  // The field follows the pointer, so an input method composes where the
  // viewer is typing, and the viewer's own paste reaches this page first.
  // It takes no pointer events, so every click, a double click's second
  // included, reaches the picture.
  if (bridge.value && bounds) {
    bridge.value.style.left = `${Math.max(0, Math.min(bounds.width - 2, event.clientX - bounds.left))}px`
    bridge.value.style.top = `${Math.max(0, Math.min(bounds.height - 2, event.clientY - bounds.top))}px`
    bridge.value.focus({ preventScroll: true })
  }
  canvas.value?.setPointerCapture(event.pointerId)
  flushMove()
  props.session?.input(inputMessage(props.tab.id, pointerInput('down', point(event), event, clicks.press(event))))
}

function pointerMove(event: PointerEvent): void {
  const at = point(event)
  pointer.value = at
  if (event.buttons) {
    move = null
    props.session?.input(inputMessage(props.tab.id, pointerInput('move', at, event)))
    return
  }
  // Hover moves are worth at most one message a frame: the last of a frame
  // goes with it, and a pointer at rest asks for no frame.
  move = { ...at, event }
  moving ??= requestAnimationFrame(() => {
    moving = null
    flushMove()
  })
}

function pointerUp(event: PointerEvent): void {
  flushMove()
  if (canvas.value?.hasPointerCapture(event.pointerId)) {
    canvas.value.releasePointerCapture(event.pointerId)
  }
  props.session?.input(inputMessage(props.tab.id, pointerInput('up', point(event), event, clicks.current)))
}

function wheel(event: WheelEvent): void {
  event.preventDefault()
  flushMove()
  props.session?.input(inputMessage(props.tab.id, wheelInput(point(event), event, generation.value.viewport.height)))
}

function key(event: KeyboardEvent, action: 'down' | 'up'): void {
  if (composing || composingKey(event)) {
    return
  }
  // DOM event fields are prototype getters; copying an event drops modifiers.
  // Paste is the viewer's own: the field's paste event carries its clipboard.
  if (localKey(event, platform)) {
    return
  }
  if (action === 'down') {
    committed = undefined
    // A copy here is the viewer's own: its clipboard takes what the tab copies.
    if (editingKey(event, 'c', platform) || editingKey(event, 'x', platform)) {
      viewerClipboard.expect()
    }
  }
  props.session?.input(inputMessage(props.tab.id, keyInput(action, event)))
  event.preventDefault()
}

function typed(event: Event): void {
  const field = bridge.value
  if (!field || composing || (event as InputEvent).isComposing) {
    return
  }
  const text = (event as InputEvent).data ?? field.value
  field.value = ''
  // An input method's commit already arrived as text.
  if (committed !== undefined && text === committed) {
    committed = undefined
    return
  }
  if (text) {
    props.session?.input(inputMessage(props.tab.id, { type: 'text', text }))
  }
}

function pasted(event: ClipboardEvent): void {
  event.preventDefault()
  const text = event.clipboardData?.getData('text/plain') ?? ''
  const html = event.clipboardData?.getData('text/html') ?? ''
  // A paste is held to the protocol's largest text and HTML (`protocol/src/live.rs`).
  if (text || html) {
    props.session?.input({
      type: 'paste',
      tab: props.tab.id,
      text: text.slice(0, 1_000_000),
      html: html.length <= 4_000_000 ? html : '',
    })
  }
  if (bridge.value) {
    bridge.value.value = ''
  }
}

function composition(event: CompositionEvent, phase: 'start' | 'update' | 'end'): void {
  composing = phase !== 'end'
  if (phase === 'start') {
    return
  }
  if (phase === 'update') {
    props.session?.input(inputMessage(props.tab.id, { type: 'composition', text: event.data }))
    return
  }
  committed = event.data
  props.session?.input(inputMessage(
    props.tab.id,
    event.data ? { type: 'text', text: event.data } : { type: 'composition', text: '' },
  ))
  if (bridge.value) {
    bridge.value.value = ''
  }
}

/** The host of the watched page, which its dialogs name; none for a page without one. */
const host = computed(() => URL.parse(props.tab.url)?.host ?? '')

/** A dialog answered: the viewer's keys reach the page again. */
function answered(accept: boolean, text: string | undefined): void {
  props.session?.answerDialog(accept, text)
  bridge.value?.focus({ preventScroll: true })
}

/**
 * A request to open a link in an app answered. Here, this page goes to the
 * link, as a page's link to an app does: the browser hands it to its app,
 * asking first where it does, and the page stays as it was.
 */
function openApp(open: AppAnswer): void {
  const url = props.session?.state.app?.request.url
  props.session?.answerApp(open)
  if (open === 'here' && url) {
    try {
      links.openApp(url)
    } catch (error) {
      errors.report(t('failures.openApp'), error)
    }
  }
  bridge.value?.focus({ preventScroll: true })
}

/**
 * The browser's menu the viewer's right click opened, built here from what lies
 * under the click: a link's, a field's, a selection's, or the page's own Back,
 * Forward and Reload.
 */
const menu = computed(() => {
  const open = state.value?.menu
  return watching.value && open && open.tab === props.tab.id ? open.menu : null
})
/** Where the menu opens on the screen: at the click. */
const menuAt = computed(() => {
  const open = menu.value
  const bounds = frame.value?.getBoundingClientRect()
  if (!open || !bounds) {
    return { x: 0, y: 0 }
  }
  const at = panelRect({ x: open.x, y: open.y, width: 0, height: 0 }, placement.value)
  return { x: bounds.left + at.left, y: bounds.top + at.top }
})

/** The menu closes and the viewer's keys reach the page again. */
function closeMenu(): void {
  props.session?.closeMenu()
  bridge.value?.focus({ preventScroll: true })
}

function chooseHistory(action: 'back' | 'forward' | 'reload'): void {
  closeMenu()
  emit('history', action)
}

function copyLink(link: string): void {
  closeMenu()
  navigator.clipboard.writeText(link).catch((error: unknown) => errors.report(t('failures.copyLink'), error))
}

/** Copy and Cut run in the page, with the platform's keys, so the page's own handlers decide what is taken. */
function edit(letter: 'c' | 'x'): void {
  closeMenu()
  viewerClipboard.expect()
  for (const key of shortcutKeys(props.tab.id, letter, platform)) {
    props.session?.input(key)
  }
}

/** Paste takes the viewer's own clipboard, which the viewer's browser may ask about first. */
async function paste(): Promise<void> {
  closeMenu()
  let text: string
  try {
    text = await navigator.clipboard.readText()
  } catch (error) {
    errors.report(t('failures.paste'), error)
    return
  }
  if (text) {
    props.session?.input({ type: 'paste', tab: props.tab.id, text: text.slice(0, 1_000_000), html: '' })
  }
}

/**
 * A hidden page's frames wait for it to show again: the hover move they hold
 * is of a pointer that has gone since, and goes.
 */
function dropHiddenMove(): void {
  if (document.hidden)
    move = null
}

/** Leaving the view releases what the viewer holds in the page. */
function release(): void {
  move = null
  composing = false
  if (bridge.value) {
    bridge.value.value = ''
  }
  props.session?.release()
}

/** A shown view takes the session's pictures; a hidden one keeps its last picture. */
function takePictures(): void {
  if (pictures && props.session && props.shown) {
    props.session.attach(pictures)
  }
}

/** Draws the picture an earlier view of the tab kept, where it stood, until this view paints its own. */
function showKept(kept: KeptPicture): void {
  const target = canvas.value
  const context = target?.getContext('2d', { alpha: false })
  if (!target || !context) {
    return
  }
  target.width = kept.image.width
  target.height = kept.image.height
  context.drawImage(kept.image, 0, 0)
  picture.value = kept.stream
  painted.value = true
}

/** A copy of the picture the canvas shows, which outlives the canvas; none before the first. */
function keepPicture(): void {
  const source = canvas.value
  const stream = picture.value
  if (!source || !stream || !painted.value || source.width === 0 || source.height === 0) {
    return
  }
  const copy = document.createElement('canvas')
  copy.width = source.width
  copy.height = source.height
  copy.getContext('2d', { alpha: false })?.drawImage(source, 0, 0)
  emit('keep', { image: copy, stream })
}

onMounted(() => {
  if (props.kept) {
    showKept(props.kept)
  }
  if (canvas.value) {
    pictures = new CanvasPictures(canvas.value, {
      shown: (stream) => {
        painted.value = true
        picture.value = stream
        props.session?.showed(stream)
      },
      lost: () => props.session?.resync(),
    })
  }
  takePictures()
  ticking = setInterval(() => props.session?.tick(), 250)
  addEventListener('blur', release)
  document.addEventListener('visibilitychange', dropHiddenMove)
})

watch([() => props.session, () => props.shown], takePictures)

// Hidden, the view lets go of what the viewer holds in the page.
watch(() => props.shown, (shown) => {
  if (!shown) {
    release()
    pointer.value = null
  }
})

onBeforeUnmount(() => {
  removeEventListener('blur', release)
  document.removeEventListener('visibilitychange', dropHiddenMove)
  if (ticking !== null) {
    clearInterval(ticking)
  }
  if (moving !== null) {
    cancelAnimationFrame(moving)
  }
  keepPicture()
  pictures?.stop()
  release()
})
</script>

<template>
  <!-- The page's cursor shows on the frame, and every element over the picture inherits it. -->
  <!-- A Web picture's uncovered part is a blank page, as a local window's while it resizes; a phone's sides are the panel's. -->
  <div
    ref="frame"
    class="relative min-h-0 flex-1 overflow-hidden"
    :class="generation.viewport.mode === 'web' ? BLANK_PAGE : 'bg-surface-base'"
    :style="{ cursor }"
  >
    <canvas
      ref="canvas"
      class="absolute origin-top-left"
      :style="{
        cursor: 'inherit',
        left: `${placement.left}px`,
        top: `${placement.top}px`,
        width: `${placement.width}px`,
        height: `${placement.height}px`,
      }"
      @pointerdown="pointerDown"
      @pointermove="pointerMove"
      @pointerup="pointerUp"
      @pointercancel="release"
      @pointerleave="pointer = null"
      @wheel.prevent="wheel"
      @contextmenu.stop.prevent
    />
    <div v-if="!painted" class="pointer-events-none absolute inset-0" :class="BLANK_PAGE" />
    <!-- A notice that leaves no picture takes the picture's place; the page's controls and dialogs stay over it. -->
    <RegionStatus
      v-if="pictureless"
      class="absolute inset-0 bg-surface"
      status="failed"
      :label="t('region.couldntShow')"
      :detail="reasonSentence(pictureless)"
      :on-retry="pictureless === LIVE_CAPTURE_STOPPED ? () => session?.recapture() : undefined"
    />
    <input
      ref="bridge"
      class="pointer-events-none absolute h-[2px] w-[2px] border-0 bg-transparent p-0 text-transparent caret-transparent outline-none"
      :aria-label="t('browserInput')"
      autocomplete="off"
      autocorrect="off"
      spellcheck="false"
      @keydown="key($event, 'down')"
      @keyup="key($event, 'up')"
      @input="typed"
      @paste="pasted"
      @compositionstart="composition($event, 'start')"
      @compositionupdate="composition($event, 'update')"
      @compositionend="composition($event, 'end')"
      @blur="release"
    >
    <LiveControls
      v-if="session && watching"
      :session="session"
      :controls="session.state.controls"
      :placement="placement"
    />
    <LiveNote v-if="stalled" class="top-0" :label="t('region.waiting')" />
    <LiveDialog
      v-if="watching && session?.state.dialog"
      :dialog="session.state.dialog.dialog"
      :host="host"
      @answer="answered($event.accept, $event.text)"
    />
    <LiveAppDialog
      v-else-if="watching && session?.state.app"
      :key="session.state.app.request.url"
      :request="session.state.app.request"
      :host="host"
      :device="device"
      @answer="openApp"
    />
    <Popover
      :overlay-store="overlays"
      :is-open="menu !== null"
      :anchor-x="menuAt.x"
      :anchor-y="menuAt.y"
      :offset="0"
      sheet
      @close="closeMenu"
    >
      <Menu v-if="menu">
        <template v-if="menu.link">
          <MenuItem :icon="Link" :label="t('menu.copyLink')" @select="copyLink(menu.link)" />
        </template>
        <template v-if="menu.editable">
          <MenuDivider v-if="menu.link" />
          <MenuItem :icon="Scissors" :label="t('menu.cut')" :disabled="!menu.selection" @select="edit('x')" />
          <MenuItem :icon="Copy" :label="t('menu.copy')" :disabled="!menu.selection" @select="edit('c')" />
          <MenuItem :icon="ClipboardPaste" :label="t('menu.paste')" @select="paste" />
        </template>
        <template v-else-if="menu.selection">
          <MenuDivider v-if="menu.link" />
          <MenuItem :icon="Copy" :label="t('menu.copy')" @select="edit('c')" />
        </template>
        <template v-if="!menu.link && !menu.editable && !menu.selection">
          <MenuItem :icon="ArrowLeft" :label="t('menu.back')" :disabled="!tab.canGoBack" @select="chooseHistory('back')" />
          <MenuItem :icon="ArrowRight" :label="t('menu.forward')" :disabled="!tab.canGoForward" @select="chooseHistory('forward')" />
          <MenuItem :icon="RotateCw" :label="t('menu.reload')" @select="chooseHistory('reload')" />
        </template>
      </Menu>
    </Popover>
  </div>
</template>
