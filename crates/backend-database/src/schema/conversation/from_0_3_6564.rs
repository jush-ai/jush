//! The job index owns dispatch. An older command may have kept its
//! script only in the start it was waiting to send.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql("
UPDATE running_commands SET script = coalesce(json_extract(unsent, '$.script'), script)
 WHERE unsent IS NOT NULL AND script = '';
ALTER TABLE running_commands DROP COLUMN unsent;
");
