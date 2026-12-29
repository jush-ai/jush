//! From the core schema before a device could be restricted: every existing
//! device keeps full access.

use super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql(CORE_FROM_0_3_6585);

const CORE_FROM_0_3_6585: &str = "
ALTER TABLE devices ADD COLUMN restricted INTEGER NOT NULL DEFAULT 0 CHECK (restricted IN (0, 1));
";
