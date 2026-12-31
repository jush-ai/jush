//! Only the comments on `blocks.left_running` and `running_commands` changed.
//! Both releases read and write the same command kinds.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Unchanged;
