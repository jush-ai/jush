//! Registration and delivery are separate writes. An outstanding input
//! already names its turn; it survives until that turn has a receipt or
//! delivery definitively ended. An answer comes only from the saved path.
//!
//! ```text
//!  occurrence + run -> input -> saved receipt -> release input -> result
//!                         ^          |
//!                         +-- retry -+  (same ID, never replay a request)
//! ```

use jush_conversation_list_protocol::listed;
use jush_plugin_interface::{Delivery, EndedTurn, PluginError, PluginPort, PortFailure, Reach, ScratchFile, TurnStanding};
use jush_shared_types::{ScheduleId, ScheduleRunId, Timestamp, TurnId};
use jush_web_api_protocol::ids::ConversationId;
use serde_json::{Map, Value};

use crate::message;
use crate::protocol::{RunCause, RunNote, RunState, Task, Timing, Trigger};
use crate::scheduler::{count_run, uncount_run};
use crate::store::{self, Body, Call, Record, Run, RunInput, Stored};
use crate::{Receipt, State, Target, ToServer, now};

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

pub(crate) fn new_run_id() -> ScheduleRunId {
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
        input: None,
    }
}

impl Record {
    pub(crate) fn start_text(
        &mut self, cause: RunCause, at: Timestamp, task: Option<String>, extra: message::Extra,
    ) -> Run {
        let prompt = message::prompt_of(self, task.as_deref());
        let text = message::text(self, prompt, cause, at, &extra);
        self.start(new_run_id(), cause, at, task, Body::Text { text })
    }

    pub(crate) fn start(
        &mut self, id: ScheduleRunId, cause: RunCause, at: Timestamp, task: Option<String>, body: Body,
    ) -> Run {
        let input = RunInput { since: self.since, name: self.name.clone(), unread: self.unread, body };
        let turn = TurnId::try_from(id.as_str()).expect("a run ID is not empty");
        let run = Run {
            id, cause, at, task, state: RunState::Running, note: None, line: None,
            turn: Some(turn), agent: self.agent.clone(), notified: false, input: Some(input),
        };
        count_run(self, at, now());
        match cause {
            RunCause::Time => self.last_time = Some(self.last_time.map_or(at, |last| last.max(at))),
            RunCause::End => self.ended = true,
            _ => {}
        }
        self.push_run(run.clone());
        run
    }
}

/// A history row can't acknowledge a delivery or supply a different run's
/// address. A receipt can only release the pending input it came from.
struct Pending<'a> {
    stored: &'a Stored,
    run: &'a Run,
    input: &'a RunInput,
    turn: &'a TurnId,
}

struct RunReceipt<'a>(&'a Pending<'a>);

enum End {
    Skipped(Option<RunNote>),
    Failed(String),
    Turn(EndedTurn),
}

impl<'a> Pending<'a> {
    fn next(stored: &'a Stored) -> Result<Option<Self>, PluginError> {
        // Newest first on the page. Reverse before taking the minimum so
        // tasks at the same time go in registration order.
        let next = stored.record.runs.iter().rev().filter(|run| run.state == RunState::Running)
            .filter_map(|run| Some((run, run.input.as_ref()?))).min_by_key(|(run, _)| run.at);
        let Some((run, input)) = next else { return Ok(None) };
        let turn = run.turn.as_ref().ok_or_else(|| PluginError::failed("a pending input has no ID"))?;
        Ok(Some(Self { stored, run, input, turn }))
    }

    fn applies(&self, record: &Record) -> bool {
        self.run.cause == RunCause::Now || (record.on(false) && record.since == self.input.since)
    }

    fn facts(&self) -> Map<String, Value> {
        let mut facts = Map::new();
        facts.insert("scheduleId".into(), Value::String(self.stored.id.to_string()));
        facts.insert("runId".into(), Value::String(self.run.id.to_string()));
        facts.insert("name".into(), Value::String(self.input.name.clone()));
        facts.insert("at".into(), serde_json::to_value(self.run.at).expect("a time encodes"));
        facts
    }

    fn text(&self, prompt: &str, zone: &str, extra: message::Extra) -> String {
        let mut record = self.stored.record.clone();
        record.name.clone_from(&self.input.name);
        record.time_zone = zone.to_owned();
        message::text(&record, prompt, self.run.cause, self.run.at, &extra)
    }

