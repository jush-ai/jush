//! What a trigger can commit. A caller supplies the occurrence, never a
//! running row without its input. No device or conversation has to open to
//! advance a clock, claim calls, or accept the output of a watch.

use std::ops::Range;

use jiff::civil::{Date, Time};
use jiff::tz::TimeZone;
use jush_shared_types::{BlockId, ScheduleId, ScheduleRunId, Timestamp, TurnId};
use jush_web_api_protocol::ids::ConversationId;
use jush_web_api_protocol::schedules::{RunNote, RunState, Trigger};
use rusqlite::{Connection, OptionalExtension, params};

use super::{
    ControlService, PendingFinish, RunCause, StorageError, StoredRun, StoredSchedule, WatchOutput,
    insert_run, new_run_id, select_schedule,
};

#[derive(Clone)]
pub struct Due {
    pub at: Timestamp,
    pub task: Option<String>,
    pub text: String,
}

/// The whole set a clock counts past, or a single observation. Only an
/// explicit request can bypass a pause and the daily limit.
#[derive(Clone)]
pub enum Occurrence {
    Time { after: Timestamp, due: Vec<Due> },
    Now(Due),
    Watch(WatchSample),
    WatchLimit { at: Timestamp },
    Calls { at: Timestamp, through: i64 },
    Finish(PendingFinish),
}

#[derive(Clone)]
pub enum WatchSample {
    Output { output: WatchOutput, change: Option<String> },
    Error { at: Timestamp, note: RunNote },
}

/// The immutable part of the message that isn't already in the run. A
/// file path and a subscription's answer are resolved only at delivery.
#[derive(serde::Serialize, serde::Deserialize, garde::Validate)]
#[serde(deny_unknown_fields)]
#[garde(allow_unvalidated)]
pub(super) struct RunInput {
    pub since: Timestamp,
    pub name: String,
    pub unread: bool,
    pub body: Body,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Body {
    Text { text: String },
    Calls { prompt: String, zone: String },
    Finish { prompt: String, zone: String, source: ConversationId, end: BlockId },
}

impl StoredRun {
    fn new(schedule: &StoredSchedule, cause: RunCause, at: Timestamp, id: ScheduleRunId) -> Self {
        let input = TurnId::try_from(id.as_str()).expect("a run ID is not empty");
        Self {
            id, schedule: schedule.id.clone(), cause, at, task: None, state: RunState::Running,
            note: None, line: None, turn: Some(input), agent: None, notified: false,
        }
    }
}

pub(super) fn last_time(db: &Connection, id: &ScheduleId) -> Result<Option<Timestamp>, StorageError> {
    let at: Option<i64> = db.query_row(
        "SELECT max(at) FROM schedule_runs WHERE schedule_id = ?1 AND cause = 'time'",
        [id.as_str()], |row| row.get(0),
    )?;
    at.map(|at| super::decode(super::RUNS, "at", Timestamp::from_millisecond(at))).transpose()
}

fn limited(
    db: &Connection, id: &ScheduleId, day: &Range<Timestamp>, limit: u32,
) -> Result<bool, StorageError> {
    Ok(db.query_row(
        "SELECT count(*) >= ?4 FROM schedule_runs WHERE schedule_id = ?1 AND at >= ?2 AND at < ?3 AND state != 'skipped'",
        params![id.as_str(), day.start.as_millisecond(), day.end.as_millisecond(), limit], |r| r.get(0),
    )?)
}

/// Count every held call once, including calls that arrived before the
/// last place was taken. A watch at its limit leaves the baseline alone.
pub(super) fn held(
    db: &Connection, schedule: &StoredSchedule,
    cause: RunCause, at: Timestamp, calls: u32,
) -> Result<bool, StorageError> {
    // Both the limit and its time zone belong to the row read in this
    // transaction, not the snapshot the trigger saw.
    let Some(limit) = schedule.max_runs_per_day else { return Ok(false) };
    let Some(day) = schedule.day(at) else { return Ok(false) };
    if !limited(db, &schedule.id, &day, limit)? { return Ok(false) }
    let previous: Option<String> = db.query_row(
        "SELECT id FROM schedule_runs WHERE schedule_id = ?1 AND at >= ?2 AND at < ?3
           AND state = 'skipped' AND json_extract(note, '$.kind') = 'limit' ORDER BY at DESC LIMIT 1",
        params![schedule.id.as_str(), day.start.as_millisecond(), day.end.as_millisecond()], |row| row.get(0),
    ).optional()?;
    if let Some(id) = previous {
        if calls > 0 {
            db.execute(
                "UPDATE schedule_runs SET note = json_set(note, '$.calls', json_extract(note, '$.calls') + ?2) WHERE id = ?1",
                params![id, calls],
            )?;
        }
    } else {
        let mut run = StoredRun::new(schedule, cause, at, new_run_id());
        run.state = RunState::Skipped;
        run.turn = None;
        run.note = Some(RunNote::Limit { limit, calls });
        insert_run(db, &run, None)?;
    }
    Ok(true)
}

pub(super) fn working(db: &Connection, id: &ScheduleId) -> Result<bool, StorageError> {
    Ok(db.query_row(
        "SELECT EXISTS (SELECT 1 FROM schedule_runs WHERE schedule_id = ?1 AND state = 'running')",
        [id.as_str()], |row| row.get(0),
    )?)
}

impl StoredSchedule {
    /// Count between local midnights. A change of offset can make the day
    /// shorter or longer than 24 hours.
    fn day(&self, at: Timestamp) -> Option<Range<Timestamp>> {
        let zone = TimeZone::get(&self.time_zone).ok()?;
        let today = at.to_jiff().to_zoned(zone.clone()).date();
        let start = |date: Date| {
            zone.to_ambiguous_zoned(date.to_datetime(Time::midnight()))
                .compatible()
                .map(|zoned| Timestamp::truncate(zoned.timestamp()))
                .unwrap_or(at)
        };
        Some(start(today)..start(today.tomorrow().unwrap_or(today)))
    }
}

impl ControlService {
    /// A preview for the next check. Registration enforces the limit in
    /// the transaction that counts the new occurrence.
    pub async fn schedule_limit_reached(
        &self, schedule: &StoredSchedule, now: Timestamp,
    ) -> Result<Option<Timestamp>, StorageError> {
        let Some(limit) = schedule.max_runs_per_day else { return Ok(None) };
        let Some(day) = schedule.day(now) else { return Ok(None) };
        let id = schedule.id.clone();
        self.call(move |db, _| Ok(limited(db, &id, &day, limit)?.then_some(day.end))).await
    }

