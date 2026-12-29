//! From the control schema whose conversations were unread for the end of a
//! turn the user asked for alone, and whose schedules never made one unread.
//! An unread conversation stays unread, and every schedule stays quiet.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql(CONTROL_FROM_0_3_6556);

const CONTROL_FROM_0_3_6556: &str = "
ALTER TABLE conversations RENAME COLUMN asked_end_revision TO unread_revision;
ALTER TABLE conversations RENAME COLUMN asked_end_failed TO unread_failed;
ALTER TABLE conversations ADD COLUMN notified INTEGER NOT NULL DEFAULT 0 CHECK (notified >= 0);
ALTER TABLE schedules ADD COLUMN unread INTEGER NOT NULL DEFAULT 0 CHECK (unread IN (0, 1));
";
