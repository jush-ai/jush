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
//!    and every record that belongs to it (its draft, work, attached devices,
//!    credential requests, shares), except the usage ledger's rows,
//!    which are the user's record of what was used. It records the deletion as
//!    pending, from which commit no request finds the conversation.
//! 2. The conversation's device resources are released as archive releases them,
//!    and its tabs in the conversation browser are closed.
//! 3. Its database file and its rows in the search index are removed.
//! 4. The pending record is removed.
//!
//! A start that finds a pending deletion finishes it from the step it reached, so
//! a crash in between leaves nothing of the conversation behind.
//!
//! # What stays
//!
//! - Its project's files stay: they belong to the device.
//! - The blobs the conversation named are left to the collection of its owner's
//!   namespace (`references`).
//! - There is no account deletion. When it comes it must also remove the account's
//!   blob namespace, `blobs/<userId>/`, which nothing else removes. A Cloud's
//!   disks stay the machine manager's.

use jush_web_api_protocol::ids::{ConversationId, UserId, WorkspaceId};
use rusqlite::params;

use super::StorageError;
use super::columns::decode;
use super::control::ControlService;
use super::conversation_index::conversation_by_id;
use super::subagent_conversations::OWN_SUBAGENTS;

/// A deletion whose conversation's record is gone and whose database may not
/// be yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDeletion {
    pub id: ConversationId,
    pub owner: UserId,
}

impl ControlService {
    /// Step 1 of a deletion: removes `owner`'s conversation `id` with its draft,
    /// work, attached devices and credential requests, and records the
    /// deletion as pending, in one transaction.
    ///
    /// Answers the id as the record spelled it, which names its database; none
    /// when the owner has no such conversation, or none in `workspace` when it
    /// names one. The usage the conversation incurred stays in the ledger: it is
    /// the owner's account of what they used.
    pub async fn delete_conversation(
        &self,
        owner: UserId,
        id: ConversationId,
        workspace: Option<WorkspaceId>,
    ) -> Result<Option<ConversationId>, StorageError> {
        self.call(move |connection, now| {
            let transaction = connection.transaction()?;
            let Some(record) = conversation_by_id(&transaction, &id)?.filter(|record| {
                record.owner == owner && workspace.as_ref().is_none_or(|workspace| record.workspace == *workspace)
            }) else {
                return Ok(None);
            };
            let id = record.id;
            // The draft, the work and the credential requests go with the
            // record through their foreign keys; the attached devices do not
            // cascade.
            transaction.execute(
                "DELETE FROM conversation_devices WHERE conversation_id = ?1",
                [id.as_str()],
            )?;
            transaction.execute("DELETE FROM conversations WHERE id = ?1", [id.as_str()])?;
            transaction.execute(
                "INSERT INTO conversation_deletions (id, user_id, deleted_at) VALUES (?1, ?2, ?3)",
                params![id.as_str(), owner.as_str(), now.as_millisecond()],
            )?;
            transaction.commit()?;
            Ok(Some(id))
        })
        .await
    }

