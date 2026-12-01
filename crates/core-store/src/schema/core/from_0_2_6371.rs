//! From the core schema the SDK's release 0.2.6371 shipped: a creation of a
//! conversation with a history keeps its id while it stores the history,
//! and none is under way.

use super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql(
    "CREATE TABLE conversation_history_creations (
       id TEXT PRIMARY KEY COLLATE NOCASE
     ) STRICT;",
);
