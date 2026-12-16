---
status: accepted
---

# A workflow can define a task board

## Problem

Alex runs a parallel development workflow where a lead agent coordinates four
subagents working on separate work packages at once. To see who is working on
what, which phase each package is in, and how long a slow worker has been stuck
in review, Alex has to open the Agents window and click through each subagent's
tab one by one, or ask the lead to summarize progress in chat. Teams work
around this by maintaining a shared Markdown table file on disk with a lock
directory, which risks concurrent overwrites, stale locks, and out-of-date
timestamps, and has no live links to Jush's subagents or live ticking timers.

## Decision

**A project workflow (`.jush/workflows/<id>.yaml`) can enable a read-only task
board with a typed column schema, shown in its own window from the rightmost
button of the taskbar's system area, and updated concurrently by the lead agent
and any subagent through `jush board`.**

Global Workflow (Settings › Subagents) does not configure a board.

### What the user sees

```text
+----------------------------------------------------------------------------+
| + | [Bot 3] [>_ 1] [~ 1] [Clock 2] [Board 4] | [Files] | (G) Docs 2        |
+---+-------------- system area ---------------+-- pins -+--- open windows --+
                                         ^
                            Task Board (rightmost in system area)
```

Clicking the board button opens the Task Board window, anchored in the
bottom-left corner as Agents, Running, and Services are. It is a single-view
`WorkWindow` (`single: true`, `anchors: true`) that can be resized, kept open,
floated, docked in the right column beside the conversation, maximized, or
minimized. On a phone, it opens from the Tabs sheet after Schedules.

```text
+-------------------------------------------------------------------------+
| [Board] Parallel Tasks                      | [pin] [corner] [-] [+] [x]|
+------------------+--------------------+----------+---------+------------+
| Agent          ^ | Item             v | Phase    | Elapsed | Updated    |
+------------------+--------------------+----------+---------+------------+
| (bot)* Fix auth  | Fix cookie parser  | [Build]  |  2m 14s |      03:01 |
| (bot)* Sidebar   | Collapse motion    | [Review] |     48s |      03:02 |
| (bot)v Research  | Compare schemas    | [Done]   |  1m 32s |      02:58 |
| -                | Merge & deploy     | [Queued] |       - |      02:55 |
+------------------+--------------------+----------+---------+------------+
```

* **Taskbar button.** Uses `SquareKanban`, stands rightmost in the taskbar's
  system area (after Agents, Running, Services, and Schedules), shows the total
  row count above zero and its icon alone at zero, wears no accent dot, and
  shows its title in a tooltip on hover rather than a tab-list popover. It
  appears while the active workflow enables a board, or while the conversation
  still holds rows from an earlier board workflow.
* **Read-only table.** Columns appear in the workflow's order with a sticky
  header, horizontal scroll for wide schemas, uniform compact row height,
  single-line truncation with full-text tooltips, and `tabular-nums` for
  numeric and time cells so ticking timers never shift the layout. Clicking a
  column header sorts ascending, descending, and back to insertion order, with
  empty cells always last. Right-clicking a cell offers `Copy Value` and
  `Copy Row ID` (plus `Open Agent` and `Stop Agent` on a `subagent` cell), and
  no UI control modifies or deletes rows.
* **Subagent linkage.** A `subagent` cell draws Jush's live `AgentMark` (robot
  icon with live status dot) and the agent's name. Clicking it (marked
  `KEEPS_WINDOWS`) opens the Agents window on that subagent's tab (or minimizes
  Agents for `0`, the main agent). Unknown or off-path agent numbers display as
  a muted `#N`.
* **Live elapsed timers.** An `elapsed` cell with no end timestamp ticks every
  second through Jush's shared clock (`holdClock`) using `formatSpan`, and
  freezes when stopped. Hovering shows the start time (while ticking) or the
  start-to-end range (when stopped).
* **Empty and paused states.** With zero rows, the column headers remain
  visible over a quiet empty state. If the conversation switches away from a
  board workflow while rows exist, the table remains readable with a quiet
  notice that board updates are paused.
