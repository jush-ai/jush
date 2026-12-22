//! One run of a schedule.
//!
//! A run is recorded as it fires, before anything else, so it never starts
//! twice.
//!
//! It is skipped when:
//!
//! - its conversation is gone or archived;
//! - the device where its agent works is offline, once one coming back had
//!   its wait (`PortMessage::Reach`);
//! - its message left the queue without running, as when the user took it
//!   out.
//!
//! Otherwise its message wakes the schedule's agent (`PortMessage::Send`):
//! queued behind a turn that runs, or, when the schedule steers, sent into
//! it as the composer's Steer sends a queued message; an agent that ended
//! goes on with it. The run records the agent its message reached, and
//! ends with the turn the message started there, read each time the
//! conversation starts or stops running (`PortMessage::Turn`). A once
//! schedule, or one whose end it told, is deleted with it once its message
//! reached the conversation.

use jush_plugin_interface::{Delivery, EndedTurn, PluginPort, Reach, ScratchFile, TurnStanding};
use jush_shared_types::{ScheduleId, ScheduleRunId, Timestamp, TurnId};
use jush_web_api_protocol::ids::ConversationId;
use serde_json::{Map, Value};

use crate::message;
use crate::protocol::{IfBusy, RunCause, RunNote, RunState, Task, Timing, Trigger};
use crate::scheduler::{archived, count_run, same, uncount_run};
use crate::store::{self, Call, Record, Run};
use crate::{State, now};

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
    /// Its end, with its trigger in words; how many runs woke the
    /// conversation, and when the last fired, are read as the end's run is
    /// recorded, when no other works.
    End { trigger: String },
}

/// What a trigger makes of a run as the schedule is when the run would be
/// recorded, which may have changed since the trigger read it.
pub(crate) enum Admit {
    /// The run is recorded and starts.
    Run,
    /// No run starts, and what the trigger changed of the schedule is
    /// written: the daily limit held it back.
    Hold,
    /// Nothing runs and nothing is written.
    No,
}