    /// None if the schedule no longer takes this occurrence. Only a
    /// committed running row can start delivery, including after a restart.
    pub async fn register_runs(
        &self, schedule: &StoredSchedule, occurrence: Occurrence,
    ) -> Result<Option<Vec<StoredRun>>, StorageError> {
        let original = schedule.clone();
        self.call(move |db, _| {
            let tx = db.transaction()?;
            let Some(current) = select_schedule(&tx, &original.id)? else { return Ok(None) };
            let active = current.on() && current.since == original.since;
            if !active && !matches!(occurrence, Occurrence::Now(_) | Occurrence::Finish(_)) {
                return Ok(None);
            }
            let runs = register(&tx, &original, &current, occurrence)?;
            tx.commit()?;
            Ok(Some(runs))
        }).await
    }
}

fn register(
    db: &Connection, original: &StoredSchedule, current: &StoredSchedule,
    occurrence: Occurrence,
) -> Result<Vec<StoredRun>, StorageError> {
    let mut runs = Vec::new();
    let input = |body| RunInput {
        since: original.since, name: original.name.clone(), unread: original.unread, body,
    };
    let mut timed = |due: Due, cause| -> Result<(), StorageError> {
        let mut run = StoredRun::new(original, cause, due.at, new_run_id());
        run.task = due.task;
        insert_run(db, &run, Some(input(Body::Text { text: due.text })))?;
        runs.push(run);
        Ok(())
    };
    match occurrence {
        Occurrence::Time { after, due } => {
            if last_time(db, &current.id)?.unwrap_or(current.since).max(current.since) != after { return Ok(runs) }
            for task in due { timed(task, RunCause::Time)? }
        }
        Occurrence::Now(due) => timed(due, RunCause::Now)?,
        Occurrence::Watch(WatchSample::Output { output, change }) => {
            if original.watch != current.watch { return Ok(runs) }
            if let Some(text) = change {
                let at = output.checked_at;
                if held(db, current, RunCause::Change, at, 1)? { return Ok(runs) }
                timed(Due { at, task: None, text }, RunCause::Change)?;
            }
            db.execute(
                "UPDATE schedules SET watch_stdout = ?2, watch_digest = ?3, watch_exit = ?4, watch_checked_at = ?5
                 WHERE id = ?1",
                params![current.id.as_str(), output.stdout, output.digest, output.exit, output.checked_at.as_millisecond()],
            )?;
        }
        Occurrence::WatchLimit { at } => { held(db, current, RunCause::Change, at, 0)?; }
        Occurrence::Watch(WatchSample::Error { at, note }) => {
            let mut run = StoredRun::new(current, RunCause::Change, at, new_run_id());
            run.state = if matches!(note, RunNote::Offline { .. }) { RunState::Skipped } else { RunState::Failed };
            run.turn = None;
            run.note = Some(note);
            insert_run(db, &run, None)?;
        }
        Occurrence::Calls { at, through } => {
            if !matches!(current.trigger, Trigger::Url {}) || working(db, &current.id)? { return Ok(runs) }
            let count: u32 = db.query_row(
                "SELECT count(*) FROM schedule_calls WHERE schedule_id = ?1 AND state = 'pending' AND run_id IS NULL AND id <= ?2",
                params![current.id.as_str(), through], |row| row.get(0),
            )?;
            if count == 0 { return Ok(runs) }
            if held(db, current, RunCause::Url, at, count)? {
                db.execute(
                    "UPDATE schedule_calls SET state = 'held', method = NULL, headers = NULL, body = NULL
                     WHERE schedule_id = ?1 AND state = 'pending' AND run_id IS NULL AND id <= ?2",
                    params![current.id.as_str(), through],
                )?;
                return Ok(runs);
            }
            let run = StoredRun::new(current, RunCause::Url, at, new_run_id());
            let body = Body::Calls { prompt: original.prompt.clone(), zone: original.time_zone.clone() };
            insert_run(db, &run, Some(input(body)))?;
            db.execute(
                "UPDATE schedule_calls SET run_id = ?2 WHERE schedule_id = ?1 AND state = 'pending' AND run_id IS NULL AND id <= ?3",
                params![current.id.as_str(), run.id.as_str(), through],
            )?;
            runs.push(run);
        }
        Occurrence::Finish(finish) => {
            if db.execute("DELETE FROM pending_finishes WHERE run_id = ?1", [finish.run.as_str()])? == 0 {
                return Ok(runs);
            }
            if !finish.applies(current) || held(db, current, RunCause::Done, finish.at, 1)? {
                return Ok(runs);
            }
            let run = StoredRun::new(current, RunCause::Done, finish.at, finish.run);
            let body = Body::Finish {
                prompt: original.prompt.clone(), zone: original.time_zone.clone(), source: finish.source, end: finish.end,
            };
            insert_run(db, &run, Some(input(body)))?;
            runs.push(run);
        }
    }
    Ok(runs)
}
