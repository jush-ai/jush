//! One run of a schedule.
//!
//! A run is recorded as it fires, before anything else, so it never starts
//! twice.
//!
//! It is skipped when:
//!
//! - its conversation's device is offline, after the restart hold for one the
//!   backend's own restart disconnected;
//! - its conversation is gone or archived;
//! - its message left the queue without running, as when the user took it
//!   out.
//!
//! Otherwise its message wakes the schedule's agent (`AgentServer::wake`):
//! queued behind a turn that runs, or, when the schedule steers, sent into it
//! as the composer's Steer sends a queued message; an agent that ended goes
//! on with it. The run records the agent its message reached and ends with
//! the turn the message started there, as the conversation answers where
//! that agent's turn stands (`Core::agent_turn`), and a once schedule, or one
//! whose end it told, is deleted with it once its message reached the
//! conversation.

use jush_agent_server::Wake;
use jush_core_store::schedules::{StoredRun, StoredSchedule};
use jush_core_store::tree::TurnState;
use jush_core_device_access::root_of;
use jush_core_sync::Part;
use jush_shared_types::{
    Block, NodeId, QueuedMessage, ScheduleId, ScheduleMark, ScheduleRunId, Timestamp, TurnId, UserContentBlock,
};
use jush_web_api_protocol::devices::DeviceKind;
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use jush_web_api_protocol::schedules::{IfBusy, RunCause, RunNote, RunState, Task, Timing, Trigger};

use super::hooks::Call;
use super::message;
use crate::Core;

/// What fired a run, with what its message carries of it.
pub(crate) struct Fired {
    pub cause: RunCause,
    /// When the trigger fired: a time of the schedule, or now.
    pub at: Timestamp,
    /// The repeat's task it runs; none for a single trigger.
    pub task: Option<String>,
    pub payload: Payload,
}

pub(crate) enum Payload {
    None,
    /// A change watch's output before and now, each cut to its last 16 KB.
    Change { before: message::Output, now: message::Output },
    /// A URL's calls, oldest first.
    Calls(Vec<Call>),
    /// Another conversation's last turn, which ended as it finished.
    Done(message::Finished),
    /// Its end: how many runs woke the conversation, when the last fired,
    /// and its trigger in words.
    End { woke: u32, last: Option<Timestamp>, trigger: String },
}

impl Fired {
    pub(crate) fn time(at: Timestamp, task: Option<String>) -> Self {
        Self {
            cause: RunCause::Time,
            at,
            task,
            payload: Payload::None,
        }
    }
}

/// A repeat's tasks; none for a single trigger.
pub(crate) fn tasks_of(trigger: &Trigger) -> Option<&[Task]> {
    match trigger {
        Trigger::Time {
            timing: Timing::Repeat { tasks, .. },
        } => Some(tasks),
        _ => None,
    }
}

/// What a trigger's runs are fired by.
pub(crate) fn cause_of(trigger: &Trigger) -> RunCause {
    match trigger {
        Trigger::Time { .. } => RunCause::Time,
        Trigger::Change { .. } => RunCause::Change,
        Trigger::Url {} => RunCause::Url,
        Trigger::Done { .. } => RunCause::Done,
    }
}

fn new_run_id() -> ScheduleRunId {
    ScheduleRunId::try_from(uuid::Uuid::new_v4().to_string()).expect("a UUID is not empty")
}

/// A run skipped as it fired, for `note`.
pub(crate) fn skipped(schedule: &StoredSchedule, cause: RunCause, at: Timestamp, note: RunNote) -> StoredRun {
    StoredRun {
        id: new_run_id(),
        schedule: schedule.id.clone(),
        cause,
        at,
        task: None,
        state: RunState::Skipped,
        note: Some(note),
        line: None,
        turn: None,
        agent: None,
        notified: false,
    }
}