* **Embedded in chat replies (`<board />`).** Any agent can embed the live task
  board directly in a Markdown reply by placing `<board />` on its own line,
  following `<attachment id="…" />` and `<credential name="…" />`. The reply
  renders a bordered `BoardCard` reusing `BoardPanel` (height-capped with
  scroll, `data-no-anchor` so live updates never shift reply comment anchors,
  and an `Open in window` header action). When the conversation has no board
  (or on a shared read-only page), the card shows a quiet unavailable notice.

### Workflow YAML schema

A workflow file adds an optional `board` field:

```yaml
# Off (omitted or false)
board: false

# On with the built-in 5-column default schema
board: true

# Custom schema (enabled defaults to true when columns are declared)
board:
  enabled: true
  title: Parallel Tasks
  columns:
    - id: agent
      label: Agent
      type: subagent
    - id: item
      label: Item
      type: string
    - id: phase
      label: Phase
      type: enum
      options:
        - { value: design, label: Design, tone: neutral }
        - { value: build, label: Build, tone: accent }
        - { value: review, label: Review, tone: warning }
        - { value: done, label: Done, tone: success }
    - id: elapsed
      label: Elapsed
      type: elapsed
      auto: created
    - id: duration
      label: Build Time
      type: duration
    - id: updated
      label: Updated
      type: datetime
      display: absolute
      auto: updated
    - id: tests
      label: Tests
      type: number
      unit: "%"
    - id: blocked
      label: Blocked
      type: boolean
```

* `board: true` expands to five default columns: `agent` (`subagent`), `task`
  (`string`), `status` (`enum`: `queued` neutral, `running` accent, `blocked`
  warning, `done` success, `failed` danger), `elapsed` (`elapsed`), and
  `updated` (`datetime`, `auto: updated`).
* `board: { enabled: false, columns: [...] }` disables the board while still
  validating its columns in `parse_workflow` and `jush agent workflows check`.
* Column rules:
  * `id`: 1 to 32 ASCII lowercase letters, digits, hyphens, and underscores,
    starting with a letter; unique within `columns`.
  * `label`: 1 to 64 characters, single line.
  * `type`: one of `subagent`, `string`, `number`, `boolean`, `enum`,
    `datetime`, `duration`, `elapsed`.
  * `options`: required and non-empty only on `enum`; each option is a string
    shorthand or `{ value, label?, tone? }` with unique single-line `value`
    and `tone` in `neutral | accent | success | warning | danger`.
  * `unit`: optional 1 to 16 single-line characters, only on `number`.
  * `display`: optional `absolute | relative` (default `absolute`), only on
    `datetime`.
  * `auto`: optional `created | updated` on `datetime`, or `created` on
    `elapsed`. When set, the backend stamps `now` automatically on row creation
    (`created`) or on every `set` (`updated`) unless the command passed an
    explicit value for that column.

### Commands (`jush board`)

`jush board` is a product command group in `backend-user-shard`, available to
both the main agent and every subagent:

* `jush board set <row> <col=value>... [--json]` — Atomically creates `<row>`
  if absent or patches only the named columns if present, leaving unspecified
  columns untouched. `<row>` is 1 to 64 printable non-whitespace characters, or
  `self` (resolved to the calling agent's decimal number, `0` for the main
  agent). `col=` clears a cell. Output prints `Created row "<key>"` or
  `Updated row "<key>"`.
  * `subagent`: non-negative integer agent number of an agent in this
    conversation, or `self`.
  * `string`: single-line text (newlines refused).
  * `number`: finite JSON number.
  * `boolean`: `true` or `false`.
  * `enum`: one of the column's declared option `value`s.
  * `datetime`: `now` or an RFC 3339 timestamp with a four-digit UTC year
    (`0000`–`9999`).
  * `duration`: a non-negative span such as `500ms`, `45s`, `2m14s`, `1h5m`, or
    plain seconds (`134`).
  * `elapsed`: `now` (starts or resets the live timer), `stop` (freezes the
    row's existing `since` at the current server time; refused if the cell has
    no timer), `<RFC3339>` (starts from that time), or `<RFC3339>..<RFC3339>` /
    `<RFC3339>..now` (sets a completed range, refusing `until < since`).
