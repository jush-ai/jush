//! What the plugin keeps, as the plugin's values and secrets:
//!
//! - `schedule.<id>`: a schedule ([`Record`]) with what its next run needs
//!   to know of the ones before: how often it woke its conversation, the
//!   day's count of runs, the delivery IDs its URL took in the last hour,
//!   when its time and another conversation's finish last fired it, and its
//!   latest runs;
//! - `call.<schedule>.<at>-<random>`: a call of a URL that waits for a run
//!   ([`WaitingCall`]), its body a blob of the user's;
//! - the secret `<id>`: a URL trigger's secret.
//!
//! A schedule is one value, which each change writes whole; the plugin's
//! `changing` lock keeps two changes from interleaving. A server's split
//! into one core per user writes these too
//! (`crates/backend-database/src/schema/control/from_0_1_65_one_core_per_user.rs`).

use std::collections::{BTreeMap, BTreeSet};

use jush_plugin_interface::{PluginError, PluginPort, SecretName, StoredValue};
use jush_shared_types::{B64Bytes, BlobRef, BlockId, Labels, NodeId, ScheduleId, ScheduleRunId, Timestamp, TurnId};
use jush_web_api_protocol::ids::ConversationId;
use serde::{Deserialize, Serialize};

use crate::protocol::{AgentTurn, RUNS_KEPT, RunCause, RunNote, RunState, Timing, Trigger};
use crate::{Change, SecretChange, Target, ToServer};

const SCHEDULE: &str = "schedule.";
const CALL: &str = "call.";

/// A schedule as the plugin keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Record {
    /// The conversation whose agent it wakes, and nothing else.
    pub conversation: ConversationId,
    /// The subagent of the conversation that created it, which it wakes;
    /// none for the main agent.
    pub agent: Option<NodeId>,
    pub name: String,
    pub trigger: Trigger,
    pub time_zone: String,
    pub max_runs_per_day: Option<u32>,
    #[serde(default)]
    pub unread: bool,
    pub prompt: String,
    pub paused: bool,
    /// Held by an archive, a stop or a change of access. The original
    /// storage key was `archived`; a hold never changes the user's pause.
    #[serde(rename = "archived")]
    pub held: bool,
    /// When its trigger was last set, or it was last turned on, restored
    /// with its conversation or given a new end after its end came: nothing
    /// it would have fired before fires.
    pub since: Timestamp,
    /// A change watch's last output; none before its first check.
    pub watch: Option<WatchOutput>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    /// The agent's turn that made it.
    pub created_in: Option<AgentTurn>,
    /// The labels and the assignment of that turn's work, which its runs'
    /// messages and its watch's commands continue.
    pub labels: Labels,
    pub assignment: Option<TurnId>,
    /// The agent's turn that last changed what it does.
    pub edited_in: Option<AgentTurn>,
    /// When it ends; none for never.
    pub ends_at: Option<Timestamp>,
    /// Whether a run of its end was recorded since `ends_at` was set: its
    /// end ran, and another end needs another time.
    pub ended: bool,
    /// How many of its runs woke the conversation, its end's aside, and
    /// when the last of them fired, which the message of its end tells.
    pub woke: u32,
    pub last_woke: Option<Timestamp>,
    /// The runs counted against its daily limit, of the day that starts at
    /// `start` in its time zone: those not skipped.
    pub day: Option<DayCount>,
    /// When its time last fired it, from which its timing's next time
    /// counts.
    pub last_time: Option<Timestamp>,
    /// When the turn of the conversation a when-done trigger names ended
    /// that last fired it or was held back by the limit: a later finish
    /// fires it, the same one told again does not.
    pub last_done: Option<Timestamp>,
    /// Two ends can share a millisecond. Only the same end is a replay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_finish: Option<BlockId>,
    /// Accepted subscription events that have yet to be charged to a run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub finishes: Vec<PendingFinish>,
    /// The delivery IDs its URL took in the last hour, which a call sent
    /// again names.
    pub deliveries: Vec<Delivery>,
    /// Its latest runs, newest first: [`RUNS_KEPT`] of them, and older ones
    /// only while they work.
    pub runs: Vec<Run>,
}

