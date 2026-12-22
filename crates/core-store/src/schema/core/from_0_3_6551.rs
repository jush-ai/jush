//! From the core schema the SDK's release 0.3.6551 shipped:
//!
//! - A conversation no longer says whether it shows the card that asks the
//!   user to turn notifications on, which is a plugin of Jush's server now:
//!   it goes.

use super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql("ALTER TABLE conversations DROP COLUMN notifications_card;");
