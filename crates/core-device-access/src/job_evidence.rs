//! A reconnect and a check for rest use the same evidence to retire an
//! index entry. Read the index first, then the commands and any path in
//! one snapshot outside registration. A failed read proves nothing.

use jush_shared_gates::retry_handoff;
use jush_core_store::StorageError;
use jush_agent_store::{CommandScope, ExecutionInput};
use jush_core_store::running::{self, CommandEvidence};
use jush_core_store::running_jobs::RecordedJob;
use jush_core_store::tree::{self, RestEvidence};
use jush_shared_types::{CommandId, Timestamp};
use jush_web_api_protocol::ids::{ConversationId, DeviceId};

use super::{DeviceCore, root_of};

fn commands(jobs: &[RecordedJob]) -> Vec<CommandId> {
    jobs.iter().filter_map(|job| job.command.clone()).collect()
}

pub struct Evidence {
    pub saved: Option<RestEvidence>,
    /// False while a command is running or an indexed job is unconfirmed.
    pub jobs_settled: bool,
}

impl dyn DeviceCore + '_ {
    async fn remove_job(&self, device: &DeviceId, job: &str) -> Result<(), StorageError> {
        self.store().end_running_job(job.to_owned()).await?;
        self.devices().jobs(device).discard_unclaimed(job);
        Ok(())
    }

    /// A crash before the session saves the tool result or report must
    /// still bring the call back without a page. Never hold up other
    /// jobs or the device on that checkpoint.
    pub(crate) fn retire_job(
        &self, conversation: &ConversationId, device: &DeviceId, job: String, pending: Option<CommandId>,
    ) {
        let slot = self.conversations().slot(conversation);
        if !slot.retiring.borrow_mut().insert(job.clone()) { return }
        let db = self.conversation_db(conversation);
        let device = device.clone();
        let core = self.this();
        self.tasks().spawn_local(async move {
            let retire = || async {
                if let Some(command) = &pending {
                    let finished = &core.conversations().checkpoints_finished;
                    loop {
                        let checkpoint = slot.checkpoint.notified();
                        let last = finished.is_cancelled();
                        let command = command.clone();
                        if !db.read(move |db| running::pending_handoff(db, &command)).await?.unwrap_or(false) {
                            break;
                        }
                        if last { return Ok(()) }
                        tokio::select! {
                            () = checkpoint => {}
                            () = finished.cancelled() => {}
                        }
                    }
                }
                core.remove_job(&device, &job).await
            };
            retry_handoff(core.closed(), retire, |error| {
                tracing::warn!(event = "job_record.remove_failed", %job, %error);
            }).await;
            slot.retiring.borrow_mut().remove(&job);
        });
    }

    /// Check just the jobs indexed at the hello, including a top-level
    /// conversation's. A second hello may find the result already saved.
    pub async fn reconcile_jobs(
        &self, conversation: &ConversationId, jobs: &[RecordedJob],
    ) -> Result<(), StorageError> {
        let slot = self.conversations().slot(conversation);
        let registration = slot.registering.acquire().await;
        let ids = commands(jobs);
        let evidence = self.conversation_db(conversation).read(move |db| {
            running::command_evidence(db, None, &ids)
        }).await?.unwrap_or_default();
        drop(registration);
        self.reconcile(jobs, &evidence).await?;
        Ok(())
    }

    /// Read the job scope under the same gate as registration. The owner
    /// chooses which jobs belong to this execution, not their usage labels.
    pub async fn execution_evidence(
        &self, conversation: &ConversationId, since: Timestamp, first: Option<ExecutionInput>,
        belongs: impl FnOnce(&jush_shared_types::InputGuard) -> Result<bool, StorageError> + Send + 'static,
        index: impl AsyncFnOnce() -> Result<(CommandScope, Vec<RecordedJob>), StorageError>,
    ) -> Result<Evidence, StorageError> {
        let db = self.conversation_db(conversation);
        let root = root_of(conversation);
        let slot = self.conversations().slot(conversation);
        let registration = slot.registering.acquire().await;
        let (scope, indexed) = index().await?;
        let ids = commands(&indexed);
        let (saved, commands) = db.read(move |db| {
            let commands = running::command_evidence(db, Some(&scope), &ids)?;
            let state = tree::rest_evidence(db, &root, first.as_ref(), since, &commands, belongs)?;
            Ok((Some(state), commands))
        }).await?.unwrap_or_default();
        drop(registration);
        let jobs_settled = self.reconcile(&indexed, &commands).await?;
        Ok(Evidence { saved, jobs_settled })
    }

    async fn reconcile(
        &self, jobs: &[RecordedJob], commands: &CommandEvidence,
    ) -> Result<bool, StorageError> {
        let mut settled = !commands.busy;
        for job in jobs {
            if commands.recorded.contains(&job.job) { continue }
            if let Some(id) = job.command.as_ref().filter(|id| commands.finished.contains(*id)) {
                self.retire_job(&job.conversation, &job.device, job.job.clone(), Some(id.clone()));
            } else if !job.dispatch.sent() || self.devices().jobs(&job.device).ended_unclaimed(&job.job) {
                // No result survives a restart. Commit the removal before
                // giving up the device's evidence or reporting rest.
                self.remove_job(&job.device, &job.job).await?;
            } else {
                settled = false;
            }
        }
        Ok(settled)
    }
}
