//! From the control schema after subagents became independent conversations:
//! adds project-wide worker pool state (`projects.pool_workflow_id`), shared
//! workflow-isolated project task boards (`project_boards`,
//! `project_board_rows`), and workflow isolation on per-conversation task
//! boards (`conversation_boards`, `conversation_board_rows`).

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql(CONTROL_FROM_SUBAGENT_CONVERSATIONS);

const CONTROL_FROM_SUBAGENT_CONVERSATIONS: &str = "
ALTER TABLE projects ADD COLUMN pool_workflow_id TEXT;

CREATE TABLE project_boards (
  project_id  TEXT NOT NULL REFERENCES projects (id) ON DELETE CASCADE,
  workflow_id TEXT NOT NULL,
  schema_json TEXT NOT NULL,
  updated_at  INTEGER NOT NULL,
  PRIMARY KEY (project_id, workflow_id)
) STRICT;

CREATE TABLE project_board_rows (
  project_id      TEXT NOT NULL,
  workflow_id     TEXT NOT NULL,
  row_key         TEXT NOT NULL,
  position        INTEGER NOT NULL CHECK (position >= 1),
  cells_json      TEXT NOT NULL,
  updated_at      INTEGER NOT NULL,
  updated_by_node TEXT,
  PRIMARY KEY (project_id, workflow_id, row_key),
  FOREIGN KEY (project_id, workflow_id) REFERENCES project_boards (project_id, workflow_id) ON DELETE CASCADE
) STRICT;
CREATE INDEX project_board_rows_order ON project_board_rows (project_id, workflow_id, position);

DROP INDEX conversation_board_rows_order;
ALTER TABLE conversation_board_rows RENAME TO old_conversation_board_rows;
ALTER TABLE conversation_boards RENAME TO old_conversation_boards;

CREATE TABLE conversation_boards (
  conversation_id TEXT NOT NULL COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  workflow_id     TEXT NOT NULL,
  schema_json     TEXT NOT NULL,
  updated_at      INTEGER NOT NULL,
  PRIMARY KEY (conversation_id, workflow_id)
) STRICT;

CREATE TABLE conversation_board_rows (
  conversation_id TEXT NOT NULL COLLATE NOCASE,
  workflow_id     TEXT NOT NULL,
  row_key         TEXT NOT NULL,
  position        INTEGER NOT NULL CHECK (position >= 1),
  cells_json      TEXT NOT NULL,
  updated_at      INTEGER NOT NULL,
  updated_by_node TEXT,
  PRIMARY KEY (conversation_id, workflow_id, row_key),
  FOREIGN KEY (conversation_id, workflow_id) REFERENCES conversation_boards (conversation_id, workflow_id) ON DELETE CASCADE
) STRICT;
CREATE INDEX conversation_board_rows_order ON conversation_board_rows (conversation_id, workflow_id, position);

INSERT INTO conversation_boards (conversation_id, workflow_id, schema_json, updated_at)
SELECT
  b.conversation_id,
  COALESCE((SELECT c.workflow_id FROM conversations c WHERE c.id = b.conversation_id), ''),
  b.schema_json,
  b.updated_at
FROM old_conversation_boards b;

INSERT INTO conversation_board_rows (conversation_id, workflow_id, row_key, position, cells_json, updated_at, updated_by_node)
SELECT
  r.conversation_id,
  COALESCE((SELECT c.workflow_id FROM conversations c WHERE c.id = r.conversation_id), ''),
  r.row_key,
  r.position,
  r.cells_json,
  r.updated_at,
  r.updated_by_node
FROM old_conversation_board_rows r
WHERE EXISTS (
  SELECT 1 FROM conversation_boards b
  WHERE b.conversation_id = r.conversation_id
    AND b.workflow_id = COALESCE((SELECT c.workflow_id FROM conversations c WHERE c.id = r.conversation_id), '')
);

DROP TABLE old_conversation_board_rows;
DROP TABLE old_conversation_boards;
";
