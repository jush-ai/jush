//! From the control schema whose schedules said what a run does while its
//! conversation works: every run's message joins the running turn now.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql(CONTROL_FROM_0_3_6520);

const CONTROL_FROM_0_3_6520: &str = "
ALTER TABLE schedules DROP COLUMN if_busy;
";