/// Why a conversation cannot run a run now.
pub(crate) enum Unrunnable {
    /// The conversation is gone or archived.
    Gone,
    Offline(String),
    /// A paired device whose runner is given the rest of its wait to come
    /// back, after its connection dropped or the backend restarted
    /// (`crates/core-devices/src/devices.rs`).
    Returning { device: DeviceId, rest: std::time::Duration },
}

impl Core {
    /// Whether `schedule`'s conversation can run a run now, or why not: it
    /// is archived or gone, or its device is offline.
    pub(crate) async fn runnable(&self, schedule: &StoredSchedule) -> Result<(), Unrunnable> {
        let store = self.store();
        let record = match store.conversation(schedule.conversation.clone()).await {
            Ok(Some(record)) if !record.archived() => record,
            _ => return Err(Unrunnable::Gone),
        };
        // The device its agent works on: a subagent's own device when it moved
        // to one, else the conversation's primary device (including a subagent
        // that only changed its directory on the primary device).
        let agent_device = self
            .agent_placement(schedule)
            .await
            .ok()
            .flatten()
            .and_then(|placement| placement.device)
            .and_then(|device| DeviceId::try_from(device).ok());
        let device = match agent_device {
            Some(device) => Some(device),
            None => self
                .device_core()
                .resolve_target(&record)
                .await
                .ok()
                .and_then(|target| target.device().cloned()),
        };
        if let Some(device) = device
            && let Some(name) = self.offline_device(&device).await
        {
            return Err(match self.devices().returning(&device) {
                Some(rest) => Unrunnable::Returning { device, rest },
                None => Unrunnable::Offline(name),
            });
        }
        Ok(())
    }

    /// Whether `schedule`'s conversation can run a run, as `runnable`
    /// answers, once a returning device is back or its wait is over.
    pub(crate) async fn runnable_after_return(&self, schedule: &StoredSchedule) -> Result<(), Unrunnable> {
        match self.runnable(schedule).await {
            Err(Unrunnable::Returning { device, rest }) => {
                self.devices().returned(&device, rest).await;
                match self.runnable(schedule).await {
                    // The wait is over: the device is offline.
                    Err(Unrunnable::Returning { device, .. }) => Err(Unrunnable::Offline(
                        self.offline_device(&device).await.unwrap_or_else(|| device.to_string()),
                    )),
                    other => other,
                }
            }
            other => other,
        }
    }

    /// The name of `device` when it is a paired device without a live
    /// runner; none for one that is online and for the Cloud, which a run
    /// wakes.
    pub(crate) async fn offline_device(&self, device: &DeviceId) -> Option<String> {
        let record = self.store().device(device.clone()).await.ok().flatten()?;
        (record.kind == DeviceKind::User && !self.devices().connected(device)).then_some(record.name)
    }

    /// The schedule's run whose message the conversation's agent `node` works
    /// for, with when it came: its own, or else the main agent's.
    ///
    /// A run covers every turn of the agent it woke from that message until
    /// that agent is written to again, whatever the run's state; the main
    /// agent's covers the subagents it starts meanwhile. None while no such
    /// message is the latest, or for a conversation no tree holds.
    pub(crate) fn schedule_input(&self, conversation: &ConversationId, node: &NodeId) -> Option<(ScheduleMark, Timestamp)> {
        let root = root_of(conversation);
        let input = |node: &NodeId| self.agent().node(&root, node)?.session().schedule_input();
        input(node).or_else(|| input(&root))
    }

