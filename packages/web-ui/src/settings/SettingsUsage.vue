<script setup lang="ts">
import { computed, ref } from 'vue'
import { ChevronLeft, ChevronRight } from '@lucide/vue'
import { pageLanguage } from '../i18n/text'
import { t as agentText } from '../agent/locales/text'
import AsyncRegion from '../ui/AsyncRegion.vue'
import IconButton from '../ui/IconButton.vue'
import Segmented, { type SegmentedOption } from '../ui/Segmented.vue'
import Tag from '../ui/Tag.vue'
import Tooltip from '../ui/Tooltip.vue'
import { formatCount, formatDollars } from '../ui/numbers'
import { formatTokens } from '../ui/token-count'
import SettingsGroup from './SettingsGroup.vue'
import SettingsPage from './SettingsPage.vue'
import SettingsRow from './SettingsRow.vue'
import UsageChart from './UsageChart.vue'
import { t } from './locales/text'
import { CHARTED_ROWS, rowId, tokensOf, type UsageMeasure, type UsageReport, type UsageRow, type UsageSplit } from './usage'
import {
  USAGE_SPANS,
  barLabel,
  barTitle,
  holdsNow,
  periodEdges,
  periodOf,
  periodTitle,
  stepPeriod,
  type UsagePeriod,
  type UsageSpan,
} from './usage-period'

/**
 * Settings › Usage: what the user's calls used over a period of the
 * calendar, by account or by model, and on a shared instance by user for an
 * administrator (`crates/backend-user-shard/src/usage.rs`).
 *
 * - The period's bar: ‹ and › step a period back and forth, › no further
 *   than the current one; D, W, M and Y choose its span.
 * - Three figures: the equivalent API price, the tokens and the requests.
 * - The chart: a bar per hour, day or month, stacked by the five rows of the
 *   largest price and one Other; Price or Tokens chooses what it measures.
 * - The rows, by price, each with its share of the largest; a note says
 *   what the price leaves out.
 *
 * A read in flight keeps the last report in place, so nothing moves while
 * the next one comes.
 */
const props = defineProps<{
  report: UsageReport | null
  load: 'loading' | 'ready' | 'failed'
  error?: string | null
  /** The splits the reader may choose: the User split is an administrator's of a shared instance. */
  splits: readonly UsageSplit[]
  /** The time the current period is counted from. */
  now: Date
  /** The bar whose tip shows without the pointer, as a gallery specimen pins it. */
  pinnedTip?: number | null
}>()
const emit = defineEmits<{
  retry: []
}>()

const period = defineModel<UsagePeriod>('period', { required: true })
const split = defineModel<UsageSplit>('split', { required: true })
const measure = ref<UsageMeasure>('price')

const spanLabels: Record<UsageSpan, () => string> = {
  day: () => t('usage.span.day'),
  week: () => t('usage.span.week'),
  month: () => t('usage.span.month'),
  year: () => t('usage.span.year'),
}
const spanOptions = computed<SegmentedOption<UsageSpan>[]>(() =>
  USAGE_SPANS.map((value) => ({ value, label: spanLabels[value]() })))
const span = computed({
  get: () => period.value.span,
  set: (value: UsageSpan) => { period.value = periodOf(value, props.now) },
})
const splitOptions = computed<SegmentedOption<UsageSplit>[]>(() =>
  props.splits.map((value) => ({ value, label: t(`usage.split.${value}`) })))
const measureOptions = computed<SegmentedOption<UsageMeasure>[]>(() => [
  { value: 'price', label: t('usage.measure.price') },
  { value: 'tokens', label: t('usage.measure.tokens') },
])

const current = computed(() => holdsNow(period.value, props.now))
const title = computed(() => periodTitle(period.value, props.now, t('usage.today')))
function step(by: number): void {
  period.value = stepPeriod(period.value, by)
}

const edges = computed(() => periodEdges(period.value))
const barStarts = computed(() => edges.value.slice(0, -1))
const labels = computed(() => barStarts.value.map((start) => barLabel(period.value, start)))
const titles = computed(() => barStarts.value.map((start, bar) => barTitle(period.value, start, edges.value[bar + 1]!)))

