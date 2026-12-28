//! An absent message alone cannot prove a withdrawal.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql("
CREATE TABLE schedule_withdrawals (
  node_id  TEXT NOT NULL REFERENCES nodes (id) ON DELETE CASCADE,
  input_id TEXT NOT NULL,
  PRIMARY KEY (node_id, input_id)
) STRICT, WITHOUT ROWID;
");