* `jush board remove <row>... [--json]` — Atomically deletes one or more rows
  while the active workflow enables a board (`self` resolves as in `set`). All
  keys are validated before writing; `--json` accepts one row.
* `jush board clear [--json]` — Atomically deletes all rows on the
  conversation's board while the active workflow enables a board.
* `jush board list [--json]` — Prints the current board as a text table with
  `row` first followed by each schema column (showing the header row even when
  empty), or full schema and rows with `--json`.

### How agents learn the schema

* `jush board` is omitted from the static system prompt's capability index
  (`GroupBuilder::omitted_from_index`), so conversations whose workflow does
  not enable a board (Global Workflow, `none`, or workflows with `board`
  omitted or disabled) receive zero task-board tokens in their system prompt,
  `<workflow>` context, or subagent instructions.
* When the active workflow enables a board, a compact self-contained summary
  of `jush board` (`set`, `remove`, `clear`, `list`), `<board />`, and the
  column schema is appended to:
  * the root agent's `<workflow>` context block
    (`crates/backend-user-shard/src/conversation/instructions.rs`), and
  * every subagent's shared instructions via `ChosenWorkflow::child_instructions`
    (`crates/agent-tools/src/product.rs`).
* Toggling `board` on or off (or switching workflows mid-conversation) updates
  the `<workflow>` context block on the next request without invalidating the
  system prompt cache, and row updates never touch context blocks.

### Interfaces, storage, and sync

Protocol types (`crates/shared-types/src/board.rs`, re-exported via
`crates/web-api-protocol/src/conversations.rs` on
`ConversationMetadata::board: Option<ConversationBoard>` and
`crates/web-api-protocol/src/workflows.rs` on `MenuWorkflow::board`):

```rust
pub struct ConversationBoard {
    pub enabled: bool,
    pub built_in: bool,
    pub title: Option<String>,
    pub columns: Vec<BoardColumn>,
    pub rows: Vec<BoardRow>,
}

pub struct BoardRow {
    pub key: String,
    pub cells: BTreeMap<String, BoardCellValue>,
    pub updated_at: Timestamp,
}

#[serde(tag = "type", rename_all = "snake_case")]
pub enum BoardCellValue {
    Subagent { number: u64 },
    String { value: String },
    Number { value: f64 },
    Boolean { value: bool },
    Enum { value: String },
    Datetime { at: Timestamp },
    Duration { ms: u64 },
    Elapsed { since: Timestamp, until: Option<Timestamp> },
}
```

Storage (`crates/backend-database/src/board.rs`, SQLite control database):

```sql
CREATE TABLE conversation_boards (
    conversation_id TEXT PRIMARY KEY REFERENCES conversations(id) ON DELETE CASCADE,
    schema_json     TEXT NOT NULL,
    updated_at      INTEGER NOT NULL
);

CREATE TABLE conversation_board_rows (
    conversation_id TEXT NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
    row_key         TEXT NOT NULL,
    position        INTEGER NOT NULL,
    cells_json      TEXT NOT NULL,
    updated_at      INTEGER NOT NULL,
    updated_by_node TEXT,
    PRIMARY KEY (conversation_id, row_key)
);
```

* **Concurrency.** Each mutating `jush board` command (`set`, `remove`, `clear`)
  runs inside a single SQLite write transaction that verifies the conversation
  still uses the expected workflow choice before committing. `set` merges only
  the specified column patches onto the existing row's `cells_json` and
  snapshots the active schema into `conversation_boards`, so concurrent
  subagents updating different rows or different columns never overwrite one
  another, and a concurrent workflow switch cannot race an in-flight write.
* **Live sync.** Every board mutation marks `Part::Metadata(conversation)` so
  only pages viewing that conversation receive the updated
  `ConversationMetadata`. When watched workflow files change on a device,
  `project_files` also marks `Part::Metadata(conversation)` so live schema
  edits reach open boards without polling or waking a device.