// Shown while a read is in flight, the last report stays in place.
const state = computed(() => (props.load === 'loading' && props.report ? 'ready' : props.load))

const SERIES = (n: number) => `var(--color-series-${n})`
const OTHER = 'var(--color-series-reserved)'

const totals = computed(() => props.report?.totals ?? null)
const price = computed(() => totals.value?.totals.price.total ?? null)

/** A row's name, what it belongs to, and its kind's tag. */
function named(row: UsageRow): { name: string, detail: string | null, tag: string | null } {
  const { key } = row
  const entry = (name: string | null) => name ?? t('usage.removedProvider')
  if (key.kind === 'model')
    return { name: key.modelId, detail: entry(key.entry), tag: null }
  if (key.kind === 'user')
    return { name: key.email ?? t('usage.removedUser'), detail: null, tag: null }
  if (key.account.kind === 'subscription')
    return { name: key.account.label ?? t('usage.removedAccount'), detail: entry(key.entry), tag: t('usage.subscription') }
  return { name: entry(key.entry), detail: null, tag: key.account.kind === 'apiKey' ? t('usage.apiKey') : t('usage.subscription') }
}

const rows = computed(() => {
  const report = props.report
  if (!report) return []
  const largest = Math.max(0, ...report.rows.map((row) => share(row)))
  return report.rows.map((row, index) => {
    const label = named(row)
    const tokens = tokensOf(row.figures.totals)
    return {
      id: `${index}:${rowId(row.key)}`,
      ...label,
      color: index < CHARTED_ROWS || report.rows.length === CHARTED_ROWS + 1 ? SERIES(index + 1) : OTHER,
      price: row.figures.totals.price.total,
      tokens,
      requests: row.figures.requests,
      kinds: kinds(row),
      width: largest > 0 ? `${(share(row) / largest) * 100}%` : '0%',
      description: [
        label.detail,
        t('usage.requests', { count: formatCount(row.figures.requests) }, row.figures.requests),
      ].filter(Boolean).join(' · '),
    }
  })
})

/** What a row's share bar measures: its price, or its tokens while the chart shows tokens. */
function share(row: UsageRow): number {
  return measure.value === 'price' ? row.figures.totals.price.total ?? 0 : tokensOf(row.figures.totals)
}

function kinds(row: UsageRow): string {
  const { totals } = row.figures
  return [
    `${agentText('context.cost.kind.input')} ${formatTokens(totals.inputTokens)}`,
    `${agentText('context.cost.kind.cacheWrite')} ${formatTokens(totals.cacheWriteTokens)}`,
    `${agentText('context.cost.kind.cacheRead')} ${formatTokens(totals.cacheReadTokens)}`,
    `${agentText('context.cost.kind.output')} ${formatTokens(totals.outputTokens)}`,
  ].join(' · ')
}

/** The chart's stacks: the five largest rows, and one Other for the rest; six rows are six stacks. */
const series = computed(() => {
  const report = props.report
  if (!report) return []
  const value = (bar: { tokens: number, price: number | null }) => (measure.value === 'price' ? bar.price : bar.tokens)
  const apart = report.rows.length === CHARTED_ROWS + 1 ? report.rows.length : CHARTED_ROWS
  const stacks = report.rows.slice(0, apart).map((row, index) => ({
    label: rows.value[index]!.name,
    color: SERIES(index + 1),
    values: row.bars.map(value),
  }))
  const rest = report.rows.slice(apart)
  if (rest.length) {
    stacks.push({
      label: t('usage.other'),
      color: OTHER,
      values: labels.value.map((_, bar) => rest.reduce((sum, row) => sum + (value(row.bars[bar] ?? { tokens: 0, price: null }) ?? 0), 0)),
    })
  }
  return stacks
})

const notes = computed(() => {
  const report = props.report
  if (!report) return []
  const unpriced = report.totals.unpricedRequests
  return [
    ...(unpriced > 0 ? [t('usage.unpriced', { count: formatCount(unpriced) }, unpriced)] : []),
    ...report.otherCurrencies.map((cost) =>
      t('usage.otherCurrency', {
        amount: new Intl.NumberFormat(pageLanguage(), { style: 'currency', currency: cost.currency.toUpperCase() }).format(cost.amount),
      })),
  ]
})
</script>

