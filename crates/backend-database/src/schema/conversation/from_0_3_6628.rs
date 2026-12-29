//! Old uploads already keep their source. No other path can be inferred.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql("
CREATE INDEX attachments_by_blob ON attachments (blob);
CREATE TABLE blob_copies (
  id     INTEGER PRIMARY KEY,
  blob   TEXT NOT NULL,
  device TEXT NOT NULL,
  path   TEXT NOT NULL CHECK (path <> ''),
  UNIQUE (blob, device, path)
) STRICT;
");
