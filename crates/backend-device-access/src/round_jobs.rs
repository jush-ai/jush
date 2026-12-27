//! Which device jobs still belong to an assignment. The job index and
//! the conversation cannot commit together. Read the index first, then
//! read the commands and the path in one snapshot. An unreadable database
//! is not the same as a conversation that has never been saved.

use jush_backend_database::StorageError;
use jush_backend_database::delegation::RoundId;
use jush_backend_database::running;
use jush_backend_database::tree::{self, RoundState};
use jush_shared_types::{Timestamp, TurnId};

use super::{DeviceShard, root_of};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Check {
    Live,
    Recovery,
}

pub struct Evidence {
    pub saved: Option<RoundState>,
    /// False while a command is running or an indexed job is unconfirmed.
    pub jobs_settled: bool,
}

impl dyn DeviceShard + '_ {
    pub async fn round_evidence(
        &self, id: RoundId, since: Timestamp, first: Option<TurnId>, check: Check,
    ) -> Result<Evidence, StorageError> {
        let db = self.conversation_db(&id.conversation);
        let root = root_of(&id.conversation);
        let control = self.control();
        let (scope, indexed) = control.round_jobs(id, since).await?;
        let ids: Vec<_> = indexed.iter().filter_map(|job| job.command.clone()).collect();
        let (saved, commands) = db.read(move |db| {
            let commands = running::round_commands(db, &scope, &ids)?;
            let state = tree::round_state(db, &root, first.as_ref(), since, &commands)?;
            Ok((Some(state), commands))
        }).await?.unwrap_or_default();
        let mut jobs_settled = !commands.busy;
        for job in indexed {
            if commands.recorded.contains(&job.job) { continue }
            // A saved output proves the job ended. In the gap at start,
            // only a restart can rule out a start still waiting to be sent.
            let finished = job.command.is_some_and(|id| commands.finished.contains(&id));
            let device = self.devices().jobs(&job.device);
            if finished || check == Check::Recovery && !job.sent || device.ended_unclaimed(&job.job) {
                control.end_running_job(job.job.clone()).await?;
                device.forget_unclaimed_end(&job.job);
            } else {
                jobs_settled = false;
            }
        }
        Ok(Evidence { saved, jobs_settled })
    }
}
