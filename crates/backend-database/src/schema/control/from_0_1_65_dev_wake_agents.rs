//! From the control schema whose messages to another conversation went to its
//! main agent only: a wake keeps the agent of the recipient its message
//! reached, null for the main agent, so every wake kept before the step waits
//! for the main agent's message, as it did.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql(CONTROL_FROM_0_1_65_DEV_WAKE_AGENTS);

const CONTROL_FROM_0_1_65_DEV_WAKE_AGENTS: &str = "
ALTER TABLE pending_wakes ADD COLUMN recipient_node TEXT;
";
