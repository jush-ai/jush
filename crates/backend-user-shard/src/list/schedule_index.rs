//! The product coordinates availability with the plugin's conditional
//! writes. The schedules plugin alone interprets the documents. The list
//! recovery barrier remains until the holds and releases have committed.

use jush_core_store::{StorageError, conversation_index, plugin_values};
use jush_plugin_host::store::{ValueWrite, Written};
use jush_plugin_interface::{PluginError, StoredValue};
use jush_plugin_schedules::{Change, PLUGIN, Target};
use jush_plugin_subagents::index::{Outcome, Sharing, access_in, member_in};
use jush_shared_types::Timestamp;
use jush_web_api_protocol::ids::ConversationId;
use rusqlite::{Connection, Transaction};

pub(super) fn apply(tx: &Transaction<'_>, changes: Vec<Change>) -> Result<bool, StorageError> {
    for change in changes {
        let written = match change {
            Change::Set { key, revision, value, blobs } => plugin_values::write_in(tx, ValueWrite {
                plugin: PLUGIN.to_owned(), key, revision, document: value, blobs,
            })?,
            Change::Remove { key, revision } => plugin_values::remove_in(tx, PLUGIN, &key, revision)?,
        };
        if matches!(written, Written::Conflict) { return Ok(false) }
    }
    Ok(true)
}

pub(super) fn target(db: &Connection, sharing: &dyn Sharing, id: &ConversationId) -> Result<Target, StorageError> {
    if member_in(db, id)?.is_some_and(|m| m.outcome == Some(Outcome::Aborted)) { return Ok(Target::Stopped) }
    if access_in(db, sharing, id)?.is_some() { return Ok(Target::Active) }
    if conversation_index::conversation_by_id(db, id)?.is_none() { return Ok(Target::Gone) }
    Ok(Target::Archived)
}

pub(crate) fn refresh(
    tx: &Transaction<'_>, sharing: &dyn Sharing, only: Option<&ConversationId>, at: Timestamp,
) -> Result<(), StorageError> {
    let values = plugin_values::values_in(tx, PLUGIN)?.into_iter().map(|(key, saved)| {
        (key, StoredValue { value: saved.document, revision: saved.revision })
    }).collect();
    let changes = jush_plugin_schedules::holds(values, at, |id| {
        if only.is_some_and(|changed| changed != id) { return Ok(None) }
        target(tx, sharing, id).map(Some).map_err(PluginError::failed)
    }).map_err(|error| StorageError::Corrupt {
        table: "plugin_values", column: "document", reason: error.to_string(),
    })?;
    if !apply(tx, changes)? {
        return Err(StorageError::Io(std::io::Error::other("a schedule's availability was not recorded")));
    }
    Ok(())
}
