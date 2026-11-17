<script setup lang="ts">
import { computed, ref, shallowRef, watch } from 'vue'
import SettingsUsage from '@jush-agent/web-ui/settings/SettingsUsage.vue'
import type { UsageKey, UsageReport, UsageRow, UsageSplit } from '@jush-agent/web-ui/settings/usage'
import { holdsNow, periodEdges, periodOf, type UsagePeriod } from '@jush-agent/web-ui/settings/usage-period'
import { slow } from '../fixtures/slow'

/**
 * Settings › Usage with invented calls: two Claude Code subscriptions, an
 * OpenAI API key and a removed account; seven models, so the chart stacks five
 * and Other; and, for an administrator of a shared instance, three users.
 * Every control reads the specimen's report again, a beat later, as the
 * product's would:
 *
 * - ‹ and › step the period, D, W, M and Y choose its span.
 * - Account, Model and User split the rows; Price and Tokens choose what the
 *   chart measures.
 *
 * A period before the first of last year has no calls. The current period's
 * bars after now are empty. The figures leave out 12 requests of a model
 * without a price and ¥18.40 of media priced in yuan, which the notes say.
 */
const props = withDefaults(
  defineProps<{
    /** Who reads the page: a member, or an administrator of a shared instance, who may split by user. */
    viewer?: 'member' | 'administrator'
    /** The state the specimen holds: the report, its first read in flight, or a failed read. */
    state?: 'ready' | 'loading' | 'failed'
    /** The bar whose tip shows without the pointer. */
    pinnedTip?: number | null
  }>(),
  { viewer: 'member', state: 'ready', pinnedTip: null },
)

const now = new Date()
const period = ref<UsagePeriod>(periodOf('month', now))
const split = ref<UsageSplit>('account')
const splits = computed<UsageSplit[]>(() => (props.viewer === 'administrator' ? ['account', 'model', 'user'] : ['account', 'model']))

/** A row: its key, its share of the period's price, its price per million tokens, its requests per dollar. */
interface Source {
  key: UsageKey
  share: number
  perMillion: number | null
  requestsPerDollar: number
}

const ACCOUNTS: Source[] = [
  { key: { kind: 'account', providerId: 'p1', entry: 'Claude Code', account: { kind: 'subscription', label: 'alex@example.com' } }, share: 0.62, perMillion: 3.1, requestsPerDollar: 13 },
  { key: { kind: 'account', providerId: 'p1', entry: 'Claude Code', account: { kind: 'subscription', label: 'team@example.com' } }, share: 0.24, perMillion: 2.3, requestsPerDollar: 21 },
  { key: { kind: 'account', providerId: 'p2', entry: 'OpenAI', account: { kind: 'apiKey' } }, share: 0.11, perMillion: 6.2, requestsPerDollar: 21 },
  { key: { kind: 'account', providerId: 'p1', entry: 'Claude Code', account: { kind: 'subscription', label: null } }, share: 0.03, perMillion: 3.4, requestsPerDollar: 9 },
]
const MODELS: Source[] = [
  ['claude-opus-4-6', 'Claude Code', 0.48, 3.4],
  ['claude-sonnet-4-6', 'Claude Code', 0.21, 1.6],
  ['gpt-5.2', 'OpenAI', 0.11, 6.2],
  ['claude-haiku-4-5', 'Claude Code', 0.06, 0.6],
  ['gpt-5.2-mini', 'OpenAI', 0.05, 1.1],
  ['gemini-3-pro', 'Google', 0.05, 4.8],
  ['local-qwen-coder', 'Compatible API', 0.04, null],
].map(([modelId, entry, share, perMillion]) => ({
  key: { kind: 'model', providerId: String(entry), entry: String(entry), modelId: String(modelId) },
  share: Number(share),
  perMillion: perMillion as number | null,
  requestsPerDollar: 15,
}))
const USERS: Source[] = [
  ['alex@example.com', 0.55],
  ['bo@example.com', 0.3],
  ['ana@example.com', 0.15],
].map(([email, share]) => ({
  key: { kind: 'user', userId: String(email), email: String(email) },
  share: Number(share),
  perMillion: 3,
  requestsPerDollar: 15,
}))

/** A steady pseudo-random number in [0, 1) for `seed`, so a period shows the same bars each time. */
function noise(seed: number): number {
  const x = Math.sin(seed * 12.9898) * 43_758.5453
  return x - Math.floor(x)
}

