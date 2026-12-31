//! Existing conversations follow the user's compaction method.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql("
ALTER TABLE conversations ADD COLUMN compaction_method TEXT CHECK (compaction_method IN ('summary', 'history'));
");
