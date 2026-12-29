//! A reconnect and an assignment use the same evidence to retire an
//! index entry. Read the index first, then the commands and any path in
//! one snapshot outside registration. A failed read proves nothing.

use jush_agent_store::retry_handoff;
use jush_backend_database::StorageError;
use jush_backend_database::delegation::RoundId;
use jush_backend_database::running::{self, CommandEvidence, RecordedJob};
use jush_backend_database::tree::{self, RoundState};
use jush_shared_types::{CommandId, Timestamp, TurnId};
use jush_web_api_protocol::ids::{ConversationId, DeviceId};

use super::{DeviceShard, root_of};

fn commands(jobs: &[RecordedJob]) -> Vec<CommandId> {
    jobs.iter().filter_map(|job| job.command.clone()).collect()
}

pub struct Evidence {
    pub saved: Option<RoundState>,
    /// False while a command is running or an indexed job is unconfirmed.
    pub jobs_settled: bool,
}

impl dyn DeviceShard + '_ {
    async fn remove_job(&self, device: &DeviceId, job: &str) -> Result<(), StorageError> {
        self.control().end_running_job(job.to_owned()).await?;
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
        let shard = self.this();
        self.tasks().spawn_local(async move {
            let retire = || async {
                if let Some(command) = &pending {
                    let finished = &shard.conversations().checkpoints_finished;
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
                shard.remove_job(&device, &job).await
            };
            retry_handoff(shard.closed(), retire, |error| {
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

    pub async fn round_evidence(
        &self, id: RoundId, since: Timestamp, first: Option<TurnId>,
    ) -> Result<Evidence, StorageError> {
        let db = self.conversation_db(&id.conversation);
        let root = root_of(&id.conversation);
        let slot = self.conversations().slot(&id.conversation);
        let registration = slot.registering.acquire().await;
        let round = id.round;
        let (scope, indexed) = self.control().round_jobs(id, since).await?;
        let ids = commands(&indexed);
        let (saved, commands) = db.read(move |db| {
            let commands = running::command_evidence(db, Some(&scope), &ids)?;
            let state = tree::round_state(db, &root, round, first.as_ref(), since, &commands)?;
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
                // giving up the device's evidence or closing an assignment.
                self.remove_job(&job.device, &job.job).await?;
            } else {
                settled = false;
            }
        }
        Ok(settled)
    }
}
