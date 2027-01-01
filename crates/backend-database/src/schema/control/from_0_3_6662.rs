//! The files an agent publishes at an address have tables of their own.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql("
CREATE TABLE publications (
  id         TEXT PRIMARY KEY,
  key        TEXT NOT NULL UNIQUE,
  user_id    TEXT NOT NULL REFERENCES users (id),
  name       TEXT NOT NULL,
  UNIQUE (user_id, name)
) STRICT;

CREATE TABLE publication_versions (
  publication_id  TEXT NOT NULL REFERENCES publications (id) ON DELETE CASCADE,
  number          INTEGER NOT NULL CHECK (number >= 1),
  published_at    INTEGER NOT NULL,
  conversation_id TEXT,
  restores        INTEGER,
  files           TEXT NOT NULL,
  PRIMARY KEY (publication_id, number)
) STRICT, WITHOUT ROWID;
");
