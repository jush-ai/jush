//! From the conversation schema of the server's release before each user's
//! records became a core of their own, whose conversation databases follow
//! into the user's core as they are. The SDK's releases shipped the schema
//! before it, which took its own steps meanwhile: this step changes nothing,
//! and those that follow take a database of either to the current schema.

use super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql("");