impl Record {
    pub(crate) fn restart(&mut self, at: Timestamp) {
        // The timestamp also identifies the activation. A pause and a
        // restore in the same millisecond must still retire the old one.
        self.since = Timestamp::from_millisecond(self.since.as_millisecond() + 1).unwrap_or(at).max(at);
        self.watch = None;
        self.finishes.clear();
    }

    pub(crate) fn hold(&mut self, held: bool, at: Timestamp) -> bool {
        if self.held == held { return false }
        self.held = held;
        if held { self.finishes.clear() } else { self.restart(at) }
        true
    }

    pub(crate) fn target(&self) -> ConversationId {
        self.agent.as_ref().map_or_else(|| self.conversation.clone(), |agent| {
            ConversationId::try_from(agent.as_str()).expect("an agent is a conversation")
        })
    }

    pub(crate) async fn availability(&self, port: &PluginPort) -> Result<Target, PluginError> {
        ToServer::Target { conversation: self.target() }.ask(port).await
    }

    /// Whether it wakes its conversation while that is `archived`: it is
    /// not paused, and its conversation is not archived.
    pub(crate) fn on(&self, archived: bool) -> bool {
        !self.paused && !self.held && !archived
    }

    /// Whether its end came by `now`: nothing fires it any more.
    pub(crate) fn over(&self, now: Timestamp) -> bool {
        self.ends_at.is_some_and(|end| end <= now)
    }

    /// Whether its trigger fires it at `now`: it is on and its end has not
    /// come.
    pub(crate) fn live(&self, archived: bool, now: Timestamp) -> bool {
        self.on(archived) && !self.over(now)
    }

    /// Whether a run of it works now.
    pub(crate) fn working(&self) -> bool {
        self.runs.iter().any(|run| run.state == RunState::Running)
    }

    /// Records `run` as its latest, forgetting the oldest that ended past
    /// [`RUNS_KEPT`]: a run that works stays until it ends.
    pub(crate) fn push_run(&mut self, run: Run) {
        self.runs.insert(0, run);
        // A later manual run can outlive the appointment. Keep proof
        // that the appointment fired until that last run settles too.
        let mut position = 0;
        let appointment = self.appointment();
        let end = self.ends_at;
        self.runs.retain(|run| {
            position += 1;
            position <= RUNS_KEPT || run.state == RunState::Running || spends(run, appointment, end)
        });
    }

    fn appointment(&self) -> Option<Timestamp> {
        match self.trigger {
            Trigger::Time { timing: Timing::Once { at } } if self.since < at => Some(at),
            _ => None,
        }
    }

    pub(crate) fn spent(&self) -> bool {
        !self.working() && self.runs.iter().any(|run| spends(run, self.appointment(), self.ends_at))
    }

    pub(crate) fn run_mut(&mut self, id: &ScheduleRunId) -> Option<&mut Run> {
        self.runs.iter_mut().find(|run| run.id == *id)
    }
}

/// What a change watch's command last gave: its standard output's last
/// 16 KB and its exit status, and when it ran.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WatchOutput {
    pub stdout: B64Bytes,
    /// The SHA-256 of the whole of it in hexadecimal, which the next check
    /// compares.
    pub digest: String,
    pub exit: i32,
    pub checked_at: Timestamp,
}

/// A day's count of runs, from the day's start in the schedule's time zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DayCount {
    pub start: Timestamp,
    pub ran: u32,
}

/// A delivery ID a call of the URL carried, and when it came.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Delivery {
    pub id: String,
    pub at: Timestamp,
}

/// An end may no longer be the source's latest when the scheduler reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PendingFinish {
    pub run: ScheduleRunId,
    pub source: ConversationId,
    pub end: BlockId,
    pub since: Timestamp,
    pub at: Timestamp,
}