<template>
  <SettingsPage :title="t('usage.title')" :description="t('usage.description')">
    <div class="flex flex-col gap-6">
      <div class="flex flex-wrap items-center justify-between gap-3">
        <div class="flex min-w-0 items-center gap-1">
          <IconButton size="sm" variant="ghost" :icon="ChevronLeft" :aria-label="t('usage.previous')" @click="step(-1)" />
          <h3 class="min-w-0 truncate px-1 text-[15px] font-medium leading-5 text-fg-emphasis tabular-nums">{{ title }}</h3>
          <IconButton size="sm" variant="ghost" :icon="ChevronRight" :aria-label="t('usage.next')" :disabled="current" @click="step(1)" />
        </div>
        <Segmented v-model="span" :options="spanOptions" size="sm" />
      </div>
      <AsyncRegion :state="state" :label="t('usage.loading')" :detail="error ?? null" @retry="emit('retry')">
        <div v-if="report && totals" class="flex flex-col gap-6">
          <SettingsGroup>
            <div class="grid grid-cols-3 items-end gap-3 px-4 py-3">
              <div class="min-w-0">
                <div class="text-[12px] leading-4 text-fg-muted">{{ agentText('context.cost.price') }}</div>
                <div class="mt-1 text-[22px] font-semibold leading-7 text-fg-emphasis tabular-nums">{{ price === null ? '—' : formatDollars(price) }}</div>
              </div>
              <div class="min-w-0">
                <div class="text-[12px] leading-4 text-fg-muted">{{ t('usage.tokens') }}</div>
                <div class="mt-1 text-[22px] font-semibold leading-7 text-fg-emphasis tabular-nums">{{ formatTokens(tokensOf(totals.totals)) }}</div>
              </div>
              <div class="min-w-0">
                <div class="text-[12px] leading-4 text-fg-muted">{{ t('usage.requestsTitle') }}</div>
                <div class="mt-1 text-[22px] font-semibold leading-7 text-fg-emphasis tabular-nums">{{ formatCount(totals.requests) }}</div>
              </div>
            </div>
          </SettingsGroup>
          <SettingsGroup :title="t(`usage.by.${split}`)">
            <template #actions>
              <Segmented v-if="splits.length > 1" v-model="split" :options="splitOptions" size="xs" fit />
              <Segmented v-model="measure" :options="measureOptions" size="xs" fit />
            </template>
            <div class="px-4 pb-2 pt-3">
              <UsageChart :series="series" :labels="labels" :titles="titles" :measure="measure" :pinned-tip="pinnedTip" />
            </div>
            <SettingsRow v-for="row in rows" :key="row.id" :label="row.name" :description="row.description">
              <template #leading><span class="mt-1.5 size-2 rounded-sm" :style="{ background: row.color }" /></template>
              <template v-if="row.tag" #tags><Tag>{{ row.tag }}</Tag></template>
              <div class="flex items-center gap-3">
                <Tooltip :content="row.kinds">
                  <span class="w-16 text-right text-[13px] tabular-nums text-fg-muted">{{ formatTokens(row.tokens) }}</span>
                </Tooltip>
                <span class="w-20 text-right text-[13px] tabular-nums text-fg">{{ row.price === null ? '—' : formatDollars(row.price) }}</span>
                <span class="w-16 phone:hidden" aria-hidden="true">
                  <span class="block h-1.5 rounded-full" :style="{ width: row.width, background: row.color }" />
                </span>
              </div>
            </SettingsRow>
            <div v-if="!rows.length" class="select-none px-4 py-6 text-center text-[13px] text-fg-subtle">
              {{ t('usage.empty') }}
            </div>
          </SettingsGroup>
          <div v-if="notes.length" class="flex flex-col gap-1 text-[12px] leading-4 text-fg-subtle">
            <p v-for="note in notes" :key="note">{{ note }}</p>
          </div>
        </div>
      </AsyncRegion>
    </div>
  </SettingsPage>
</template>
