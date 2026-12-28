//! Delivery and settlement are different work. Only a committed run can
//! reach the agent. On recovery the same entry point checks for a receipt
//! before touching a device. Any branch, the queue or a withdrawal proves
//! receipt. Only the turn on the selected path can supply the answer.
//!
//!   trigger -> registered input -> saved receipt -> saved turn -> end
//!                        |               ^
//!                        +-- same ID ----+
//!
//! A busy agent takes the message at its next boundary. Several runs can
//! share one turn; each is settled by its own input. An archived conversation
//! can owe a result without being eligible to start work.

use jush_agent_server::Wake;
use jush_backend_database::StorageError;
use jush_backend_database::schedules::{
    Body, Hold, Occurrence, RunCause, RunEnd, RunInput, StoredRun, StoredSchedule,
};
use jush_backend_database::tree::{self, InputResult};
use jush_backend_device_access::root_of;
use jush_backend_page_sync::Part;
use jush_shared_types::{
    NodeId, QueuedMessage, ScheduleId, ScheduleMark, SessionPhase, Timestamp, UserContentBlock,
};
use jush_web_api_protocol::devices::DeviceKind;
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use jush_web_api_protocol::schedules::{RunNote, RunState, Task, Timing, Trigger};

use super::hooks::Call;
use super::message;
use crate::shard::Shard;

/// A repeat's tasks; none for a single trigger.
pub(crate) fn tasks_of(trigger: &Trigger) -> Option<&[Task]> {
    match trigger {
        Trigger::Time {
            timing: Timing::Repeat { tasks, .. },
        } => Some(tasks),
        _ => None,
    }
}

/// A schedule hands off its inputs in order. A conversation settles runs
/// from any number of schedules sharing its turns.
#[derive(Clone, Hash, PartialEq, Eq)]
pub(super) enum Check {
    Finishes(ScheduleId),
    Inputs(ScheduleId),
    Results(ConversationId),
}

pub(super) enum Unrunnable {
    Gone,
    Offline { device: DeviceId, name: String },
}

impl Shard {
    /// Recheck placement and eligibility after the wait. The user may
    /// have moved or archived the conversation in the meantime.
    pub(super) async fn runnable_after_return(&self, schedule: &StoredSchedule) -> Result<(), Unrunnable> {
        let check = || self.retry_handoff("read schedule target", &schedule.id, || self.blocked(schedule));
        let mut blocked = check().await.unwrap_or(Some(Unrunnable::Gone));
        if let Some(Unrunnable::Offline { device, .. }) = &blocked
            && let Some(rest) = self.devices().reconnect_wait(device)
        {
            tokio::select! {
                _ = self.closed() => return Err(Unrunnable::Gone),
                _ = self.devices().returned(device, rest) => {}
            }
            blocked = check().await.unwrap_or(Some(Unrunnable::Gone));
        }
        match blocked {
            Some(why) => Err(why),
            None => Ok(()),
        }
    }

