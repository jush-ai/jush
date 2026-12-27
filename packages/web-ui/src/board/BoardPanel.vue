<script setup lang="ts">
import { computed, onScopeDispose, watch } from 'vue'
import { Check, ChevronDown, ChevronUp, ChevronsUpDown, Copy, Minus } from '@lucide/vue'
import AgentMark from '../agent/AgentMark.vue'
import { agentPhaseWords, useMessageAgents, type MessageAgent } from '../agent/agent-links'
import { agentMenu } from '../agent/agent-menu'
import { clockNow, holdClock } from '../composables/useClock'
import { elapsedBetween } from '../composables/useElapsedTime'
import { copyId } from '../infra/copy-id'
import { vContextMenu, type ContextMenuGroup } from '../ui/context-menu'
import { formatSpan } from '../ui/dates'
import { ICON_PX } from '../ui/icon-metrics'
import ScrollArea from '../ui/ScrollArea.vue'
import Tag from '../ui/Tag.vue'
import Tooltip from '../ui/Tooltip.vue'
import TruncatedText from '../ui/TruncatedText.vue'
import { KEEPS_WINDOWS } from '../ui/window-stack'
import {
  cellCopyText,
  cellFallbackText,
  columnDisplayLabel,
  columnWidthPx,
  datetimeTooltip,
  elapsedTooltip,
  enumOptionFor,
  formatBoardDatetime,
  formatBoardDuration,
  formatBoardElapsed,
  formatBoardNumber,
  formatExactDuration,
  isCenteredColumn,
  isNumericColumn,
  sortBoardRows,
} from './format'
import { t } from './locales/text'
import type { BoardCellValue, BoardColumn, BoardRow, BoardSort, ConversationBoard } from './types'

/**
 * The conversation's read-only Task Board table.
 *
 * Columns follow the active workflow's schema in order. Clicking a column header
 * cycles ascending, descending, and insertion order, with empty cells always
 * last. The sort is the board's, which its host keeps, so every table of one
 * board shows one order. `subagent` cells show live agent marks and open the
 * Agents window on that agent's tab; running `elapsed` cells tick together on
 * the shared clock with tabular numerals so nothing shifts while values update.
 */
const props = defineProps<{
  board: ConversationBoard
  /** Compact height-capped layout when embedded inside a reply card (`BoardCard`). */
  embedded?: boolean
}>()

const emit = defineEmits<{
  /** The user sorted the board; null for the order its rows were added. */
  sort: [sort: BoardSort | null]
}>()

const agents = useMessageAgents()

/**
 * Whether any visible cell or tooltip depends on current wall time: live
 * `elapsed` timers, `datetime` cells (relative labels, "ago" tooltips, and
 * midnight rollovers), or running `subagent` cells whose hover tooltip shows
 * elapsed time.
 */
const needsClock = computed(() => {
  const datetimeCols = new Set(
    props.board.columns
      .filter((column) => column.type === 'datetime')
      .map((column) => column.id),
  )
  const elapsedCols = new Set(
    props.board.columns
      .filter((column) => column.type === 'elapsed')
      .map((column) => column.id),
  )
  const subagentCols = new Set(
    props.board.columns
      .filter((column) => column.type === 'subagent')
      .map((column) => column.id),
  )
  for (const row of props.board.rows) {
    for (const colId of elapsedCols) {
      const cell = row.cells[colId]
      if (cell?.type === 'elapsed' && !cell.until) {
        return true
      }
    }
    for (const colId of datetimeCols) {
      if (row.cells[colId]?.type === 'datetime') {
        return true
      }
    }
    for (const colId of subagentCols) {
      const cell = row.cells[colId]
      if (cell?.type === 'subagent') {
        const agent = findAgent(cell.number)
        if (agent?.run && !agent.run.endedAt) {
          return true
        }
      }
    }
  }
  return false
})

let releaseClock: (() => void) | null = null
function stopClock(): void {
  releaseClock?.()
  releaseClock = null
}
watch(
  needsClock,
  (active) => {
    if (active) {
      releaseClock ??= holdClock()
    } else {
      stopClock()
    }
  },
  { immediate: true },
)
onScopeDispose(stopClock)

const nowMs = computed(() => (needsClock.value ? clockNow.value : Date.now()))

function findAgent(number: number): MessageAgent | null {
  return agents()?.find(number) ?? null
}

