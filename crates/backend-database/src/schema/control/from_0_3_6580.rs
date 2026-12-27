//! From the control schema whose task boards kept no sort. A board stored
//! before has none.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql(CONTROL_FROM_0_3_6580);

const CONTROL_FROM_0_3_6580: &str = "
ALTER TABLE conversation_boards ADD COLUMN sort_json TEXT;
ALTER TABLE project_boards ADD COLUMN sort_json TEXT;
";