    async fn blocked(&self, schedule: &StoredSchedule) -> Result<Option<Unrunnable>, StorageError> {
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
        // A Cloud can wake on demand. Only a paired device needs a runner.
        if let Some(device) = device
            && let Some(record) = control.device(device.clone()).await?
            && record.kind == DeviceKind::User && !self.devices().connected(&device)
        {
            return Ok(Some(Unrunnable::Offline { device, name: record.name }));
        }
        Ok(None)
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
                for id in accepted { shard.check_runs(Check::Finishes(id)) }
            }
        });
    }

    pub(crate) async fn recover_runs(&self) {
        let control = &self.services().control;
        if let Some(ids) = self.retry_handoff("recover subscriptions", self.user(), || {
            control.schedules_with_finishes(self.user().clone())
        }).await {
            for id in ids { self.check_runs(Check::Finishes(id)) }
        }
        if let Some(ids) = self.retry_handoff("recover schedule inputs", self.user(), || {
            control.schedules_with_inputs(self.user().clone())
        }).await {
            for id in ids { self.check_runs(Check::Inputs(id)) }
        }
        if let Some(conversations) = self.retry_handoff("recover runs", self.user(), || {
            control.conversations_with_runs(self.user().clone())
        }).await {
            for conversation in conversations { self.follow_runs(&conversation) }
        }
    }

    async fn register_finishes(&self, id: &ScheduleId) {
        let control = &self.services().control;
        while let Some(Some((schedule, finish))) = self.retry_handoff("read subscription", id, || {
            control.next_finish(id.clone())
        }).await {
            self.retry_handoff("register subscription", id, || {
                self.register(&schedule, Occurrence::Finish(finish.clone()))
            }).await;
        }
    }

    /// The only handoff from a trigger. A manual caller needs the write's
    /// actual result. An automatic trigger can retry its observation.
    pub(super) async fn register(
        &self, schedule: &StoredSchedule, occurrence: Occurrence,
    ) -> Result<bool, StorageError> {
        let day = match &occurrence {
            Occurrence::Time { .. } | Occurrence::Now(_) | Occurrence::WatchError { .. } => None,
            Occurrence::Watch { output, .. } => super::schedule_day(schedule, output.checked_at),
            Occurrence::WatchLimit { at } | Occurrence::Calls { at, .. } => super::schedule_day(schedule, *at),
            Occurrence::Finish(finish) => super::schedule_day(schedule, finish.at),
        };
        let Some(runs) = self.services().control.register_runs(schedule, occurrence, day).await? else {
            return Ok(false);
        };
        self.mark(Part::Metadata(schedule.conversation.clone()));
        for run in &runs {
            tracing::info!(
                event = "schedule.fired", user = %self.user(), schedule = %schedule.id, run = %run.id,
                trigger = cause_name(run.cause), conversation = %schedule.conversation, "a schedule fired"
            );
        }
        if !runs.is_empty() { self.check_runs(Check::Inputs(schedule.id.clone())) }
        Ok(true)
    }

    /// The startup scan and a new registration can see the same work.
    /// Both ask the current reader to check again, even if its last read
    /// has already found nothing. No change carries a message of its own.
    fn check_runs(&self, check: Check) {
        if self.is_closing() || self.schedules().checks.borrow_mut().insert(check.clone(), true).is_some() { return }
        let shard = self.this();
        self.tasks().spawn_local(async move {
            let checks = &shard.schedules().checks;
            while !shard.is_closing() && checks.borrow()[&check] {
                checks.borrow_mut().insert(check.clone(), false);
                match &check {
                    Check::Finishes(schedule) => shard.register_finishes(schedule).await,
                    Check::Inputs(schedule) => shard.deliver_inputs(schedule).await,
                    Check::Results(conversation) => shard.settle_runs(conversation).await,
                }
            }
            checks.borrow_mut().remove(&check);
        });
    }

    async fn deliver_inputs(&self, id: &ScheduleId) {
        let control = &self.services().control;
        while let Some(Some((schedule, run, input))) = self.retry_handoff("read schedule input", id, || {
            control.next_run_input(id.clone())
        }).await {
            match self.deliver(&schedule, &run, input).await {
                Ok(false) => continue,
                Ok(true) => {
                    self.retry_handoff("acknowledge schedule input", &run.id, || {
                        control.acknowledge_run(&run)
                    }).await;
                    self.follow_runs(&schedule.conversation);
                }
                Err(end) => self.end_run(&run, &schedule.conversation, end).await,
            }
        }
    }

    /// A receipt takes precedence over a later pause, edit or offline
    /// device. None of those can take back work the session already owns.
    /// If the session closes before confirming the save, check the
    /// receipt again rather than acknowledging an input it may not hold.
    async fn deliver(&self, schedule: &StoredSchedule, run: &StoredRun, input: RunInput) -> Result<bool, RunEnd> {
        let conversation = &schedule.conversation;
        let turn = run.turn.as_ref().expect("a pending input has an ID");
        let received = self.retry_handoff("check schedule receipt", &run.id, || {
            let (root, turn) = (root_of(conversation), turn.clone());
            self.services().conversations.read(conversation, move |db| tree::received_schedule(db, &root, &turn))
        }).await;
        let Some(received) = received else { return Ok(false) };
        if received == Some(true) { return Ok(true) }
        let applies = |s: &StoredSchedule| run.cause == RunCause::Now || (s.on() && s.since == input.since);
        if !applies(schedule) { return Err(RunEnd::Skipped(None)) }
        if let Err(why) = self.runnable_after_return(schedule).await {
            let note = match why {
                Unrunnable::Gone => None,
                Unrunnable::Offline { name, .. } => Some(RunNote::Offline { device: name }),
            };
            return Err(RunEnd::Skipped(note));
        }
        let failed = |message| RunEnd::Failed(RunNote::TurnFailed { message, code: None });
        let control = &self.services().control;
        let root = root_of(conversation);
        self.mark(Part::Conversation(conversation.clone()));
        self.restore_for_work(conversation, "open schedule target").await.map_err(failed)?;
        let text = match input.body {
            Body::Text { text } => text,
            Body::Calls { prompt, zone } => {
                let Some(calls) = self.retry_handoff("read schedule calls", &run.id, || control.run_calls(run.id.clone())).await
                    else { return Ok(false) };
                if calls.is_empty() { return Err(RunEnd::Skipped(None)) }
                let calls: Vec<_> = calls.into_iter().map(Call::from).collect();
                let written = self.write_bodies(conversation, &root, &run.id, &calls).await.map_err(failed)?;
                message::text(&input.name, &zone, &prompt, run.cause, run.at, &message::Extra::Calls { calls, written })
            }
            Body::Finish { prompt, zone, source, end } => {
                let saved = self.retry_handoff("read subscription answer", &run.id, || {
                    let (root, id) = (root_of(&source), end.clone());
                    self.services().conversations.read(&source, move |db| tree::saved_turn(db, &root, &id))
                }).await;
                let Some(saved) = saved else { return Ok(false) };
                let Some(end) = saved.flatten() else { return Err(RunEnd::Skipped(None)) };
                let record = self.retry_handoff("read subscription source", &run.id, || control.conversation(source.clone())).await;
                let Some(record) = record else { return Ok(false) };
                let Some(record) = record else { return Err(RunEnd::Skipped(None)) };
                let mut finished = message::Finished { conversation: source, title: record.title, end };
                if let Some(answer) = finished.end.answer.take() {
                    let carried = self.carry_attachments_of_notice(&finished.conversation, conversation, answer).await;
                    finished.end.answer = Some(carried);
                }
                message::text(&input.name, &zone, &prompt, run.cause, run.at, &message::Extra::Done(finished))
            }
        };
        let message = QueuedMessage {
            comments: Vec::new(), id: turn.clone(), content: vec![UserContentBlock::Text { text }],
            schedule: Some(ScheduleMark {
                schedule_id: schedule.id.clone(), run_id: run.id.clone(), name: input.name, at: run.at, unread: input.unread,
            }),
        };
        let Some(stored) = self.retry_handoff("check schedule", &run.id, || control.schedule(schedule.id.clone())).await
            else { return Ok(false) };
        if !stored.as_ref().is_some_and(applies) { return Err(RunEnd::Skipped(None)) }
        let Some(sending) = self.use_trees() else { return Ok(false) };
        let tree = self.agent().tree(&root).ok_or_else(|| failed("the conversation's tree closed".to_owned()))?;
        self.agent().wake(&root, Wake::Message(message)).await.map_err(failed)?;
        drop(sending);
        let session = tree.root().session();
        Ok(self.save_session("save schedule input", &run.id, session).await.is_some())
    }

    /// Records the run's end, which woke `conversation`, and tells the
    /// pages; a once schedule whose time woke the conversation is deleted, and
    /// a URL's calls that came while it worked start the next run.
    async fn end_run(&self, run: &StoredRun, conversation: &ConversationId, end: RunEnd) {
        let schedule = &run.schedule;
        let id = &run.id;
        let saved = self.retry_handoff("end schedule run", id, || {
            self.services().control.end_schedule_run(run, end.clone())
        }).await;
        let Some(Some((state, deleted))) = saved else { return };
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
        if deleted { self.forget_schedule(schedule); }
        self.schedules_changed(conversation);
    }

    pub(crate) fn follow_runs(&self, conversation: &ConversationId) {
        self.check_runs(Check::Results(conversation.clone()));
    }

    async fn settle_runs(&self, conversation: &ConversationId) {
        if self.restart_resumes().contains(conversation) { return }
        let control = &self.services().control;
        let runs = self.retry_handoff("read runs", conversation, || control.running_runs_in(conversation.clone())).await;
        let Some(runs) = runs else { return };
        for run in runs {
            let Some(turn) = &run.turn else {
                // A run from an older backend, recorded before it chose the input.
                self.end_run(&run, conversation, RunEnd::Skipped(None)).await;
                continue;
            };
            let root = root_of(conversation);
            let node = run.agent.as_ref().unwrap_or(&root);
            // An opening tree is visible before the session gets its
            // queue back. Flushing then would overwrite the saved queue.
            let tree = self.agent().ready_tree(&root).await;
            if let Some(live) = tree.as_ref().and_then(|tree| tree.node(node))
                && live.session().phase() == SessionPhase::Idle
                && self.save_session("save schedule result", &run.id, live.session()).await.is_none()
            {
                return;
            }
            let result = self.retry_handoff("read schedule result", &run.id, || {
                let (node, turn) = (node.clone(), turn.clone());
                self.services().conversations.read(conversation, move |db| tree::scheduled_result(db, &node, &turn))
            }).await;
            let end = match result {
                None => return,
                Some(Some(InputResult::Pending)) if tree.is_some() => continue,
                Some(Some(InputResult::Pending)) => {
                    // A stop can commit just before a crash leaves the old
                    // queue on disk. A pause cannot take back a receipt.
                    let stored = self.retry_handoff("check pending target", &run.id, || control.schedule(run.schedule.clone())).await;
                    let Some(schedule) = stored.flatten() else { continue };
                    match schedule.hold {
                        Some(Hold::Stopped) => RunEnd::Skipped(None),
                        Some(Hold::Archived) => continue,
                        None => {
                            match self.restore_for_work(conversation, "open schedule target").await {
                                Ok(()) => self.follow_runs(conversation),
                                Err(error) => tracing::warn!(event = "schedule_run.conversation_open_failed", %conversation, %error),
                            }
                            continue;
                        }
                    }
                }
                Some(None | Some(InputResult::Missing)) => RunEnd::Skipped(None),
                Some(Some(InputResult::Ended(turn))) => RunEnd::Turn(turn),
            };
            self.end_run(&run, conversation, end).await;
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
