//! From the control schema before workflow-defined task boards: a conversation
//! whose workflow enables a task board keeps its latest active schema snapshot
//! and its rows, updated concurrently by the lead agent and subagents.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql(CONTROL_FROM_0_1_65_DEV_TASK_BOARD);

const CONTROL_FROM_0_1_65_DEV_TASK_BOARD: &str = "
CREATE TABLE conversation_boards (
  conversation_id TEXT PRIMARY KEY COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  schema_json     TEXT NOT NULL,
  updated_at      INTEGER NOT NULL
) STRICT;

CREATE TABLE conversation_board_rows (
  conversation_id TEXT NOT NULL COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  row_key         TEXT NOT NULL,
  position        INTEGER NOT NULL CHECK (position >= 1),
  cells_json      TEXT NOT NULL,
  updated_at      INTEGER NOT NULL,
  updated_by_node TEXT,
  PRIMARY KEY (conversation_id, row_key)
) STRICT;
CREATE INDEX conversation_board_rows_order ON conversation_board_rows (conversation_id, position);
";
