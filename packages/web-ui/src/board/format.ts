import { pageLanguage } from '../i18n/text'
import { elapsedBetween } from '../composables/useElapsedTime'
import type { MessageAgent } from '../agent/agent-links'
import { formatAge, formatClockAgo, formatClockRange, formatShortClock, formatSpan } from '../ui/dates'
import { t } from './locales/text'
import type { BoardCellValue, BoardColumn, BoardColumnType, BoardRow, BoardSort, BoardTone } from './types'

/** Whether a column right-aligns its header and values. */
export function isNumericColumn(type: BoardColumnType): boolean {
  return type === 'number' || type === 'datetime' || type === 'duration' || type === 'elapsed'
}

/** Whether a column centers its header and values. */
export function isCenteredColumn(type: BoardColumnType): boolean {
  return type === 'boolean'
}

const BUILT_IN_COLUMN_KEYS = {
  agent: 'defaultColumns.agent',
  task: 'defaultColumns.task',
  status: 'defaultColumns.status',
  elapsed: 'defaultColumns.elapsed',
  updated: 'defaultColumns.updated',
} as const

type BuiltInColumnId = keyof typeof BUILT_IN_COLUMN_KEYS

const BUILT_IN_STATUS_KEYS = {
  queued: 'defaultStatuses.queued',
  running: 'defaultStatuses.running',
  blocked: 'defaultStatuses.blocked',
  done: 'defaultStatuses.done',
  failed: 'defaultStatuses.failed',
} as const

type BuiltInStatusValue = keyof typeof BUILT_IN_STATUS_KEYS

function isBuiltInColumnId(id: string): id is BuiltInColumnId {
  return Object.prototype.hasOwnProperty.call(BUILT_IN_COLUMN_KEYS, id)
}

function isBuiltInStatusValue(value: string): value is BuiltInStatusValue {
  return Object.prototype.hasOwnProperty.call(BUILT_IN_STATUS_KEYS, value)
}

/** Display label for a column, localizing built-in `board: true` defaults. */
export function columnDisplayLabel(column: BoardColumn, builtIn?: boolean): string {
  if (builtIn && isBuiltInColumnId(column.id)) {
    return t(BUILT_IN_COLUMN_KEYS[column.id])
  }
  return column.label
}

/** Approximate rendered pixel width of a short label for fixed column sizing. */
function estimateLabelWidthPx(text: string): number {
  let width = 0
  for (const ch of text) {
    width += ch.charCodeAt(0) > 0x2e80 ? 13 : 7.5
  }
  return Math.ceil(width)
}

/**
 * Stable width in px derived purely from a column's schema so live value
 * updates, ticking timers, and empty-to-populated transitions never shift
 * column boundaries.
 */
export function columnWidthPx(column: BoardColumn, builtIn?: boolean): number {
  const headerPx = estimateLabelWidthPx(columnDisplayLabel(column, builtIn)) + 40
  switch (column.type) {
    case 'subagent':
      return Math.max(184, Math.min(220, headerPx))
    case 'string':
      return Math.max(220, Math.min(280, headerPx))
    case 'enum': {
      const longestOption = (column.options ?? []).reduce((max, option) => {
        const label = enumOptionFor(column, option.value, builtIn).label
        return Math.max(max, estimateLabelWidthPx(label) + 36)
      }, 0)
      return Math.max(92, Math.min(176, Math.max(headerPx, longestOption)))
    }
    case 'datetime':
      return Math.max(96, Math.min(144, headerPx))
    case 'duration':
    case 'elapsed':
      return Math.max(104, Math.min(144, headerPx))
    case 'number':
      return Math.max(92, Math.min(140, headerPx))
    case 'boolean':
      return Math.max(76, Math.min(116, headerPx))
  }
}

/** Formats a number cell in the page's locale without discarding significant decimals. */
export function formatBoardNumber(value: number, unit?: string): string {
  const abs = Math.abs(value)
  const formatted =
    abs >= 1e15 || (abs > 0 && abs < 1e-12)
      ? String(value)
      : new Intl.NumberFormat(pageLanguage(), { maximumFractionDigits: 20 }).format(value)
  if (!unit) {
    return formatted
  }
  return unit === '%' ? `${formatted}%` : `${formatted} ${unit}`
}

/** Exact lossless representation of a number cell for Copy Value. */
function formatExactNumber(value: number, unit?: string): string {
  const raw = String(value)
  if (!unit) {
    return raw
  }
  return unit === '%' ? `${raw}%` : `${raw} ${unit}`
}

/** Formats a datetime cell as a compact clock or relative age. */
export function formatBoardDatetime(
  at: string,
  display: 'absolute' | 'relative' | undefined,
  nowMs: number,
): string {
  if (display === 'relative') {
    return formatAge(at, nowMs)
  }
  return formatShortClock(at, nowMs)
}

