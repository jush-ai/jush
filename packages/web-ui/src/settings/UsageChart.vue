<script setup lang="ts">
import { computed, ref, useTemplateRef } from 'vue'
import { useElementSize } from '@vueuse/core'
import { niceTicks } from '@jush-agent/utils'
import { formatDollars } from '../ui/numbers'
import { formatTokens } from '../ui/token-count'
import type { UsageMeasure } from './usage'

/**
 * Settings › Usage's chart: a bar per span of the period, each stacked by the
 * rows it shows, largest at the bottom, the measure's ticks at the left and
 * the bars' labels under them
 * (`packages/web-ui/src/settings/SettingsUsage.vue`).
 *
 * Resting the pointer on a bar, or a tap on a phone, shows its tip at the
 * top of the plot: the bar's name and each stack's figure. A bar of the
 * future is empty, so the axis stays as the period fills.
 */
const props = defineProps<{
  /** The stacks, bottom first, each with a value per bar; null for a bar of no priced call. */
  series: readonly { label: string, color: string, values: readonly (number | null)[] }[]
  /** A label per bar, shown where there is room. */
  labels: readonly string[]
  /** A name per bar, for its tip. */
  titles: readonly string[]
  measure: UsageMeasure
  /** The bar whose tip shows without the pointer, as a gallery specimen pins it. */
  pinnedTip?: number | null
}>()

const HEIGHT = 168
const AXIS = 18
const TOP = 6
const LEFT = 44
const PLOT = HEIGHT - AXIS - TOP
/** The room a label's character takes at the caption's size, and the gap between labels, so labels never touch. */
const LABEL_CHARACTER = 7
const LABEL_GAP = 10

const wrap = useTemplateRef<HTMLElement>('wrap')
const { width } = useElementSize(wrap)

const bars = computed(() => props.labels.length)
const totals = computed(() =>
  Array.from({ length: bars.value }, (_, bar) => props.series.reduce((sum, stack) => sum + (stack.values[bar] ?? 0), 0)))
const ticks = computed(() => {
  const top = Math.max(0, ...totals.value)
  if (top === 0) return [0]
  const found = niceTicks(0, top, 3)
  const step = found.length > 1 ? found[1]! - found[0]! : top
  // The plot reaches the tick above the tallest bar.
  return found[found.length - 1]! < top ? [...found, found[found.length - 1]! + step] : found
})
const ceiling = computed(() => Math.max(...ticks.value, 0) || 1)
const yOf = (value: number) => TOP + PLOT - (value / ceiling.value) * PLOT

const pitch = computed(() => (bars.value > 0 ? (width.value - LEFT) / bars.value : 0))
const barWidth = computed(() => Math.max(1, pitch.value * 0.62))
const xOf = (bar: number) => LEFT + bar * pitch.value + (pitch.value - barWidth.value) / 2

/** Every how many bars a label shows, so the longest has its room. */
const labelEvery = computed(() => {
  const longest = Math.max(1, ...props.labels.map((label) => label.length))
  return Math.max(1, Math.ceil((longest * LABEL_CHARACTER + LABEL_GAP) / Math.max(pitch.value, 1)))
})

const rects = computed(() =>
  Array.from({ length: bars.value }, (_, bar) => {
    let base = 0
    return props.series.flatMap((stack, index) => {
      const value = stack.values[bar] ?? 0
      if (value <= 0) return []
      const y = yOf(base + value)
      const rect = { key: `${bar}:${index}`, x: xOf(bar), y, height: yOf(base) - y, color: stack.color }
      base += value
      return [rect]
    })
  }).flat())

function format(value: number): string {
  return props.measure === 'price' ? formatDollars(value) : formatTokens(value)
}
function tickLabel(value: number): string {
  return props.measure === 'price' ? `$${value}` : formatTokens(value)
}

const pointed = ref<number | null>(null)
const shown = computed(() => pointed.value ?? props.pinnedTip ?? null)
function point(event: PointerEvent): void {
  const box = wrap.value?.getBoundingClientRect()
  if (!box || pitch.value === 0) return
  const bar = Math.floor((event.clientX - box.left - LEFT) / pitch.value)
  pointed.value = bar >= 0 && bar < bars.value ? bar : null
}
function leave(event: PointerEvent): void {
  // A tap's tip stays until the next tap.
  if (event.pointerType === 'mouse') pointed.value = null
}

