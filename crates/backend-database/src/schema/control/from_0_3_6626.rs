//! The evidence for a missing parent lives in the recipient's database.
//! Request the cross-database check in the same commit as the upgrade.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql("
ALTER TABLE server_settings ADD COLUMN legacy_delegations_checked INTEGER NOT NULL DEFAULT 1
  CHECK (legacy_delegations_checked IN (0, 1));
INSERT INTO server_settings (id, legacy_delegations_checked)
  SELECT 1, 0 WHERE EXISTS (SELECT 1 FROM subagent_rounds WHERE source = 'unproven')
  ON CONFLICT (id) DO UPDATE SET legacy_delegations_checked = 0;
");
