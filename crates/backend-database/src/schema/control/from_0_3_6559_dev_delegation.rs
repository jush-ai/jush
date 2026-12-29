//! Old requested wakes still name their input. No old answer is evidence
//! that a subscription accepted an occurrence.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql("
ALTER TABLE pending_wakes ADD COLUMN end_id TEXT;
CREATE TABLE pending_finishes (
  run_id      TEXT PRIMARY KEY,
  schedule_id TEXT NOT NULL REFERENCES schedules (id) ON DELETE CASCADE,
  since       INTEGER NOT NULL,
  source_id   TEXT NOT NULL COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  end_id      TEXT NOT NULL,
  at          INTEGER NOT NULL,
  UNIQUE (schedule_id, source_id, end_id)
) STRICT;
");
