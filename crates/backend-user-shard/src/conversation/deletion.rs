//! Deleting a conversation (`crates/backend-database/src/deletions.rs`).
//!
//! Reserve any adopted branches before stopping anything. Native subagents
//! and commands stop with the root. An archive and a deletion end the same
//! streams and device operations. Then, in order:
//!
//! 1. One transaction of the control database removes its records and records
//!    the deletion as pending.
//! 2. Its tree closes.
//! 3. Its connected devices are told to let go of it, which closes its tabs in
//!    the conversation browser; the others are told by their next `hello`,
//!    which names the conversations they hold.
//! 4. The plugins that keep something of a conversation are told, and its
//!    database goes.
//! 5. The pending record goes last.
//!
//! The owner's blob namespace is collected after it (`lifecycle::collection`).

use jush_backend_database::StorageError;
use jush_backend_database::control::ControlService;
use jush_backend_database::deletions::{DeleteRefusal, Deleted};
use jush_backend_database::delegation::roles::{Refusal, home_project};
use jush_backend_device_access::access::Leaving;
use jush_backend_device_access::root_of;
use jush_backend_page_sync::Part;
use jush_device_interface::CommandWait;
use jush_web_api_protocol::ids::{ConversationId, WorkspaceId};

use crate::shard::{Shard, Shards};

/// Finishes each deletion an earlier backend left pending
/// (`crates/backend-database/src/deletions.rs`), in its owner's shard, and
/// collects the owner's blobs after it. A deletion that fails again stays
/// pending for the next start; only listing them fails the call.
pub async fn finish_deletions(control: &ControlService, shards: &Shards) -> Result<(), StorageError> {
    for pending in control.pending_deletions().await? {
        let id = pending.id;
        let finished = shards
            .of(&pending.owner)
            .call(move |shard, _| async move {
                let finished = shard.finish_deletion(&id).await;
                if finished.is_ok() {
                    shard.collect_blobs();
                }
                finished.map_err(|error| (id, error))
            })
            .await;
        match finished {
            Ok(Ok(())) => {}
            Ok(Err((id, error))) => {
                tracing::error!(event = "conversation_deletion.failed", conversation = %id, stage = "finish", outcome = "next_start", error = &error as &dyn std::error::Error, "a pending deletion was not finished");
            }
            // The backend is shutting down; the next start finishes the rest.
            Err(_) => return Ok(()),
        }
    }
    Ok(())
}

impl Shard {
    /// Deletes the user's conversation `id`; false when the user has no such
    /// conversation, a deletion already begun included. A failure before its
    /// records go leaves the conversation as it was; one after leaves the
    /// deletion pending, and the next start finishes it.
    pub async fn delete_conversation(&self, id: &ConversationId) -> Result<bool, DeleteRefusal> {
        self.delete_conversation_in(id, None).await
    }