    /// Fires a run of `schedule`: records it, skipped when its conversation
    /// cannot run it, and otherwise carries it in a task of its own. Answers
    /// the run as it was recorded; none when it could not be, and it did not
    /// start.
    pub(crate) async fn fire(&self, schedule: &StoredSchedule, fired: Fired) -> Option<StoredRun> {
        let store = self.store();
        let runnable = self.runnable(schedule).await;
        let skipped = matches!(runnable, Err(Unrunnable::Gone | Unrunnable::Offline(_)));
        let note = match &runnable {
            Err(Unrunnable::Offline(device)) => Some(RunNote::Offline { device: device.clone() }),
            _ => None,
        };
        let mut run = StoredRun {
            id: new_run_id(),
            schedule: schedule.id.clone(),
            cause: fired.cause,
            at: fired.at,
            task: fired.task.clone(),
            state: if skipped { RunState::Skipped } else { RunState::Running },
            note,
            line: None,
            turn: None,
            agent: None,
            notified: false,
        };
        if let Err(error) = store.insert_schedule_run(run.clone()).await {
            tracing::error!(event = "schedule_run.start_failed", user = %self.user(), schedule = %schedule.id, run = %run.id, %error, "a run was not recorded, and did not start");
            return None;
        }
        let recorded = run.clone();
        tracing::info!(
            event = "schedule.fired",
            user = %self.user(),
            schedule = %schedule.id,
            run = %run.id,
            trigger = cause_name(fired.cause),
            conversation = %schedule.conversation,
            skipped_reason = skipped.then(|| run.note.as_ref().map_or("gone", note_name)),
            "a schedule fired"
        );
        self.mark(Part::Conversation(schedule.conversation.clone()));
        if skipped {
            return Some(recorded);
        }
        let core = self.this();
        let schedule = schedule.clone();
        self.tasks().spawn_local(async move {
            // A returning device is waited for in this task, the run
            // recorded already, so the scheduler goes on and never starts it
            // twice; still away after the wait, it is skipped.
            let runnable = match runnable {
                Err(Unrunnable::Returning { .. }) => core.runnable_after_return(&schedule).await,
                runnable => runnable,
            };
            if let Err(unrunnable) = runnable {
                run.state = RunState::Skipped;
                run.note = match unrunnable {
                    Unrunnable::Gone => None,
                    Unrunnable::Offline(device) => Some(RunNote::Offline { device }),
                    Unrunnable::Returning { device, .. } => Some(RunNote::Offline { device: device.to_string() }),
                };
                core.end_run(run, &schedule.conversation).await;
                return;
            }
            // Held until a failed carry is recorded too, which a settle
            // would otherwise take for a message that left the queue.
            let _carrying = core.schedules().carrying(&run.id);
            if let Err(message) = core.carry(&schedule, &mut run, fired).await {
                run.state = RunState::Failed;
                run.note = Some(RunNote::TurnFailed { message, code: None });
                // Its message never went, so it started no turn: a schedule
                // it would have spent stays, its menu row saying why.
                run.turn = None;
                core.end_run(run, &schedule.conversation).await;
            }
        });
        Some(recorded)
    }

