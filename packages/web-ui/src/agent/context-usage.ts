import type { Ref } from 'vue'
import type { ShownError } from '../infra/errors'
import { useLocalStorage } from '@vueuse/core'
import type { ContextRow, ContextRowKind, ContextUsage } from '@jush-agent/protocol'
import type { SettingsQuotaWindow } from '../settings/types'
import { pageLanguage } from '../i18n/text'
import { formatPercent } from '../ui/percent'
import { formatTokens } from '../ui/token-count'
import { INSTRUCTIONS, WORKFLOWS } from './instructions'
import { t } from './locales/text'

/**
 * How full the context is, from 0 to 1 of its window, full at most; null
 * without a window.
 */
export function contextRatio(usage: ContextUsage | null): number | null {
  if (!usage?.window) {
    return null
  }
  return Math.min(usage.tokens / usage.window, 1)
}

/**
 * How full the context is as the page says it: whole percent of its
 * window, rounded down as every meter's label is (`formatPercent`) and as
 * the backend words its refusal; null without a window.
 */
export function contextPercent(usage: ContextUsage | null): string | null {
  return usage?.window ? formatPercent(usage.tokens, usage.window) : null
}

/**
 * Why Compact waits while the agent's turn runs, which the session refuses as
 * busy.
 */
export function compactAfterTurn(): string {
  return t('context.afterTurn')
}

/**
 * Why the user may not compact at `usage`, or null when they may. Compact is
 * refused below the estimate the backend takes a `compact` frame from, unless
 * the unfinished turn failed for its size (`sizeRefused`, `refusedForSize`),
 * which the backend compacts at any share. Where the provider keeps the
 * context, it compacts by itself and the user never does. A model without a
 * window, and a usage not known yet, leave the decision to the backend.
 */
export function compactionRefusal(usage: ContextUsage | null, sizeRefused = false): string | null {
  if (usage?.keptByVendor) {
    return t('context.compactedByProvider')
  }
  if (sizeRefused || !usage?.window || usage.compactFrom == null || usage.tokens >= usage.compactFrom) {
    return null
  }
  const from = formatPercent(usage.compactFrom, usage.window)
  return t('context.availableFrom', { from, now: formatPercent(usage.tokens, usage.window) })
}

/**
 * What a row of the context card counts: a kind the usage tells, and of the
 * context blocks, those of the instructions, of the skills and of every other
 * source.
 */
export type ContextCardRowKind = Exclude<ContextRowKind, 'context'> | 'instructions' | 'skills' | 'otherContext'

/** The sources whose blocks the card counts in a row of their own. */
const SOURCE_ROWS: Readonly<Record<string, ContextCardRowKind>> = {
  [INSTRUCTIONS]: 'instructions',
  [WORKFLOWS]: 'instructions',
  skills: 'skills',
}

function cardRowKind(row: ContextRow): ContextCardRowKind {
  return row.kind === 'context' ? SOURCE_ROWS[row.source ?? ''] ?? 'otherContext' : row.kind
}

/** One row of the context card, one figure. */
export interface ContextCardRow {
  kind: ContextCardRowKind
  label: string
  tokens: number
  estimated: boolean
}

/**
 * What the context card's header counts: the rows before the compaction
 * buffer, which add up to the estimate, or to more when the rows above
 * Messages alone exceed it; the estimate itself while the usage has no rows.
 */
export function contextFilled(usage: ContextUsage): number {
  const filled = usage.rows
    .filter((row) => row.kind !== 'compactionBuffer' && row.kind !== 'freeSpace')
    .reduce((sum, row) => sum + row.tokens, 0)
  return Math.max(usage.tokens, filled)
}

/**
 * The figure the context card's header shows and the ring's tip repeats after
 * its label: what fills the context against the window and its share, such as
 * `139K / 1M (13%)`. The filled tokens alone while the model has no window.
 */
export function contextFigure(usage: ContextUsage): string {
  const filled = formatTokens(contextFilled(usage))
  return usage.window ? `${filled} / ${formatTokens(usage.window)} (${contextPercent(usage)})` : filled
}

/**
 * The ring's tip: the card header's figure under the word Context; none while
 * the model has no window.
 */
export function contextTip(usage: ContextUsage | null): string | undefined {
  return usage?.window ? t('context.tip', { figure: contextFigure(usage) }) : undefined
}

/** The rows that stand after what the request carries, in this order. */
const TRAILING_ROWS: readonly ContextCardRowKind[] = ['compactionBuffer', 'freeSpace']

