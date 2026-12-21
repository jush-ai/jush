//! From the control schema before paired devices could be marked ephemeral:
//! every existing device stays persistent.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql(CONTROL_FROM_0_3_6495);

const CONTROL_FROM_0_3_6495: &str = "
ALTER TABLE devices ADD COLUMN ephemeral INTEGER NOT NULL DEFAULT 0 CHECK (ephemeral IN (0, 1));
";
