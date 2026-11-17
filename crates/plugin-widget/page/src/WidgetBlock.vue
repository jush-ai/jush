<script lang="ts">
/**
 * A widget in its reply: its page (`./WidgetFrame.vue`) in a card the block
 * draws, a line with round corners, as wide as the reply's text, under a
 * row of the card's own with the widget's title, as a code block names its
 * language above its code. The page draws no card of its own, so every
 * widget, a chart or a screen's mockup, stands apart from the reply's text
 * alike; the page fills the card below the row and keeps its own room
 * inside it, so what is meant to reach the edges can.
 *
 * - The frame, inside the card's line, has the size the page declares
 *   (`jush-frame`) from the first moment: the reply's data brings each
 *   widget's frame and title with the reply (`facts`), as it brings the
 *   attachments a reply names, and the block asks nothing of the plugin.
 *   One that declares none starts 320px
 *   high and follows the height the page reports, at most the window's. A
 *   page whose content reports more than the height its frame declares at
 *   its width, as text wraps or a header stays while a drawing scales at a
 *   narrower reply, grows its frame to hold it, at most to the window's
 *   height: content is not cut, and a page measured right at the
 *   screenshots' width rarely grows. A frame of an aspect ratio scales with
 *   its width, and is as wide as the reply however its declared bounds pull
 *   its height. Whatever the widget shows instead, its room stays.
 * - A widget the user does not have says so in its room, as does one whose
 *   document its route could not serve, and so does a plugin turned off,
 *   while the block shows or before, in the room the widget had; turned on
 *   again, once the backend has it on, the widget shows again.
 * - The row shows the title at its start and two buttons at its end, over
 *   none of the page: Copy as Image puts a PNG of what the frame shows now
 *   on the clipboard (`WidgetFrame`'s `picture`), and Share, where the page
 *   can share (`share`), opens the share dialog for the widget under its
 *   page's title. The row stays while the widget shows no page, without the
 *   buttons, so nothing below it moves.
 * - `whole` draws the widget alone with no card, as a widget's share shows
 *   it: as wide as its box, as high as in a reply but at most the box's
 *   height, and centered in the box's height when it is lower, with no row:
 *   the buttons stand on the frame's corner, always shown since the frame
 *   takes the pointer's hover from the box.
 */

/**
 * The height each widget's frame takes from its page, kept for the page's
 * life, so a frame its content grew keeps its room when the list unmounts
 * its reply and draws it again, or while its plugin is off.
 */
const knownHeights = new Map<string, number>()

/**
 * The widgets whose page follows its frame's height, as a page sized by its
 * viewport does: once its frame grew to hold it, it was taller than the frame
 * by as much as before, and would grow it up to the window's height. Their
 * frame keeps its own height from then on, and the rest scrolls inside it.
 */
const following = new Set<string>()
</script>

<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { Check, Images, Share } from '@lucide/vue'
import { IconButton, useCopy, usePage, windowHeight, type ReplyBlockCommenting } from '@jush-agent/plugin-sdk'
import { widgetFactsSchema, type FrameSize, type WidgetFacts } from './generated/plugin'
import { t } from './locales/text'
import WidgetFrame from './WidgetFrame.vue'

const props = defineProps<{
  id: string
  facts: unknown
  /** Its place among a Markdown document's widgets, where the document draws it from its source. */
  number?: number
  share?: (title: string) => void
  comments?: ReplyBlockCommenting
  whole?: boolean
}>()
const page = usePage()

/** The frame's height while a page that declares no size has not reported its own. */
const UNDECLARED_PX = 320

/** The widget, as the reply's data brought it; null for one the user does not have. */
const widget = computed<WidgetFacts | null>(() => {
  const read = widgetFactsSchema.safeParse(props.facts)
  return read.success ? read.data : null
})

/**
 * The widget's title: its page's, else the widget by its number, a reply's
 * by its ID's and a document's by its place among the document's widgets, as
 * an untitled document is named by the app that shows it.
 */
const title = computed(() => widget.value?.title ?? t('block.untitled', { number: props.number ?? props.id.replace(/^w/, '') }))

/** Whether the frame's document could not be served. */
const unavailable = ref(false)

/** What the block shows: the widget's page, or why it does not. */
const state = computed<'shown' | 'missing' | 'off'>(() => {
  if (!page.plugin.enabled.value)
    return 'off'
  return widget.value && !unavailable.value ? 'shown' : 'missing'
})

/**
 * The height the frame takes from its page: the height the page last
 * reported, for a frame that follows it, or that of content taller than a
 * declared frame's own height at its width, which grows the frame; it stays
 * while the page draws again. A whole widget's box is no reply's width, so
 * it neither takes nor keeps the height a reply's frame keeps.
 */
const held = ref<number | null>(props.whole ? null : knownHeights.get(props.id) ?? null)
watch(() => props.id, (id) => {
  held.value = props.whole ? null : knownHeights.get(id) ?? null
  growth = null
})
// A block drawn again, for another widget or with its plugin turned on again, asks for its document again.
watch(() => [props.id, page.plugin.enabled.value] as const, () => {
  unavailable.value = false
})

/**
 * The frame's growth the page has not reported on yet: the width it grew
 * at, the frame's height before it, and how much taller than the frame the
 * page then was. The page reports again as its frame grows; a report it
 * measured before, as the page's load repeats the one before, says nothing
 * of it.
 */
let growth: { width: number, from: number, over: number } | null = null