/** Tooltip text for a datetime cell: exact clock with relative distance. */
export function datetimeTooltip(at: string, nowMs: number): string {
  const ms = Date.parse(at)
  if (Number.isNaN(ms)) {
    return at
  }
  return formatClockAgo(at, nowMs)
}

/**
 * Formats a fixed duration cell, preserving sub-second precision so values
 * like `500ms` or `1.5s` never collapse to `0s` or `1s`.
 */
export function formatBoardDuration(ms: number): string {
  const clamped = Math.max(0, Math.round(ms))
  if (clamped === 0) {
    return formatSpan(0)
  }
  if (clamped < 1000) {
    return t('milliseconds', { ms: clamped })
  }
  if (clamped < 60_000 && clamped % 1000 !== 0) {
    const seconds = new Intl.NumberFormat(pageLanguage(), { maximumFractionDigits: 3 }).format(clamped / 1000)
    return t('fractionalSeconds', { seconds })
  }
  return formatSpan(clamped)
}

/** Lossless canonical duration string (e.g. `500ms`, `1s 500ms`, `1h 5m 30s`). */
export function formatExactDuration(ms: number): string {
  const clamped = Math.max(0, Math.round(ms))
  if (clamped === 0) {
    return '0s'
  }
  if (clamped < 1000) {
    return `${clamped}ms`
  }
  const remMs = clamped % 1000
  const totalSeconds = Math.floor(clamped / 1000)
  const hours = Math.floor(totalSeconds / 3600)
  const minutes = Math.floor((totalSeconds % 3600) / 60)
  const seconds = totalSeconds % 60
  const parts: string[] = []
  if (hours > 0) {
    parts.push(`${hours}h`)
  }
  if (minutes > 0) {
    parts.push(`${minutes}m`)
  }
  if (seconds > 0) {
    parts.push(`${seconds}s`)
  }
  if (remMs > 0) {
    parts.push(`${remMs}ms`)
  }
  return parts.join(' ')
}

/** Returns the elapsed milliseconds of an `elapsed` cell at `nowMs`. */
export function elapsedCellMs(since: string, until: string | null | undefined, nowMs: number): number | null {
  const start = Date.parse(since)
  const end = until ? Date.parse(until) : nowMs
  return elapsedBetween(start, end)
}

/** Formats an `elapsed` cell using Jush's standard span words. */
export function formatBoardElapsed(since: string, until: string | null | undefined, nowMs: number): string {
  const ms = elapsedCellMs(since, until, nowMs)
  return ms === null ? '—' : formatSpan(ms)
}

/** Tooltip text for an `elapsed` cell: start time while ticking, or range once stopped. */
export function elapsedTooltip(since: string, until: string | null | undefined, nowMs: number): string {
  if (Number.isNaN(Date.parse(since))) {
    return since
  }
  if (until && !Number.isNaN(Date.parse(until))) {
    return formatClockRange(since, until, nowMs)
  }
  return t('startedAt', { when: formatShortClock(since, nowMs) })
}

/** Looks up the declared option for an `enum` cell, localizing built-in status defaults. */
export function enumOptionFor(
  column: BoardColumn,
  value: string,
  builtIn?: boolean,
): { value: string; label: string; tone: BoardTone } {
  const found = column.options?.find((option) => option.value === value)
  let label = found?.label ?? value
  if (builtIn && column.id === 'status' && isBuiltInStatusValue(value)) {
    label = t(BUILT_IN_STATUS_KEYS[value])
  }
  return {
    value,
    label,
    tone: found?.tone ?? 'neutral',
  }
}

/**
 * Fallback display text when a stored cell's type no longer matches its
 * column's current type after a workflow schema edit.
 */
export function cellFallbackText(cell: BoardCellValue): string {
  switch (cell.type) {
    case 'subagent':
      return `#${cell.number}`
    case 'string':
    case 'enum':
      return cell.value
    case 'number':
      return String(cell.value)
    case 'boolean':
      return cell.value ? t('yes') : t('no')
    case 'datetime':
      return cell.at
    case 'duration':
      return formatBoardDuration(cell.ms)
    case 'elapsed':
      return cell.until ? `${cell.since}..${cell.until}` : cell.since
  }
}

/** Plain text copied by right-click "Copy Value" on a cell. */
export function cellCopyText(
  column: BoardColumn,
  cell: BoardCellValue | undefined,
  agent: MessageAgent | null,
  nowMs: number,
  builtIn?: boolean,
): string | null {
  if (!cell) {
    return null
  }
  if (cell.type !== column.type) {
    return cellFallbackText(cell)
  }
  switch (cell.type) {
    case 'subagent':
      if (!agent) return `#${cell.number}`
      return agent.run ? `${agent.description} (#${agent.number})` : agent.description
    case 'string':
      return cell.value
    case 'number':
      return formatExactNumber(cell.value, column.unit)
    case 'boolean':
      return cell.value ? 'true' : 'false'
    case 'enum':
      return enumOptionFor(column, cell.value, builtIn).label
    case 'datetime':
      return cell.at
    case 'duration':
      return formatExactDuration(cell.ms)
    case 'elapsed':
      return formatBoardElapsed(cell.since, cell.until, nowMs)
  }
}