const sortedRows = computed(() =>
  sortBoardRows(props.board.rows, props.board.columns, props.board.sort, findAgent, nowMs.value),
)

function toggleSort(columnId: string): void {
  const sort = props.board.sort
  if (sort?.columnId !== columnId) {
    emit('sort', { columnId, direction: 'asc' })
  } else if (sort.direction === 'asc') {
    emit('sort', { columnId, direction: 'desc' })
  } else {
    emit('sort', null)
  }
}

function ariaSort(columnId: string): 'ascending' | 'descending' | 'none' {
  const sort = props.board.sort
  if (sort?.columnId !== columnId) {
    return 'none'
  }
  return sort.direction === 'asc' ? 'ascending' : 'descending'
}

function openAgent(number: number): void {
  agents()?.open(number)
}

const columnSizes = computed(() =>
  props.board.columns.map((column) => ({
    id: column.id,
    type: column.type,
    px: columnWidthPx(column, props.board.builtIn),
  })),
)

const hasStringColumn = computed(() => props.board.columns.some((column) => column.type === 'string'))
const hasSubagentColumn = computed(() => props.board.columns.some((column) => column.type === 'subagent'))

const tableMinWidthPx = computed(() =>
  columnSizes.value.reduce((total, entry) => total + entry.px, 0),
)

/**
 * Fixed `<col>` widths derived purely from the schema. When `string` columns
 * exist, they stay flexible to absorb extra viewport width while every other
 * column holds its exact width; otherwise `subagent` columns absorb it.
 */
function colStyle(entry: { type: BoardColumn['type']; px: number }): { width?: string } {
  if (hasStringColumn.value && entry.type === 'string') {
    return {}
  }
  if (!hasStringColumn.value && hasSubagentColumn.value && entry.type === 'subagent') {
    return {}
  }
  return { width: `${entry.px}px` }
}

function durationTooltip(ms: number): string | undefined {
  const shown = formatBoardDuration(ms)
  const exact = formatExactDuration(ms)
  return exact !== shown ? exact : undefined
}

function agentTooltip(agent: MessageAgent): string {
  if (!agent.run) {
    return agent.description
  }
  const end = agent.run.endedAt ? Date.parse(agent.run.endedAt) : nowMs.value
  const span = elapsedBetween(Date.parse(agent.run.startedAt), end)
  const parts = [agent.description, `#${agent.number}`, agentPhaseWords(agent.run.phase)]
  if (span !== null) {
    parts.push(formatSpan(span))
  }
  return parts.join(' · ')
}

function cellMenu(row: BoardRow, column: BoardColumn, cell: BoardCellValue | undefined): () => ContextMenuGroup[] {
  return () => {
    const groups: ContextMenuGroup[] = []
    const agent = cell?.type === 'subagent' && column.type === 'subagent' ? findAgent(cell.number) : null
    if (agent) {
      const api = agents()
      if (api) {
        groups.push(
          ...agentMenu(
            { number: agent.number, running: agent.run?.phase === 'running' },
            {
              open: () => api.open(agent.number),
              stop: () => api.stop(agent.number),
            },
          ),
        )
      }
    }
    const copyItems = []
    const value = cellCopyText(column, cell, agent, nowMs.value, props.board.builtIn)
    if (value !== null) {
      copyItems.push({
        icon: Copy,
        label: t('copyValue'),
        run: () => copyId(value),
      })
    }
    copyItems.push({
      icon: Copy,
      label: t('copyRowId'),
      run: () => copyId(row.key),
    })
    groups.push(copyItems)
    return groups
  }
}

function headerAlignClass(column: BoardColumn): string {
  if (isNumericColumn(column.type)) {
    return 'justify-end text-right'
  }
  if (isCenteredColumn(column.type)) {
    return 'justify-center text-center'
  }
  return 'justify-start text-left'
}

function cellAlignClass(column: BoardColumn): string {
  if (isNumericColumn(column.type)) {
    return 'text-right tabular-nums'
  }
  if (isCenteredColumn(column.type)) {
    return 'text-center'
  }
  return 'text-left'
}
</script>

