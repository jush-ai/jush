import { useLocalStorage } from '@vueuse/core'
import type { Ref } from 'vue'
import type { CostTotals } from '@jush-agent/protocol'
import { USAGE_SPANS, type UsageSpan } from './usage-period'

/**
 * Settings › Usage's report as the section reads it, the shape of `GET
 * /usage` (`crates/web-api-protocol/src/usage.rs`): the period's totals, and
 * a row per account, model or user, each with a bar per span of the period.
 */

/** What the report's rows are: the reader's accounts or models, or every user, an administrator's of a shared instance. */
export type UsageSplit = 'account' | 'model' | 'user'

/** What the chart's bars measure. */
export type UsageMeasure = 'price' | 'tokens'

export interface UsageFigures {
  requests: number
  totals: CostTotals
  /** The calls of a model without a price, which the price leaves out. */
  unpricedRequests: number
}

export type UsageAccount =
  | { kind: 'apiKey' }
  /** The account's label; null once it is removed. */
  | { kind: 'subscription', label: string | null }
  /** An entry another user configures, whose accounts are that user's. */
  | { kind: 'shared' }

export type UsageKey =
  | { kind: 'account', providerId: string, entry: string | null, account: UsageAccount }
  | { kind: 'model', providerId: string, entry: string | null, modelId: string }
  | { kind: 'user', userId: string, email: string | null }

export interface UsageBar {
  tokens: number
  price: number | null
}

export interface UsageRow {
  key: UsageKey
  figures: UsageFigures
  bars: UsageBar[]
}

export interface UsageReport {
  totals: UsageFigures
  /** By price, largest first. */
  rows: UsageRow[]
  /** Media cost in another currency than dollars, never converted. */
  otherCurrencies: { amount: number, currency: 'usd' | 'cny' }[]
}

/** The rows the chart stacks apart; the rest are one Other, so each stack keeps a color a reader tells apart. */
export const CHARTED_ROWS = 5

/** Every token of `totals`, of all four kinds. */
export function tokensOf(totals: CostTotals): number {
  return totals.inputTokens + totals.cacheWriteTokens + totals.cacheReadTokens + totals.outputTokens
}

/** A row's identity among the report's, stable across reads. */
export function rowId(key: UsageKey): string {
  switch (key.kind) {
    case 'account':
      return `account:${key.providerId}:${key.account.kind === 'subscription' ? key.account.label ?? '' : key.account.kind}`
    case 'model':
      return `model:${key.providerId}:${key.modelId}`
    case 'user':
      return `user:${key.userId}`
  }
}

/** Where the browser keeps the span the section shows. */
const SPAN_KEY = 'jush-usage-span'
/** Where the browser keeps what the section splits by. */
const SPLIT_KEY = 'jush-usage-split'

/** The span the section shows, a month until the user chooses. */
export function useUsageSpan(): Ref<UsageSpan> {
  return useLocalStorage<UsageSpan>(SPAN_KEY, 'month', {
    serializer: { read: (raw) => (USAGE_SPANS.find((span) => span === raw) ?? 'month'), write: (span) => span },
  })
}

/** What the section splits by, the accounts until the user chooses. */
export function useUsageSplit(): Ref<UsageSplit> {
  return useLocalStorage<UsageSplit>(SPLIT_KEY, 'account', {
    serializer: { read: (raw) => (raw === 'model' || raw === 'user' ? raw : 'account'), write: (split) => split },
  })
}