/// The immutable input of a run until its message reaches the conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RunInput {
    pub since: Timestamp,
    pub name: String,
    pub unread: bool,
    pub body: Body,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Body {
    Text { text: String },
    Calls { prompt: String, zone: String },
    Finish { prompt: String, zone: String, source: ConversationId, end: BlockId },
}

/// One run of a schedule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Run {
    pub id: ScheduleRunId,
    pub cause: RunCause,
    /// When its trigger fired.
    pub at: Timestamp,
    /// The repeat's task that started it; none for a single trigger.
    pub task: Option<String>,
    pub state: RunState,
    pub note: Option<RunNote>,
    /// The start of its agent's last answer.
    pub line: Option<String>,
    /// The turn its message started; none for a run that sent none.
    pub turn: Option<TurnId>,
    /// The agent its message reached when that is a subagent: the
    /// schedule's, or the nearest live one above it.
    pub agent: Option<NodeId>,
    /// Its agent ran `jush notify send` while it worked: it ends Notified.
    pub notified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<RunInput>,
}

/// A call of a URL that waits for a run, as its value holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WaitingCall {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<ScheduleRunId>,
    pub at: Timestamp,
    pub method: String,
    /// Each header a run's message shows, in the order they came.
    pub headers: Vec<(String, String)>,
    /// None for an empty body.
    pub body: Option<BlobRef>,
}

/// A schedule read with the revision its next write names.
#[derive(Debug, Clone)]
pub(crate) struct Stored {
    pub id: ScheduleId,
    pub record: Record,
    pub revision: u64,
}

fn spends(run: &Run, appointment: Option<Timestamp>, end: Option<Timestamp>) -> bool {
    run.turn.is_some() && run.input.is_none() && match run.cause {
        RunCause::Time => appointment == Some(run.at),
        RunCause::End => end == Some(run.at),
        _ => false,
    }
}

fn key(id: &ScheduleId) -> String {
    format!("{SCHEDULE}{id}")
}

fn calls_of(id: &ScheduleId) -> String {
    format!("{CALL}{id}.")
}

fn secret_name(id: &ScheduleId) -> Result<SecretName, PluginError> {
    SecretName::try_from(id.as_str().to_ascii_lowercase()).map_err(PluginError::failed)
}

fn stored(id: &str, value: StoredValue) -> Result<Stored, PluginError> {
    let id = ScheduleId::try_from(id).map_err(|_| PluginError::failed("a schedule's value has no id"))?;
    let record = serde_json::from_value(value.value)
        .map_err(|error| PluginError::failed(format!("the schedule {id} is not one this release reads: {error}")))?;
    Ok(Stored { id, record, revision: value.revision })
}

/// Every schedule of the user, newest first.
pub(crate) async fn all(port: &PluginPort) -> Result<Vec<Stored>, PluginError> {
    let mut schedules = port
        .values()
        .await?
        .into_iter()
        .filter_map(|(key, value)| key.strip_prefix(SCHEDULE).map(|id| stored(id, value)))
        .collect::<Result<Vec<_>, _>>()?;
    schedules.sort_by(|a, b| (b.record.created_at, &b.id).cmp(&(a.record.created_at, &a.id)));
    Ok(schedules)
}

/// The schedule `id`.
pub(crate) async fn read(port: &PluginPort, id: &ScheduleId) -> Result<Option<Stored>, PluginError> {
    port.value(key(id)).await?.map(|value| stored(id.as_str(), value)).transpose()
}

/// Writes the schedule `id` over the revision it was read at, none for a
/// new one, and answers its new revision.
pub(crate) async fn write(
    port: &PluginPort,
    id: &ScheduleId,
    record: &Record,
    revision: Option<u64>,
) -> Result<u64, PluginError> {
    let document = serde_json::to_value(record).expect("a schedule encodes as JSON");
    Ok(port.write_value(key(id), document, revision).await?)
}

/// The schedule revision guards all its calls, including the absence of
/// any calls after the set a burst read. No other writer can add a call
/// without advancing that same revision.
pub(crate) async fn commit(
    port: &PluginPort, stored: &Stored, calls: Vec<Change>,
) -> Result<u64, PluginError> {
    save(port, stored, calls, None).await
}