/** The period's report: each bar's price, shared out among the rows, none after now or before the first of last year. */
function reportOf(shown: UsagePeriod, by: UsageSplit): UsageReport {
  const sources = by === 'account' ? ACCOUNTS : by === 'model' ? MODELS : USERS
  const edges = periodEdges(shown)
  const start = new Date(now.getFullYear() - 1, 0, 1)
  const hourly = shown.span === 'day'
  const rows: UsageRow[] = sources.map((source, index) => {
    const bars = edges.slice(0, -1).map((from, bar) => {
      if (from > now || from < start) return { tokens: 0, price: null as number | null }
      const day = Math.floor(from.getTime() / 86_400_000)
      const weekend = [0, 6].includes(from.getDay()) ? 0.35 : 1
      const night = hourly && (from.getHours() < 8 || from.getHours() > 22) ? 0.05 : 1
      const perBar = hourly ? 0.9 : shown.span === 'year' ? 410 : 14
      const dollars = perBar * weekend * night * (0.35 + 1.3 * noise(day * 31 + bar + index * 7)) * source.share * 2.4
      const tokens = Math.round(dollars / (source.perMillion ?? 3) * 1_000_000)
      return { tokens, price: source.perMillion === null ? null : dollars }
    })
    const price = bars.reduce((sum, bar) => sum + (bar.price ?? 0), 0)
    const tokens = bars.reduce((sum, bar) => sum + bar.tokens, 0)
    const priced = bars.some((bar) => bar.price !== null)
    return {
      key: source.key,
      figures: {
        requests: Math.round((source.perMillion === null ? tokens / 60_000 : price * source.requestsPerDollar)),
        totals: {
          inputTokens: Math.round(tokens * 0.03),
          cacheWriteTokens: Math.round(tokens * 0.07),
          cacheReadTokens: Math.round(tokens * 0.86),
          outputTokens: Math.round(tokens * 0.04),
          price: priced
            ? { total: price, input: price * 0.05, cacheWrite: price * 0.25, cacheRead: price * 0.3, output: price * 0.4 }
            : { total: null, input: null, cacheWrite: null, cacheRead: null, output: null },
        },
        unpricedRequests: source.perMillion === null && tokens > 0 ? 12 : 0,
      },
      bars,
    }
  }).filter((row) => row.figures.requests > 0)
  rows.sort((a, b) => (b.figures.totals.price.total ?? -1) - (a.figures.totals.price.total ?? -1))
  const sum = (pick: (row: UsageRow) => number) => rows.reduce((total, row) => total + pick(row), 0)
  const price = sum((row) => row.figures.totals.price.total ?? 0)
  const any = rows.length > 0
  return {
    totals: {
      requests: sum((row) => row.figures.requests),
      totals: {
        inputTokens: sum((row) => row.figures.totals.inputTokens),
        cacheWriteTokens: sum((row) => row.figures.totals.cacheWriteTokens),
        cacheReadTokens: sum((row) => row.figures.totals.cacheReadTokens),
        outputTokens: sum((row) => row.figures.totals.outputTokens),
        price: any
          ? { total: price, input: price * 0.05, cacheWrite: price * 0.25, cacheRead: price * 0.3, output: price * 0.4 }
          : { total: null, input: null, cacheWrite: null, cacheRead: null, output: null },
      },
      unpricedRequests: sum((row) => row.figures.unpricedRequests),
    },
    rows,
    otherCurrencies: any && holdsNow(shown, now) ? [{ amount: 18.4, currency: 'cny' }] : [],
  }
}

const report = shallowRef<UsageReport | null>(props.state === 'ready' ? reportOf(period.value, split.value) : null)
const load = ref<'loading' | 'ready' | 'failed'>(props.state)
let reads = 0
watch([period, split], async () => {
  const read = ++reads
  load.value = 'loading'
  await slow(500)
  if (read !== reads) return
  report.value = reportOf(period.value, split.value)
  load.value = 'ready'
})

async function retry(): Promise<void> {
  load.value = 'loading'
  await slow(700)
  report.value = reportOf(period.value, split.value)
  load.value = 'ready'
}
</script>

<template>
  <SettingsUsage
    v-model:period="period"
    v-model:split="split"
    :report="report"
    :load="load"
    :error="state === 'failed' && load === 'failed' ? 'The server could not be reached.' : null"
    :splits="splits"
    :now="now"
    :pinned-tip="pinnedTip"
    @retry="retry"
  />
</template>
