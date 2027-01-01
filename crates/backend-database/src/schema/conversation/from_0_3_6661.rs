//! The choices a reply offers and the answers to them. No earlier text offers
//! any, so the tables start empty.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql("
CREATE TABLE block_choices (
  node_id TEXT NOT NULL,
  idx     INTEGER NOT NULL,
  number  INTEGER NOT NULL CHECK (number >= 1),
  PRIMARY KEY (node_id, idx, number),
  FOREIGN KEY (node_id, idx) REFERENCES blocks (node_id, idx) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;
CREATE TABLE block_answers (
  node_id  TEXT NOT NULL,
  idx      INTEGER NOT NULL,
  block_id TEXT NOT NULL,
  number   INTEGER NOT NULL CHECK (number >= 1),
  PRIMARY KEY (node_id, idx, block_id, number),
  FOREIGN KEY (node_id, idx) REFERENCES blocks (node_id, idx) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;
CREATE TABLE ignored_choices (
  block_id TEXT NOT NULL,
  number   INTEGER NOT NULL CHECK (number >= 1),
  PRIMARY KEY (block_id, number)
) STRICT, WITHOUT ROWID;
");