    /// Starts the run's turn: writes a URL's bodies into the conversation's
    /// scratch directory, and wakes the schedule's agent with the message,
    /// which waits in its queue behind a turn that runs.
    async fn carry(&self, schedule: &StoredSchedule, run: &mut StoredRun, fired: Fired) -> Result<(), String> {
        let store = self.store();
        let conversation = schedule.conversation.clone();
        let turn = TurnId::try_from(uuid::Uuid::new_v4().to_string()).expect("a UUID is not empty");
        run.turn = Some(turn.clone());
        store.update_schedule_run(run.clone()).await.map_err(|error| error.to_string())?;
        self.mark(Part::Conversation(conversation.clone()));
        self.restore_tree(&conversation).await?;
        let root = root_of(&conversation);
        let agent = schedule.agent.clone().unwrap_or_else(|| root.clone());
        let prompt = message::prompt_of(schedule, fired.task.as_deref());
        let text = match fired.payload {
            Payload::None => message::text(schedule, prompt, fired.cause, fired.at, &message::Extra::None),
            Payload::Change { before, now } => message::text(
                schedule,
                prompt,
                fired.cause,
                fired.at,
                &message::Extra::Change { before, now },
            ),
            Payload::Calls(calls) => {
                let recipient = self.agent().wake_recipient(&root, &agent).await?;
                let written = self.write_bodies(&conversation, &recipient, &run.id, &calls).await?;
                message::text(schedule, prompt, fired.cause, fired.at, &message::Extra::Calls { calls, written })
            }
            Payload::Done(finished) => {
                message::text(schedule, prompt, fired.cause, fired.at, &message::Extra::Done(finished))
            }
            Payload::End { woke, last, trigger } => message::text(
                schedule,
                prompt,
                fired.cause,
                fired.at,
                &message::Extra::End { woke, last, trigger },
            ),
        };
        let message = QueuedMessage {
            comments: Vec::new(),
            id: turn.clone(),
            content: vec![UserContentBlock::Text { text }],
            schedule: Some(ScheduleMark {
                schedule_id: schedule.id.clone(),
                run_id: run.id.clone(),
                name: schedule.name.clone(),
                at: fired.at,
            }),
            // A run of a schedule an agent made continues the work the turn
            // that made it did; one of a program's, or of one made before
            // that work was kept, opens an assignment of its own id, which
            // the run names.
            labels: schedule.created_for.labels.clone(),
            assignment_id: Some(schedule.created_for.assignment_id.clone().unwrap_or_else(|| turn.clone())),
        };
        let wake = Wake::Queued {
            message,
            steer: schedule.if_busy == IfBusy::Steer,
        };
        let took = self.agent().wake(&root, &agent, wake).await?;
        // Named once the agent holds the message: a settle before reads the
        // main agent, which does not hold it, and waits, where an ended
        // subagent the wake was about to reopen would end the run.
        if took != root {
            run.agent = Some(took);
            store.update_schedule_run(run.clone()).await.map_err(|error| error.to_string())?;
            // Its turn may have ended before the run named it.
            self.follow_runs(&conversation);
        }
        Ok(())
    }

    /// Records the run's end, which woke `conversation`, and tells the
    /// pages; a once schedule whose time woke the conversation is deleted, as
    /// is one whose end did, and a URL's calls that came while it worked
    /// start the next run.
    pub(crate) async fn end_run(&self, run: StoredRun, conversation: &ConversationId) {
        let schedule = run.schedule.clone();
        let id = run.id.clone();
        let cause = run.cause;
        // A schedule that fires once is spent when its time's message reached
        // the conversation, and one that ended when its end's did. One the
        // agent ran now still has its time ahead, and one whose run was
        // skipped or failed before its message went stays, and its menu row
        // says why.
        let spent = matches!(cause, RunCause::Time | RunCause::End) && run.turn.is_some();
        let ms = u64::try_from(self.store().now().as_millisecond() - run.at.as_millisecond()).unwrap_or(0);
        let outcome = match run.state {
            RunState::Running => "running",
            RunState::Done => "done",
            RunState::Notified => "notified",
            RunState::Skipped => "skipped",
            RunState::Failed => "failed",
        };
        if let Err(error) = self.store().update_schedule_run(run).await {
            tracing::warn!(event = "schedule_run.end_record_failed", %schedule, run = %id, %error, "a run's end was not recorded");
        }
        tracing::info!(
            event = "schedule_run.ended",
            user = %self.user(),
            %schedule,
            run = %id,
            %conversation,
            outcome,
            ms,
            "a schedule's run ended"
        );
        if spent {
            self.delete_spent(conversation, &schedule, cause).await;
        }
        self.schedules_changed(conversation);
        self.run_ended(&schedule).await;
    }

    /// Deletes the schedule `id` of `conversation`, whose run of `cause`
    /// woke it, when that spent it: a time of a once schedule, or its end,
    /// unless a new end was set since, which a run of its end has not told
    /// yet, even one that came already.
    async fn delete_spent(&self, conversation: &ConversationId, id: &ScheduleId, cause: RunCause) {
        let spent = match self.stored_schedule(conversation, id).await {
            Ok(schedule) => match cause {
                RunCause::End => schedule.ended,
                _ => matches!(schedule.trigger, Trigger::Time { timing: Timing::Once { .. } }),
            },
            Err(_) => false,
        };
        if spent && let Err(error) = self.delete_schedule(conversation, id).await {
            tracing::warn!(event = "schedule.spent_not_deleted", %conversation, schedule = %id, %error, "a spent schedule stays");
        }
    }

