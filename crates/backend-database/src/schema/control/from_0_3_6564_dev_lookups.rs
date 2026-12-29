//! A member's turn can have been stopped without ending the round.
//! No job from before the upgrade can prove its reply generation.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql("
ALTER TABLE subagent_conversations ADD COLUMN reply_generation INTEGER NOT NULL DEFAULT 1 CHECK (reply_generation >= 1);
ALTER TABLE pending_wakes ADD COLUMN reply_generation INTEGER CHECK (reply_generation >= 1 AND (reply_generation IS NULL) = (sender_round IS NULL OR wake_kind != 'conversation'));
ALTER TABLE running_jobs ADD COLUMN reply_generation INTEGER CHECK (reply_generation >= 1);
");
