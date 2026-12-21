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

use std::collections::BTreeSet;

use jush_plugin_interface::{PluginError, PluginPort, SecretName, StoredValue};
use jush_shared_types::{B64Bytes, BlobRef, Labels, NodeId, ScheduleId, ScheduleRunId, Timestamp, TurnId};
use jush_web_api_protocol::ids::ConversationId;
use rand::RngCore;
use serde::{Deserialize, Serialize};

use crate::protocol::{AgentTurn, IfBusy, RUNS_KEPT, RunCause, RunNote, RunState, Trigger};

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
    pub if_busy: IfBusy,
    pub prompt: String,
    pub paused: bool,
    /// Whether its conversation was archived when the scheduler last
    /// looked: a restore it finds makes the schedule count from then.
    pub archived: bool,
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
    /// The delivery IDs its URL took in the last hour, which a call sent
    /// again names.
    pub deliveries: Vec<Delivery>,
    /// Its latest runs, newest first: [`RUNS_KEPT`] of them, and older ones
    /// only while they work.
    pub runs: Vec<Run>,
}

impl Record {
    /// Whether it wakes its conversation while that is `archived`: it is
    /// not paused, and its conversation is not archived.
    pub(crate) fn on(&self, archived: bool) -> bool {
        !self.paused && !archived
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

    /// What says it was set anew: its last edit, a pause or a resume among
    /// them, and when it counts from, which a restore moves. Work decided on
    /// a read of it goes on only while this is the same.
    pub(crate) fn set_at(&self) -> (Timestamp, Timestamp) {
        (self.updated_at, self.since)
    }

    /// Records `run` as its latest, forgetting the oldest that ended past
    /// [`RUNS_KEPT`]: a run that works stays until it ends.
    pub(crate) fn push_run(&mut self, run: Run) {
        self.runs.insert(0, run);
        while self.runs.len() > RUNS_KEPT {
            let Some(oldest) = self.runs.iter().rposition(|run| run.state != RunState::Running) else {
                break;
            };
            self.runs.remove(oldest);
        }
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
}

/// A call of a URL that waits for a run, as its value holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WaitingCall {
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

/// Removes the schedule, then its waiting calls and its secret.
pub(crate) async fn remove(port: &PluginPort, stored: &Stored) -> Result<(), PluginError> {
    port.remove_value(key(&stored.id), stored.revision).await?;
    drop_calls(port, &stored.id).await?;
    set_secret(port, &stored.id, None).await
}

/// The URL trigger's secret of the schedule `id`; none for one without.
pub(crate) async fn secret(port: &PluginPort, id: &ScheduleId) -> Result<Option<String>, PluginError> {
    Ok(port.secret(secret_name(id)?).await?.map(|secret| secret.value))
}

/// Gives the schedule `id` the secret `secret`, or takes its secret away.
pub(crate) async fn set_secret(port: &PluginPort, id: &ScheduleId, secret: Option<String>) -> Result<(), PluginError> {
    let name = secret_name(id)?;
    let current = port.secret(name.clone()).await?;
    match (secret, current) {
        (Some(secret), current) => {
            port.write_secret(name, secret, current.map(|current| current.revision)).await?;
        }
        (None, Some(current)) => port.remove_secret(name, current.revision).await?,
        (None, None) => {}
    }
    Ok(())
}

/// Keeps a call of the schedule `id`'s URL until a run takes it; its body,
/// when it has one, becomes a blob first.
pub(crate) async fn keep_call(
    port: &PluginPort,
    id: &ScheduleId,
    at: Timestamp,
    method: String,
    headers: Vec<(String, String)>,
    body: B64Bytes,
) -> Result<(), PluginError> {
    let body = match body.as_bytes().is_empty() {
        true => None,
        false => Some(port.put_blob(body).await?),
    };
    let blobs = body.iter().cloned().collect();
    let call = WaitingCall { at, method, headers, body };
    let mut random = [0u8; 4];
    rand::rng().fill_bytes(&mut random);
    // The time first, its digits padded, so the keys sort in the order the
    // calls came.
    let name = format!("{}{:015}-{}", calls_of(id), at.as_millisecond().max(0), hex::encode(random));
    let document = serde_json::to_value(&call).expect("a call encodes as JSON");
    port.write_value_naming(name, document, None, blobs).await?;
    Ok(())
}

/// The calls of the schedule `id` waiting for a run, oldest first, with
/// their keys and revisions.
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

/// Takes the calls of the schedule `id` waiting for a run, oldest first.
///
/// Every body is read before any call's value goes, so a read that fails
/// leaves them all for the next try. A value that does not go is logged and
/// its call carried all the same: it may run again, but is never lost.
pub(crate) async fn take_calls(port: &PluginPort, id: &ScheduleId) -> Result<Vec<Call>, PluginError> {
    let waiting = waiting(port, id).await?;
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
    for (key, _, revision) in waiting {
        if let Err(error) = port.remove_value(key, revision).await {
            tracing::warn!(event = "schedule_call.kept", schedule = %id, %error, "a taken call stays, and may run again");
        }
    }
    Ok(calls)
}

/// Drops the calls of the schedule `id` waiting for a run.
pub(crate) async fn drop_calls(port: &PluginPort, id: &ScheduleId) -> Result<(), PluginError> {
    for (key, _, revision) in waiting(port, id).await? {
        port.remove_value(key, revision).await?;
    }
    Ok(())
}

/// Whether calls of the schedule `id` wait for a run.
pub(crate) async fn has_calls(port: &PluginPort, id: &ScheduleId) -> Result<bool, PluginError> {
    Ok(!waiting(port, id).await?.is_empty())
}

/// The schedules with calls waiting for a run.
pub(crate) async fn with_calls(port: &PluginPort) -> Result<BTreeSet<ScheduleId>, PluginError> {
    Ok(port
        .values()
        .await?
        .into_keys()
        .filter_map(|key| {
            let rest = key.strip_prefix(CALL)?;
            let (id, _) = rest.rsplit_once('.')?;
            ScheduleId::try_from(id).ok()
        })
        .collect())
}
