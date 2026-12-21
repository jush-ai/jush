//! From the control schema before a Claude Code entry could keep Claude
//! Code's own system prompt: every entry goes on without it.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql(CONTROL_FROM_0_3_6493);

const CONTROL_FROM_0_3_6493: &str = "
ALTER TABLE providers ADD COLUMN cli_system_prompt INTEGER NOT NULL DEFAULT 0 CHECK (cli_system_prompt IN (0, 1));
";