    /// Atomically deletes `owner`'s conversation `id` together with every
    /// subagent conversation owned by `id` (`root_conversation_id = id`) in a
    /// single transaction, recording every deleted conversation in
    /// `conversation_deletions` and returning `(root_id, subagent_ids)` plus
    /// the device ids each subagent held before deletion.
    ///
    /// Returns `None` without modifying anything when `id` is missing, owned by
    /// someone else, or outside `workspace`.
    pub async fn delete_conversation_with_subagents(
        &self,
        owner: UserId,
        id: ConversationId,
        workspace: Option<WorkspaceId>,
    ) -> Result<Option<(ConversationId, Vec<(ConversationId, Vec<jush_web_api_protocol::ids::DeviceId>)>)>, StorageError> {
        self.call(move |connection, now| {
            let transaction = connection.transaction()?;
            let Some(record) = conversation_by_id(&transaction, &id)?.filter(|record| {
                record.owner == owner && workspace.as_ref().is_none_or(|workspace| record.workspace == *workspace)
            }) else {
                return Ok(None);
            };
            let root_id = record.id;
            let now_ms = now.as_millisecond();

            // Read all subagent ids owned by this root BEFORE deleting the root
            // (whose FK ON DELETE SET NULL would otherwise unlink them).
            // Workers belonging to their project's currently active worker pool
            // survive the deletion of an individual top-level conversation
            // (`root_conversation_id` becomes NULL via ON DELETE SET NULL).
            let subagent_ids: Vec<ConversationId> = {
                let mut stmt = transaction.prepare(&format!("{OWN_SUBAGENTS} ORDER BY sc.number DESC"))?;
                let mut rows = stmt.query([root_id.as_str()])?;
                let mut ids = Vec::new();
                while let Some(row) = rows.next()? {
                    ids.push(decode(
                        "subagent_conversations",
                        "conversation_id",
                        ConversationId::try_from(row.get::<_, String>(0)?),
                    )?);
                }
                ids
            };

            let mut deleted_subagents = Vec::with_capacity(subagent_ids.len());
            for sub_id in subagent_ids {
                let Some(sub_rec) = conversation_by_id(&transaction, &sub_id)?.filter(|r| r.owner == owner) else {
                    continue;
                };
                let canonical = sub_rec.id;
                let mut devices = Vec::new();
                if let Some(primary) = super::selection::execution_target(&transaction, &owner, &canonical, &sub_rec.target)
                    .ok()
                    .and_then(|target| target.device().cloned())
                {
                    devices.push(primary);
                }
                {
                    let mut stmt = transaction.prepare(
                        "SELECT device_id FROM conversation_devices WHERE conversation_id = ?1",
                    )?;
                    let mut rows = stmt.query([canonical.as_str()])?;
                    while let Some(row) = rows.next()? {
                        let dev = decode(
                            "conversation_devices",
                            "device_id",
                            jush_web_api_protocol::ids::DeviceId::try_from(row.get::<_, String>(0)?),
                        )?;
                        if !devices.contains(&dev) {
                            devices.push(dev);
                        }
                    }
                }
                transaction.execute(
                    "DELETE FROM conversation_devices WHERE conversation_id = ?1",
                    [canonical.as_str()],
                )?;
                transaction.execute(
                    "DELETE FROM pending_wakes WHERE recipient_id = ?1 OR sender_id = ?1",
                    [canonical.as_str()],
                )?;
                transaction.execute("DELETE FROM conversations WHERE id = ?1", [canonical.as_str()])?;
                transaction.execute(
                    "INSERT INTO conversation_deletions (id, user_id, deleted_at) VALUES (?1, ?2, ?3)",
                    params![canonical.as_str(), owner.as_str(), now_ms],
                )?;
                deleted_subagents.push((canonical, devices));
            }

            transaction.execute(
                "DELETE FROM conversation_devices WHERE conversation_id = ?1",
                [root_id.as_str()],
            )?;
            transaction.execute("DELETE FROM conversations WHERE id = ?1", [root_id.as_str()])?;
            transaction.execute(
                "INSERT INTO conversation_deletions (id, user_id, deleted_at) VALUES (?1, ?2, ?3)",
                params![root_id.as_str(), owner.as_str(), now_ms],
            )?;
            transaction.commit()?;
            Ok(Some((root_id, deleted_subagents)))
        })
        .await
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

    /// The deletions not finished, oldest first.
    pub async fn pending_deletions(&self) -> Result<Vec<PendingDeletion>, StorageError> {
        self.call(|connection, _| {
            let mut statement = connection
                .prepare("SELECT id, user_id FROM conversation_deletions ORDER BY deleted_at, id")?;
            let mut rows = statement.query([])?;
            let mut pending = Vec::new();
            while let Some(row) = rows.next()? {
                pending.push(PendingDeletion {
                    id: decode(
                        "conversation_deletions",
                        "id",
                        ConversationId::try_from(row.get::<_, String>(0)?),
                    )?,
                    owner: decode(
                        "conversation_deletions",
                        "user_id",
                        UserId::try_from(row.get::<_, String>(1)?),
                    )?,
                });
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
