//! The conversations' schedules and their runs.
//!
//! The module stores each schedule's parts as the web contract carries them,
//! its URL secret sealed by the caller, a change watch's last output, and every
//! run. A schedule belongs to one conversation, whose owner is the schedule's,
//! and wakes the agent of it that created it: the schedule is deleted with the
//! conversation. The backend's scheduler reads what it needs of these when it
//! starts and when one changes; nothing here polls.

mod starts;

pub use starts::{Body, Due, Occurrence, RunInput};

use std::ops::Range;

use jush_shared_types::{BlockId, NodeId, ScheduleId, ScheduleRunId, Timestamp, TurnId};
use jush_web_api_protocol::ids::{ConversationId, UserId};
use jush_web_api_protocol::schedules::{RunNote, RunState, Timing, Trigger};
use rusqlite::{Connection, OptionalExtension, Row, params};

use super::StorageError;
use super::columns::{decode, instant, json, to_json};
use super::control::ControlService;
use super::conversation_index::{ARCHIVED_AT, CONVERSATION_FROM};
use super::subagent_conversations::OWN_SUBAGENTS;

const TABLE: &str = "schedules";
const RUNS: &str = "schedule_runs";
const CALLS: &str = "schedule_calls";
const FINISHES: &str = "pending_finishes";

fn new_run_id() -> ScheduleRunId {
    ScheduleRunId::try_from(uuid::Uuid::new_v4().to_string()).expect("a UUID is not empty")
}

/// The columns of a [`StoredSchedule`].
fn columns() -> String {
    format!(
        "id, conversation_id, name, trigger, time_zone, max_runs_per_day, prompt,
         paused, since, secret IS NOT NULL AS has_secret,
         (SELECT CASE
            WHEN sc.outcome = 'aborted' THEN 'stopped'
            WHEN {ARCHIVED_AT} IS NOT NULL THEN 'archived' END
          FROM {CONVERSATION_FROM} WHERE conversations.id = schedules.conversation_id) AS hold,
         watch_stdout, watch_digest, watch_exit, watch_checked_at, created_at, updated_at, agent_id, unread"
    )
}

const RUN_COLUMNS: &str = "id, schedule_id, cause, at, state, note, line, turn_id, notified, task_id, agent_id";

/// Either prevents automatic work. Only a committed stop also cancels
/// input still waiting in the conversation's saved queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    Stopped,
    Archived,
}

/// A schedule as it is stored, without its secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredSchedule {
    pub id: ScheduleId,
    /// The conversation whose agent it wakes, and nothing else.
    pub conversation: ConversationId,
    /// The agent of the conversation that created it, which it wakes; none
    /// for the main agent, whose node the conversation's id names.
    pub agent: Option<NodeId>,
    pub name: String,
    pub trigger: Trigger,
    pub time_zone: String,
    pub max_runs_per_day: Option<u32>,
    pub prompt: String,
    /// Whether the ends of its runs make the conversation unread and notify,
    /// as answers to the user do.
    pub unread: bool,
    pub paused: bool,
    /// Read from the conversation, never kept with the schedule.
    pub hold: Option<Hold>,
    /// When its trigger was last set or it was last turned on: no time of
    /// its timing before this fires.
    pub since: Timestamp,
    /// Whether it holds a URL trigger's secret.
    pub has_secret: bool,
    /// A change watch's last output; none before its first run.
    pub watch: Option<WatchOutput>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl StoredSchedule {
    /// Whether it wakes its conversation: neither paused, by the user, nor
    /// held back while its conversation is archived or its subagent stopped.
    pub fn on(&self) -> bool {
        !self.paused && self.hold.is_none()
    }
}

/// Has the schedules of `conversation` and of its subagents, which were held
/// back, count from `now`, as a schedule turned on does, so nothing held back
/// fires: no time that passed, and no change a watch's command shows since,
/// whose next check only records its output again.
pub(crate) fn count_from_now_in(connection: &Connection, conversation: &ConversationId, now: Timestamp) -> Result<(), StorageError> {
    connection.execute(
        &format!(
            "UPDATE schedules SET since = max(since + 1, ?2), watch_stdout = NULL, watch_digest = NULL, watch_exit = NULL,
               watch_checked_at = NULL
             WHERE conversation_id = ?1 OR conversation_id IN ({OWN_SUBAGENTS})"
        ),
        params![conversation.as_str(), now.as_millisecond()],
    )?;
    Ok(())
}

