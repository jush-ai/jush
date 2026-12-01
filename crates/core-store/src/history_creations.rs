//! The creations of conversations with a history under way, in the control
//! store (`crates/core/src/conversation/earlier_history.rs`).
//!
//! A creation keeps its id while it stores the history in the conversation's
//! database, so no other creation takes the id meanwhile and a collection of
//! the owner's blobs keeps what the history names. The conversation's
//! record publishes it, in the transaction that ends the reservation. A
//! reservation without a record at a start is a creation a crash cut short.

use jush_web_api_protocol::ids::{ConversationId, WorkspaceId};
use rusqlite::params;

use super::StorageError;
use super::columns::decode;
use super::conversation_index::{ConversationRecord, ConversationStart, Creation, conversation_by_id, create_in, reserved};
use super::projects::ProjectRecord;
use super::store::CoreStore;

/// How a creation with a history found its id.
#[derive(Debug)]
pub enum Reservation {
    /// The id is the creation's until it publishes or releases it.
    Reserved,
    /// A conversation has the id.
    Existing(ConversationRecord),
    /// A Fork, another creation or an unfinished deletion keeps the id.
    Unavailable,
    /// The creation names a workspace the owner does not have.
    WorkspaceNotFound,
}

impl CoreStore {
    /// Keeps `id` for a creation with a history in `workspace`.
    pub async fn reserve_history_creation(
        &self,
        id: ConversationId,
        workspace: WorkspaceId,
    ) -> Result<Reservation, StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            if let Some(record) = conversation_by_id(&transaction, &id)? {
                return Ok(Reservation::Existing(record));
            }
            if reserved(&transaction, &id)? {
                return Ok(Reservation::Unavailable);
            }
            if !super::workspaces::owns(&transaction, &workspace)? {
                return Ok(Reservation::WorkspaceNotFound);
            }
            transaction.execute(
                "INSERT INTO conversation_history_creations (id) VALUES (?1)",
                params![id.as_str()],
            )?;
            transaction.commit()?;
            Ok(Reservation::Reserved)
        })
        .await
    }

    /// Publishes the conversation `id` the creation reserved, with `start`:
    /// its record, in the transaction that ends the reservation. A creation
    /// refused, as for a directory it cannot select, keeps the reservation,
    /// which the caller releases.
    pub async fn publish_history_creation(
        &self,
        id: ConversationId,
        start: ConversationStart,
    ) -> Result<(Creation, Option<ProjectRecord>), StorageError> {
        self.call(move |connection, now| {
            let transaction = connection.transaction()?;
            transaction.execute(
                "DELETE FROM conversation_history_creations WHERE id = ?1",
                params![id.as_str()],
            )?;
            let created = create_in(&transaction, &id, &start, now)?;
            if matches!(created.0, Creation::Created(_)) {
                transaction.commit()?;
            }
            Ok(created)
        })
        .await
    }

    /// Ends the reservation of `id`, whose creation stopped.
    pub async fn release_history_creation(&self, id: ConversationId) -> Result<(), StorageError> {
        self.call(move |connection, _| {
            connection.execute(
                "DELETE FROM conversation_history_creations WHERE id = ?1",
                params![id.as_str()],
            )?;
            Ok(())
        })
        .await
    }

    /// The creations with a history under way, or that a crash cut short.
    pub async fn history_creations(&self) -> Result<Vec<ConversationId>, StorageError> {
        self.call(|connection, _| {
            let mut statement = connection.prepare("SELECT id FROM conversation_history_creations")?;
            let mut rows = statement.query([])?;
            let mut ids = Vec::new();
            while let Some(row) = rows.next()? {
                ids.push(decode(
                    "conversation_history_creations",
                    "id",
                    ConversationId::try_from(row.get::<_, String>(0)?),
                )?);
            }
            Ok(ids)
        })
        .await
    }
}