    async fn deliver(&'a self, port: &PluginPort) -> Result<Result<RunReceipt<'a>, End>, PluginError> {
        let record = &self.stored.record;
        let to = record.target();
        let receipt = ToServer::Receipt {
            conversation: to.clone(), id: self.turn.clone(), unread: self.input.unread, facts: self.facts(),
        };
        match receipt.ask(port).await? {
            Receipt::Saved => return Ok(Ok(RunReceipt(self))),
            Receipt::Conflict => return Ok(Err(End::Failed("the input ID belongs to another message".into()))),
            Receipt::Missing => {}
        }
        let skip = || Ok(Err(End::Skipped(None)));
        if !self.applies(record) || record.availability(port).await? != Target::Active { return skip() }
        match port.reach(to.clone(), None).await {
            Ok(Reach::Online) => {}
            Ok(Reach::Offline { device }) => return Ok(Err(End::Skipped(Some(RunNote::Offline { device })))),
            Err(PortFailure::Refused(error)) => return Ok(Err(End::Failed(error.to_string()))),
            Err(error) => return Err(error.into()),
        }
        let text = match &self.input.body {
            Body::Text { text } => text.clone(),
            Body::Calls { prompt, zone } => {
                let calls = store::claimed(port, &self.stored.id, &self.run.id).await?;
                if calls.is_empty() { return skip() }
                let written = match write_bodies(port, &to, &self.run.id, &calls).await {
                    Ok(written) => written,
                    Err(message) => return Ok(Err(End::Failed(message))),
                };
                self.text(prompt, zone, message::Extra::Calls { calls, written })
            }
            Body::Finish { prompt, zone, source, end } => {
                let Some(facts) = listed(port, source).await? else { return skip() };
                let finish = ToServer::Finish { source: source.clone(), end: end.clone(), to: to.clone() };
                let Some(end) = finish.ask(port).await? else { return skip() };
                let finished = message::Finished { conversation: source.clone(), title: facts.title, end };
                self.text(prompt, zone, message::Extra::Done(finished))
            }
        };
        let Some(current) = store::read(port, &self.stored.id).await? else { return skip() };
        if !self.applies(&current.record) || current.record.availability(port).await? != Target::Active { return skip() }
        let delivery = Delivery::Steer { unread: self.input.unread, order_by: Some("scheduleId".to_owned()) };
        match port.send_message(
            to, None, self.turn.clone(), text, delivery, record.labels.clone(), record.assignment.clone(), self.facts(),
        ).await {
            Ok(_) => Ok(Ok(RunReceipt(self))),
            Err(PortFailure::Refused(error)) => Ok(Err(End::Failed(error.to_string()))),
            // A disconnected port doesn't prove rejection. Check the same
            // input again before touching the device.
            Err(error) => Err(error.into()),
        }
    }
}

pub(crate) async fn retry<T, F: Future<Output = Result<T, PluginError>>>(
    port: &PluginPort, step: &'static str, attempt: impl FnMut() -> F,
) -> Option<T> {
    jush_shared_gates::retry_handoff(port.cancelled(), attempt, |error| {
        tracing::warn!(event = "schedule.retry", step, %error);
    }).await
}

impl State {
    /// Only the loop for this schedule waits for a reconnect or failed
    /// write. A trigger arriving during the last read requests another pass.
    pub(crate) fn work(&self, id: &ScheduleId) {
        if self.carrying.borrow_mut().insert(id.clone(), true).is_some() { return }
        let id = id.clone();
        self.spawn(async move |state, port| {
            loop {
                state.carrying.borrow_mut().insert(id.clone(), false);
                let ran = retry(&port, "deliver", || state.drain(&port, &id)).await;
                let mut carrying = state.carrying.borrow_mut();
                if ran.is_none() || carrying.get(&id) != Some(&true) {
                    carrying.remove(&id);
                    break;
                }
            }
        });
    }

    async fn drain(&self, port: &PluginPort, id: &ScheduleId) -> Result<(), PluginError> {
        while let Some(stored) = store::read(port, id).await? {
            if !stored.record.finishes.is_empty() {
                self.register_finish(port, id).await?;
                continue;
            }
            let Some(pending) = Pending::next(&stored)? else {
                return self.settle(port, &stored).await;
            };
            let saved = match pending.deliver(port).await? {
                Ok(receipt) => retry(port, "acknowledge", || self.acknowledge(port, &receipt)).await,
                Err(end) => retry(port, "end delivery", || self.end_run(port, id, pending.run, &end)).await,
            };
            if saved.is_none() { return Ok(()) }
        }
        Ok(())
    }