* **Schema evolution.** Existing cells carry their own `BoardCellValue` tag.
  Adding, renaming, reordering, or removing columns in the workflow YAML takes
  effect immediately without migration; if a column's type changes, old cells
  whose tag no longer matches render as muted fallback text while new writes
  validate against the new type.
* **Delete and fork.** Deleting a conversation cascades to both tables. Forking
  a conversation does not copy board rows, matching 0040 (subagents are not
  forked) and schedules.
* **Compatibility.** Existing workflow files without `board` read unchanged.
  Older databases gain the two new tables via a forward migration. No runner,
  `runner-protocol`, `runner-client`, `agent-session`, or `plugin-host` changes
  are needed.

## Spike

None. Every building block is already proven in the codebase:
`command-declarations` parses trailing `Vec<String>` positional arguments,
`backend-user-shard` owns `Workflow` watching and conversation-scoped command
groups (`jush pin`, `jush schedule`), `ConversationMetadata` pushes live
per-conversation updates via `Part::Metadata`, and `SessionWindows` renders
anchored single-view `WorkWindow`s alongside `Agents`, `Running`, and
`Services`.

## Prior art

* **GitHub Projects v2** ([Projects fields reference](https://docs.github.com/en/graphql/reference/projects))
  defines strongly typed custom table fields (`TEXT`, `NUMBER`, `DATE`,
  `SINGLE_SELECT`) with validated values and option labels. Jush adopts typed
  columns and closed-set options, and adds live `subagent` references and
  live-ticking `elapsed` timers tailored to multi-agent runs.
* **NocoDB** ([`packages/nocodb-sdk/src/lib/UITypes.ts`](https://github.com/nocodb/nocodb/blob/develop/packages/nocodb-sdk/src/lib/UITypes.ts))
  and **Baserow** ([`backend/src/baserow/contrib/database/fields/registries.py`](https://github.com/baserow/baserow/blob/develop/backend/src/baserow/contrib/database/fields/registries.py))
  define a closed enum/registry of typed columns (`SingleLineText`, `Number`,
  `Checkbox`, `SingleSelect`, `DateTime`, `Duration`, `CreatedTime`,
  `LastModifiedTime`) keyed by stable field IDs separate from display titles so
  renaming or reordering columns preserves row data. Jush adopts the same
  `id` / `label` / `type` separation inside workflow YAML, drops spreadsheet
  formulas and relations, and adds `subagent` and live `elapsed` columns.
* **Claude Code Agent Teams** ([Agent teams](https://code.claude.com/docs/en/agent-teams))
  gives parallel agents a shared session task list updated concurrently by
  teammates, but with a fixed schema and terminal-only presentation. Jush makes
  the schema workflow-defined and presents it as a dockable live table window.
* **macOS Finder and Activity Monitor** establish single-line compact rows,
  click-to-sort column headers, and tabular-numeral live counters that update
  without shifting adjacent columns.

## Alternatives

* **A taskbar dropdown menu like Schedules.** Fixed width (`20rem`–`40rem`),
  cannot be resized, docked beside the conversation, or kept open while
  inspecting subagents. A `WorkWindow` gives all of these with zero custom
  windowing code.
* **Build as a plugin crate.** Plugins intentionally cannot read workflow
  configurations, resolve a calling node's subagent number, inject into
  `ChosenWorkflow::child_instructions`, or occupy a taskbar system button
  linked to `useMessageAgents`. Adding those single-purpose hooks to
  `plugin-interface` would violate the plugin contract; keeping it in
  `backend-user-shard` matches `jush pin` and `jush schedule`.
* **Markdown table files on disk.** Requires file locking, manual timestamp
  formatting, and full-file rewrites across concurrent subagents, and cannot
  render live `AgentMark` links or ticking `elapsed` timers.
* **Combine `duration` and `elapsed` into one type.** Forces one column type to
  carry two unrelated shapes (a fixed millisecond length versus a live start
  instant with optional stop), complicating validation, sorting, and display.

## Open questions

None.