<template>
  <div
    class="flex min-h-0 flex-col bg-surface"
    :class="embedded ? 'max-h-[24rem]' : 'h-full'"
    data-board-panel
  >
    <ScrollArea axis="both" class="min-h-0 flex-1">
      <div class="flex min-h-full min-w-full flex-col">
        <table
          class="w-full table-fixed border-collapse text-left"
          :style="{ minWidth: `${tableMinWidthPx}px` }"
        >
          <colgroup>
            <col v-for="entry in columnSizes" :key="entry.id" :style="colStyle(entry)" />
          </colgroup>
          <thead>
            <tr>
              <th
                v-for="column in board.columns"
                :key="column.id"
                scope="col"
                :aria-sort="ariaSort(column.id)"
                class="sticky top-0 z-10 h-8 bg-surface px-2.5 first:pl-3 last:pr-3 text-detail font-medium text-fg-subtle shadow-[inset_0_-1px_0_var(--color-line)] select-none"
              >
                <button
                  type="button"
                  class="flex h-full w-full cursor-default items-center gap-1 transition-colors duration-150 enabled:hover:text-fg"
                  :class="headerAlignClass(column)"
                  :disabled="board.rows.length === 0"
                  @click="toggleSort(column.id)"
                >
                  <span class="truncate">{{ columnDisplayLabel(column, board.builtIn) }}</span>
                  <component
                    :is="
                      board.sort?.columnId === column.id
                        ? board.sort.direction === 'asc'
                          ? ChevronUp
                          : ChevronDown
                        : ChevronsUpDown
                    "
                    :size="ICON_PX.in20"
                    class="shrink-0"
                    :class="board.sort?.columnId === column.id ? 'text-fg' : 'text-fg-faint'"
                  />
                </button>
              </th>
            </tr>
          </thead>
          <tbody v-if="sortedRows.length > 0">
            <tr
              v-for="row in sortedRows"
              :key="row.key"
              :data-board-row="row.key"
              class="h-9 border-b border-line-subtle text-chrome font-normal text-fg-body transition-colors duration-100 last:border-b-0 hover:bg-hover"
            >
              <td
                v-for="column in board.columns"
                :key="column.id"
                :data-board-col="column.id"
                class="overflow-hidden px-2.5 py-1.5 align-middle first:pl-3 last:pr-3"
                :class="cellAlignClass(column)"
                v-context-menu="cellMenu(row, column, row.cells[column.id])"
              >
                <template v-if="!row.cells[column.id]">
                  <span class="text-fg-faint">—</span>
                </template>
                <template v-else-if="row.cells[column.id]!.type !== column.type">
                  <TruncatedText :text="cellFallbackText(row.cells[column.id]!)" class="text-fg-subtle" />
                </template>
                <template v-else-if="row.cells[column.id]!.type === 'subagent'">
                  <template v-if="findAgent((row.cells[column.id] as { type: 'subagent'; number: number }).number)">
                    <Tooltip
                      tag="span"
                      class="-mx-1.5 inline-flex max-w-[calc(100%+0.75rem)]"
                      :content="agentTooltip(findAgent((row.cells[column.id] as { type: 'subagent'; number: number }).number)!)"
                    >
                      <button
                        type="button"
                        v-bind="{ [KEEPS_WINDOWS]: '' }"
                        class="inline-flex max-w-full items-center gap-1.5 rounded-md px-1.5 py-0.5 text-left text-chrome font-normal text-fg-body transition-colors duration-100 hover:bg-active hover:text-fg"
                        @click="openAgent((row.cells[column.id] as { type: 'subagent'; number: number }).number)"
                      >
                        <AgentMark
                          :run="findAgent((row.cells[column.id] as { type: 'subagent'; number: number }).number)!.run"
                          :size="ICON_PX.in28"
                        />
                        <span class="min-w-0 truncate">
                          {{ findAgent((row.cells[column.id] as { type: 'subagent'; number: number }).number)!.description }}
                        </span>
                        <span
                          v-if="(row.cells[column.id] as { type: 'subagent'; number: number }).number > 0"
                          class="shrink-0 text-caption tabular-nums text-fg-faint"
                        >
                          #{{ (row.cells[column.id] as { type: 'subagent'; number: number }).number }}
                        </span>
                      </button>
                    </Tooltip>
                  </template>
                  <Tooltip
                    v-else
                    tag="span"
                    class="inline-flex"
                    :content="t('unknownAgent', { number: (row.cells[column.id] as { type: 'subagent'; number: number }).number })"
                  >
                    <span class="tabular-nums text-fg-subtle">
                      #{{ (row.cells[column.id] as { type: 'subagent'; number: number }).number }}
                    </span>
                  </Tooltip>
                </template>
                <template v-else-if="row.cells[column.id]!.type === 'string'">
                  <TruncatedText :text="(row.cells[column.id] as { type: 'string'; value: string }).value" />
                </template>
                <template v-else-if="row.cells[column.id]!.type === 'number'">
                  <TruncatedText
                    :text="formatBoardNumber((row.cells[column.id] as { type: 'number'; value: number }).value, column.unit)"
                  />
                </template>
                <template v-else-if="row.cells[column.id]!.type === 'boolean'">
                  <span
                    class="inline-flex items-center justify-center"
                    :aria-label="(row.cells[column.id] as { type: 'boolean'; value: boolean }).value ? t('yes') : t('no')"
                  >
                    <Check
                      v-if="(row.cells[column.id] as { type: 'boolean'; value: boolean }).value"
                      :size="ICON_PX.in20"
                      class="text-fg"
                    />
                    <Minus v-else :size="ICON_PX.in20" class="text-fg-faint" />
                  </span>
                </template>
                <template v-else-if="row.cells[column.id]!.type === 'enum'">
                  <Tag
                    class="max-w-full"
                    :tone="enumOptionFor(column, (row.cells[column.id] as { type: 'enum'; value: string }).value, board.builtIn).tone"
                  >
                    <span class="truncate">
                      {{ enumOptionFor(column, (row.cells[column.id] as { type: 'enum'; value: string }).value, board.builtIn).label }}
                    </span>
                  </Tag>
                </template>
                <template v-else-if="row.cells[column.id]!.type === 'datetime'">
                  <Tooltip
                    tag="span"
                    class="inline-flex max-w-full"
                    :content="datetimeTooltip((row.cells[column.id] as { type: 'datetime'; at: string }).at, nowMs)"
                  >
                    <span class="truncate whitespace-nowrap text-fg-muted">
                      {{ formatBoardDatetime((row.cells[column.id] as { type: 'datetime'; at: string }).at, column.display, nowMs) }}
                    </span>
                  </Tooltip>
                </template>
                <template v-else-if="row.cells[column.id]!.type === 'duration'">
                  <Tooltip
                    tag="span"
                    class="inline-flex max-w-full"
                    :content="durationTooltip((row.cells[column.id] as { type: 'duration'; ms: number }).ms)"
                    :disabled="!durationTooltip((row.cells[column.id] as { type: 'duration'; ms: number }).ms)"
                  >
                    <span class="truncate whitespace-nowrap text-fg-muted">
                      {{ formatBoardDuration((row.cells[column.id] as { type: 'duration'; ms: number }).ms) }}
                    </span>
                  </Tooltip>
                </template>
                <template v-else-if="row.cells[column.id]!.type === 'elapsed'">
                  <Tooltip
                    tag="span"
                    class="inline-flex"
                    :content="
                      elapsedTooltip(
                        (row.cells[column.id] as { type: 'elapsed'; since: string; until?: string | null }).since,
                        (row.cells[column.id] as { type: 'elapsed'; since: string; until?: string | null }).until,
                        nowMs,
                      )
                    "
                  >
                    <span
                      class="whitespace-nowrap"
                      :class="
                        (row.cells[column.id] as { type: 'elapsed'; since: string; until?: string | null }).until
                          ? 'text-fg-muted'
                          : 'text-fg-body'
                      "
                    >
                      {{
                        formatBoardElapsed(
                          (row.cells[column.id] as { type: 'elapsed'; since: string; until?: string | null }).since,
                          (row.cells[column.id] as { type: 'elapsed'; since: string; until?: string | null }).until,
                          nowMs,
                        )
                      }}
                    </span>
                  </Tooltip>
                </template>
              </td>
            </tr>
          </tbody>
        </table>
        <div
          v-if="sortedRows.length === 0"
          class="sticky left-0 flex flex-1 items-center justify-center px-4 text-center"
          :class="embedded ? 'py-6' : 'py-12'"
        >
          <p class="m-0 text-chrome text-fg-muted">{{ t('empty') }}</p>
        </div>
      </div>
    </ScrollArea>
    <footer
      v-if="!board.enabled && board.rows.length > 0"
      class="flex h-7 shrink-0 items-center border-t border-line-subtle bg-surface-base px-3 text-detail text-fg-subtle"
    >
      <span class="truncate">{{ t('paused') }}</span>
    </footer>
  </div>
</template>
