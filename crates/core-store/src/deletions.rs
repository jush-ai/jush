//! Retention and a conversation's deletion as the control database records it.
//!
//! # Retention
//!
//! Jush keeps everything a conversation made for as long as the conversation
//! exists: its messages, the files the user sent in it, a tool result's images and
//! videos, a command's whole output and its media, edit copies and every other
//! blob. Nothing expires.
//!
//! Deleting the conversation removes it and the blobs no other record of its user
//! names. A blob a failed write leaves without a reference costs storage until the
//! next collection of its user's namespace, never correctness, since no row names
//! it.
//!
//! # Steps of a deletion
//!
//! A deletion goes in four steps:
//!
//! 1. One transaction of the control database removes the conversation's record
//!    and every record that belongs to it (its work, the devices it reached, waits
//!    for the user, shares, and its commands' rows in the command history,
//!    which hold its scripts), except the usage ledger's rows,
//!    which are the user's record of what was used. It records the deletion as
//!    pending, from which commit no request finds the conversation.
//! 2. The conversation's device resources are released, and its tabs in the
//!    conversation browser are closed.
//! 3. Its database file and its rows in the search index are removed.
//! 4. The pending record is removed.
//!
//! A start that finds a pending deletion finishes it from the step it reached, so
//! a crash in between leaves nothing of the conversation behind.
//!
//! # What stays
//!
//! - Its directory's files stay: they belong to the device.
//! - The blobs the conversation named are left to the collection of its owner's
//!   namespace (`references`).
//! - There is no account deletion. When it comes it must also remove the account's
//!   blob namespace, `blobs/<userId>/`, which nothing else removes. A Cloud's
//!   disks stay the machine manager's.

use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use jush_shared_types::Timestamp;
use rusqlite::params;

use super::StorageError;
use super::columns::decode;
use super::store::CoreStore;
use super::conversation_index::conversation_by_id;

/// What remains to release once the conversation is no longer in the
/// index. Its spelling and the devices it reached go with the record.
pub struct Removed {
    pub id: ConversationId,
    pub devices: Vec<DeviceId>,
}

/// Step 1, on the writer. A native owner can include other records it
/// owns in this transaction. Usage is a ledger, not part of a deletion.
pub fn remove_in(
    tx: &rusqlite::Transaction<'_>, id: &ConversationId, now: Timestamp,
) -> Result<Option<Removed>, StorageError> {
    let Some(record) = conversation_by_id(tx, id)? else { return Ok(None) };
    let id = record.id;
    let mut devices = super::conversation_index::reached_in(tx, &id)?;
    if !devices.contains(&record.target.device) { devices.push(record.target.device); }
    tx.execute("DELETE FROM conversation_devices WHERE conversation_id = ?1", [id.as_str()])?;
    if tx.execute("DELETE FROM conversations WHERE id = ?1", [id.as_str()])? != 1 {
        return Err(StorageError::Corrupt { table: "conversations", column: "id", reason: "the deletion was not saved".to_owned() });
    }
    super::command_history::forget(tx, &id)?;
    tx.execute("INSERT INTO conversation_deletions (id, deleted_at) VALUES (?1, ?2)", params![id.as_str(), now.as_millisecond()])?;
    Ok(Some(Removed { id, devices }))
}

impl CoreStore {
    pub async fn remove(&self, id: ConversationId) -> Result<Vec<Removed>, StorageError> {
        self.call(move |db, now| {
            let tx = db.transaction()?;
            let removed = remove_in(&tx, &id, now)?;
            tx.commit()?;
            Ok(removed.into_iter().collect())
        }).await
    }

    pub async fn delete_conversation(&self, id: ConversationId) -> Result<Option<ConversationId>, StorageError> {
        Ok(self.remove(id).await?.pop().map(|removed| removed.id))
    }

    /// Those of `conversations` that do not exist, or no longer do.
    pub async fn absent_conversations(
        &self,
        conversations: Vec<ConversationId>,
    ) -> Result<Vec<ConversationId>, StorageError> {
        self.call(move |connection, _| {
            let mut exists =
                connection.prepare_cached("SELECT EXISTS (SELECT 1 FROM conversations WHERE id = ?1)")?;
            let mut absent = Vec::new();
            for conversation in conversations {
                if !exists.query_row([conversation.as_str()], |row| row.get::<_, bool>(0))? {
                    absent.push(conversation);
                }
            }
            Ok(absent)
        })
        .await
    }

    /// The deletions not finished, oldest first: each conversation's record is
    /// gone, and its database may not be yet.
    pub async fn pending_deletions(&self) -> Result<Vec<ConversationId>, StorageError> {
        self.call(|connection, _| {
            let mut statement = connection
                .prepare("SELECT id FROM conversation_deletions ORDER BY deleted_at, id")?;
            let mut rows = statement.query([])?;
            let mut pending = Vec::new();
            while let Some(row) = rows.next()? {
                pending.push(decode(
                    "conversation_deletions",
                    "id",
                    ConversationId::try_from(row.get::<_, String>(0)?),
                )?);
            }
            Ok(pending)
        })
        .await
    }

    /// The last step of a deletion: its pending record goes.
    pub async fn finish_deletion(&self, id: ConversationId) -> Result<(), StorageError> {
        self.call(move |connection, _| {
            connection.execute(
                "DELETE FROM conversation_deletions WHERE id = ?1",
                [id.as_str()],
            )?;
            Ok(())
        })
        .await
    }
}
