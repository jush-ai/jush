//! From the control schema before paired devices could be restricted:
//! every existing device keeps full access.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql(CONTROL_FROM_0_3_6498);

const CONTROL_FROM_0_3_6498: &str = "
ALTER TABLE devices ADD COLUMN restricted INTEGER NOT NULL DEFAULT 0 CHECK (restricted IN (0, 1));
";