/// Discard unclaimed calls in the transaction that begins the hold. No
/// cleanup can then run after a restore and discard a newly accepted call.
pub(crate) fn hold_calls_in(connection: &Connection, conversation: &ConversationId) -> Result<(), StorageError> {
    connection.execute(
        &format!("UPDATE schedule_calls SET state = 'held', method = NULL, headers = NULL, body = NULL
                  WHERE state = 'pending' AND run_id IS NULL AND schedule_id IN
                    (SELECT id FROM schedules WHERE conversation_id = ?1 OR conversation_id IN ({OWN_SUBAGENTS}))"),
        [conversation.as_str()],
    )?;
    Ok(())
}

/// What a change watch's command last gave: its standard output's last
/// 16 KB and its exit status, and when it ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchOutput {
    /// The last 16 KB of its standard output, which a run's message shows.
    pub stdout: Vec<u8>,
    /// The SHA-256 of the whole of it, which the next check compares.
    pub digest: Vec<u8>,
    pub exit: i32,
    pub checked_at: Timestamp,
}

pub enum CallStatus {
    Refused,
    Taken,
    Held(ConversationId),
    Gather,
}

/// A verified call. Acceptance decides whether to retain the body.
#[derive(Debug, Clone)]
pub struct NewCall {
    pub at: Timestamp,
    pub delivery: Option<String>,
    pub method: String,
    /// Each header, as the run's message shows them.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// A call's headers as their column holds them: schedule call headers
/// format 1, a JSON array of name and value pairs.
#[derive(serde::Serialize, serde::Deserialize, garde::Validate)]
struct CallHeaders(#[garde(skip)] Vec<(String, String)>);

/// A call waiting for a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingCall {
    pub at: Timestamp,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// What fired a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunCause {
    Time,
    Change,
    Url,
    /// Another conversation finished working.
    Done,
    /// An agent's `jush schedule run`.
    Now,
}

impl RunCause {
    fn as_str(self) -> &'static str {
        match self {
            Self::Time => "time",
            Self::Change => "change",
            Self::Url => "url",
            Self::Done => "done",
            Self::Now => "now",
        }
    }

    fn of(text: &str) -> Result<Self, StorageError> {
        Ok(match text {
            "time" => Self::Time,
            "change" => Self::Change,
            "url" => Self::Url,
            "done" => Self::Done,
            "now" => Self::Now,
            other => {
                return Err(StorageError::Corrupt {
                    table: RUNS,
                    column: "cause",
                    reason: format!("unknown cause {other}"),
                });
            }
        })
    }
}
/// One run as it is stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredRun {
    pub id: ScheduleRunId,
    pub schedule: ScheduleId,
    pub cause: RunCause,
    pub at: Timestamp,
    /// The repeat's task that started it; none for a single trigger.
    pub task: Option<String>,
    pub state: RunState,
    pub note: Option<RunNote>,
    pub line: Option<String>,
    /// Its input, either a turn's opening message or a steer within it.
    pub turn: Option<TurnId>,
    /// Older runs could reach another node. New ones address the root of
    /// the schedule's own conversation, including a subagent's.
    pub agent: Option<NodeId>,
    /// Its agent ran `jush notify send` while it worked: it ends Notified.
    pub notified: bool,
}

/// A caller can finish a running run, not replace its state or decide
/// whether an answer notified. That fact belongs to `notify_run`.
#[derive(Clone)]
pub enum RunEnd {
    Turn(super::tree::EndedTurn),
    Skipped(Option<RunNote>),
    Failed(RunNote),
}

/// One subscription that was active at a particular rest. Its ID is the
/// run's, even before insertion into `schedule_runs` succeeds.
#[derive(Clone)]
#[non_exhaustive]
pub struct PendingFinish {
    pub run: ScheduleRunId,
    pub schedule: ScheduleId,
    pub since: Timestamp,
    pub source: ConversationId,
    pub end: BlockId,
    pub at: Timestamp,
}

impl PendingFinish {
    pub fn applies(&self, schedule: &StoredSchedule) -> bool {
        schedule.id == self.schedule && schedule.on() && schedule.since == self.since
            && matches!(&schedule.trigger, Trigger::Done { conversation } if conversation == &self.source)
    }
}

fn state_str(state: RunState) -> &'static str {
    match state {
        RunState::Running => "running",
        RunState::Done => "done",
        RunState::Notified => "notified",
        RunState::Skipped => "skipped",
        RunState::Failed => "failed",
    }
}

fn state_of(text: &str) -> Result<RunState, StorageError> {
    Ok(match text {
        "running" => RunState::Running,
        "done" => RunState::Done,
        "notified" => RunState::Notified,
        "skipped" => RunState::Skipped,
        "failed" => RunState::Failed,
        other => {
            return Err(StorageError::Corrupt {
                table: RUNS,
                column: "state",
                reason: format!("unknown state {other}"),
            });
        }
    })
}

