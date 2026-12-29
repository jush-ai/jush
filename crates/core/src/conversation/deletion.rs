//! Deleting a conversation (`crates/core-store/src/deletions.rs`).
//!
//! Nothing refuses a deletion. Its work stops as Stop stops it, including
//! commands, and its streams and device operations end as a release
//! ends them. Then, in order:
//!
//! 1. One transaction of the control database removes its records and records
//!    the deletion as pending.
//! 2. Its tree closes.
//! 3. Its connected devices are told to let go of it, which closes its tabs in
//!    the conversation browser; the others are told by their next `hello`,
//!    which names the conversations they hold.
//! 4. The plugins that keep something of a conversation are told, and the
//!    starter, and its database goes.
//! 5. The pending record goes last.
//!
//! The owner's blob namespace is collected after it (`lifecycle::collection`).

use jush_core_store::StorageError;
use jush_device_interface::CommandWait;
use jush_core_device_access::access::Leaving;
use jush_core_device_access::root_of;
use jush_core_sync::Part;
use jush_web_api_protocol::ids::ConversationId;

use crate::Core;


impl Core {
    /// Deletes the user's conversation `id`; false when the user has no such
    /// conversation, a deletion already begun included. A failure before its
    /// records go leaves the conversation as it was; one after leaves the
    /// deletion pending, and the next start finishes it.
    pub async fn delete_conversation(&self, id: &ConversationId) -> Result<bool, StorageError> {
        let Some(record) = self.store().conversation(id.clone()).await? else {
            return Ok(false);
        };
        let root = root_of(&record.id);
        let slot = self.conversations().slot(&record.id);
        let access = self.device_core();
        let devices = access.release_devices(&record).await?;
        // Commands running on a device whose runner is away are left to it: a
        // device that may never return holds no file gate, and the deletion
        // waits for no stop that only that runner could report. The runner
        // stops them when it is back, as it lists jobs the backend has no
        // record of.
        for device in &devices {
            if !self.devices().connected(device) {
                slot.leave_jobs_on(device, Leaving::Every);
            }
        }
        // A plugin that waits for work here hears of the deletion, not that
        // the stop below ended the work.
        let _deleting = Deleting::of(self, &record.id);
        // The work stops first: the tree takes no action, the root's stops as
        // Stop stops it, its children are aborted and its commands end, so
        // the file gate their jobs hold comes free.
        let mut stopped = match self.agent().tree(&root) {
            Some(tree) => Some(tree.interrupt("the conversation is being deleted", CommandWait::Device).await),
            None => None,
        };
        let _transfers = slot.transfers.close().await;
        // Every device operation and frame ahead of it ends; those that arrive
        // later wait behind it and then find no conversation.
        let _files = slot.file_gate().reserve().await;
        // A frame ahead of the reservation may have opened the tree.
        if stopped.is_none()
            && let Some(tree) = self.agent().tree(&root)
        {
            stopped = Some(tree.interrupt("the conversation is being deleted", CommandWait::Device).await);
        }
        // Step 1: from this commit on, no request finds the conversation. A
        // fork of it under way finishes first, its plugins told
        // (`fork.rs`).
        let lifecycle = self.lifecycle().acquire().await;
        let removed = self.control().remove(self.store(), record.id).await?;
        if removed.is_empty() { return Ok(false) }
        let _deletions: Vec<_> = removed.iter().skip(1).map(|r| Deleting::of(self, &r.id)).collect();
        for record in &removed {
            let id = &record.id;
            let tree_id = root_of(id);
            if tree_id != root {
                let slot = self.conversations().slot(id);
                for device in &record.devices {
                    if !self.devices().connected(device) { slot.leave_jobs_on(device, Leaving::Every); }
                }
                if let Some(tree) = self.agent().tree(&tree_id) {
                    stopped = Some(tree.interrupt("the conversation is being deleted", CommandWait::Device).await);
                }
            }
            self.mark(Part::Conversation(id.clone()));
            self.agent().close_tree(&tree_id).await;
            drop(stopped.take());
            self.titles().abort(id);
            self.failure_waits().forget(id);
            self.idle_compactions().forget(id);
            self.forget_idle(id);
            access.tell_release(id, &record.devices, true);
        }
        // Every record is gone already. Keep a failed cleanup pending and
        // continue with the others, each retried separately on startup.
        for record in &removed {
            if let Err(error) = self.finish_deletion(&record.id).await {
                tracing::error!(event = "conversation_deletion.failed", conversation = %record.id, stage = "step_3", outcome = "pending", error = &error as &dyn std::error::Error, "the deletion stays pending until the next start");
            }
        }
        drop(lifecycle);
        self.collect_blobs();
        Ok(true)
    }

    /// Steps 3 and 4 of the deletion of `id`, whose records are gone: its
    /// database goes, then the pending record.
    ///
    /// Its rows in the search index go with the summary mark step 1 raised,
    /// since the indexer drops the rows of a conversation it no longer finds
    /// (`search.rs`). A start runs them for each deletion it finds pending; a device
    /// that was not told of the deletion lets go of the conversation at its
    /// next `hello`, which no longer lists it.
    pub async fn finish_deletion(&self, id: &ConversationId) -> Result<(), DeletionError> {
        // What the plugins keep of it goes before the pending record does,
        // so a plugin that failed is told again at the next start; telling
        // one again changes nothing it did.
        self.plugins()
            .conversation_deleted(id)
            .await
            .map_err(|error| DeletionError::Plugin(error.to_string()))?;
        self.starter().conversation_deleted(id).await?;
        self.store().databases().remove(id).await?;
        Ok(self.store().finish_deletion(id.clone()).await?)
    }
}

/// Marks a conversation as being deleted until its plugins were told, or the
/// deletion failed: no plugin reads a turn of it meanwhile
/// (`Core::plugin_turn`).
struct Deleting<'a> {
    core: &'a Core,
    conversation: ConversationId,
}

impl<'a> Deleting<'a> {
    fn of(core: &'a Core, conversation: &ConversationId) -> Self {
        core.deleting.borrow_mut().insert(conversation.clone());
        Self { core, conversation: conversation.clone() }
    }
}

impl Drop for Deleting<'_> {
    fn drop(&mut self) {
        self.core.deleting.borrow_mut().remove(&self.conversation);
    }
}

/// Why the end of a deletion did not finish: it stays pending for the next
/// start.
#[derive(Debug, thiserror::Error)]
pub enum DeletionError {
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error("a plugin could not let go of the conversation: {0}")]
    Plugin(String),
}
