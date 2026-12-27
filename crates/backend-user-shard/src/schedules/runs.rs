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
//! - its message never reached the agent, as when the agent was stopped, or the
//!   user removed the message, while it waited.
//!
//! Otherwise its message wakes the schedule's agent (`AgentServer::wake`): a
//! turn that runs takes it at its next step, as it takes the composer's Steer;
//! an agent that ended goes on with it. The run records the agent its message
//! reached and ends with the turn the message started or joined there, read
//! from its saved path. A once schedule is deleted with it unless skipped.
//!
//! A subscription keeps an accepted occurrence until the input is saved:
//!
//!   source end -> pending finish -> running run -> saved input -> run end
//!                        |                              |
//!                        +------ same ID on retry ------+
//!
//! After a restart, a receipt on any branch rules out another delivery.
//! Only the current branch can supply the run's answer.

use std::rc::Rc;
use std::time::Instant;

use jush_agent_server::Wake;
use jush_backend_database::StorageError;
use jush_backend_database::schedules::{PendingFinish, RunCause, RunEnd, StoredRun, StoredSchedule, new_run_id};
use jush_backend_database::tree::{self, InputResult};
use jush_backend_device_access::root_of;
use jush_backend_page_sync::Part;
use jush_shared_types::{
    NodeId, QueuedMessage, ScheduleId, ScheduleMark, ScheduleRunId, SessionPhase, Timestamp, TurnId,
    UserContentBlock,
};
use jush_web_api_protocol::devices::DeviceKind;
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use jush_web_api_protocol::schedules::{RunNote, RunState, Task, Timing, Trigger};

use super::hooks::Call;
use super::message;
use crate::shard::Shard;

/// Ordinary triggers cannot fire a subscription. Only the accepted
/// occurrence supplies its run and the block to read on recovery.
pub(super) enum Fired {
    Time(Option<String>),
    Now(Option<String>),
    Change { before: message::Output, now: message::Output },
    Calls(Vec<Call>),
}

enum Payload {
    Trigger(Fired),
    Done(PendingFinish),
}

struct Start {
    schedule: StoredSchedule,
    run: StoredRun,
    runnable: Result<(), Unrunnable>,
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

/// Keep the input identity in the first write of the run. A second write
/// to assign one would leave a gap a crash could turn into a lost message.
fn new_run(
    schedule: &StoredSchedule, id: ScheduleRunId, cause: RunCause, at: Timestamp, task: Option<String>,
    runnable: &Result<(), Unrunnable>,
) -> StoredRun {
    let skipped = matches!(runnable, Err(Unrunnable::Gone | Unrunnable::Offline(_)));
    let turn = (!skipped).then(|| TurnId::try_from(id.as_str()).expect("a run ID is not empty"));
    StoredRun {
        id, schedule: schedule.id.clone(), cause, at, task,
        state: if skipped { RunState::Skipped } else { RunState::Running },
        note: match runnable {
            Err(Unrunnable::Offline(device)) => Some(RunNote::Offline { device: device.clone() }),
            _ => None,
        },
        line: None, turn, agent: None, notified: false,
    }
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
    /// (`crates/backend-runners/src/devices.rs`).
    Returning { device: DeviceId, rest: std::time::Duration },
}

impl Shard {
    /// Whether `schedule`'s conversation can run a run now, or why not: it
    /// is archived or gone, or its device is offline.
    async fn runnable(&self, schedule: &StoredSchedule, reconnect: Option<Instant>) -> Result<(), Unrunnable> {
        match self.retry_handoff("read schedule target", &schedule.id, || self.blocked(schedule, reconnect)).await {
            Some(None) => Ok(()),
            Some(Some(why)) => Err(why),
            None => Err(Unrunnable::Gone), // Closing: no new work.
        }
    }