/// A run's note as its column holds it: schedule run note format 1.
fn note_text(note: &Option<RunNote>) -> Option<String> {
    note.as_ref().map(to_json)
}
fn schedule_row(row: &Row<'_>) -> Result<StoredSchedule, StorageError> {
    let stdout: Option<Vec<u8>> = row.get("watch_stdout")?;
    let digest: Option<Vec<u8>> = row.get("watch_digest")?;
    let exit: Option<i32> = row.get("watch_exit")?;
    let checked: Option<i64> = row.get("watch_checked_at")?;
    let watch = match (stdout, digest, exit, checked) {
        (Some(stdout), Some(digest), Some(exit), Some(checked)) => Some(WatchOutput {
            stdout,
            digest,
            exit,
            checked_at: decode(TABLE, "watch_checked_at", Timestamp::from_millisecond(checked))?,
        }),
        (None, None, None, None) => None,
        _ => {
            return Err(StorageError::Corrupt {
                table: TABLE,
                column: "watch_stdout",
                reason: "a watch's output, digest, exit status and time go together".into(),
            });
        }
    };
    let limit: Option<i64> = row.get("max_runs_per_day")?;
    let agent: Option<String> = row.get("agent_id")?;
    Ok(StoredSchedule {
        id: decode(TABLE, "id", ScheduleId::try_from(row.get::<_, String>("id")?))?,
        conversation: decode(TABLE, "conversation_id", ConversationId::try_from(row.get::<_, String>("conversation_id")?))?,
        agent: agent.map(|id| decode(TABLE, "agent_id", NodeId::try_from(id))).transpose()?,
        name: row.get("name")?,
        trigger: json(TABLE, "trigger", &row.get::<_, String>("trigger")?)?,
        time_zone: row.get("time_zone")?,
        max_runs_per_day: limit
            .map(|limit| decode(TABLE, "max_runs_per_day", u32::try_from(limit)))
            .transpose()?,
        prompt: row.get("prompt")?,
        unread: row.get("unread")?,
        paused: row.get("paused")?,
        hold: match row.get::<_, Option<String>>("hold")?.as_deref() {
            Some("stopped") => Some(Hold::Stopped),
            Some("archived") => Some(Hold::Archived),
            None => None,
            Some(_) => unreachable!("the schedule query names both holds"),
        },
        since: instant(row, TABLE, "since")?,
        has_secret: row.get("has_secret")?,
        watch,
        created_at: instant(row, TABLE, "created_at")?,
        updated_at: instant(row, TABLE, "updated_at")?,
    })
}

fn run_row(row: &Row<'_>) -> Result<StoredRun, StorageError> {
    let note: Option<String> = row.get("note")?;
    let turn: Option<String> = row.get("turn_id")?;
    let agent: Option<String> = row.get("agent_id")?;
    Ok(StoredRun {
        id: decode(RUNS, "id", ScheduleRunId::try_from(row.get::<_, String>("id")?))?,
        schedule: decode(RUNS, "schedule_id", ScheduleId::try_from(row.get::<_, String>("schedule_id")?))?,
        cause: RunCause::of(&row.get::<_, String>("cause")?)?,
        at: instant(row, RUNS, "at")?,
        task: row.get("task_id")?,
        state: state_of(&row.get::<_, String>("state")?)?,
        note: note
            .map(|text| decode(RUNS, "note", serde_json::from_str::<RunNote>(&text)))
            .transpose()?,
        line: row.get("line")?,
        turn: turn.map(|id| decode(RUNS, "turn_id", TurnId::try_from(id))).transpose()?,
        agent: agent.map(|id| decode(RUNS, "agent_id", NodeId::try_from(id))).transpose()?,
        notified: row.get("notified")?,
    })
}

fn select_schedule(connection: &Connection, id: &ScheduleId) -> Result<Option<StoredSchedule>, StorageError> {
    connection
        .prepare_cached(&format!("SELECT {} FROM schedules WHERE id = ?1", columns()))?
        .query_row([id.as_str()], |row| Ok(schedule_row(row)))
        .optional()?
        .transpose()
}

fn insert_run(db: &Connection, run: &StoredRun, input: Option<RunInput>) -> Result<(), StorageError> {
    db.execute(
        &format!("INSERT INTO schedule_runs ({RUN_COLUMNS}, input)
                  VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)"),
        params![
            run.id.as_str(), run.schedule.as_str(), run.cause.as_str(), run.at.as_millisecond(),
            state_str(run.state), note_text(&run.note), run.line, run.turn.as_ref().map(TurnId::as_str),
            run.notified, run.task, run.agent.as_ref().map(NodeId::as_str), input.as_ref().map(to_json),
        ],
    )?;
    Ok(())
}

