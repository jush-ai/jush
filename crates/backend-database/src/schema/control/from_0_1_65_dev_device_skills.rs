//! From the control schema whose skills plugin kept only its sources among its
//! values: it also keeps the device skills switch, under a key a release of
//! this schema would read as a source and fail on. The step rewrites nothing,
//! since no value of the switch exists before it; it is a step so that an
//! upgrade to it keeps a snapshot, which a rollback restores.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql("");