    async fn blocked(&self, schedule: &StoredSchedule, reconnect: Option<Instant>) -> Result<Option<Unrunnable>, StorageError> {
        let control = &self.services().control;
        let Some(record) = control.conversation(schedule.conversation.clone()).await?
            .filter(|record| record.owner == *self.user() && !record.archived())
        else { return Ok(Some(Unrunnable::Gone)) };
        // The device its agent works on: a subagent's own device when it moved
        // to one, else the conversation's primary device (including a subagent
        // that only changed its directory on the primary device).
        let agent_device = self.agent_placement(schedule).await?
            .and_then(|placement| placement.device)
            .and_then(|device| DeviceId::try_from(device).ok());
        let device = match agent_device {
            Some(device) => Some(device),
            None => self.device_shard().resolve_target(&record).await?.device().cloned(),
        };
        if let Some(device) = device
            && let Some(name) = self.offline_device(&device).await?
        {
            // A crash cannot leave the shutdown's list of returning devices.
            // Give already accepted work the same chance to reach its runner.
            let grace = reconnect.and_then(|until| until.checked_duration_since(Instant::now()));
            return Ok(Some(match self.devices().returning(&device).or(grace) {
                Some(rest) => Unrunnable::Returning { device, rest },
                None => Unrunnable::Offline(name),
            }));
        }
        Ok(None)
    }

    /// Whether `schedule`'s conversation can run a run, as `runnable`
    /// answers, once a returning device is back or its wait is over.
    pub(crate) async fn runnable_after_return(&self, schedule: &StoredSchedule) -> Result<(), Unrunnable> {
        self.after_return(schedule, self.runnable(schedule, None).await).await
    }