pub(crate) async fn save(
    port: &PluginPort, stored: &Stored, mut calls: Vec<Change>, secret: Option<SecretChange>,
) -> Result<u64, PluginError> {
    if calls.is_empty() && secret.is_none() {
        return write(port, &stored.id, &stored.record, stored.revision()).await;
    }
    calls.push(update(stored));
    commit_all(port, calls, secret).await?;
    Ok(stored.revision + 1)
}

impl Stored {
    fn revision(&self) -> Option<u64> { (self.revision != 0).then_some(self.revision) }
}

async fn commit_all(port: &PluginPort, changes: Vec<Change>, secret: Option<SecretChange>) -> Result<(), PluginError> {
    if (ToServer::Commit { changes, secret }).ask::<bool>(port).await? { return Ok(()) }
    Err(PluginError::Port { refusal: jush_plugin_interface::PortRefusal::Conflict })
}

pub(crate) async fn remove(port: &PluginPort, stored: &Stored) -> Result<(), PluginError> {
    let mut changes = releases(port, &stored.id, |_| true).await?;
    changes.push(Change::Remove { key: key(&stored.id), revision: stored.revision });
    let secret = if matches!(stored.record.trigger, Trigger::Url {}) {
        change_secret(port, &stored.id, false, false).await?
    } else { None };
    commit_all(port, changes, secret).await
}

pub(crate) async fn secret(port: &PluginPort, id: &ScheduleId) -> Result<Option<String>, PluginError> {
    Ok(port.secret(secret_name(id)?).await?.map(|secret| secret.value))
}

pub(crate) async fn change_secret(
    port: &PluginPort, id: &ScheduleId, url: bool, replaced: bool,
) -> Result<Option<SecretChange>, PluginError> {
    let name = secret_name(id)?;
    let revision = port.secret(name.clone()).await?.map(|secret| secret.revision);
    Ok(match (url, revision) {
        (true, revision) if replaced || revision.is_none() => Some(SecretChange::Rotate { name, revision }),
        (false, Some(revision)) => Some(SecretChange::Forget { name, revision }),
        _ => None,
    })
}

fn call_change(key: String, revision: Option<u64>, call: WaitingCall) -> Change {
    let blobs = call.body.iter().cloned().collect();
    Change::Set { key, revision, value: serde_json::to_value(call).expect("a call encodes"), blobs }
}

/// When two calls arrive in one millisecond their schedule revision
/// keeps them in arrival order.
pub(crate) async fn keep_call(
    port: &PluginPort, schedule: &Stored, at: Timestamp, method: String, headers: Vec<(String, String)>, body: B64Bytes,
) -> Result<Change, PluginError> {
    let body = if body.as_bytes().is_empty() { None } else { Some(port.put_blob(body).await?) };
    let call = WaitingCall { run: None, at, method, headers, body };
    let key = format!("{}{:015}-r{:020}", calls_of(&schedule.id), at.as_millisecond().max(0), schedule.revision);
    Ok(call_change(key, None, call))
}

async fn waiting(port: &PluginPort, id: &ScheduleId) -> Result<Vec<(String, WaitingCall, u64)>, PluginError> {
    let prefix = calls_of(id);
    port.values()
        .await?
        .into_iter()
        .filter(|(key, _)| key.starts_with(&prefix))
        .map(|(key, value)| {
            let call = serde_json::from_value(value.value)
                .map_err(|error| PluginError::failed(format!("a call of the schedule {id} does not read: {error}")))?;
            Ok((key, call, value.revision))
        })
        .collect()
}

/// A call as a run's message carries it, its body read.
#[derive(Debug, Clone)]
pub(crate) struct Call {
    pub at: Timestamp,
    pub method: String,
    pub headers: Vec<(String, String)>,
    /// Its body's blob and bytes; none for an empty body.
    pub body: Option<(BlobRef, B64Bytes)>,
}