/** Sort rank of a subagent phase so active agents group ahead of finished ones. */
function agentStatusRank(agent: MessageAgent | null): number {
  if (!agent) {
    return 7
  }
  if (!agent.run) {
    return 0
  }
  if (agent.run.phase === 'running') {
    return agent.run.sessionPhase === 'running' || agent.run.sessionPhase === 'compacting' ? 1 : 2
  }
  if (agent.run.phase === 'available') {
    return 3
  }
  if (agent.run.phase === 'error') {
    return 4
  }
  return agent.run.phase === 'completed' ? 5 : 6
}

/**
 * Returns `rows` sorted by `sort` (or in insertion order when `sort` is null).
 * Empty cells always sort after populated cells in both directions.
 */
export function sortBoardRows(
  rows: readonly BoardRow[],
  columns: readonly BoardColumn[],
  sort: BoardSort | undefined,
  findAgent: (cell: Extract<BoardCellValue, { type: 'subagent' }>) => MessageAgent | null,
  nowMs: number,
): BoardRow[] {
  if (!sort) {
    return [...rows]
  }
  const column = columns.find((each) => each.id === sort.columnId)
  if (!column) {
    return [...rows]
  }
  const sign = sort.direction === 'asc' ? 1 : -1
  const indexed = rows.map((row, index) => ({ row, index }))
  indexed.sort((a, b) => {
    const cellA = a.row.cells[column.id]
    const cellB = b.row.cells[column.id]
    if (!cellA && !cellB) {
      return a.index - b.index
    }
    if (!cellA) {
      return 1
    }
    if (!cellB) {
      return -1
    }
    const diff = compareCells(column, cellA, cellB, findAgent, nowMs)
    return diff !== 0 ? diff * sign : a.index - b.index
  })
  return indexed.map((item) => item.row)
}

function compareCells(
  column: BoardColumn,
  a: BoardCellValue,
  b: BoardCellValue,
  findAgent: (cell: Extract<BoardCellValue, { type: 'subagent' }>) => MessageAgent | null,
  nowMs: number,
): number {
  // Keep cells matching the column's current type strictly partitioned ahead
  // of historical mismatched cells so the comparator is always transitive.
  const matchA = a.type === column.type
  const matchB = b.type === column.type
  if (matchA !== matchB) {
    return matchA ? -1 : 1
  }
  if (!matchA) {
    return cellFallbackText(a).localeCompare(cellFallbackText(b), undefined, { numeric: true, sensitivity: 'base' })
  }
  switch (column.type) {
    case 'subagent': {
      const left = a as Extract<BoardCellValue, { type: 'subagent' }>
      const right = b as typeof left
      const first = findAgent(left)
      const second = findAgent(right)
      const rankDiff = agentStatusRank(first) - agentStatusRank(second)
      return rankDiff || (first?.number ?? left.number) - (second?.number ?? right.number)
    }
    case 'string':
      return (a as { type: 'string'; value: string }).value.localeCompare(
        (b as { type: 'string'; value: string }).value,
        undefined,
        { numeric: true, sensitivity: 'base' },
      )
    case 'number':
      return (a as { type: 'number'; value: number }).value - (b as { type: 'number'; value: number }).value
    case 'boolean':
      return Number((b as { type: 'boolean'; value: boolean }).value) - Number((a as { type: 'boolean'; value: boolean }).value)
    case 'enum': {
      const valA = (a as { type: 'enum'; value: string }).value
      const valB = (b as { type: 'enum'; value: string }).value
      const indexA = column.options?.findIndex((option) => option.value === valA) ?? -1
      const indexB = column.options?.findIndex((option) => option.value === valB) ?? -1
      // Partition declared options strictly ahead of removed historical values
      // so declared order and alphabetical fallback never form a cycle.
      if (indexA >= 0 || indexB >= 0) {
        if (indexA < 0) {
          return 1
        }
        if (indexB < 0) {
          return -1
        }
        if (indexA !== indexB) {
          return indexA - indexB
        }
      }
      return valA.localeCompare(valB, undefined, { numeric: true, sensitivity: 'base' })
    }
    case 'datetime':
      return Date.parse((a as { type: 'datetime'; at: string }).at) - Date.parse((b as { type: 'datetime'; at: string }).at)
    case 'duration':
      return (a as { type: 'duration'; ms: number }).ms - (b as { type: 'duration'; ms: number }).ms
    case 'elapsed': {
      const cellA = a as { type: 'elapsed'; since: string; until?: string | null }
      const cellB = b as { type: 'elapsed'; since: string; until?: string | null }
      const msA = elapsedCellMs(cellA.since, cellA.until, nowMs) ?? -1
      const msB = elapsedCellMs(cellB.since, cellB.until, nowMs) ?? -1
      return msA - msB
    }
  }
}