    async fn after_return(&self, schedule: &StoredSchedule, status: Result<(), Unrunnable>) -> Result<(), Unrunnable> {
        match status {
            Err(Unrunnable::Returning { device, rest }) => {
                self.devices().returned(&device, rest).await;
                match self.runnable(schedule, None).await {
                    // The wait is over: the device is offline.
                    Err(Unrunnable::Returning { device, .. }) => Err(Unrunnable::Offline(
                        self.offline_device(&device).await.ok().flatten().unwrap_or_else(|| device.to_string()),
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
    async fn offline_device(&self, device: &DeviceId) -> Result<Option<String>, StorageError> {
        Ok(self.services().control.device(device.clone()).await?
            .filter(|record| record.kind == DeviceKind::User && !self.devices().connected(device))
            .map(|record| record.name))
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

    pub(crate) fn fire_done(&self, source: ConversationId, end: tree::EndedTurn, at: Timestamp) {
        let shard = self.this();
        self.tasks().spawn_local(async move {
            let control = &shard.services().control;
            let accepted = shard.retry_handoff("accept subscriptions", &source, || {
                control.accept_finishes(shard.user().clone(), source.clone(), &end, at)
            }).await;
            if let Some(accepted) = accepted {
                for finish in accepted { shard.queue_finish(finish, None) }
            }
        });
    }

    pub(crate) async fn recover_finishes(&self) {
        let control = &self.services().control;
        let pending = self.retry_handoff("recover subscriptions", self.user(), || control.pending_finishes(self.user().clone())).await;
        if let Some(pending) = pending {
            let until = Instant::now() + jush_backend_runners::devices::RETURN_GRACE;
            for finish in pending { self.queue_finish(finish, Some(until)) }
        }
    }

    fn queue_finish(&self, finish: PendingFinish, reconnect: Option<Instant>) {
        let Some(carried) = Carried::take(self.this(), finish.run.clone()) else { return };
        let shard = self.this();
        self.tasks().spawn_local(async move {
            let start = shard.retry_handoff("register subscription", &finish.run, || shard.start_finish(&finish, reconnect)).await;
            if let Some(start) = start.flatten() { shard.launch(start, Payload::Done(finish), carried) }
        });
    }

    async fn start_finish(
        &self, finish: &PendingFinish, reconnect: Option<Instant>,
    ) -> Result<Option<Start>, StorageError> {
        let control = &self.services().control;
        let Some(schedule) = control.schedule(finish.schedule.clone()).await? else { return Ok(None) };
        let conversation = &schedule.conversation;
        let recorded = control.schedule_run(finish.run.clone()).await?;
        if let Some(run) = &recorded {
            let node = root_of(conversation);
            let turn = run.turn.clone();
            let received = self.services().conversations.read(conversation, move |db| match turn {
                Some(turn) => tree::received_schedule(db, &node, &turn),
                None => Ok(false),
            }).await?.unwrap_or(false);
            if received || run.state != RunState::Running {
                control.forget_finish(finish.run.clone()).await?;
                self.follow_runs(conversation);
                return Ok(None);
            }
        }
        if !finish.applies(&schedule) {
            if let Some(run) = recorded {
                self.end_run(&run, conversation, RunEnd::Skipped(None)).await;
            } else {
                control.forget_finish(finish.run.clone()).await?;
            }
            return Ok(None);
        }
        let runnable = self.runnable(&schedule, reconnect).await;
        let run = match recorded {
            Some(run) => run,
            None => {
                let run = new_run(&schedule, finish.run.clone(), RunCause::Done, finish.at, None, &runnable);
                let day = super::schedule_day(&schedule, finish.at);
                if !control.register_finish(finish.clone(), run.clone(), day).await? {
                    self.mark(Part::Metadata(conversation.clone()));
                    return Ok(None);
                }
                self.fired(&schedule, &run);
                run
            }
        };
        Ok(Some(Start { schedule, run, runnable }))
    }

    /// Record a run before sending anything. While it is on its way, a
    /// status change must not mistake it for an unread message.
    pub(super) async fn fire(&self, schedule: &StoredSchedule, at: Timestamp, fired: Fired) {
        let id = new_run_id();
        let Some(carried) = Carried::take(self.this(), id.clone()) else { return };
        let runnable = self.runnable(schedule, None).await;
        let (cause, task) = match &fired {
            Fired::Time(task) => (RunCause::Time, task.clone()),
            Fired::Now(task) => (RunCause::Now, task.clone()),
            Fired::Change { .. } => (RunCause::Change, None),
            Fired::Calls(_) => (RunCause::Url, None),
        };
        let run = new_run(schedule, id, cause, at, task, &runnable);
        if let Err(error) = self.services().control.insert_schedule_run(run.clone()).await {
            tracing::error!(event = "schedule_run.start_failed", user = %self.user(), schedule = %schedule.id, run = %run.id, %error, "a run was not recorded, and did not start");
            return;
        }
        self.fired(schedule, &run);
        self.launch(Start { schedule: schedule.clone(), run, runnable }, Payload::Trigger(fired), carried);
    }

    fn fired(&self, schedule: &StoredSchedule, run: &StoredRun) {
        let skipped = run.state == RunState::Skipped;
        tracing::info!(
            event = "schedule.fired",
            user = %self.user(),
            schedule = %schedule.id,
            run = %run.id,
            trigger = cause_name(run.cause),
            conversation = %schedule.conversation,
            skipped_reason = skipped.then(|| run.note.as_ref().map_or("gone", note_name)),
            "a schedule fired"
        );
        self.mark(Part::Metadata(schedule.conversation.clone()));
    }

    fn launch(&self, start: Start, payload: Payload, carried: Carried) {
        let Start { schedule, run, runnable } = start;
        if run.state != RunState::Running { return }
        let shard = self.this();
        self.tasks().spawn_local(async move {
            // A returning device is waited for in this task, the run
            // recorded already, so the scheduler goes on and never starts it
            // twice; still away after the wait, it is skipped.
            let runnable = tokio::select! {
                _ = shard.closed() => return,
                result = shard.after_return(&schedule, runnable) => result,
            };
            if let Err(unrunnable) = runnable {
                let note = match unrunnable {
                    Unrunnable::Gone => None,
                    Unrunnable::Offline(device) => Some(RunNote::Offline { device }),
                    Unrunnable::Returning { device, .. } => Some(RunNote::Offline { device: device.to_string() }),
                };
                shard.end_run(&run, &schedule.conversation, RunEnd::Skipped(note)).await;
                return;
            }
            if let Err(message) = shard.carry(&schedule, &run, payload).await {
                let end = RunEnd::Failed(RunNote::TurnFailed { message, code: None });
                shard.end_run(&run, &schedule.conversation, end).await;
            }
            // A fast answer may have ended before the input save returned.
            drop(carried);
            shard.follow_runs(&schedule.conversation);
        });
    }

    /// Starts the run's turn: writes a URL's bodies into the conversation's
    /// scratch directory, and wakes the schedule's agent with the message,
    /// which joins the turn it runs.
    ///
    /// The run is skipped when its schedule was paused, held back, given
    /// another trigger or deleted before its message went. One that someone
    /// asked for goes on all the same.
    async fn carry(&self, schedule: &StoredSchedule, run: &StoredRun, payload: Payload) -> Result<(), String> {
        let control = &self.services().control;
        let conversation = schedule.conversation.clone();
        let turn = run.turn.as_ref().expect("a running schedule has an input");
        self.mark(Part::Conversation(conversation.clone()));
        self.restore_for_work(&conversation, "open schedule target").await?;
        let root = root_of(&conversation);
        let prompt = message::prompt_of(schedule, run.task.as_deref());
        let extra = match payload {
            Payload::Trigger(Fired::Time(_) | Fired::Now(_)) => message::Extra::None,
            Payload::Trigger(Fired::Change { before, now }) => message::Extra::Change { before, now },
            Payload::Trigger(Fired::Calls(calls)) => {
                let written = self.write_bodies(&conversation, &root, &run.id, &calls).await?;
                message::Extra::Calls { calls, written }
            }
            Payload::Done(finish) => {
                let saved = self.retry_handoff("read subscription answer", &run.id, || {
                    let (root, id) = (root_of(&finish.source), finish.end.clone());
                    self.services().conversations.read(&finish.source, move |db| tree::saved_turn(db, &root, &id))
                }).await;
                let Some(saved) = saved else { return Ok(()) };
                let Some(end) = saved.flatten() else {
                    self.end_run(run, &conversation, RunEnd::Skipped(None)).await;
                    return Ok(());
                };
                let source = self.retry_handoff("read subscription source", &run.id, || control.conversation(finish.source.clone())).await;
                let Some(source) = source else { return Ok(()) };
                let Some(source) = source else {
                    self.end_run(run, &conversation, RunEnd::Skipped(None)).await;
                    return Ok(());
                };
                let mut finished = message::Finished { conversation: finish.source, title: source.title, end };
                // The answer alone: the prompt names this conversation's own.
                if let Some(answer) = finished.end.answer.take() {
                    let carried = self.carry_attachments_of_notice(&finished.conversation, &conversation, answer).await;
                    finished.end.answer = Some(carried);
                }
                message::Extra::Done(finished)
            }
        };
        let text = message::text(schedule, prompt, run.cause, run.at, &extra);
        let message = QueuedMessage {
            comments: Vec::new(),
            id: turn.clone(),
            content: vec![UserContentBlock::Text { text }],
            schedule: Some(ScheduleMark {
                schedule_id: schedule.id.clone(),
                run_id: run.id.clone(),
                name: schedule.name.clone(),
                at: run.at,
                unread: schedule.unread,
            }),
        };
        // Each of those sets anew from when it counts.
        let Some(stored) = self.retry_handoff("check schedule", &run.id, || control.schedule(schedule.id.clone())).await else {
            return Ok(());
        };
        let stands = stored.is_some_and(|stored| stored.on() && stored.since == schedule.since);
        if run.cause != RunCause::Now && !stands {
            self.end_run(run, &conversation, RunEnd::Skipped(None)).await;
            return Ok(());
        }
        let tree = self.agent().tree(&root).ok_or("the conversation's tree closed")?;
        self.agent().wake(&root, Wake::Message(message)).await?;
        let session = tree.root().session();
        if self.retry_handoff("save schedule input", &run.id, || session.flush()).await.is_some()
            && run.cause == RunCause::Done
        {
            self.retry_handoff("acknowledge subscription", &run.id, || control.forget_finish(run.id.clone())).await;
        }
        Ok(())
    }

    /// Records the run's end, which woke `conversation`, and tells the
    /// pages; a once schedule whose time woke the conversation is deleted, and
    /// a URL's calls that came while it worked start the next run.
    async fn end_run(&self, run: &StoredRun, conversation: &ConversationId, end: RunEnd) {
        let schedule = &run.schedule;
        let id = &run.id;
        let saved = self.retry_handoff("end schedule run", id, || {
            self.services().control.end_schedule_run(id.clone(), end.clone())
        }).await;
        let Some(Some(state)) = saved else { return };
        // A schedule that fires once is spent when its time's message reached
        // the conversation. One the agent ran now still has its time ahead,
        // and one whose run was skipped or failed before its message went
        // stays, and its menu row says why.
        let spent = run.cause == RunCause::Time && run.turn.is_some() && state != RunState::Skipped;
        let ms = u64::try_from(self.services().control.now().as_millisecond() - run.at.as_millisecond()).unwrap_or(0);
        let outcome = match state {
            RunState::Running => unreachable!("an end is terminal"),
            RunState::Done => "done",
            RunState::Notified => "notified",
            RunState::Skipped => "skipped",
            RunState::Failed => "failed",
        };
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
            self.delete_spent_once(conversation, schedule).await;
        }
        self.schedules_changed(conversation);
        self.run_ended(schedule).await;
    }

    /// Deletes the schedule `id` of `conversation` when it fires once.
    async fn delete_spent_once(&self, conversation: &ConversationId, id: &ScheduleId) {
        let spent = match self.stored_schedule(conversation, id).await {
            Ok(schedule) => matches!(schedule.trigger, Trigger::Time { timing: Timing::Once { .. } }),
            Err(_) => false,
        };
        if spent && let Err(error) = self.delete_schedule(conversation, id).await {
            tracing::warn!(event = "schedule.once_not_deleted", %conversation, schedule = %id, %error, "a spent once schedule stays");
        }
    }

    /// A change asks for a check. If it comes during a read, check again
    /// before releasing the conversation. It cannot itself finish a run.
    pub(crate) fn follow_runs(&self, conversation: &ConversationId) {
        if self.is_closing() || self.schedules().settling.borrow_mut().insert(conversation.clone(), true).is_some() { return }
        let shard = self.this();
        let conversation = conversation.clone();
        self.tasks().spawn_local(async move {
            let checks = &shard.schedules().settling;
            while !shard.is_closing() && checks.borrow()[&conversation] {
                checks.borrow_mut().insert(conversation.clone(), false);
                shard.settle_runs(&conversation).await;
            }
            checks.borrow_mut().remove(&conversation);
        });
    }

    async fn settle_runs(&self, conversation: &ConversationId) {
        if self.restart_resumes().contains(conversation) { return }
        let control = &self.services().control;
        let runs = self.retry_handoff("read runs", conversation, || control.running_runs_in(conversation.clone())).await;
        let Some(runs) = runs else { return };
        for run in runs {
            if self.schedules().carried.borrow().contains(&run.id) { continue }
            let Some(turn) = &run.turn else {
                // A run from an older backend, recorded before it chose the input.
                self.end_run(&run, conversation, RunEnd::Skipped(None)).await;
                continue;
            };
            let root = root_of(conversation);
            let node = run.agent.as_ref().unwrap_or(&root);
            // An opening tree is visible before the session gets its
            // queue back. Flushing then would overwrite the saved queue.
            if let Some(tree) = self.agent().ready_tree(&root).await
                && let Some(live) = tree.node(node)
                && live.session().phase() == SessionPhase::Idle
            {
                self.retry_handoff("save schedule result", &run.id, || live.session().flush()).await;
            }
            let result = self.retry_handoff("read schedule result", &run.id, || {
                let (node, turn) = (node.clone(), turn.clone());
                self.services().conversations.read(conversation, move |db| tree::scheduled_result(db, &node, &turn))
            }).await;
            let end = match result {
                None | Some(Some(InputResult::Pending)) => continue,
                Some(None | Some(InputResult::Missing)) => RunEnd::Skipped(None),
                Some(Some(InputResult::Ended(turn))) => RunEnd::Turn(turn),
            };
            self.end_run(&run, conversation, end).await;
        }
    }

    /// Open the conversations that still owe a run an outcome. A saved
    /// input may still be queued, or a graceful restart may resume its turn.
    pub(crate) async fn settle_left_runs(&self) {
        let control = &self.services().control;
        let conversations = self.retry_handoff("recover runs", self.user(), || control.conversations_with_runs(self.user().clone())).await;
        let Some(conversations) = conversations else { return };
        // One unavailable store must not keep unrelated schedules from firing.
        for conversation in conversations {
            let shard = self.this();
            self.tasks().spawn_local(async move {
                if let Err(error) = shard.restore_for_work(&conversation, "open schedule target").await {
                    tracing::warn!(event = "schedule_run.conversation_open_failed", %conversation, %error, "a run's conversation did not open");
                    return;
                }
                shard.follow_runs(&conversation);
            });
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
    }
}

/// Why a run was skipped, as the log names it.
fn note_name(note: &RunNote) -> &'static str {
    match note {
        RunNote::Offline { .. } => "offline",
        _ => "other",
    }
}

/// A run in the shard's `Schedules::carried` while it lives.
struct Carried {
    shard: Rc<Shard>,
    run: ScheduleRunId,
}

impl Carried {
    fn take(shard: Rc<Shard>, run: ScheduleRunId) -> Option<Self> {
        if !shard.schedules().carried.borrow_mut().insert(run.clone()) { return None }
        Some(Self { shard, run })
    }
}

impl Drop for Carried {
    fn drop(&mut self) {
        self.shard.schedules().carried.borrow_mut().remove(&self.run);
    }
}