impl Admit {
    /// A run, while `ok` holds.
    pub(crate) fn when(ok: bool) -> Self {
        if ok { Self::Run } else { Self::No }
    }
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
pub(crate) fn skipped(cause: RunCause, at: Timestamp, note: RunNote) -> Run {
    Run {
        id: new_run_id(),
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

/// What a run's message tells the transcript of it, which the page reads to
/// name the schedule above the message, and a `jush notify send` of its
/// agent names back.
fn facts(id: &ScheduleId, record: &Record, run: &Run) -> Map<String, Value> {
    let mut facts = Map::new();
    facts.insert("scheduleId".into(), Value::String(id.to_string()));
    facts.insert("runId".into(), Value::String(run.id.to_string()));
    facts.insert("name".into(), Value::String(record.name.clone()));
    facts.insert("at".into(), serde_json::to_value(run.at).expect("a time encodes as JSON"));
    facts
}

impl State {
    /// Fires a run of the schedule `id` that `admit` lets run as the
    /// schedule is then: records it, skipped when its conversation is gone
    /// or archived, and otherwise carries it in a task of its own. Answers
    /// the run as it was recorded; none when `admit` did not let it run, or
    /// it could not be recorded, and it did not start.
    pub(crate) async fn fire(
        &self,
        port: &PluginPort,
        id: &ScheduleId,
        fired: Fired,
        admit: impl FnOnce(&mut Record) -> Admit,
    ) -> Option<Run> {
        let conversation = match store::read(port, id).await {
            Ok(Some(stored)) => stored.record.conversation,
            Ok(None) => return None,
            Err(error) => {
                tracing::error!(event = "schedule_run.start_failed", schedule = %id, %error, "a run was not recorded, and did not start");
                return None;
            }
        };
        let gone = !matches!(archived(port, &conversation).await, Ok(Some(false)));
        let now = now();
        let run = Run {
            id: new_run_id(),
            cause: fired.cause,
            at: fired.at,
            task: fired.task.clone(),
            state: if gone { RunState::Skipped } else { RunState::Running },
            note: None,
            line: None,
            turn: None,
            agent: None,
            notified: false,
        };
        // Held from before it is recorded until its carry is, failed or
        // not: a settle would otherwise take it for a run a closed core left
        // before its message went, or for a message that left the queue.
        if !gone {
            self.carrying.borrow_mut().insert(run.id.clone());
        }
        let recorded = self
            .change(port, id, |record| {
                match admit(record) {
                    Admit::Run => {}
                    Admit::Hold => return Some(None),
                    Admit::No => return None,
                }
                if !gone {
                    count_run(record, run.at, now);
                }
                match run.cause {
                    RunCause::Time => record.last_time = Some(record.last_time.map_or(run.at, |last| last.max(run.at))),
                    RunCause::End => record.ended = true,
                    _ => {}
                }
                record.push_run(run.clone());
                Some(Some(record.clone()))
            })
            .await;
        let record = match recorded {
            Ok(Some(Some(record))) => record,
            Ok(held) => {
                self.carrying.borrow_mut().remove(&run.id);
                if held.is_some() {
                    self.changed(port).await;
                }
                return None;
            }
            Err(error) => {
                self.carrying.borrow_mut().remove(&run.id);
                tracing::error!(event = "schedule_run.start_failed", schedule = %id, run = %run.id, %error, "a run was not recorded, and did not start");
                return None;
            }
        };
        tracing::info!(
            event = "schedule.fired",
            schedule = %id,
            run = %run.id,
            trigger = cause_name(fired.cause),
            %conversation,
            skipped = gone,
            "a schedule fired"
        );
        self.changed(port).await;
        if gone {
            return Some(run);
        }
        let id = id.clone();
        let started = run.clone();
        self.spawn(async move |state, port| {
            let mut run = started;
            let ended = state.carry(&port, &id, &record, &mut run, fired).await;
            state.carrying.borrow_mut().remove(&run.id);
            match ended {
                Ok(()) => state.settle(&port, &record.conversation).await,
                Err(()) => state.end_run(&port, &id, &record.conversation, run).await,
            }
        });
        Some(run)
    }

    /// Starts the run's turn once the device where its agent works is
    /// online: writes a URL's bodies into the agent's scratch directory, and
    /// wakes the schedule's agent with the message, which waits in its queue
    /// behind a turn that runs. A run that cannot start is left skipped or
    /// failed, for its end.
    async fn carry(
        &self,
        port: &PluginPort,
        id: &ScheduleId,
        record: &Record,
        run: &mut Run,
        fired: Fired,
    ) -> Result<(), ()> {
        let conversation = record.conversation.clone();
        match port.reach(conversation.clone(), record.agent.clone()).await {
            Ok(Reach::Online) => {}
            Ok(Reach::Offline { device }) => {
                run.state = RunState::Skipped;
                run.note = Some(RunNote::Offline { device });
                return Err(());
            }
            Err(error) => return Err(fail(run, error.to_string())),
        }
        let turn = TurnId::try_from(uuid::Uuid::new_v4().to_string()).expect("a UUID is not empty");
        run.turn = Some(turn.clone());
        let named = run.clone();
        let recorded = self
            .change(port, id, |record| {
                let kept = record.run_mut(&named.id)?;
                *kept = named;
                Some(())
            })
            .await;
        match recorded {
            Ok(Some(())) => {}
            Ok(None) => return Err(fail(run, "the schedule was deleted".into())),
            Err(error) => return Err(fail(run, error.to_string())),
        }
        let prompt = message::prompt_of(record, fired.task.as_deref());
        let extra = match fired.payload {
            Payload::None => message::Extra::None,
            Payload::Change { before, now } => message::Extra::Change { before, now },
            Payload::Calls(calls) => {
                let written = match self.write_bodies(port, record, &run.id, &calls).await {
                    Ok(written) => written,
                    Err(message) => return Err(fail(run, message)),
                };
                message::Extra::Calls { calls, written }
            }
            Payload::Done(finished) => message::Extra::Done(finished),
            Payload::End { trigger } => message::Extra::End { woke: record.woke, last: record.last_woke, trigger },
        };
        let text = message::text(record, prompt, fired.cause, fired.at, &extra);
        let sent = port
            .send_message(
                conversation.clone(),
                record.agent.clone(),
                turn,
                text,
                if record.if_busy == IfBusy::Steer { Delivery::Now } else { Delivery::Queue },
                record.labels.clone(),
                record.assignment.clone(),
                facts(id, record, run),
            )
            .await;
        let took = match sent {
            Ok(took) => took,
            Err(error) => return Err(fail(run, error.to_string())),
        };
        let root = jush_shared_types::NodeId::try_from(conversation.as_str()).ok();
        // Named once the agent holds the message: a settle before reads the
        // main agent, which does not hold it, and waits.
        let agent = (Some(&took) != root.as_ref()).then_some(took);
        let (run_id, at, cause) = (run.id.clone(), run.at, run.cause);
        run.agent = agent.clone();
        let woke = self
            .change(port, id, |record| {
                if cause != RunCause::End {
                    record.woke += 1;
                    record.last_woke = Some(record.last_woke.map_or(at, |last| last.max(at)));
                }
                record.run_mut(&run_id)?.agent = agent;
                Some(())
            })
            .await;
        if let Err(error) = woke {
            tracing::warn!(event = "schedule_run.agent_not_recorded", schedule = %id, run = %run_id, %error, "the agent a run's message reached was not recorded");
        }
        Ok(())
    }

    /// Records the run's end, which woke `conversation`, and tells the
    /// pages; a once schedule whose time woke the conversation is deleted, as
    /// is one whose end did, and a URL's calls that came while it worked
    /// start the next run.
    pub(crate) async fn end_run(&self, port: &PluginPort, id: &ScheduleId, conversation: &ConversationId, run: Run) {
        let run_id = run.id.clone();
        let cause = run.cause;
        // A schedule that fires once is spent when its time's message reached
        // the conversation, and one that ended when its end's did. One the
        // agent ran now still has its time ahead, and one whose run was
        // skipped or failed before its message went stays, and its menu row
        // says why.
        let sent = run.turn.is_some();
        let ms = u64::try_from(now().as_millisecond() - run.at.as_millisecond()).unwrap_or(0);
        let spends = move |record: &Record| match cause {
            RunCause::End => record.ended,
            RunCause::Time => matches!(record.trigger, Trigger::Time { timing: Timing::Once { .. } }),
            _ => false,
        };
        let ended = self
            .change(port, id, |record| {
                let kept = record.run_mut(&run.id)?;
                let counted = kept.state == RunState::Running;
                // A `jush notify send` told while the run settled stays told.
                let notified = kept.notified;
                *kept = run.clone();
                if notified {
                    kept.notified = true;
                    if kept.state == RunState::Done {
                        kept.state = RunState::Notified;
                    }
                }
                let state = kept.state;
                if counted && state == RunState::Skipped {
                    uncount_run(record, run.at);
                }
                Some((spends(record), state))
            })
            .await;
        let (spent, state) = match ended {
            Ok(Some((spent, state))) => (spent && sent, state),
            Ok(None) => (false, run.state),
            Err(error) => {
                tracing::warn!(event = "schedule_run.end_record_failed", schedule = %id, run = %run_id, %error, "a run's end was not recorded");
                (false, run.state)
            }
        };
        let outcome = state_name(state);
        tracing::info!(event = "schedule_run.ended", schedule = %id, run = %run_id, %conversation, outcome, ms, "a schedule's run ended");
        if spent {
            self.delete_spent(port, conversation, id, spends).await;
        }
        self.changed(port).await;
        self.run_ended(port, id).await;
    }

    /// `conversation` started or stopped running: each running run whose
    /// message went there ends once the turn it started has ended, or once
    /// the message left the queue without running; one that a closed core
    /// left before its message went is skipped.
    pub(crate) async fn settle(&self, port: &PluginPort, conversation: &ConversationId) {
        let schedules = match store::all(port).await {
            Ok(schedules) => schedules,
            Err(error) => {
                tracing::warn!(event = "schedule_runs.read_failed", %conversation, %error, "the running runs were not read");
                return;
            }
        };
        for stored in schedules.into_iter().filter(|stored| same(&stored.record.conversation, conversation)) {
            let running: Vec<Run> = stored
                .record
                .runs
                .iter()
                .filter(|run| run.state == RunState::Running)
                .cloned()
                .collect();
            for mut run in running {
                // A run whose message is on its way has no turn to read yet,
                // which would read as a message that left the queue.
                if self.carrying.borrow().contains(&run.id) {
                    continue;
                }
                let Some(turn) = run.turn.clone() else {
                    run.state = RunState::Skipped;
                    self.end_run(port, &stored.id, conversation, run).await;
                    continue;
                };
                match port.turn(conversation.clone(), run.agent.clone(), turn).await {
                    Ok(Some(TurnStanding::Queued | TurnStanding::Running)) => continue,
                    // Its message left the queue without running.
                    Ok(None) => run.state = RunState::Skipped,
                    Ok(Some(TurnStanding::Ended { turn: EndedTurn { error: Some(error), .. } })) => {
                        run.state = RunState::Failed;
                        run.note = Some(RunNote::TurnFailed { message: error.message, code: error.code });
                    }
                    // A run whose agent ran `jush notify send` is Notified; a
                    // stopped one tells what it wrote before the Stop.
                    Ok(Some(TurnStanding::Ended { turn: EndedTurn { answer, error: None, .. } })) => {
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
                self.end_run(port, &stored.id, conversation, run).await;
            }
        }
    }

    /// The runs a closed core left running: each settles, its turn read
    /// again, which opens its conversation when the turn still waits or
    /// runs, so its end is told.
    pub(crate) async fn settle_left(&self, port: &PluginPort) {
        let schedules = match store::all(port).await {
            Ok(schedules) => schedules,
            Err(error) => {
                tracing::warn!(event = "schedule_runs.left_read_failed", %error, "the runs left running were not read");
                return;
            }
        };
        let mut conversations: Vec<ConversationId> = Vec::new();
        for stored in schedules {
            if stored.record.working() && !conversations.iter().any(|each| same(each, &stored.record.conversation)) {
                conversations.push(stored.record.conversation);
            }
        }
        for conversation in conversations {
            self.settle(port, &conversation).await;
        }
    }

    /// Writes each call's body into the scratch directory of the agent the
    /// run's message goes to, never into the project, and answers each
    /// file's path, none for an empty body.
    async fn write_bodies(
        &self,
        port: &PluginPort,
        record: &Record,
        run: &ScheduleRunId,
        calls: &[Call],
    ) -> Result<Vec<Option<String>>, String> {
        let short: String = run.as_str().chars().take(8).collect();
        let mut files = Vec::new();
        for (index, call) in calls.iter().enumerate() {
            let Some((blob, _)) = &call.body else {
                continue;
            };
            let json = call
                .headers
                .iter()
                .any(|(name, value)| name == "content-type" && value.to_ascii_lowercase().contains("json"));
            let name = format!("schedule-{short}-call-{}.{}", index + 1, if json { "json" } else { "txt" });
            files.push(ScratchFile { name, blob: blob.clone() });
        }
        if files.is_empty() {
            return Ok(vec![None; calls.len()]);
        }
        let mut paths = port
            .write_scratch(record.conversation.clone(), record.agent.clone(), files)
            .await
            .map_err(|error| error.to_string())?
            .into_iter();
        Ok(calls.iter().map(|call| call.body.as_ref().and_then(|_| paths.next())).collect())
    }
}

/// Leaves `run` failed for `message`: its message never went, so it started
/// no turn, and a schedule it would have spent stays, its menu row saying
/// why.
fn fail(run: &mut Run, message: String) {
    run.state = RunState::Failed;
    run.note = Some(RunNote::TurnFailed { message, code: None });
    run.turn = None;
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

/// How a run stands, as the log names it.
fn state_name(state: RunState) -> &'static str {
    match state {
        RunState::Running => "running",
        RunState::Done => "done",
        RunState::Notified => "notified",
        RunState::Skipped => "skipped",
        RunState::Failed => "failed",
    }
}
