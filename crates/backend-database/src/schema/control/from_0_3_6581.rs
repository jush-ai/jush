//! From the control schema whose waits for a failure to pass were in memory
//! alone. A turn that failed before has none.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql(CONTROL_FROM_0_3_6581);

const CONTROL_FROM_0_3_6581: &str = "
CREATE TABLE failure_waits (
  conversation_id TEXT PRIMARY KEY COLLATE NOCASE REFERENCES conversations (id) ON DELETE CASCADE,
  error_id        TEXT NOT NULL,
  retry_at        INTEGER NOT NULL,
  account_id      TEXT
) STRICT;
";
