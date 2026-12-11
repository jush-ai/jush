//! From the conversation schema before subagent nodes kept a web search
//! setting: existing nodes default to allowing vendor web search.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql(CONVERSATION_FROM_0_1_65_DEV_SUBAGENT_WEB_SEARCH);

const CONVERSATION_FROM_0_1_65_DEV_SUBAGENT_WEB_SEARCH: &str = "
ALTER TABLE nodes ADD COLUMN web_search INTEGER NOT NULL DEFAULT 1 CHECK (web_search IN (0, 1));
";
