import { computed, reactive, ref } from 'vue'
import type { BoardColumn, BoardRow, BoardSort, ConversationBoard } from '@jush-agent/web-ui/board/types'
import { gallerySubagents } from './subagents'
import { previewService, runningRunCommand } from './terminals'
import { ago } from './time'

/** Columns exercising all eight supported board column types. */
export const GALLERY_BOARD_COLUMNS: BoardColumn[] = [
  { id: 'agent', label: 'Agent', type: 'subagent' },
  { id: 'item', label: 'Item', type: 'string' },
  {
    id: 'phase',
    label: 'Phase',
    type: 'enum',
    options: [
      { value: 'queued', label: 'Queued', tone: 'neutral' },
      { value: 'build', label: 'Build', tone: 'accent' },
      { value: 'review', label: 'Review', tone: 'warning' },
      { value: 'done', label: 'Done', tone: 'success' },
      { value: 'failed', label: 'Failed', tone: 'danger' },
    ],
  },
  { id: 'elapsed', label: 'Elapsed', type: 'elapsed', auto: 'created' },
  { id: 'build_time', label: 'Build', type: 'duration' },
  { id: 'coverage', label: 'Tests', type: 'number', unit: '%' },
  { id: 'reviewed', label: 'Checked', type: 'boolean' },
  { id: 'updated', label: 'Updated', type: 'datetime', display: 'absolute', auto: 'updated' },
]

/** Initial parallel task board rows linked to `gallerySubagents()` numbers. */
export function galleryBoardRows(): BoardRow[] {
  return [
    {
      key: 'cookie-fix',
      updatedAt: ago(18_000),
      cells: {
        agent: { type: 'subagent', number: 1 },
        item: { type: 'string', value: 'Update cookie parser and expiration assertions' },
        phase: { type: 'enum', value: 'build' },
        elapsed: { type: 'elapsed', since: ago(142_000), until: null },
        build_time: { type: 'duration', ms: 34_000 },
        coverage: { type: 'number', value: 84 },
        reviewed: { type: 'boolean', value: false },
        updated: { type: 'datetime', at: ago(18_000) },
      },
    },
    {
      key: 'logout-path',
      updatedAt: ago(7_000),
      cells: {
        agent: { type: 'subagent', number: 2 },
        item: { type: 'string', value: 'Verify logout redirect clears session token' },
        phase: { type: 'enum', value: 'review' },
        elapsed: { type: 'elapsed', since: ago(64_000), until: null },
        build_time: { type: 'duration', ms: 19_000 },
        coverage: { type: 'number', value: 96 },
        reviewed: { type: 'boolean', value: false },
        updated: { type: 'datetime', at: ago(7_000) },
      },
    },
    {
      key: 'helper-docs',
      updatedAt: ago(210_000),
      cells: {
        agent: { type: 'subagent', number: 4 },
        item: { type: 'string', value: 'Refresh test helper comments and JSDoc' },
        phase: { type: 'enum', value: 'done' },
        elapsed: { type: 'elapsed', since: ago(302_000), until: ago(210_000) },
        build_time: { type: 'duration', ms: 12_000 },
        coverage: { type: 'number', value: 100 },
        reviewed: { type: 'boolean', value: true },
        updated: { type: 'datetime', at: ago(210_000) },
      },
    },
    {
      key: 'fixture-srv',
      updatedAt: ago(95_000),
      cells: {
        agent: { type: 'subagent', number: 6 },
        item: { type: 'string', value: 'Start local OAuth fixture server for E2E' },
        phase: { type: 'enum', value: 'failed' },
        elapsed: { type: 'elapsed', since: ago(170_000), until: ago(95_000) },
        build_time: { type: 'duration', ms: 48_000 },
        coverage: { type: 'number', value: 42 },
        reviewed: { type: 'boolean', value: false },
        updated: { type: 'datetime', at: ago(95_000) },
      },
    },
    {
      key: 'merge-batch',
      updatedAt: ago(320_000),
      cells: {
        item: { type: 'string', value: 'Merge verified fixes onto main' },
        phase: { type: 'enum', value: 'queued' },
        updated: { type: 'datetime', at: ago(320_000) },
      },
    },
  ]
}