    async fn acknowledge(&self, port: &PluginPort, receipt: &RunReceipt<'_>) -> Result<(), PluginError> {
        let pending = receipt.0;
        let id = &pending.stored.id;
        let _changing = self.changing.lock().await;
        let Some(mut stored) = store::read(port, id).await? else { return Ok(()) };
        let record = &mut stored.record;
        let Some(run) = record.run_mut(&pending.run.id) else { return Ok(()) };
        if run.state != RunState::Running || run.turn.as_ref() != Some(pending.turn) || run.input.take().is_none() {
            return Ok(());
        }
        let calls = if run.cause == RunCause::Url { store::release(port, id, Some(&run.id)).await? } else { vec![] };
        if run.cause != RunCause::End {
            let at = run.at;
            record.woke += 1;
            record.last_woke = Some(record.last_woke.map_or(at, |last| last.max(at)));
        }
        store::commit(port, &stored, calls).await?;
        Ok(())
    }

    async fn settle(&self, port: &PluginPort, stored: &Stored) -> Result<(), PluginError> {
        for run in stored.record.runs.iter().rev().filter(|r| r.state == RunState::Running && r.input.is_none()) {
            let end = if let Some(id) = run.turn.clone() {
                let conversation = run.agent.as_ref().map_or_else(|| stored.record.target(), |agent| {
                    ConversationId::try_from(agent.as_str()).expect("an agent is a conversation")
                });
                match (ToServer::Result { conversation, id }).ask(port).await? {
                    Some(TurnStanding::Queued | TurnStanding::Running) => continue,
                    Some(TurnStanding::Ended { turn }) => End::Turn(turn),
                    None => End::Skipped(None),
                }
            } else {
                // Prior releases could leave a running row with no ID.
                // It isn't a request to create an input on recovery.
                End::Skipped(None)
            };
            self.end_run(port, &stored.id, run, &end).await?;
        }
        Ok(())
    }

    async fn end_run(&self, port: &PluginPort, id: &ScheduleId, expected: &Run, end: &End) -> Result<(), PluginError> {
        let _changing = self.changing.lock().await;
        let Some(mut stored) = store::read(port, id).await? else { return Ok(()) };
        let record = &mut stored.record;
        let Some(run) = record.run_mut(&expected.id) else { return Ok(()) };
        if run.state != RunState::Running || run.input.is_some() != expected.input.is_some() { return Ok(()) }
        if run.input.is_some() && matches!(end, End::Turn(_)) { return Ok(()) }
        let undelivered = run.input.take().is_some();
        if undelivered { run.turn = None }
        match end {
            End::Skipped(note) => { run.state = RunState::Skipped; run.note.clone_from(note); }
            End::Failed(message) => {
                run.state = RunState::Failed;
                run.note = Some(RunNote::TurnFailed { message: message.clone(), code: None });
            }
            End::Turn(EndedTurn { error: Some(error), .. }) => {
                run.state = RunState::Failed;
                run.note = Some(RunNote::TurnFailed { message: error.message.clone(), code: error.code.clone() });
            }
            End::Turn(turn) => {
                run.state = if run.notified { RunState::Notified } else { RunState::Done };
                run.line = turn.answer.as_ref().map(|answer| {
                    answer.chars().take(jush_web_api_protocol::push::ANSWER_START_CHARS).collect()
                });
            }
        }
        let outcome = state_name(run.state);
        let calls = if undelivered && run.cause == RunCause::Url { store::release(port, id, Some(&run.id)).await? } else { vec![] };
        if run.state == RunState::Skipped { uncount_run(record, expected.at) }
        let spent = record.spent();
        if spent {
            self.remove(port, &stored).await?;
        } else {
            store::commit(port, &stored, calls).await?;
        }
        drop(_changing);
        tracing::info!(event = "schedule_run.ended", schedule = %id, run = %expected.id, trigger = cause_name(expected.cause), outcome);
        self.changed(port).await;
        if !spent { self.run_ended(port, id).await }
        Ok(())
    }
}

/// Writes each call's body into the scratch directory of the agent the
/// run's message goes to, never into the project, and answers each
/// file's path, none for an empty body.
async fn write_bodies(
    port: &PluginPort,
    to: &ConversationId,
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
        .write_scratch(to.clone(), None, files)
        .await
        .map_err(|error| error.to_string())?
        .into_iter();
    Ok(calls.iter().map(|call| call.body.as_ref().and_then(|_| paths.next())).collect())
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