/// Deletion cascades to all runs. The time that fired may have settled
/// before a manual run, even before that run delivered its message.
fn delete_spent_appointment(db: &Connection, id: &ScheduleId) -> Result<bool, StorageError> {
    let Some(StoredSchedule { trigger: Trigger::Time { timing: Timing::Once { at } }, since, .. }) = select_schedule(db, id)?
        else { return Ok(false) };
    if since >= at || starts::working(db, id)? { return Ok(false) }
    Ok(db.execute(
        "DELETE FROM schedules WHERE id = ?1 AND EXISTS (
             SELECT 1 FROM schedule_runs WHERE schedule_id = ?1 AND at = ?2 AND cause = 'time' AND turn_id IS NOT NULL
         )",
        params![id.as_str(), at.as_millisecond()],
    )? == 1)
}

fn drop_calls(db: &Connection, schedule: &ScheduleId) -> Result<(), StorageError> {
    db.execute(
        "UPDATE schedule_calls SET state = 'held', method = NULL, headers = NULL, body = NULL
         WHERE schedule_id = ?1 AND state = 'pending' AND run_id IS NULL",
        [schedule.as_str()],
    )?;
    Ok(())
}

fn release_calls(db: &Connection, run: &ScheduleRunId) -> Result<(), StorageError> {
    db.execute(
        "UPDATE schedule_calls SET state = 'taken', run_id = NULL, method = NULL, headers = NULL, body = NULL
         WHERE run_id = ?1",
        [run.as_str()],
    )?;
    Ok(())
}

impl ControlService {
    /// The user's schedules, newest first: every conversation's.
    pub async fn schedules(&self, user: UserId) -> Result<Vec<StoredSchedule>, StorageError> {
        self.call(move |connection, _| {
            connection
                .prepare_cached(&format!(
                    "SELECT {} FROM schedules
                     WHERE conversation_id IN (SELECT id FROM conversations WHERE user_id = ?1)
                     ORDER BY created_at DESC, id",
                    columns()
                ))?
                .query_map([user.as_str()], |row| Ok(schedule_row(row)))?
                .map(|row| row?)
                .collect()
        })
        .await
    }

    /// The conversation's schedules, newest first.
    pub async fn conversation_schedules(&self, conversation: ConversationId) -> Result<Vec<StoredSchedule>, StorageError> {
        self.call(move |connection, _| {
            connection
                .prepare_cached(&format!(
                    "SELECT {} FROM schedules WHERE conversation_id = ?1 ORDER BY created_at DESC, id",
                    columns()
                ))?
                .query_map([conversation.as_str()], |row| Ok(schedule_row(row)))?
                .map(|row| row?)
                .collect()
        })
        .await
    }

    /// The schedules held back while the conversation `root` is archived, or its
    /// subagent stopped: its own and its subagents'.
    pub async fn schedules_held_with(&self, root: ConversationId) -> Result<Vec<StoredSchedule>, StorageError> {
        self.call(move |connection, _| {
            connection
                .prepare_cached(&format!(
                    "SELECT {} FROM schedules
                     WHERE conversation_id = ?1 OR conversation_id IN ({OWN_SUBAGENTS})",
                    columns()
                ))?
                .query_map([root.as_str()], |row| Ok(schedule_row(row)))?
                .map(|row| row?)
                .collect()
        })
        .await
    }

    /// The schedule `id` of the conversation `conversation`, while `user` owns
    /// that conversation: what the user's page and the conversation's agent
    /// may read and change. The conversation is matched as its record spells
    /// it.
    pub async fn owned_schedule(
        &self,
        user: UserId,
        conversation: ConversationId,
        id: ScheduleId,
    ) -> Result<Option<StoredSchedule>, StorageError> {
        self.call(move |connection, _| {
            connection
                .prepare_cached(&format!(
                    "SELECT {} FROM schedules
                     WHERE id = ?1
                       AND conversation_id = (SELECT id FROM conversations WHERE id = ?2 AND user_id = ?3)",
                    columns()
                ))?
                .query_row(params![id.as_str(), conversation.as_str(), user.as_str()], |row| Ok(schedule_row(row)))
                .optional()?
                .transpose()
        })
        .await
    }

    /// The schedule `id`, of whichever conversation.
    pub async fn schedule(&self, id: ScheduleId) -> Result<Option<StoredSchedule>, StorageError> {
        self.call(move |connection, _| select_schedule(connection, &id)).await
    }