export function galleryBoard(): ConversationBoard {
  return {
    enabled: true,
    title: 'Parallel Tasks',
    columns: GALLERY_BOARD_COLUMNS,
    rows: galleryBoardRows(),
  }
}

/**
 * Shared live board specimen state used by both `GalleryBoard` (taskbar window)
 * and `GalleryEmbeddedBoard` (`<board />` inline in a reply).
 */
export function useGalleryBoardState() {
  const agents = reactive(gallerySubagents())
  const terminals = reactive([runningRunCommand(), previewService()])
  const rows = reactive<BoardRow[]>(galleryBoardRows())
  const enabled = ref(true)
  const sort = ref<BoardSort | null>(null)
  let extraCount = 0

  const board = computed<ConversationBoard | null>(() =>
    !enabled.value && rows.length === 0
      ? null
      : {
          enabled: enabled.value,
          title: 'Parallel Tasks',
          columns: GALLERY_BOARD_COLUMNS,
          rows,
          sort: sort.value ?? undefined,
        },
  )

  function simulateUpdate(): void {
    if (!enabled.value) {
      return
    }
    const now = new Date().toISOString()
    const target = rows.find((row) => row.key === 'cookie-fix')
    if (!target) {
      reset()
      return
    }
    const currentPhase = target.cells.phase?.type === 'enum' ? target.cells.phase.value : 'build'
    const nextPhase = currentPhase === 'build' ? 'review' : currentPhase === 'review' ? 'done' : 'build'
    const prevElapsed = target.cells.elapsed?.type === 'elapsed' ? target.cells.elapsed : null
    target.updatedAt = now
    target.cells = {
      ...target.cells,
      phase: { type: 'enum', value: nextPhase },
      elapsed: nextPhase === 'done'
        ? { type: 'elapsed', since: prevElapsed?.since ?? now, until: now }
        : { type: 'elapsed', since: now, until: null },
      coverage: { type: 'number', value: nextPhase === 'build' ? 84 : nextPhase === 'review' ? 95 : 100 },
      reviewed: { type: 'boolean', value: nextPhase === 'done' },
      updated: { type: 'datetime', at: now },
    }
  }

  function addRow(): void {
    if (!enabled.value) {
      return
    }
    extraCount += 1
    const now = new Date().toISOString()
    rows.push({
      key: `snapshot-${extraCount}`,
      updatedAt: now,
      cells: {
        agent: { type: 'subagent', number: 7 },
        item: { type: 'string', value: `Audit locale snapshot batch #${extraCount}` },
        phase: { type: 'enum', value: 'build' },
        elapsed: { type: 'elapsed', since: now, until: null },
        coverage: { type: 'number', value: 60 },
        reviewed: { type: 'boolean', value: false },
        updated: { type: 'datetime', at: now },
      },
    })
  }

  function clearRows(): void {
    if (!enabled.value) {
      return
    }
    rows.splice(0, rows.length)
  }

  function reset(): void {
    enabled.value = true
    sort.value = null
    extraCount = 0
    agents.splice(0, agents.length, ...gallerySubagents())
    terminals.splice(0, terminals.length, runningRunCommand(), previewService())
    rows.splice(0, rows.length, ...galleryBoardRows())
  }

  function abortAgent(id: string): void {
    const agent = agents.find((each) => each.id === id)
    if (agent && agent.phase === 'running') {
      agent.phase = 'aborted'
      agent.endedAt = new Date().toISOString()
    }
  }

  function abortAllAgents(): void {
    for (const agent of agents) {
      abortAgent(agent.id)
    }
  }

  function abortTerminal(id: string): void {
    const terminal = terminals.find((each) => each.id === id)
    if (terminal && terminal.phase === 'running') {
      terminal.phase = 'aborted'
      terminal.endedAt = new Date().toISOString()
    }
  }

  return {
    agents,
    terminals,
    rows,
    enabled,
    sort,
    board,
    simulateUpdate,
    addRow,
    clearRows,
    reset,
    abortAgent,
    abortAllAgents,
    abortTerminal,
  }
}
