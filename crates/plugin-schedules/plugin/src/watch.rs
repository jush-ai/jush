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

use jush_plugin_interface::{CommandRun, PluginError, PluginPort};
use jush_shared_types::{B64Bytes, ScheduleId, Timestamp};
use tokio_util::task::AbortOnDropHandle;

use crate::message::{CUT_BYTES, Output, last_bytes};
use crate::protocol::{RunCause, RunNote, RunState, Trigger};
use crate::runs::{self, retry};
use crate::scheduler::{count_run, hold_back, limit_reached};
use crate::store::{self, Run, Stored, WatchOutput};
use crate::{State, Target, message, now};

/// How long a watch's command may run.
const COMMAND_TIME: Duration = Duration::from_secs(60);

/// The observation owns the timestamp. A failed registration never
/// executes the command a second time or produces a manual run.
enum Sample {
    Output(WatchOutput),
    Error(Run),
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
    pub(crate) fn start_watch(&self, id: &ScheduleId, since: Timestamp) {
        if self.checking(id) {
            return;
        }
        let generation = self.pending.borrow_mut().entry(id.clone()).or_default().generation;
        let watched = id.clone();
        let task = self.spawn(async move |state, port| {
            state.check(&port, &watched, generation, since).await;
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

    async fn check(&self, port: &PluginPort, id: &ScheduleId, generation: u64, since: Timestamp) {
        let Some(Some(stored)) = retry(port, "read watch", || store::read(port, id)).await else { return };
        let record = &stored.record;
        let Trigger::Change { command, .. } = &record.trigger else { return };
        if record.since != since || !record.live(false, now()) || limit_reached(record, now()).is_some()
            || !matches!(retry(port, "read watch target", || record.availability(port)).await, Some(Target::Active))
            || !self.current(id, generation)
        { return }
        let ran = port.run_command(
            record.target(), None, command.clone(), COMMAND_TIME, CUT_BYTES as u64,
            record.labels.clone(), record.assignment.clone(),
        ).await;
        let at = now();
        if !self.current(id, generation) { return }
        let failed = |note| {
            let mut run = runs::skipped(RunCause::Change, at, note);
            run.state = RunState::Failed;
            Sample::Error(run)
        };
        let sample = match ran {
            Ok(CommandRun::Exited { status, digest, tail }) => Sample::Output(WatchOutput {
                stdout: B64Bytes::new(last_bytes(tail.as_bytes(), CUT_BYTES)), digest, exit: status, checked_at: at,
            }),
            Ok(CommandRun::Offline { device }) => Sample::Error(runs::skipped(RunCause::Change, at, RunNote::Offline { device })),
            Ok(CommandRun::TimedOut) => failed(RunNote::CommandTimedOut),
            Ok(CommandRun::Failed { message }) => failed(RunNote::CommandFailed { message }),
            Err(error) => failed(RunNote::CommandFailed { message: error.to_string() }),
        };
        retry(port, "register sample", || self.register_sample(port, &stored, generation, &sample)).await;
    }

    async fn register_sample(
        &self, port: &PluginPort, observed: &Stored, generation: u64, sample: &Sample,
    ) -> Result<(), PluginError> {
        let id = &observed.id;
        let _changing = self.changing.lock().await;
        let Some(mut stored) = store::read(port, id).await? else { return Ok(()) };
        let record = &mut stored.record;
        if record.since != observed.record.since || record.watch != observed.record.watch
            || !record.live(false, now()) || record.availability(port).await? != Target::Active
            || !self.current(id, generation)
        { return Ok(()) }
        match sample {
            Sample::Error(run) => {
                if record.runs.iter().any(|seen| seen.id == run.id) { return Ok(()) }
                if run.state != RunState::Skipped { count_run(record, run.at, run.at) }
                record.push_run(run.clone());
            }
            Sample::Output(checked) => {
                let at = checked.checked_at;
                let changed = record.watch.as_ref().filter(|old| old.digest != checked.digest || old.exit != checked.exit);
                if let Some(before) = changed {
                    if limit_reached(record, at).is_some() {
                        // Compare with the same baseline when the limit lifts.
                        hold_back(record, at, 1);
                    } else {
                        let output = |sample: &WatchOutput| Output { stdout: sample.stdout.as_bytes().to_vec(), exit: sample.exit };
                        let extra = message::Extra::Change { before: output(before), now: output(checked) };
                        record.start_text(RunCause::Change, at, None, extra);
                        record.watch = Some(checked.clone());
                    }
                } else { record.watch = Some(checked.clone()) }
            }
        }
        store::commit(port, &stored, vec![]).await?;
        drop(_changing);
        if stored.record.working() { self.work(id) }
        self.changed(port).await;
        Ok(())
    }
}
