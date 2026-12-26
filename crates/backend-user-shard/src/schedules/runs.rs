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
//! from that agent's session, or from its transcript once it has ended; a once
//! schedule is deleted with it, unless it was skipped.

use std::rc::Rc;

use jush_agent_server::Wake;
use jush_backend_database::schedules::{RunCause, StoredRun, StoredSchedule};
use jush_backend_database::tree;
use jush_backend_device_access::root_of;
use jush_backend_page_sync::Part;
use jush_shared_types::{
    Block, BlockId, NodeId, QueuedMessage, ScheduleId, ScheduleMark, ScheduleRunId, SessionPhase, Timestamp, TurnId,
    UserContentBlock,
};
use jush_web_api_protocol::devices::DeviceKind;
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use jush_web_api_protocol::schedules::{RunNote, RunState, Task, Timing, Trigger};

use super::hooks::Call;
use super::message;
use crate::shard::Shard;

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
    /// (`crates/backend-runners/src/devices.rs`).
    Returning { device: DeviceId, rest: std::time::Duration },
}

impl Shard {
    /// Whether `schedule`'s conversation can run a run now, or why not: it
    /// is archived or gone, or its device is offline.
    pub(crate) async fn runnable(&self, schedule: &StoredSchedule) -> Result<(), Unrunnable> {
        let control = &self.services().control;
        let record = match control.conversation(schedule.conversation.clone()).await {
            Ok(Some(record)) if record.owner == *self.user() && !record.archived() => record,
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
                .device_shard()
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
        let record = self.services().control.device(device.clone()).await.ok().flatten()?;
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
    /// cannot run it, and otherwise carries it in a task of its own.
    pub(crate) async fn fire(&self, schedule: &StoredSchedule, fired: Fired) {
        let control = &self.services().control;
        let id = new_run_id();
        // Before the run is recorded, so no settlement takes it for one that a
        // backend before left.
        let carried = Carried::new(self.this(), id.clone());
        let runnable = self.runnable(schedule).await;
        let skipped = matches!(runnable, Err(Unrunnable::Gone | Unrunnable::Offline(_)));
        let note = match &runnable {
            Err(Unrunnable::Offline(device)) => Some(RunNote::Offline { device: device.clone() }),
            _ => None,
        };
        let mut run = StoredRun {
            id,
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
        if let Err(error) = control.insert_schedule_run(run.clone()).await {
            tracing::error!(event = "schedule_run.start_failed", user = %self.user(), schedule = %schedule.id, run = %run.id, %error, "a run was not recorded, and did not start");
            return;
        }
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
        self.mark(Part::Metadata(schedule.conversation.clone()));
        if skipped {
            return;
        }
        let shard = self.this();
        let schedule = schedule.clone();
        self.tasks().spawn_local(async move {
            let _carried = carried;
            // A returning device is waited for in this task, the run
            // recorded already, so the scheduler goes on and never starts it
            // twice; still away after the wait, it is skipped.
            let runnable = match runnable {
                Err(Unrunnable::Returning { .. }) => shard.runnable_after_return(&schedule).await,
                runnable => runnable,
            };
            if let Err(unrunnable) = runnable {
                run.state = RunState::Skipped;
                run.note = match unrunnable {
                    Unrunnable::Gone => None,
                    Unrunnable::Offline(device) => Some(RunNote::Offline { device }),
                    Unrunnable::Returning { device, .. } => Some(RunNote::Offline { device: device.to_string() }),
                };
                shard.end_run(run, &schedule.conversation).await;
                return;
            }
            if let Err(message) = shard.carry(&schedule, &mut run, fired).await {
                run.state = RunState::Failed;
                run.note = Some(RunNote::TurnFailed { message, code: None });
                shard.end_run(run, &schedule.conversation).await;
            }
        });
    }

    /// Starts the run's turn: writes a URL's bodies into the conversation's
    /// scratch directory, and wakes the schedule's agent with the message,
    /// which joins the turn it runs.
    ///
    /// The run is skipped when its schedule was paused, held back, given
    /// another trigger or deleted before its message went. One that someone
    /// asked for goes on all the same.
    async fn carry(&self, schedule: &StoredSchedule, run: &mut StoredRun, fired: Fired) -> Result<(), String> {
        let control = &self.services().control;
        let conversation = schedule.conversation.clone();
        let turn = TurnId::try_from(uuid::Uuid::new_v4().to_string()).expect("a UUID is not empty");
        run.turn = Some(turn.clone());
        control.update_schedule_run(run.clone()).await.map_err(|error| error.to_string())?;
        self.mark(Part::Conversation(conversation.clone()));
        self.restore_tree(&conversation).await?;
        let root = root_of(&conversation);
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
                let written = self.write_bodies(&conversation, &root, &run.id, &calls).await?;
                message::text(schedule, prompt, fired.cause, fired.at, &message::Extra::Calls { calls, written })
            }
            Payload::Done(mut finished) => {
                // The answer alone: the prompt names this conversation's own.
                if let Some(answer) = finished.end.answer.take() {
                    let carried = self.carry_attachments_of_notice(&finished.conversation, &conversation, answer).await;
                    finished.end.answer = Some(carried);
                }
                message::text(schedule, prompt, fired.cause, fired.at, &message::Extra::Done(finished))
            }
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
                unread: schedule.unread,
            }),
        };
        // Each of those sets anew from when it counts.
        let stored = control.schedule(schedule.id.clone()).await.map_err(|error| error.to_string())?;
        let stands = stored.is_some_and(|stored| stored.on() && stored.since == schedule.since);
        if run.cause != RunCause::Now && !stands {
            run.state = RunState::Skipped;
            run.turn = None;
            self.end_run(run.clone(), &conversation).await;
            return Ok(());
        }
        self.subagents().clear_direct_turn_intent(&conversation);
        let _ = self.agent().wake(&root, Wake::Message(message)).await?;
        Ok(())
    }

    /// Records the run's end, which woke `conversation`, and tells the
    /// pages; a once schedule whose time woke the conversation is deleted, and
    /// a URL's calls that came while it worked start the next run.
    pub(crate) async fn end_run(&self, run: StoredRun, conversation: &ConversationId) {
        let schedule = run.schedule.clone();
        let id = run.id.clone();
        // A schedule that fires once is spent when its time's message reached
        // the conversation. One the agent ran now still has its time ahead,
        // and one whose run was skipped or failed before its message went
        // stays, and its menu row says why.
        let spent = run.cause == RunCause::Time && run.turn.is_some();
        let ms = u64::try_from(self.services().control.now().as_millisecond() - run.at.as_millisecond()).unwrap_or(0);
        let outcome = match run.state {
            RunState::Running => "running",
            RunState::Done => "done",
            RunState::Notified => "notified",
            RunState::Skipped => "skipped",
            RunState::Failed => "failed",
        };
        if let Err(error) = self.services().control.update_schedule_run(run).await {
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
            self.delete_spent_once(conversation, &schedule).await;
        }
        self.schedules_changed(conversation);
        self.run_ended(&schedule).await;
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

    /// The conversation's tree started or stopped working, or closed: each
    /// running run whose message went there ends once the turn it started or
    /// joined has ended.
    pub(crate) fn follow_runs(&self, conversation: &ConversationId) {
        let shard = self.this();
        let conversation = conversation.clone();
        self.tasks().spawn_local(async move {
            shard.settle_runs(&conversation).await;
        });
    }

    async fn settle_runs(&self, conversation: &ConversationId) {
        let runs = match self.services().control.running_runs_in(conversation.clone()).await {
            Ok(runs) => runs,
            Err(error) => {
                tracing::warn!(event = "schedule_runs.read_failed", %conversation, %error, "the running runs were not read");
                return;
            }
        };
        for mut run in runs {
            if self.schedules().carried.borrow().contains(&run.id) {
                continue;
            }
            let end = match &run.turn {
                // The backend that fired it ended before its message went.
                None => TurnEnd::Unread,
                Some(turn) => match turn_end(self, conversation, run.agent.as_ref(), turn).await {
                    Ok(Some(end)) => end,
                    Ok(None) => continue,
                    Err(error) => {
                        // The run stays running; the next settle of the
                        // conversation reads it again.
                        tracing::warn!(event = "schedule_run.turn_read_failed", %conversation, run = %run.id, %error, "a run's turn was not read");
                        continue;
                    }
                },
            };
            match end {
                // A run whose agent ran `jush notify send` is Notified.
                TurnEnd::Answered(line) => {
                    run.state = if run.notified { RunState::Notified } else { RunState::Done };
                    run.line = line;
                }
                TurnEnd::Unread => {
                    run.state = RunState::Skipped;
                    run.turn = None;
                }
                TurnEnd::Failed { message, code } => {
                    run.state = RunState::Failed;
                    run.note = Some(RunNote::TurnFailed { message, code });
                }
            }
            self.end_run(run, conversation).await;
        }
    }

    /// The runs a run of the backend before left running: each whose
    /// conversation no tree holds now ends as its checkpoint says; the
    /// others end with their turns.
    pub(crate) async fn settle_left_runs(&self) {
        let runs = match self.services().control.running_runs(self.user().clone()).await {
            Ok(runs) => runs,
            Err(error) => {
                tracing::warn!(event = "schedule_runs.left_read_failed", user = %self.user(), %error, "the runs left running were not read");
                return;
            }
        };
        let conversations: std::collections::BTreeSet<ConversationId> =
            runs.into_iter().map(|(_, conversation)| conversation).collect();
        for conversation in conversations {
            // A turn the shutdown interrupted resumes, which ends it; one
            // that lost its message failed to start.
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
    fn new(shard: Rc<Shard>, run: ScheduleRunId) -> Self {
        shard.schedules().carried.borrow_mut().insert(run.clone());
        Self { shard, run }
    }
}

impl Drop for Carried {
    fn drop(&mut self) {
        self.shard.schedules().carried.borrow_mut().remove(&self.run);
    }
}

/// How a run's turn ended.
enum TurnEnd {
    /// With the start of its last answer, none when it gave none, or when
    /// the user stopped it before one.
    Answered(Option<String>),
    /// With its error block's message and code.
    Failed { message: String, code: Option<String> },
    /// Before it began: the agent never read its message, as when it was
    /// stopped, or the message withdrawn, while it waited.
    Unread,
}

/// How the turn that the message `turn` started or joined ended, of the
/// conversation's agent `node`, the main agent for none, from its blocks after
/// the message through the next one: wherever they are for a live agent
/// (`AgentSession::turn_blocks`), and in its transcript for one that has
/// ended, which rests. None while its message waits or the turn runs, and
/// while the conversation's tree is closed, whose agents' state its restore
/// settles.
async fn turn_end(
    shard: &Shard,
    conversation: &ConversationId,
    node: Option<&NodeId>,
    turn: &TurnId,
) -> Result<Option<TurnEnd>, String> {
    let root = root_of(conversation);
    // One that is opening has not given its session the messages it kept.
    let Some(open) = shard.agent().ready_tree(&root).await else {
        return Ok(None);
    };
    let node = node.cloned().unwrap_or(root);
    if let Some(live) = open.node(&node) {
        let session = live.session();
        let steer = BlockId::try_from(turn.as_str().to_owned()).expect("a turn id is not empty");
        let ahead = session.knows_turn(turn) || session.waits(&steer);
        let resting = session.phase() == SessionPhase::Idle;
        let blocks = session.turn_blocks(turn).await.map_err(|error| error.to_string())?;
        return Ok(match blocks {
            Some(blocks) => turn_end_in(&blocks, resting),
            None if ahead => None,
            None => Some(TurnEnd::Unread),
        });
    }
    let turn = turn.clone();
    let blocks = shard
        .services()
        .conversations
        .read(conversation, move |connection| {
            // One its tree is still bringing back has not ended.
            let ended = tree::node_record(connection, &node)?.is_some_and(|record| record.closed.is_some());
            if !ended {
                return Ok(None);
            }
            Ok(Some(tree::turn_blocks(connection, &node, &turn)?))
        })
        .await
        .map_err(|error| error.to_string())?
        .flatten();
    Ok(blocks.and_then(|blocks| blocks.map_or(Some(TurnEnd::Unread), |blocks| turn_end_in(&blocks, true))))
}

/// How a turn ended from `blocks`, the blocks after its message; none while
/// it runs: it is not `resting` and no other message follows it.
fn turn_end_in(blocks: &[Block], resting: bool) -> Option<TurnEnd> {
    let later = blocks.iter().position(|block| matches!(block, Block::User(_)));
    // A turn followed by another's message has ended; the last one ends
    // when the root rests.
    if later.is_none() && !resting {
        return None;
    }
    let end = later.unwrap_or(blocks.len());
    let mut answer = None;
    let mut failure = None;
    for block in &blocks[..end] {
        match block {
            Block::Text(text) if !jush_shared_types::is_blank(&text.text) => {
                answer = Some(text.text.clone());
                failure = None;
            }
            Block::Error(error) if !error.outside_turn => failure = Some((error.message.clone(), error.code.clone())),
            Block::Response(_) => failure = None,
            _ => {}
        }
    }
    Some(match failure {
        Some((message, code)) => TurnEnd::Failed { message, code },
        None => TurnEnd::Answered(answer.map(|answer| {
            answer
                .chars()
                .take(jush_web_api_protocol::push::ANSWER_START_CHARS)
                .collect()
        })),
    })
}
