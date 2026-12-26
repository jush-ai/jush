//! From the conversation schema before Skydive's tasks had a sequence of
//! their own: the table's check of the names takes theirs too.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql(CONVERSATION_FROM_0_1_65_DEV_SKYDIVE);

const CONVERSATION_FROM_0_1_65_DEV_SKYDIVE: &str = "
CREATE TABLE sequences_next (
  name TEXT PRIMARY KEY CHECK (name IN ('command', 'agent', 'tab', 'attachment', 'device', 'skydive')),
  next INTEGER NOT NULL CHECK (next >= 1)
) STRICT;
INSERT INTO sequences_next (name, next) SELECT name, next FROM sequences;
DROP TABLE sequences;
ALTER TABLE sequences_next RENAME TO sequences;
";
