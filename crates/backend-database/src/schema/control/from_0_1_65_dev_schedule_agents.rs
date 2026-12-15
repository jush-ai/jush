//! From the control schema whose schedules woke only their conversation's main
//! agent: a schedule keeps the agent that created it, which it wakes, and a run
//! the agent its message reached. Both are null for the main agent, so every
//! schedule and run kept before the step wakes the main agent, as it did.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql(CONTROL_FROM_0_1_65_DEV_SCHEDULE_AGENTS);

const CONTROL_FROM_0_1_65_DEV_SCHEDULE_AGENTS: &str = "
ALTER TABLE schedules ADD COLUMN agent_id TEXT;
ALTER TABLE schedule_runs ADD COLUMN agent_id TEXT;
";
