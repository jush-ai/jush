/**
 * A conversation's workflow-defined task board as the window and a reply's
 * card draw it: what the workflows plugin's state holds of it
 * (`crates/plugin-workflows/plugin/src/board.rs`).
 */

/** The tone of an `enum` column's option, as `Tag.vue` draws it. */
export type BoardTone = 'neutral' | 'accent' | 'success' | 'warning' | 'danger'

/** What kind of value a column holds. */
export type BoardColumnType = 'subagent' | 'string' | 'number' | 'boolean' | 'enum' | 'datetime' | 'duration' | 'elapsed'

/** How a `datetime` column shows its time. */
export type BoardDatetimeDisplay = 'absolute' | 'relative'

/** When a column stamps itself: as its row is made, or at every change. */
export type BoardAutoStamp = 'created' | 'updated'

/** One option of an `enum` column. */
export interface BoardEnumOption {
  value: string
  label: string
  tone: BoardTone
}

/** One column, in display order. */
export interface BoardColumn {
  id: string
  label: string
  type: BoardColumnType
  options?: BoardEnumOption[]
  unit?: string
  display?: BoardDatetimeDisplay
  auto?: BoardAutoStamp
}

/** The value of one cell; its times are ISO 8601. */
export type BoardCellValue =
  | { type: 'subagent', number: number }
  | { type: 'string', value: string }
  | { type: 'number', value: number }
  | { type: 'boolean', value: boolean }
  | { type: 'enum', value: string }
  | { type: 'datetime', at: string }
  | { type: 'duration', ms: number }
  | { type: 'elapsed', since: string, until: string | null }

/** One row, a value for each column that has one. */
export interface BoardRow {
  key: string
  cells: Record<string, BoardCellValue>
  updatedAt: string
}

/** The column the user picked, even if the workflow no longer has it. */
export interface BoardSort {
  columnId: string
  direction: 'asc' | 'desc'
}

export interface ConversationBoard {
  /** Whether the chosen workflow has the board now; false while rows of an earlier one remain. */
  enabled: boolean
  /** The built-in board, whose column headers and status labels are the page's language's. */
  builtIn?: boolean
  /** The workflow's title; null for the window's own. */
  title: string | null
  columns: BoardColumn[]
  /** In insertion order. Only the view applies the sort. */
  rows: BoardRow[]
  sort?: BoardSort
}
