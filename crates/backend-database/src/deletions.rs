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

use std::collections::HashSet;

use jush_web_api_protocol::ids::{ConversationId, DeviceId, UserId, WorkspaceId};
use rusqlite::params;

use super::StorageError;
use super::delegation::roles::Survivors;
use jush_shared_types::BlockId;

#[derive(Debug, thiserror::Error)]
pub enum DeleteRefusal {
    #[error("A conversation that would become independent is busy. Try again when it finishes.")]
    Busy,
    #[error(transparent)]
    Storage(#[from] StorageError),
}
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

/// Records the shard must forget or revisit after the commit.
pub struct Deleted {
    pub survivors: Vec<ConversationId>,
    pub id: ConversationId,
    pub subagents: Vec<(ConversationId, Vec<DeviceId>)>,
    pub released: HashSet<ConversationId>,
    pub wakes: Vec<super::wakes::PendingWake>,
    pub jobs: Vec<(DeviceId, String)>,
}

/// The cascade removes the index. The device may still be keeping the
/// output for a command that could not write its result.
fn deleting_jobs(
    db: &rusqlite::Connection, conversation: &ConversationId, jobs: &mut Vec<(DeviceId, String)>,
) -> Result<(), StorageError> {
    let mut query = db.prepare_cached("SELECT device_id, job_id FROM running_jobs WHERE conversation_id = ?1")?;
    let mut rows = query.query([conversation.as_str()])?;
    while let Some(row) = rows.next()? {
        let device = decode("running_jobs", "device_id", DeviceId::try_from(row.get::<_, String>(0)?))?;
        jobs.push((device, row.get(1)?));
    }
    Ok(())
}

impl ControlService {
    pub async fn deletion_survivors(&self, id: ConversationId) -> Result<Survivors, DeleteRefusal> {
        self.read(move |db, _| {
            let plan = Survivors::load(db, &id)?;
            Ok(plan.settled(db)?.then_some(plan))
        }).await?.ok_or(DeleteRefusal::Busy)
    }

    /// Deletes the conversation and the private tree it owns. The ledger
    /// keeps the usage. Each deleted member leaves its devices for the
    /// shard to release, along with any surviving callers to check again.
    ///
    /// Returns `None` without modifying anything when `id` is missing, owned by
    /// someone else, or outside `workspace`.
    pub async fn delete_conversation_with_subagents(
        &self,
        owner: UserId,
        id: ConversationId,
        workspace: Option<WorkspaceId>,
        plan: Survivors,
        failures: Vec<(ConversationId, BlockId)>,
    ) -> Result<Option<Deleted>, DeleteRefusal> {
        self.call(move |connection, now| {
            let transaction = connection.transaction()?;
            let Some(record) = conversation_by_id(&transaction, &id)?.filter(|record| {
                record.owner == owner && workspace.as_ref().is_none_or(|workspace| record.workspace == *workspace)
            }) else {
                return Ok(Ok(None));
            };
            let root_id = record.id;
            let now_ms = now.as_millisecond();

            let Some(survivors) = plan.preserve(&transaction, &root_id, now, failures)? else {
                return Ok(Err(DeleteRefusal::Busy));
            };
            // The remaining private links belong to the native cascade.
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

            let mut jobs = Vec::new();
            let mut released = HashSet::new();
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
                            DeviceId::try_from(row.get::<_, String>(0)?),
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
                deleting_jobs(&transaction, &canonical, &mut jobs)?;
                super::delegation::deleting(&transaction, &canonical, &mut released)?;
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
            deleting_jobs(&transaction, &root_id, &mut jobs)?;
            super::delegation::deleting(&transaction, &root_id, &mut released)?;
            // A notice can finish saving or reach its sender while the
            // root stops. Only the requests this delete removes count.
            let wakes = super::wakes::conversation_wakes(&transaction, &root_id)?;
            transaction.execute("DELETE FROM conversations WHERE id = ?1", [root_id.as_str()])?;
            transaction.execute(
                "INSERT INTO conversation_deletions (id, user_id, deleted_at) VALUES (?1, ?2, ?3)",
                params![root_id.as_str(), owner.as_str(), now_ms],
            )?;
            transaction.commit()?;
            released.remove(&root_id);
            for (id, _) in &deleted_subagents {
                released.remove(id);
            }
            Ok(Ok(Some(Deleted { id: root_id, subagents: deleted_subagents, released, wakes, jobs, survivors })))
        })
        .await?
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