    /// [`Self::delete_conversation`], of a conversation still in `workspace`
    /// when it names one: one moved out meanwhile is not deleted, and answers
    /// false.
    pub async fn delete_conversation_in(
        &self,
        id: &ConversationId,
        workspace: Option<&WorkspaceId>,
    ) -> Result<bool, DeleteRefusal> {
        let services = self.services();
        let lifecycle = self.lifecycle().acquire().await;
        let Some(record) = services
            .control
            .conversation(id.clone())
            .await?
            .filter(|record| record.owner == *self.user() && workspace.is_none_or(|workspace| record.workspace == *workspace))
        else {
            return Ok(false);
        };
        let project = home_project(&record).cloned();
        let pool = match &project {
            Some(id) => Some(self.subagents().pool_switches.acquire(id.clone()).await),
            None => None,
        };
        let plan = services.control.deletion_survivors(record.id.clone()).await?;
        let refusal = |error| match error {
            Refusal::Storage(error) => DeleteRefusal::Storage(error),
            _ => DeleteRefusal::Busy,
        };
        let mut reserved = self.delegation().reserve_roles(plan.reserve()).map_err(refusal)?;
        let failures = reserved.check().await.map_err(refusal)?;
        let root = root_of(&record.id);
        let slot = self.conversations().slot(&record.id);
        let access = self.device_shard();
        let devices = access.release_devices(&record).await?;
        // Prepare before releasing any jobs. A failed read must leave their
        // file admissions intact. Only a committed deletion sends the replies.
        let mut replies = self.prepare_wakes_for_deletion(&record.id, record.title.as_deref()).await?;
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
        // The root stops first so it cannot spawn any further children while
        // deletion proceeds, and its commands end so its file gate comes free.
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
        // Its schedules go with its records; the shard forgets them after.
        let schedules = self.conversation_schedule_ids(&record.id).await;
        // Step 1: atomically delete the root AND all of its subagent
        // conversations in one control transaction so no late spawn or crash
        // can leave hidden orphans behind.
        let mut pool_projects_affected: std::collections::HashSet<jush_web_api_protocol::ids::ProjectId> =
            std::collections::HashSet::new();
        if let Some(pid) = self.subagents().pool_project_of(&record.id) {
            pool_projects_affected.insert(pid);
        }
        if let Some(pool) = &record.pool {
            pool_projects_affected.insert(pool.project_id.clone());
        }
        if let jush_backend_database::Selection::Project { project_id, .. } = &record.target {
            if let Ok(Some(proj)) = services.control.project(project_id.clone()).await
                && proj.pool_workflow_id.is_some()
            {
                pool_projects_affected.insert(project_id.clone());
            }
        }
        let Some(Deleted { id, subagents: deleted_subagents, released, wakes, jobs, survivors }) = services
            .control
            .delete_conversation_with_subagents(self.user().clone(), record.id, workspace.cloned(), plan, failures)
            .await?
        else {
            return Ok(false);
        };
        reserved.changed();
        drop(pool);
        if !survivors.is_empty() {
            self.delegation().refresh_roles(survivors, project).await;
        }
        drop(reserved);
        for (sub_id, _) in &deleted_subagents {
            if let Some(pid) = self.subagents().pool_project_of(sub_id) {
                pool_projects_affected.insert(pid);
            }
            self.subagents().forget(sub_id);
        }
        self.subagents().forget(&id);
        for parent in released {
            self.delegation().settle_parent_if_waiting(&parent);
        }
        // Collect schedule ids of deleted subagents before forgetting them.
        let mut sub_schedules = Vec::new();
        for (sub_id, _) in &deleted_subagents {
            sub_schedules.extend(self.conversation_schedule_ids(sub_id).await);
        }
        self.mark(Part::Conversation(id.clone()));
        if !pool_projects_affected.is_empty() {
            self.mark(Part::Projects);
            for pid in pool_projects_affected {
                self.mark_project_pool_metadata_async(pid);
            }
        }
        for wake in wakes { self.wake_after_deletion(wake, record.title.as_deref(), &mut replies) }
        // What the shard holds of its schedules stops.
        self.conversation_deleted_schedules(&schedules);
        self.conversation_deleted_schedules(&sub_schedules);
        self.agent().close_tree(&root).await;
        drop(stopped);
        self.forget_deleted(&id);
        // Step 3: its devices let go of what they hold for it, its Chrome with
        // its tabs among them; nothing waits for them.
        access.tell_release(&id, &devices, true);
        // Stop, close, and clean up every deleted subagent with its own devices.
        for (sub_id, sub_devices) in &deleted_subagents {
            let sub_root = root_of(sub_id);
            let sub_stopped = match self.agent().tree(&sub_root) {
                Some(tree) => Some(tree.interrupt("the parent conversation was deleted", CommandWait::Device).await),
                None => None,
            };
            let sub_slot = self.conversations().slot(sub_id);
            let _sub_transfers = sub_slot.transfers.close().await;
            self.agent().close_tree(&sub_root).await;
            drop(sub_stopped);
            self.forget_deleted(sub_id);
            access.tell_release(sub_id, sub_devices, true);
            if let Err(error) = self.finish_deletion(sub_id).await {
                tracing::error!(
                    event = "conversation_deletion.failed",
                    conversation = %sub_id,
                    stage = "subagent_finish",
                    outcome = "pending",
                    error = &error as &dyn std::error::Error,
                    "a deleted parent's subagent deletion stays pending until the next start"
                );
            }
        }
        for (device, job) in jobs {
            self.devices().jobs(&device).discard_unclaimed(&job);
        }
        // The conversation is gone for every request already, so a failure
        // of what is left refuses nothing: the deletion stays pending.
        let finished = self.finish_deletion(&id).await;
        drop(lifecycle);
        if let Err(error) = finished {
            tracing::error!(event = "conversation_deletion.failed", conversation = %id, stage = "step_3", outcome = "pending", error = &error as &dyn std::error::Error, "the deletion stays pending until the next start");
            return Ok(true);
        }
        self.collect_blobs();
        Ok(true)
    }

    /// Only after the deletion committed and the tree can no longer arm a
    /// timer. A refused deletion still needs its original work.
    fn forget_deleted(&self, id: &ConversationId) {
        self.titles().abort(id);
        self.suggested_replies().stop(id);
        self.failure_waits().forget(id);
        self.idle_compactions().forget(id);
        self.forget_idle(id);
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
        let services = self.services();
        services.conversations.remove(id).await?;
        self.conversations().checkpoint_changed(id);
        Ok(services.control.finish_deletion(id.clone()).await?)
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
