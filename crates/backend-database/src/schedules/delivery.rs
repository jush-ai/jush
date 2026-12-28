//! Being in the run history proves neither delivery nor a right to settle.
//! Only the two work queries below issue active runs. A receipt refers to
//! the input found in the saved tree or saved by the live inbox, never a
//! second run supplied by the caller.

use jush_shared_types::{NodeId, QueuedMessage, ScheduleId, ScheduleMark, ScheduleRunId, Timestamp, TurnId, UserContentBlock};
use jush_web_api_protocol::ids::ConversationId;
use rusqlite::OptionalExtension;

use super::{
    Body, ControlService, RUN_COLUMNS, RUNS, RunCause, RunInput, StorageError, StoredRun, StoredSchedule,
    json, release_calls, run_row, select_schedule,
};
use crate::conversations::ConversationStores;
use crate::tree;

pub struct ActiveRun(StoredRun);

impl ActiveRun {
    pub fn record(&self) -> &StoredRun { &self.0 }
}

pub struct RunReceipt<'a>(&'a ActiveRun);

pub struct PendingRun {
    schedule: StoredSchedule,
    active: ActiveRun,
    since: Timestamp,
    name: String,
    unread: bool,
}

/// The shard owns live sessions. Release admission after enqueueing, but
/// keep that same session alive until it saves or closes.
pub trait ScheduleInbox {
    type Session;

    fn enqueue(
        &self, to: &ConversationId, message: QueuedMessage,
    ) -> impl Future<Output = Result<Option<Self::Session>, String>>;

    fn save(&self, id: &ScheduleRunId, session: Self::Session) -> impl Future<Output = Option<()>>;
}

impl PendingRun {
    pub fn schedule(&self) -> &StoredSchedule { &self.schedule }
    pub fn active(&self) -> &ActiveRun { &self.active }
    pub fn name(&self) -> &str { &self.name }

    pub fn applies(&self, current: &StoredSchedule) -> bool {
        self.active.record().cause == RunCause::Now || (current.on() && current.since == self.since)
    }

    fn turn(&self) -> &TurnId {
        self.active.record().turn.as_ref().expect("a pending input has an ID")
    }

    /// Check before opening a device. A pause, edit or withdrawal can't
    /// undo delivery, even if the selected branch no longer has the input.
    pub async fn receipt(&self, stores: &ConversationStores) -> Result<Option<RunReceipt<'_>>, StorageError> {
        let to = &self.schedule.conversation;
        let root = NodeId::try_from(to.as_str()).expect("a conversation ID is a node ID");
        let turn = self.turn().clone();
        let saved = stores.read(to, move |db| tree::received_schedule(db, &root, &turn)).await?;
        Ok((saved == Some(true)).then_some(RunReceipt(&self.active)))
    }

    pub async fn send_to(&self, inbox: &impl ScheduleInbox, text: String) -> Result<Option<RunReceipt<'_>>, String> {
        let run = self.active.record();
        let message = QueuedMessage {
            comments: Vec::new(), id: self.turn().clone(), content: vec![UserContentBlock::Text { text }],
            schedule: Some(ScheduleMark {
                schedule_id: run.schedule.clone(), run_id: run.id.clone(), name: self.name.clone(), at: run.at, unread: self.unread,
            }),
        };
        let Some(session) = inbox.enqueue(&self.schedule.conversation, message).await? else { return Ok(None) };
        Ok(inbox.save(&run.id, session).await.map(|()| RunReceipt(&self.active)))
    }
}

impl ControlService {
    /// Equal times keep the order in which the clock recorded the tasks.
    pub async fn next_run_input(&self, id: ScheduleId) -> Result<Option<(PendingRun, Body)>, StorageError> {
        self.read(move |db, _| {
            let record = db.query_row(
                &format!("SELECT {RUN_COLUMNS}, input FROM schedule_runs
                          WHERE schedule_id = ?1 AND state = 'running' AND input IS NOT NULL ORDER BY at, rowid LIMIT 1"),
                [id.as_str()], |row| Ok((run_row(row), row.get::<_, String>("input")?)),
            ).optional()?;
            let Some((run, text)) = record else { return Ok(None) };
            let run = run?;
            let RunInput { since, name, unread, body } = json(RUNS, "input", &text)?;
            Ok(select_schedule(db, &run.schedule)?.map(|schedule| {
                (PendingRun { schedule, active: ActiveRun(run), since, name, unread }, body)
            }))
        }).await
    }

    pub async fn acknowledge_run(&self, receipt: &RunReceipt<'_>) -> Result<(), StorageError> {
        let run = receipt.0.record();
        let (id, cause) = (run.id.clone(), run.cause);
        self.call(move |db, _| {
            let tx = db.transaction()?;
            tx.execute("UPDATE schedule_runs SET input = NULL WHERE id = ?1 AND input IS NOT NULL", [id.as_str()])?;
            if cause == RunCause::Url { release_calls(&tx, &id)?; }
            Ok(tx.commit()?)
        }).await
    }

    /// Runs that can now settle, including old rows with no message ID.
    pub async fn running_runs_in(&self, id: ConversationId) -> Result<Vec<ActiveRun>, StorageError> {
        self.call(move |connection, _| {
            connection
                .prepare_cached(&format!(
                    "SELECT {RUN_COLUMNS} FROM schedule_runs
                     WHERE state = 'running' AND input IS NULL
                       AND schedule_id IN (SELECT id FROM schedules WHERE conversation_id = ?1)
                     ORDER BY at"
                ))?
                .query_map([id.as_str()], |row| Ok(run_row(row)))?
                .map(|row| row?.map(ActiveRun))
                .collect()
        })
        .await
    }
}