    /// The conversation's tree started or stopped working, or closed: each
    /// running run whose message went there ends once the turn it started
    /// has ended, or once the message left the queue without running.
    pub(crate) fn follow_runs(&self, conversation: &ConversationId) {
        let core = self.this();
        let conversation = conversation.clone();
        self.tasks().spawn_local(async move {
            core.settle_runs(&conversation).await;
        });
    }

    async fn settle_runs(&self, conversation: &ConversationId) {
        let runs = match self.store().running_runs_in(conversation.clone()).await {
            Ok(runs) => runs,
            Err(error) => {
                tracing::warn!(event = "schedule_runs.read_failed", %conversation, %error, "the running runs were not read");
                return;
            }
        };
        for mut run in runs {
            let Some(turn) = run.turn.clone() else {
                continue;
            };
            // A run whose message is on its way has no turn to read yet,
            // which would read as a message that left the queue.
            if self.schedules().carries(&run.id) {
                continue;
            }
            match self.agent_turn(conversation, run.agent.as_ref(), &turn).await {
                Ok(Some(TurnState::Queued | TurnState::Running)) => continue,
                // Its message left the queue without running.
                Ok(None) => run.state = RunState::Skipped,
                Ok(Some(TurnState::Ended { end: Block::Error(error), .. })) => {
                    run.state = RunState::Failed;
                    run.note = Some(RunNote::TurnFailed { message: error.message, code: error.code });
                }
                // A run whose agent ran `jush notify send` is Notified; a
                // stopped one tells what it wrote before the Stop.
                Ok(Some(TurnState::Ended { answer, .. })) => {
                    run.state = if run.notified { RunState::Notified } else { RunState::Done };
                    run.line = answer.map(|answer| {
                        answer.chars().take(jush_web_api_protocol::push::ANSWER_START_CHARS).collect()
                    });
                }
                Err(error) => {
                    // The run stays running; the next settle of the
                    // conversation reads it again.
                    tracing::warn!(event = "schedule_run.turn_read_failed", %conversation, run = %run.id, %error, "a run's turn was not read");
                    continue;
                }
            }
            self.end_run(run, conversation).await;
        }
    }

    /// The runs a run of the backend before left running: each whose
    /// conversation no tree holds now ends as its checkpoint says; the
    /// others end with their turns.
    pub(crate) async fn settle_left_runs(&self) {
        let runs = match self.store().running_runs().await {
            Ok(runs) => runs,
            Err(error) => {
                tracing::warn!(event = "schedule_runs.left_read_failed", user = %self.user(), %error, "the runs left running were not read");
                return;
            }
        };
        let conversations: std::collections::BTreeSet<ConversationId> =
            runs.into_iter().map(|(_, conversation)| conversation).collect();
        for conversation in conversations {
            // A turn the shutdown interrupted resumes, which ends it; a run
            // whose message the stop lost is skipped.
            if let Err(error) = self.restore_tree(&conversation).await {
                tracing::warn!(event = "schedule_run.conversation_open_failed", %conversation, %error, "a run's conversation did not open");
                continue;
            }
            self.settle_runs(&conversation).await;
        }
    }
}

/// What started a run, as the log names it.
fn cause_name(cause: RunCause) -> &'static str {
    match cause {
        RunCause::Time => "time",
        RunCause::Change => "watch",
        RunCause::Url => "url",
        RunCause::Done => "when-done",
        RunCause::Now => "now",
        RunCause::End => "end",
    }
}

/// Why a run was skipped, as the log names it.
fn note_name(note: &RunNote) -> &'static str {
    match note {
        RunNote::Offline { .. } => "offline",
        _ => "other",
    }
}