/** Takes the page's `height`, measured in a viewport of `viewport`'s size. */
function onHeight(height: number, viewport: { width: number, height: number }): void {
  const size = declared.value
  const own = size && ownHeight(size, viewport.width)
  if (own == null) {
    held.value = height
    if (!props.whole)
      knownHeights.set(props.id, height)
    return
  }
  const over = height - viewport.height
  if (growth != null && (growth.width !== viewport.width || viewport.height > growth.from)) {
    if (growth.width === viewport.width && over > 0 && Math.abs(over - growth.over) <= 1)
      following.add(props.id)
    growth = null
  }
  // A page that fits its frame's own height leaves it, so a frame that
  // narrows shrinks with a page sized by its viewport.
  const taller = height > Math.ceil(own) && !following.has(props.id) ? height : null
  if (taller != null && over > 0 && growth == null)
    growth = { width: viewport.width, from: viewport.height, over }
  held.value = taller
  if (props.whole)
    return
  if (taller == null)
    knownHeights.delete(props.id)
  else
    knownHeights.set(props.id, taller)
}

/** The frame the page declares, which the reply's data brought; it stays while the plugin is off. */
const declared = computed<FrameSize | null>(() => widget.value?.frame ?? null)

/**
 * The height `size` gives the frame at `width`, as CSS lays it out; null
 * for a frame that declares no height and no aspect ratio, which follows
 * its page.
 */
function ownHeight(size: FrameSize, width: number): number | null {
  const ratio = size.aspectRatio
  const height = size.height ?? (ratio != null ? width * ratio.height / ratio.width : null)
  if (height == null)
    return null
  return Math.max(size.minHeight ?? 0, Math.min(height, size.maxHeight ?? Infinity))
}

/** The frame's size, as CSS lays out what the page declares. */
const frameStyle = computed<Record<string, string>>(() => {
  const size = declared.value
  if (size?.height != null || size?.aspectRatio != null) {
    // Content taller than the frame's own height grows the frame to hold
    // it, up to the window's height and any declared maximum, rather than
    // being cut. A frame of an aspect ratio scales with its width as a
    // drawing does.
    const grownTo = held.value != null ? Math.min(held.value, windowHeight.value, size.maxHeight ?? Infinity) : 0
    const least = Math.max(size.minHeight ?? 0, grownTo)
    // A grown frame takes the height it holds, in place of its own.
    const height = size.height != null ? Math.max(size.height, least) : grownTo > 0 ? least : null
    return {
      ...(height != null ? { height: `${height}px` } : {}),
      ...(size.aspectRatio != null ? { aspectRatio: `${size.aspectRatio.width} / ${size.aspectRatio.height}` } : {}),
      // Whole, a floor would hold the frame past its box, which a flex item
      // cannot shrink below: a frame takes the height it would hold to, and
      // shrinks to the box from there.
      ...(!props.whole && height == null && least > 0 ? { minHeight: `${least}px` } : {}),
      ...(size.maxHeight != null ? { maxHeight: `${Math.max(size.maxHeight, least)}px` } : {}),
    }
  }
  return { height: `${Math.min(held.value ?? UNDECLARED_PX, windowHeight.value)}px` }
})

/** What the block says in the widget's room when it shows no page. */
const note = computed(() => {
  switch (state.value) {
    case 'off': return t('block.off')
    case 'missing': return t('block.missing', { id: props.number ?? props.id })
    default: return null
  }
})

const frame = ref<InstanceType<typeof WidgetFrame>>()
// The item's picture is still being drawn when it is written: Safari lets a
// page write the clipboard only inside the click.
const { copy, copied } = useCopy(() => frame.value
  ? new ClipboardItem({ 'image/png': frame.value.picture() })
  : undefined)

/** Opens the share dialog for the widget, under its page's title. */
function shareWidget(): void {
  props.share?.(title.value)
}
</script>

<template>
  <!-- Whole, the frame shrinks to the box's height as a flex item may. -->
  <div :class="whole ? 'flex size-full flex-col justify-center' : 'contents'">
    <div class="relative overflow-hidden" :class="whole ? 'flex max-h-full min-h-0 flex-col' : 'rounded-xl border border-line'">
      <div
        v-if="!whole || state === 'shown'"
        :class="whole
          ? 'absolute end-2 top-2 z-1 flex gap-0.5 opacity-60 transition-opacity hover:opacity-100 focus-within:opacity-100'
          : 'flex h-9 items-center gap-0.5 ps-3.5 pe-1.5'"
      >
        <span v-if="!whole" class="min-w-0 flex-1 truncate pe-2 text-xs text-fg-muted">{{ title }}</span>
        <template v-if="state === 'shown'">
          <IconButton
            :icon="copied ? Check : Images"
            size="sm"
            variant="ghost"
            :aria-label="t('block.copyAsImage')"
            @click="copy"
          />
          <IconButton
            v-if="share"
            :icon="Share"
            size="sm"
            variant="ghost"
            :aria-label="t('block.share')"
            @click="shareWidget"
          />
        </template>
      </div>
      <div class="relative w-full" :class="whole ? 'min-h-0 shrink' : ''" :style="frameStyle">
        <WidgetFrame
          v-if="state === 'shown'"
          :id="id"
          ref="frame"
          :title="title"
          :comments="whole ? undefined : comments"
          @height="onHeight"
          @unavailable="unavailable = true"
        />
        <p v-if="note" class="absolute inset-0 m-0 flex items-center justify-center text-fg-muted">{{ note }}</p>
      </div>
    </div>
  </div>
</template>
