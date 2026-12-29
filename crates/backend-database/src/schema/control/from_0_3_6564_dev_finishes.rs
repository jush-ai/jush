//! Index the active workspace targets and subscriptions without rewriting
//! conversations or triggers. An unreadable trigger keeps a non-UUID key.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql("
ALTER TABLE schedules ADD COLUMN finish_source TEXT GENERATED ALWAYS AS (
    CASE WHEN json_error_position(trigger) <> 0 THEN ''
         WHEN json_extract(trigger, '$.kind') = 'done' THEN nullif(json_extract(trigger, '$.conversation'), '') END
  ) VIRTUAL;
CREATE INDEX schedules_by_finish ON schedules (finish_source, since)
  WHERE paused = 0 AND finish_source IS NOT NULL;
CREATE INDEX conversations_workspace_device ON conversations (workspace_id, target_device_id)
  WHERE archived_at IS NULL;
");