/**
 * The context card's rows for `usage`, the sources that share a row added
 * up: what the request carries largest first, equal sizes in the frame's
 * order, then Compaction buffer, then Free space.
 */
export function contextCardRows(usage: ContextUsage): ContextCardRow[] {
  const byKind = new Map<ContextCardRowKind, ContextCardRow>()
  for (const row of usage.rows) {
    const kind = cardRowKind(row)
    const held = byKind.get(kind)
    byKind.set(kind, {
      kind,
      label: t(`context.row.${kind}`),
      tokens: (held?.tokens ?? 0) + row.tokens,
      estimated: (held?.estimated ?? false) || row.estimated,
    })
  }
  const rows = [...byKind.values()]
  const carried = rows.filter((row) => !TRAILING_ROWS.includes(row.kind)).toSorted((a, b) => b.tokens - a.tokens)
  const trailing = TRAILING_ROWS.flatMap((kind) => rows.filter((row) => row.kind === kind))
  return [...carried, ...trailing]
}

/**
 * The room before compaction runs: the threshold, the window less the
 * compaction buffer, less the estimate, never below zero; null without a
 * window, and where the provider compacts at a moment of its own.
 */
export function untilCompaction(usage: ContextUsage): number | null {
  if (!usage.window || usage.keptByVendor) {
    return null
  }
  const buffer = usage.rows.find((row) => row.kind === 'compactionBuffer')?.tokens ?? 0
  return Math.max(0, usage.window - buffer - usage.tokens)
}

/**
 * The parts of the context card that open and close: the context window's rows,
 * and the cost's details.
 */
export const CONTEXT_CARD_SECTIONS = ['context', 'cost'] as const
export type ContextCardSection = (typeof CONTEXT_CARD_SECTIONS)[number]

/**
 * `raw` as one of the card's sections, or none for anything else the browser
 * holds under the key.
 */
function parseSection(raw: string): ContextCardSection | null {
  return CONTEXT_CARD_SECTIONS.find((section) => section === raw) ?? null
}

/**
 * The part of the context card that stands open, one at most, as an
 * accordion's: none at first, then as the user last left it, kept in the
 * browser for the next card. Opening one closes the other.
 */
export function useContextCardSection(): Ref<ContextCardSection | null> {
  return useLocalStorage<ContextCardSection | null>(CONTEXT_CARD_SECTION_KEY, null, {
    // A null value removes the key, so `write` only ever sees a section.
    serializer: { read: parseSection, write: (section) => section ?? '' },
  })
}

/** Where the browser keeps which part of the context card stands open. */
const CONTEXT_CARD_SECTION_KEY = 'jush-context-card-open'

/**
 * `tokens` as a share of `window` to a tenth of a percent, "24.2%"; a share too
 * small to show reads "<0.1%".
 */
export function formatShare(tokens: number, window: number): string {
  const share = tokens / window
  const format = new Intl.NumberFormat(pageLanguage(), {
    style: 'percent',
    minimumFractionDigits: 1,
    maximumFractionDigits: 1,
  })
  return share > 0 && share < 0.0005 ? `<${format.format(0.001)}` : format.format(share)
}

/** The parts of the context card there is something to show in. */
export interface ContextCardParts {
  /**
   * The context's header, bar, rows and Compact line, and the instructions
   * under the limits.
   */
  context: boolean
  /** The usage limits of the conversation's account. */
  limits: boolean
}

/**
 * What the context card shows: the context part while its usage and its
 * window are known, or while it compacts, and the usage limits when the
 * account has them. With neither there is no indicator, as for a new
 * conversation on an API key.
 */
export function contextCardParts(usage: ContextUsage | null, limits: UsageLimits | null, compacting: boolean): ContextCardParts {
  return { context: compacting || usage?.window != null, limits: limits != null }
}

/**
 * The usage limits the context card shows under its rows: the label Settings
 * shows for the account the conversation's model runs on (empty when it has
 * none) and that account's windows
 * (`packages/web-ui/src/ui/dates.ts`), the last the backend holds: only the
 * card's Refresh usage button asks the vendor again, as in Settings.
 */
export interface UsageLimits {
  accountLabel: string
  windows: SettingsQuotaWindow[]
  /** When the vendor reported them, as an ISO 8601 timestamp; null when unknown. */
  observedAt?: string | null
  /**
   * A manual refresh runs: the card's button turns and the windows stay as they
   * were.
   */
  refreshing?: boolean
  /**
   * The vendor's words for the last manual refresh that failed, with its
   * request, shown under the header until the next answer.
   */
  error?: ShownError | null
}