pub(crate) async fn claimed(port: &PluginPort, id: &ScheduleId, run: &ScheduleRunId) -> Result<Vec<Call>, PluginError> {
    let waiting: Vec<_> = waiting(port, id).await?.into_iter().filter(|(_, call, _)| call.run.as_ref() == Some(run)).collect();
    let mut calls = Vec::with_capacity(waiting.len());
    for (_, call, _) in &waiting {
        let body = match &call.body {
            Some(blob) => match port.blob(blob.clone()).await? {
                Some(bytes) => Some((blob.clone(), bytes)),
                None => {
                    tracing::warn!(event = "schedule_call.body_missing", schedule = %id, "a call's body is gone, and its run carries the call without it");
                    None
                }
            },
            None => None,
        };
        calls.push(Call { at: call.at, method: call.method.clone(), headers: call.headers.clone(), body });
    }
    Ok(calls)
}

pub(crate) async fn claim(port: &PluginPort, id: &ScheduleId, run: &ScheduleRunId) -> Result<Vec<Change>, PluginError> {
    Ok(waiting(port, id).await?.into_iter().filter_map(|(key, mut call, revision)| {
        if call.run.is_some() { return None }
        call.run = Some(run.clone());
        Some(call_change(key, Some(revision), call))
    }).collect())
}

async fn releases(
    port: &PluginPort, id: &ScheduleId, take: impl Fn(&WaitingCall) -> bool,
) -> Result<Vec<Change>, PluginError> {
    Ok(waiting(port, id).await?.into_iter().filter_map(|(key, call, revision)| {
        take(&call).then_some(Change::Remove { key, revision })
    }).collect())
}

pub(crate) async fn release(port: &PluginPort, id: &ScheduleId, run: Option<&ScheduleRunId>) -> Result<Vec<Change>, PluginError> {
    releases(port, id, |call| call.run.as_ref() == run).await
}

pub(crate) async fn has_calls(port: &PluginPort, id: &ScheduleId) -> Result<bool, PluginError> {
    Ok(waiting(port, id).await?.into_iter().any(|(_, call, _)| call.run.is_none()))
}

/// The schedules with calls waiting for a run.
pub(crate) async fn with_calls(port: &PluginPort) -> Result<BTreeSet<ScheduleId>, PluginError> {
    Ok(port
        .values()
        .await?
        .into_iter()
        .filter_map(|(key, value)| {
            if !value.value["run"].is_null() { return None }
            let rest = key.strip_prefix(CALL)?;
            let (id, _) = rest.rsplit_once('.')?;
            ScheduleId::try_from(id).ok()
        })
        .collect())
}

fn update(stored: &Stored) -> Change {
    Change::Set {
        key: key(&stored.id), revision: stored.revision(), blobs: vec![],
        value: serde_json::to_value(&stored.record).expect("a schedule encodes"),
    }
}

/// Reconcile the plugin's own documents inside the product transition.
/// A quick stop and restart, even before the scheduler sees either event,
/// retires the old activation and just its unclaimed calls.
pub fn holds(
    values: BTreeMap<String, StoredValue>, at: Timestamp,
    mut target: impl FnMut(&ConversationId) -> Result<Option<Target>, PluginError>,
) -> Result<Vec<Change>, PluginError> {
    let mut changes = Vec::new();
    for (name, value) in &values {
        let Some(id) = name.strip_prefix(SCHEDULE) else { continue };
        let mut schedule = stored(id, value.clone())?;
        let Some(target) = target(&schedule.record.target())? else { continue };
        if target == Target::Gone || !schedule.record.hold(target != Target::Active, at) { continue }
        if schedule.record.held {
            let prefix = calls_of(&schedule.id);
            for (key, call) in values.range(prefix.clone()..).take_while(|(key, _)| key.starts_with(&prefix)) {
                if call.value["run"].is_null() { changes.push(Change::Remove { key: key.clone(), revision: call.revision }) }
            }
        }
        changes.push(update(&schedule));
    }
    Ok(changes)
}