const tip = computed(() => {
  const bar = shown.value
  if (bar === null || bar >= bars.value) return null
  const rows = props.series
    .map((stack) => ({ label: stack.label, color: stack.color, value: stack.values[bar] ?? 0 }))
    .filter((row) => row.value > 0)
    .reverse()
  // A bar of no priced call has no price, where one of priced calls that cost nothing has $0.
  const measured = props.series.some((stack) => stack.values[bar] != null)
  return { bar, title: props.titles[bar] ?? '', total: measured ? totals.value[bar] ?? 0 : null, rows }
})
const TIP_WIDTH = 220
const tipWidth = computed(() => Math.min(TIP_WIDTH, width.value))
const tipLeft = computed(() => {
  const bar = tip.value?.bar
  if (bar === undefined) return 0
  const center = xOf(bar) + barWidth.value / 2
  // Beside the bar, on the side with room, inside the chart.
  const left = center + 12 + tipWidth.value <= width.value ? center + 12 : center - 12 - tipWidth.value
  return Math.max(0, Math.min(left, width.value - tipWidth.value))
})
</script>

<template>
  <div
    ref="wrap"
    class="relative select-none"
    :style="{ height: `${HEIGHT}px` }"
    @pointermove="point"
    @pointerdown="point"
    @pointerleave="leave"
  >
    <svg v-if="width > 0" class="block" :width="width" :height="HEIGHT" aria-hidden="true">
      <template v-for="value in ticks" :key="value">
        <line class="stroke-line-subtle" :x1="LEFT" :x2="width" :y1="yOf(value)" :y2="yOf(value)" />
        <text class="usage-chart-label" :x="LEFT - 6" :y="yOf(value) + 3" text-anchor="end">{{ tickLabel(value) }}</text>
      </template>
      <rect
        v-if="shown !== null"
        class="fill-overlay/6"
        :x="LEFT + shown * pitch"
        :y="TOP"
        :width="pitch"
        :height="PLOT"
      />
      <rect
        v-for="rect in rects"
        :key="rect.key"
        :x="rect.x"
        :y="rect.y"
        :width="barWidth"
        :height="rect.height"
        :style="{ fill: rect.color }"
      />
      <template v-for="(label, bar) in labels" :key="`label:${bar}`">
        <text
          v-if="bar % labelEvery === 0"
          class="usage-chart-label"
          :x="xOf(bar) + barWidth / 2"
          :y="HEIGHT - 4"
          text-anchor="middle"
        >{{ label }}</text>
      </template>
    </svg>
    <div
      v-if="tip"
      class="overlay-shell pointer-events-none absolute top-0 rounded-md px-2.5 py-1.5 text-[12px] leading-4 text-fg phone:text-[15px] phone:leading-5"
      :style="{ left: `${tipLeft}px`, width: `${tipWidth}px` }"
      role="tooltip"
    >
      <div class="usage-tip-row mb-1 font-medium text-fg-emphasis">
        <span class="truncate">{{ tip.title }}</span>
        <span class="tabular-nums">{{ tip.total === null ? '—' : format(tip.total) }}</span>
      </div>
      <div v-for="row in tip.rows" :key="row.label" class="usage-tip-row">
        <span class="flex min-w-0 items-center gap-1.5 text-fg-subtle">
          <span class="size-2 shrink-0 rounded-sm" :style="{ background: row.color }" />
          <span class="truncate">{{ row.label }}</span>
        </span>
        <span class="tabular-nums">{{ format(row.value) }}</span>
      </div>
    </div>
  </div>
</template>

<style>
.usage-chart-label {
  font-size: var(--text-caption);
  font-weight: 500;
  fill: var(--color-fg-subtle);
  font-variant-numeric: tabular-nums;
}

.usage-tip-row {
  display: grid;
  grid-template-columns: minmax(0, 1fr) auto;
  column-gap: 1rem;
  min-height: 1rem;
}
</style>
