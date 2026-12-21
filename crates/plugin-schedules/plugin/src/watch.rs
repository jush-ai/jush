//! Change watches.
//!
//! Every interval, the watch's command runs where the schedule's agent
//! works, as its shell would run it, `jush` commands included, under the
//! labels and the assignment of the turn that made the schedule
//! (`PortMessage::RunCommand`): a subagent's own device and directory,
//! where it last worked once it has ended, and the main agent's in the
//! conversation's.
//!
//! The SHA-256 of its whole standard output and its exit status are
//! compared with the last ones, and its output's last 16 KB kept for the
//! message. The first run only records them, and a change fires a run.
//!
//! - A command that runs over 60 seconds is stopped and fails the check.
//! - A check a pause, an edit of the trigger or a deletion overtook is
//!   stopped, its command on its device too, and records nothing.

use std::time::Duration;

use jush_plugin_interface::{CommandRun, PluginPort};
use jush_shared_types::{B64Bytes, ScheduleId, Timestamp};
use tokio_util::task::AbortOnDropHandle;

use crate::message::{CUT_BYTES, Output, last_bytes};
use crate::protocol::{RunCause, RunNote, RunState, Trigger};
use crate::runs::{self, Admit, Fired, Payload};
use crate::scheduler::{archived, count_run, limit_reached};
use crate::store::{self, WatchOutput};
use crate::{State, now};

/// How long a watch's command may run.
const COMMAND_TIME: Duration = Duration::from_secs(60);

/// What a check's output was to the one before.
enum Compared {
    /// The first, or the same: recorded.
    Recorded,
    /// Changed while the day's limit was reached: the old one is kept, so
    /// the change fires the next day.
    Held,
    /// Changed: recorded, and the one before, with when the schedule was
    /// set as it was read (`Record::set_at`).
    Changed(WatchOutput, (Timestamp, Timestamp)),
}

impl State {
    /// Whether the watch's check runs now, which the scheduler does not
    /// start again.
    pub(crate) fn checking(&self, id: &ScheduleId) -> bool {
        self.pending
            .borrow()
            .get(id)
            .is_some_and(|pending| pending.check.is_some())
    }

    /// Runs the watch's check in a task of its own, which a pause, an edit
    /// of the trigger or a deletion stops; the scheduler starts it again
    /// only after it ends.
    pub(crate) fn start_watch(&self, id: &ScheduleId) {
        if self.checking(id) {
            return;
        }
        let generation = self.pending.borrow_mut().entry(id.clone()).or_default().generation;
        let watched = id.clone();
        let task = self.spawn(async move |state, port| {
            state.check(&port, &watched, generation).await;
            state.tried.borrow_mut().insert(watched.clone(), now());
            let done = state
                .pending
                .borrow_mut()
                .get_mut(&watched)
                .filter(|entry| entry.generation == generation)
                .and_then(|entry| entry.check.take());
            // The check is this task: dropping its handle would stop it at
            // its next wait, so it is let go of instead.
            if let Some(done) = done {
                drop(done.detach());
            }
            state.rearm();
        });
        if let Some(entry) = self.pending.borrow_mut().get_mut(id) {
            entry.check = Some(AbortOnDropHandle::new(task));
        }
    }

    async fn check(&self, port: &PluginPort, id: &ScheduleId, generation: u64) {
        let Ok(Some(stored)) = store::read(port, id).await else {
            return;
        };
        let record = stored.record;
        let Trigger::Change { command, .. } = &record.trigger else {
            return;
        };
        // Paused, or at its end, since the scheduler read it.
        if !record.live(false, now()) {
            return;
        }
        // Its conversation is archived or gone, which keeps it from waking
        // or deletes the schedule: nothing to record.
        if !matches!(archived(port, &record.conversation).await, Ok(Some(false))) {
            return;
        }
        let ran = port
            .run_command(
                record.conversation.clone(),
                record.agent.clone(),
                command.clone(),
                COMMAND_TIME,
                CUT_BYTES as u64,
                record.labels.clone(),
                record.assignment.clone(),
            )
            .await;
        let now = now();
        if !self.current(id, generation) {
            return;
        }
        let (state, note) = match ran {
            Ok(CommandRun::Exited { status, digest, tail }) => {
                let output = Output { stdout: last_bytes(tail.as_bytes(), CUT_BYTES), exit: status };
                if let Err(error) = self.compare(port, id, generation, output, digest, now).await {
                    tracing::warn!(event = "schedule_watch.record_failed", schedule = %id, what = "output", %error, "a watch's output was not recorded");
                }
                return;
            }
            Ok(CommandRun::Offline { device }) => (RunState::Skipped, RunNote::Offline { device }),
            Ok(CommandRun::TimedOut) => (RunState::Failed, RunNote::CommandTimedOut),
            Ok(CommandRun::Failed { message }) => (RunState::Failed, RunNote::CommandFailed { message }),
            Err(error) => (RunState::Failed, RunNote::CommandFailed { message: error.to_string() }),
        };
        let mut run = runs::skipped(RunCause::Change, now, note);
        run.state = state;
        let recorded = self
            .change(port, id, |record| {
                if run.state != RunState::Skipped {
                    count_run(record, run.at, now);
                }
                record.push_run(run);
                Some(())
            })
            .await;
        match recorded {
            Ok(_) => self.changed(port).await,
            Err(error) => tracing::warn!(event = "schedule_watch.record_failed", schedule = %id, what = "run", %error, "a watch's run was not recorded"),
        }
    }

    /// Compares a check's output with the last one recorded: the first only
    /// records it, the same one moves its time, and a changed one fires a
    /// run, unless the day's limit was reached, which keeps the old one so
    /// the change fires the next day.
    async fn compare(
        &self,
        port: &PluginPort,
        id: &ScheduleId,
        generation: u64,
        output: Output,
        digest: String,
        now: Timestamp,
    ) -> Result<(), jush_plugin_interface::PluginError> {
        let checked = WatchOutput {
            stdout: B64Bytes::new(output.stdout.clone()),
            digest,
            exit: output.exit,
            checked_at: now,
        };
        let compared = self
            .change(port, id, |record| {
                let compared = match &record.watch {
                    Some(before) if before.digest != checked.digest || before.exit != checked.exit => {
                        if limit_reached(record, now).is_some() {
                            return Some(Compared::Held);
                        }
                        // A check that outlasted the schedule's end fires
                        // nothing after it.
                        if record.over(crate::now()) {
                            return None;
                        }
                        Compared::Changed(before.clone(), record.set_at())
                    }
                    _ => Compared::Recorded,
                };
                record.watch = Some(checked);
                Some(compared)
            })
            .await?;
        match compared {
            None | Some(Compared::Recorded) => {}
            Some(Compared::Held) => self.count_held_back(port, id, 1).await?,
            // A change since drops this check.
            Some(Compared::Changed(..)) if !self.current(id, generation) => {}
            Some(Compared::Changed(before, read)) => {
                let fired = Fired {
                    cause: RunCause::Change,
                    task: None,
                    at: now,
                    payload: Payload::Change {
                        before: Output { stdout: before.stdout.as_bytes().to_vec(), exit: before.exit },
                        now: output,
                    },
                };
                self.fire(port, id, fired, |fresh| Admit::when(fresh.set_at() == read)).await;
            }
        }
        Ok(())
    }
}