    /// The owner of the schedule `id`'s conversation, whoever it is, for its
    /// URL's calls, which carry no session.
    pub async fn schedule_owner(&self, id: ScheduleId) -> Result<Option<UserId>, StorageError> {
        self.call(move |connection, _| {
            connection
                .query_row(
                    "SELECT c.user_id FROM schedules s JOIN conversations c ON c.id = s.conversation_id
                     WHERE s.id = ?1",
                    [id.as_str()],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .map(|user| decode(TABLE, "user_id", UserId::try_from(user)))
                .transpose()
        })
        .await
    }

    /// A pending wake needs recovery even when neither party has a schedule.
    pub async fn users_with_schedules_or_wakes(&self) -> Result<Vec<UserId>, StorageError> {
        self.call(move |connection, _| {
            connection
                .prepare(
                    "SELECT c.user_id FROM schedules s JOIN conversations c ON c.id = s.conversation_id
                     UNION SELECT c.user_id FROM pending_wakes w JOIN conversations c ON c.id = w.sender_id
                     WHERE w.wake_kind = 'conversation' ORDER BY 1",
                )?
                .query_map([], |row| row.get::<_, String>(0))?
                .map(|user| decode(TABLE, "user_id", UserId::try_from(user?)))
                .collect()
        })
        .await
    }

    /// A stale edit must neither resurrect a deleted schedule nor undo
    /// another change. False asks the caller to apply the patch afresh.
    pub async fn put_schedule(
        &self, schedule: StoredSchedule, previous: Option<&StoredSchedule>, secret: Option<Option<Vec<u8>>>,
    ) -> Result<bool, StorageError> {
        let expected = previous.map(|s| (s.updated_at, s.since));
        self.call(move |db, _| {
            let tx = db.transaction()?;
            let a = &schedule;
            let before = select_schedule(&tx, &a.id)?;
            if before.as_ref().map(|s| (s.updated_at, s.since)) != expected { return Ok(false) }
            let sql = if before.is_none() {
                "INSERT INTO schedules (id, conversation_id, name, trigger, time_zone, max_runs_per_day,
                   prompt, paused, since, created_at, updated_at, agent_id, unread)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)"
            } else {
                "UPDATE schedules SET name = ?3, trigger = ?4, time_zone = ?5, max_runs_per_day = ?6,
                   prompt = ?7, paused = ?8, since = ?9, updated_at = ?11, unread = ?13
                 WHERE id = ?1 AND conversation_id = ?2"
            };
            tx.execute(sql, params![
                a.id.as_str(), a.conversation.as_str(), a.name, to_json(&a.trigger), a.time_zone,
                a.max_runs_per_day, a.prompt, a.paused, a.since.as_millisecond(), a.created_at.as_millisecond(),
                a.updated_at.as_millisecond(), a.agent.as_ref().map(NodeId::as_str), a.unread,
            ])?;
            if let Some(secret) = secret {
                tx.execute("UPDATE schedules SET secret = ?2 WHERE id = ?1", params![a.id.as_str(), secret])?;
            }
            if let Some(old) = before {
                if a.paused || old.trigger != a.trigger { drop_calls(&tx, &a.id)?; }
                let keep_watch = matches!((&old.trigger, &a.trigger),
                    (Trigger::Change { command: old, .. }, Trigger::Change { command, .. }) if old == command);
                if old.watch.is_some() && (!keep_watch || (old.paused && !a.paused)) {
                    tx.execute(
                        "UPDATE schedules SET watch_stdout = NULL, watch_digest = NULL, watch_exit = NULL,
                           watch_checked_at = NULL WHERE id = ?1", [a.id.as_str()],
                    )?;
                }
            }
            tx.commit()?;
            Ok(true)
        }).await
    }

    /// The sealed URL secret of the schedule `id`.
    pub async fn schedule_secret(&self, id: ScheduleId) -> Result<Option<Vec<u8>>, StorageError> {
        self.call(move |connection, _| {
            Ok(connection
                .query_row("SELECT secret FROM schedules WHERE id = ?1", [id.as_str()], |row| row.get(0))
                .optional()?
                .flatten())
        })
        .await
    }

    /// Deletes the schedule `id` with its runs' records and its calls.
    /// Answers whether there was one.
    pub async fn delete_schedule(&self, id: ScheduleId) -> Result<bool, StorageError> {
        self.call(move |connection, _| {
            Ok(connection.execute("DELETE FROM schedules WHERE id = ?1", [id.as_str()])? > 0)
        })
        .await
    }

    /// The latest runs of the schedule `id`, newest first.
    pub async fn schedule_runs(&self, id: ScheduleId, limit: usize) -> Result<Vec<StoredRun>, StorageError> {
        self.call(move |connection, _| {
            connection
                .prepare_cached(&format!(
                    "SELECT {RUN_COLUMNS} FROM schedule_runs WHERE schedule_id = ?1
                     ORDER BY at DESC, rowid DESC LIMIT ?2"
                ))?
                .query_map(params![id.as_str(), limit as i64], |row| Ok(run_row(row)))?
                .map(|row| row?)
                .collect()
        })
        .await
    }

    /// The agent working for the run `id` ran `jush notify send`: the run
    /// notified; one that already ended Done ends Notified. Answers whether
    /// the run is there.
    pub async fn notify_run(&self, id: ScheduleRunId) -> Result<bool, StorageError> {
        self.call(move |connection, _| {
            let changed = connection.execute(
                "UPDATE schedule_runs SET notified = 1,
                   state = CASE state WHEN 'done' THEN 'notified' ELSE state END
                 WHERE id = ?1",
                [id.as_str()],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    /// Accept only active subscriptions that already existed at rest. A
    /// failed run insert cannot erase these obligations or add listeners.
    pub async fn accept_finishes(
        &self, user: UserId, source: ConversationId, end: &super::tree::EndedTurn, at: Timestamp,
    ) -> Result<Vec<ScheduleId>, StorageError> {
        let end = end.id.clone();
        self.call(move |db, _| {
            let tx = db.transaction()?;
            // The empty key keeps a malformed trigger visible to schedule_row.
            // Check both owners by ID, not by listing every conversation of the user.
            let schedules = tx.prepare_cached(&format!(
                "SELECT {} FROM schedules INDEXED BY schedules_by_finish
                 WHERE paused = 0 AND finish_source IN (?2, '') AND since <= ?1
                   AND EXISTS (SELECT 1 FROM conversations WHERE id = schedules.conversation_id AND user_id = ?3)
                   AND EXISTS (SELECT 1 FROM conversations WHERE id = ?2 AND user_id = ?3)", columns(),
            ))?.query_map(params![at.as_millisecond(), source.as_str(), user.as_str()], |row| Ok(schedule_row(row)))?
                .map(|row| row?).collect::<Result<Vec<_>, _>>()?;
            let mut accepted = Vec::new();
            for schedule in schedules.into_iter().filter(StoredSchedule::on) {
                let run = new_run_id();
                if tx.execute(
                    "INSERT INTO pending_finishes (run_id, schedule_id, since, source_id, end_id, at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT (schedule_id, source_id, end_id) DO NOTHING",
                    params![run.as_str(), schedule.id.as_str(), schedule.since.as_millisecond(),
                            source.as_str(), end.as_str(), at.as_millisecond()],
                )? == 1 {
                    accepted.push(schedule.id);
                }
            }
            tx.commit()?;
            Ok(accepted)
        }).await
    }

    pub async fn schedules_with_finishes(&self, user: UserId) -> Result<Vec<ScheduleId>, StorageError> {
        self.call(move |db, _| {
            db.prepare(
                "SELECT DISTINCT schedule_id FROM pending_finishes
                 WHERE source_id IN (SELECT id FROM conversations WHERE user_id = ?1)",
            )?.query_map([user.as_str()], |row| row.get::<_, String>(0))?
                .map(|id| decode(FINISHES, "schedule_id", ScheduleId::try_from(id?))).collect()
        }).await
    }

    /// An accepted end has first claim on the day's remaining runs even
    /// while its registration waits for storage.
    pub async fn next_finish(&self, id: ScheduleId) -> Result<Option<(StoredSchedule, PendingFinish)>, StorageError> {
        self.read(move |db, _| {
            let mut statement = db.prepare_cached(
                "SELECT * FROM pending_finishes WHERE schedule_id = ?1 ORDER BY at, rowid LIMIT 1",
            )?;
            let mut rows = statement.query([id.as_str()])?;
            let Some(row) = rows.next()? else { return Ok(None) };
            let Some(schedule) = select_schedule(db, &id)? else { return Ok(None) };
            Ok(Some((schedule, PendingFinish {
                run: decode(FINISHES, "run_id", ScheduleRunId::try_from(row.get::<_, String>("run_id")?))?,
                schedule: id,
                since: instant(row, FINISHES, "since")?,
                source: decode(FINISHES, "source_id", ConversationId::try_from(row.get::<_, String>("source_id")?))?,
                end: decode(FINISHES, "end_id", BlockId::try_from(row.get::<_, String>("end_id")?))?,
                at: instant(row, FINISHES, "at")?,
            })))
        }).await
    }

    /// Read identifiers only. A blocked recipient must not delay recovery
    /// for another one or make startup retain all the messages and bodies.
    pub async fn schedules_with_inputs(&self, user: UserId) -> Result<Vec<ScheduleId>, StorageError> {
        self.call(move |db, _| {
            db.prepare(
                "SELECT DISTINCT r.schedule_id FROM schedule_runs r JOIN schedules s ON s.id = r.schedule_id
                 JOIN conversations c ON c.id = s.conversation_id
                 WHERE c.user_id = ?1 AND r.state = 'running' AND r.input IS NOT NULL",
            )?.query_map([user.as_str()], |row| row.get::<_, String>(0))?
                .map(|id| decode(RUNS, "schedule_id", ScheduleId::try_from(id?))).collect()
        }).await
    }

    /// Equal times keep the order in which the clock recorded the tasks.
    pub async fn next_run_input(&self, id: ScheduleId) -> Result<Option<(StoredSchedule, StoredRun, RunInput)>, StorageError> {
        self.read(move |db, _| {
            let record = db.query_row(
                &format!("SELECT {RUN_COLUMNS}, input FROM schedule_runs
                          WHERE schedule_id = ?1 AND state = 'running' AND input IS NOT NULL ORDER BY at, rowid LIMIT 1"),
                [id.as_str()], |row| Ok((run_row(row), row.get::<_, String>("input")?)),
            ).optional()?;
            let Some((run, text)) = record else { return Ok(None) };
            let run = run?;
            let input = json(RUNS, "input", &text)?;
            Ok(select_schedule(db, &run.schedule)?.map(|schedule| (schedule, run, input)))
        }).await
    }

    pub async fn acknowledge_run(&self, run: &StoredRun) -> Result<(), StorageError> {
        let (id, cause) = (run.id.clone(), run.cause);
        self.call(move |db, _| {
            let tx = db.transaction()?;
            tx.execute("UPDATE schedule_runs SET input = NULL WHERE id = ?1 AND input IS NOT NULL", [id.as_str()])?;
            if cause == RunCause::Url { release_calls(&tx, &id)?; }
            Ok(tx.commit()?)
        }).await
    }

    /// Only the writer that moved the run out of `running` gets an end
    /// to publish. A stale read cannot erase a concurrent notification.
    pub async fn end_schedule_run(&self, run: &StoredRun, end: RunEnd) -> Result<Option<(RunState, bool)>, StorageError> {
        let received = matches!(end, RunEnd::Turn(_));
        let release = !received && run.cause == RunCause::Url;
        let (id, schedule) = (run.id.clone(), run.schedule.clone());
        self.call(move |db, _| {
            let (state, note, line) = match end {
                RunEnd::Turn(turn) if turn.outcome == super::tree::Terminal::Error => {
                    let note = RunNote::TurnFailed { message: turn.error_message.unwrap_or_default(), code: turn.error_code };
                    (RunState::Failed, Some(note), None)
                }
                RunEnd::Turn(turn) => {
                    let line = turn.answer.map(|text| {
                        text.chars().take(jush_web_api_protocol::push::ANSWER_START_CHARS).collect::<String>()
                    });
                    (RunState::Done, None, line)
                }
                RunEnd::Skipped(note) => (RunState::Skipped, note, None),
                RunEnd::Failed(note) => (RunState::Failed, Some(note), None),
            };
            let tx = db.transaction()?;
            let saved: Option<String> = tx.query_row(
                "UPDATE schedule_runs SET state = CASE WHEN ?2 = 'done' AND notified THEN 'notified' ELSE ?2 END,
                    note = ?3, line = ?4, input = NULL, turn_id = CASE WHEN ?5 THEN turn_id END
                 WHERE id = ?1 AND state = 'running' RETURNING state",
                params![id.as_str(), state_str(state), note_text(&note), line, received], |row| row.get(0),
            ).optional()?;
            let Some(saved) = saved else { return Ok(None) };
            if release { release_calls(&tx, &id)?; }
            let deleted = delete_spent_appointment(&tx, &schedule)?;
            tx.commit()?;
            Ok(Some((state_of(&saved)?, deleted)))
        }).await
    }

    /// A delivery ID, its payload or its contribution to the day's count,
    /// and whether to start a burst are decided against one schedule.
    pub async fn accept_call(
        &self, id: ScheduleId, sealed: Vec<u8>, call: NewCall, since: Timestamp,
        day: fn(&StoredSchedule, Timestamp) -> Option<Range<Timestamp>>,
    ) -> Result<CallStatus, StorageError> {
        self.call(move |db, _| {
            let tx = db.transaction()?;
            // A rotation invalidates the proof, a rename doesn't. Apply the
            // current pause and daily limit, not the ones at verification.
            let current = tx.query_row(
                &format!("SELECT {} FROM schedules WHERE id = ?1 AND secret = ?2", columns()),
                params![id.as_str(), sealed], |row| Ok(schedule_row(row)),
            ).optional()?.transpose()?;
            let Some(current) = current.filter(|s| matches!(s.trigger, Trigger::Url {})) else {
                return Ok(CallStatus::Refused);
            };
            tx.execute(
                "DELETE FROM schedule_calls WHERE schedule_id = ?1 AND state <> 'pending' AND at < ?2",
                params![id.as_str(), since.as_millisecond()],
            )?;
            if let Some(delivery) = &call.delivery {
                let seen: bool = tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM schedule_calls
                                    WHERE schedule_id = ?1 AND delivery_id = ?2 AND at >= ?3)",
                    params![id.as_str(), delivery, since.as_millisecond()], |row| row.get(0),
                )?;
                if seen { return Ok(CallStatus::Taken) }
            }
            let held = !current.on() || starts::held(&tx, &current, day(&current, call.at).as_ref(), RunCause::Url, call.at, 1)?;
            let (state, method, headers, body) = if held {
                ("held", None, None, None)
            } else {
                ("pending", Some(call.method), Some(to_json(&CallHeaders(call.headers))), Some(call.body))
            };
            tx.execute(
                "INSERT INTO schedule_calls (schedule_id, at, delivery_id, state, method, headers, body)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![id.as_str(), call.at.as_millisecond(), call.delivery, state, method, headers, body],
            )?;
            let status = if held { CallStatus::Held(current.conversation) }
                else if starts::working(&tx, &id)? { CallStatus::Taken }
                else { CallStatus::Gather };
            tx.commit()?;
            Ok(status)
        }).await
    }

    /// Only the calls claimed by this run, in their original order.
    pub async fn run_calls(&self, run: ScheduleRunId) -> Result<Vec<PendingCall>, StorageError> {
        self.call(move |db, _| {
            db.prepare("SELECT at, method, headers, body FROM schedule_calls WHERE run_id = ?1 ORDER BY id")?
                .query_map([run.as_str()], |row| Ok((row.get::<_, i64>(0)?, row.get(1)?, row.get::<_, String>(2)?, row.get(3)?)))?
                .map(|row| {
                    let (at, method, headers, body) = row?;
                    Ok(PendingCall {
                        at: decode(CALLS, "at", Timestamp::from_millisecond(at))?,
                        method, headers: json::<CallHeaders>(CALLS, "headers", &headers)?.0, body,
                    })
                }).collect()
        }).await
    }

    /// Only unclaimed calls without a run ahead of them need a timer.
    pub async fn waiting_calls(&self, user: UserId) -> Result<std::collections::HashMap<ScheduleId, i64>, StorageError> {
        self.call(move |db, _| {
            db.prepare(
                "SELECT c.schedule_id, max(c.id) FROM schedule_calls c
                 JOIN schedules a ON a.id = c.schedule_id JOIN conversations v ON v.id = a.conversation_id
                 WHERE v.user_id = ?1 AND c.state = 'pending' AND c.run_id IS NULL
                 AND NOT EXISTS (SELECT 1 FROM schedule_runs WHERE schedule_id = a.id AND state = 'running')
                 GROUP BY c.schedule_id",
            )?.query_map([user.as_str()], |row| Ok((row.get::<_, String>(0)?, row.get(1)?)))?
                .map(|row| {
                    let (id, last) = row?;
                    Ok((decode(CALLS, "schedule_id", ScheduleId::try_from(id))?, last))
                }).collect()
        }).await
    }

    pub async fn schedule_limited(
        &self, id: ScheduleId, day: Range<Timestamp>, limit: u32,
    ) -> Result<bool, StorageError> {
        self.call(move |db, _| starts::limited(db, &id, &day, limit)).await
    }

    pub async fn schedule_last_fired(&self, id: ScheduleId) -> Result<Option<Timestamp>, StorageError> {
        self.call(move |db, _| starts::last_time(db, &id)).await
    }

    /// The running runs of the conversation `id`'s schedules, whose message
    /// went to it.
    pub async fn running_runs_in(&self, id: ConversationId) -> Result<Vec<StoredRun>, StorageError> {
        self.call(move |connection, _| {
            connection
                .prepare_cached(&format!(
                    "SELECT {RUN_COLUMNS} FROM schedule_runs
                     WHERE state = 'running' AND input IS NULL
                       AND schedule_id IN (SELECT id FROM schedules WHERE conversation_id = ?1)
                     ORDER BY at"
                ))?
                .query_map([id.as_str()], |row| Ok(run_row(row)))?
                .map(|row| row?)
                .collect()
        })
        .await
    }

    /// Each conversation that owes an outcome, not those still awaiting
    /// delivery. Acknowledging an input requests a fresh check.
    pub async fn conversations_with_runs(&self, user: UserId) -> Result<Vec<ConversationId>, StorageError> {
        self.call(move |db, _| {
            db.prepare(
                "SELECT DISTINCT s.conversation_id FROM schedule_runs r JOIN schedules s ON s.id = r.schedule_id
                 JOIN conversations c ON c.id = s.conversation_id WHERE c.user_id = ?1 AND r.state = 'running'
                   AND r.input IS NULL",
            )?.query_map([user.as_str()], |row| row.get::<_, String>(0))?
                .map(|id| decode(TABLE, "conversation_id", ConversationId::try_from(id?)))
                .collect()
        }).await
    }
}
