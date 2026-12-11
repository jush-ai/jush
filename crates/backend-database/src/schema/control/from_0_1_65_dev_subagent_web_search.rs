//! From the control schema before subagent profiles had a web search switch:
//! existing profiles default to allowing vendor web search.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql(CONTROL_FROM_0_1_65_DEV_SUBAGENT_WEB_SEARCH);

const CONTROL_FROM_0_1_65_DEV_SUBAGENT_WEB_SEARCH: &str = "
ALTER TABLE subagent_profiles ADD COLUMN web_search INTEGER NOT NULL DEFAULT 1 CHECK (web_search IN (0, 1));
";
