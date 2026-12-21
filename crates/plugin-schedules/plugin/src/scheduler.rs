//! The schedules of the user's conversations: what `jush schedule` and the
//! Schedules menu read and change, and the scheduler that owns every
//! trigger.
//!
//! While a conversation is archived its schedules wake nothing, which is
//! read from the conversation each time and never written to the
//! schedule's own `paused`.
//!
//! A schedule may end. From its end nothing fires it, and a run of its end
//! tells the conversation so, after the schedule's other runs, and deletes
//! it; one that is off at its end is deleted without a word.
//!
//! The scheduler runs while the core is open. It reads the user's schedules
//! as the core opens and whenever one changes, fires what is due, ends what
//! reached its end, and sleeps until the nearest next time or end, or the
//! next change; nothing polls the values.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use base64::Engine;
use jush_plugin_interface::{AgentFacts, EndedTurn, PluginError, PluginPort, Scope, conversation_name};
use jush_shared_types::{Attribution, NodeId, ScheduleId, ScheduleRunId, Timestamp};
use jush_web_api_protocol::ids::ConversationId;
use rand::RngCore;
use serde_json::{Map, Value};

use crate::message;
use crate::plan::{self, Plan, PlanError};
use crate::protocol::{
    AgentTurn, ConversationSchedule, IfBusy, LastRun, MonthDay, NEW_NAME, Repeat, RepeatUnit, RunCause, RunNote,
    RunState, ScheduleAgent, ScheduleDto, SchedulePatch, ScheduleRunDto, SchedulesState, Task, Timing, Trigger,
    Weekday,
};
use crate::runs::{self, Admit, Fired, Payload};
use crate::store::{self, DayCount, Record, Run, Stored};
use crate::{State, ToServer, now};

/// Why a change of a schedule was refused.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ScheduleError {
    #[error("This conversation has no such schedule.")]
    NotFound,
    #[error("No such conversation.")]
    ConversationNotFound,
    #[error("{0}")]
    Cron(String),
    #[error("{0}")]
    TimeZone(String),
    #[error("{0}")]
    Holidays(String),
    #[error("The schedule has no task {0}.")]
    NoTask(String),
    #[error("The schedule has several tasks: give the one to run.")]
    TaskNeeded,
    #[error("A single trigger has no tasks.")]
    NoTasks,
    #[error("The task has no message to send.")]
    NoMessage,
    #[error("A limit on runs a day is for a change watch, a URL or a when-done trigger.")]
    LimitNotTaken,
    #[error("Only a URL trigger has a secret.")]
    NoSecret,
    #[error("A once schedule ends when it fires, and takes no end.")]
    EndNotTaken,
    /// The end, as the schedule's time zone reads it.
    #[error("The end {0} has passed: give a later one.")]
    EndPassed(String),
    #[error("{0}")]
    NotDoneOf(String),
    /// A run now that could not be recorded, which the log says why of.
    #[error("The run could not be recorded, and did not start.")]
    NotRecorded,
    #[error(transparent)]
    Plugin(#[from] PluginError),
}

impl From<PlanError> for ScheduleError {
    fn from(error: PlanError) -> Self {
        match error {
            PlanError::TimeZone(_) => Self::TimeZone(error.to_string()),
            PlanError::Cron { .. } => Self::Cron(error.to_string()),
            PlanError::Holidays(_) => Self::Holidays(error.to_string()),
        }
    }
}

impl From<ScheduleError> for PluginError {
    fn from(error: ScheduleError) -> Self {
        match error {
            ScheduleError::Plugin(error) => error,
            error => PluginError::failed(error),
        }
    }
}

/// What a write of a schedule is.
#[derive(Clone, Copy)]
enum Save {
    Create,
    /// A change, which may replace a URL trigger's secret.
    Edit { new_secret: bool },
}

/// A new secret: 32 random bytes in URL-safe base64.
fn new_secret() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// 128 random bits as 32 hexadecimal digits.
fn random_id() -> String {
    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// A new task at the cycle's first moment, Monday, the 1st, in January, at
/// 09:00, as Add Task makes it.
pub(crate) fn new_task(prompt: String) -> Task {
    Task {
        id: random_id(),
        time: "09:00".into(),
        days: vec![Weekday::Mon],
        day: MonthDay::Date { date: 1 },
        month: 1,
        holidays: None,
        prompt,
    }
}

/// Whether `a` and `b` name one conversation, whose ids the user's store
/// compares without regard to case.
pub(crate) fn same(a: &ConversationId, b: &ConversationId) -> bool {
    a.as_str().eq_ignore_ascii_case(b.as_str())
}

/// Whether `conversation` is archived; none when it is gone.
pub(crate) async fn archived(port: &PluginPort, conversation: &ConversationId) -> Result<Option<bool>, PluginError> {
    Ok(port.conversation(conversation.clone()).await?.map(|facts| facts.archived))
}

/// The start of the day that holds `now` in the schedule's time zone, and of
/// the next; none for a zone this release does not know.
fn today(record: &Record, now: Timestamp) -> Option<(Timestamp, Timestamp)> {
    let zone = plan::zone(&record.time_zone).ok()?;
    let (today, tomorrow) = plan::day_bounds(now.to_jiff(), &zone);
    Some((Timestamp::truncate(today), Timestamp::truncate(tomorrow)))
}

/// Counts a run that fired at `at` in the day's runs, which the daily
/// limit reads.
pub(crate) fn count_run(record: &mut Record, at: Timestamp, now: Timestamp) {
    let Some((start, _)) = today(record, now) else {
        return;
    };
    if at < start {
        return;
    }
    record.day = Some(match record.day {
        Some(day) if day.start == start => DayCount { start, ran: day.ran + 1 },
        _ => DayCount { start, ran: 1 },
    });
}

/// Takes a run that fired at `at` out of the day's runs, as one that ended
/// skipped.
pub(crate) fn uncount_run(record: &mut Record, at: Timestamp) {
    if let Some(day) = &mut record.day
        && at >= day.start
    {
        day.ran = day.ran.saturating_sub(1);
    }
}

/// The day's count of the runs `record` keeps, of the day that holds `now`
/// in its time zone: those not skipped. What a new time zone counts from.
fn recount(record: &Record, now: Timestamp) -> Option<DayCount> {
    let (start, _) = today(record, now)?;
    let ran = record
        .runs
        .iter()
        .filter(|run| run.at >= start && run.state != RunState::Skipped)
        .count();
    Some(DayCount { start, ran: u32::try_from(ran).unwrap_or(u32::MAX) })
}

/// When the schedule's daily limit is reached, the start of the next day,
/// from which it runs again; none while runs are left today or it has no
/// limit.
pub(crate) fn limit_reached(record: &Record, now: Timestamp) -> Option<Timestamp> {
    let limit = record.max_runs_per_day?;
    let (start, tomorrow) = today(record, now)?;
    let ran = record.day.filter(|day| day.start == start).map_or(0, |day| day.ran);
    (ran >= limit).then_some(tomorrow)
}

/// Counts a trigger the daily limit held back in the day's one skipped
/// run, *Skipped, the limit of 10 runs a day was reached, 7 calls since*,
/// made by the first and grown by each later one. Answers whether that
/// changed the schedule: a watch held back again adds nothing.
pub(crate) fn hold_back(record: &mut Record, now: Timestamp, calls: u32) -> bool {
    let Some(limit) = record.max_runs_per_day else {
        return false;
    };
    let Some((start, _)) = today(record, now) else {
        return false;
    };
    let held = record
        .runs
        .iter_mut()
        .find(|run| run.at >= start && matches!(run.note, Some(RunNote::Limit { .. })));
    match held {
        Some(run) => {
            let Some(RunNote::Limit { calls: count, .. }) = &mut run.note else {
                return false;
            };
            if calls == 0 {
                return false;
            }
            *count += calls;
        }
        None => record.push_run(runs::skipped(runs::cause_of(&record.trigger), now, RunNote::Limit { limit, calls })),
    }
    true
}

fn run_dto(run: &Run) -> ScheduleRunDto {
    ScheduleRunDto {
        id: run.id.clone(),
        cause: run.cause,
        at: run.at,
        task_id: run.task.clone(),
        state: run.state,
        note: run.note.clone(),
        line: run.line.clone(),
        turn: run.turn.clone(),
    }
}

/// The subagent `record` wakes among the conversation's `agents`; none for
/// the main agent, and for an agent the conversation no longer has.
fn agent_of(record: &Record, agents: &[AgentFacts]) -> Option<ScheduleAgent> {
    let node = record.agent.as_ref()?;
    agents.iter().find(|agent| agent.id == *node).map(|agent| ScheduleAgent {
        number: agent.number,
        description: agent.description.clone(),
    })
}

/// The conversation's agents, read only when one of `records` wakes a
/// subagent.
async fn agents_for<'a>(
    port: &PluginPort,
    conversation: &ConversationId,
    mut records: impl Iterator<Item = &'a Record>,
) -> Result<Vec<AgentFacts>, PluginError> {
    if records.any(|record| record.agent.is_some()) {
        Ok(port.agents(conversation.clone()).await?)
    } else {
        Ok(Vec::new())
    }
}

impl State {
    /// Changes the schedule `id` with `change` under the lock, and writes it
    /// when `change` answers something; answers that, none when the
    /// schedule is gone or `change` changed nothing.
    pub(crate) async fn change<T>(
        &self,
        port: &PluginPort,
        id: &ScheduleId,
        change: impl FnOnce(&mut Record) -> Option<T>,
    ) -> Result<Option<T>, PluginError> {
        let _changing = self.changing.lock().await;
        let Some(mut stored) = store::read(port, id).await? else {
            return Ok(None);
        };
        let Some(answer) = change(&mut stored.record) else {
            return Ok(None);
        };
        store::write(port, id, &stored.record, Some(stored.revision)).await?;
        Ok(Some(answer))
    }

    /// The schedules changed: the pages read them again, and the scheduler
    /// looks at their times again.
    pub(crate) async fn changed(&self, port: &PluginPort) {
        if let Err(error) = port.changed(Scope::User).await {
            tracing::warn!(event = "schedules.mark_failed", %error, "the schedules were not marked as changed");
        }
        self.rearm();
    }

    /// The conversation's schedule `id`; any other is not found, so neither
    /// the page nor an agent reaches another conversation's schedule by its
    /// id, which a URL trigger's address shows.
    pub(crate) async fn owned(
        &self,
        port: &PluginPort,
        conversation: &ConversationId,
        id: &ScheduleId,
    ) -> Result<Stored, ScheduleError> {
        if let Some(stored) = store::read(port, id).await?
            && same(&stored.record.conversation, conversation)
        {
            return Ok(stored);
        }
        match archived(port, conversation).await? {
            Some(_) => Err(ScheduleError::NotFound),
            None => Err(ScheduleError::ConversationNotFound),
        }
    }

    /// The conversation's schedules as `jush schedule list` shows them,
    /// newest first.
    pub(crate) async fn list(&self, port: &PluginPort, conversation: &ConversationId) -> Result<Vec<ScheduleDto>, ScheduleError> {
        let archived = archived(port, conversation).await?.ok_or(ScheduleError::ConversationNotFound)?;
        let schedules: Vec<Stored> = store::all(port)
            .await?
            .into_iter()
            .filter(|stored| same(&stored.record.conversation, conversation))
            .collect();
        let agents = agents_for(port, conversation, schedules.iter().map(|stored| &stored.record)).await?;
        Ok(schedules.iter().map(|stored| self.dto(stored, archived, &agents)).collect())
    }

    /// The conversation's schedule `id` as `jush schedule show` shows it.
    pub(crate) async fn show(
        &self,
        port: &PluginPort,
        conversation: &ConversationId,
        id: &ScheduleId,
    ) -> Result<ScheduleDto, ScheduleError> {
        let stored = self.owned(port, conversation, id).await?;
        self.dto_of(port, &stored).await
    }

    async fn dto_of(&self, port: &PluginPort, stored: &Stored) -> Result<ScheduleDto, ScheduleError> {
        let conversation = &stored.record.conversation;
        let archived = archived(port, conversation).await?.unwrap_or(true);
        let agents = agents_for(port, conversation, std::iter::once(&stored.record)).await?;
        Ok(self.dto(stored, archived, &agents))
    }

    fn dto(&self, stored: &Stored, archived: bool, agents: &[AgentFacts]) -> ScheduleDto {
        let record = &stored.record;
        ScheduleDto {
            id: stored.id.clone(),
            name: record.name.clone(),
            trigger: record.trigger.clone(),
            time_zone: record.time_zone.clone(),
            max_runs_per_day: record.max_runs_per_day,
            if_busy: record.if_busy,
            prompt: record.prompt.clone(),
            paused: record.paused,
            next_at: self.next_fire(&stored.id, record, archived, now()),
            ends_at: record.ends_at,
            created_at: record.created_at,
            agent: agent_of(record, agents),
            created_in: record.created_in.clone(),
            edited_in: record.edited_in.clone(),
            runs: record.runs.iter().map(run_dto).collect(),
        }
    }

    /// Every conversation's schedules, as the sidebar and the Schedules
    /// menu read them.
    pub(crate) async fn user_state(&self, port: &PluginPort) -> Result<SchedulesState, PluginError> {
        let mut by_conversation: BTreeMap<ConversationId, Vec<Stored>> = BTreeMap::new();
        for stored in store::all(port).await? {
            by_conversation.entry(stored.record.conversation.clone()).or_default().push(stored);
        }
        let now = now();
        let mut conversations = BTreeMap::new();
        for (conversation, schedules) in by_conversation {
            let Some(archived) = archived(port, &conversation).await? else {
                continue;
            };
            let agents = agents_for(port, &conversation, schedules.iter().map(|stored| &stored.record)).await?;
            let listed = schedules
                .iter()
                .map(|stored| {
                    let record = &stored.record;
                    ConversationSchedule {
                        id: stored.id.clone(),
                        name: record.name.clone(),
                        trigger: record.trigger.clone(),
                        time_zone: record.time_zone.clone(),
                        paused: record.paused,
                        next_at: self.next_fire(&stored.id, record, archived, now),
                        ends_at: record.ends_at,
                        last_run: record.runs.first().map(|run| LastRun {
                            at: run.at,
                            state: run.state,
                            note: run.note.clone(),
                        }),
                        agent: agent_of(record, &agents),
                    }
                })
                .collect();
            conversations.insert(conversation, listed);
        }
        Ok(SchedulesState { conversations })
    }

    /// When the schedule next fires by itself, as its menu says it: before
    /// its end, which is no firing of its trigger.
    fn next_fire(&self, id: &ScheduleId, record: &Record, archived: bool, now: Timestamp) -> Option<Timestamp> {
        if !record.live(archived, now) {
            return None;
        }
        let next = match &record.trigger {
            Trigger::Time { timing } => {
                let plan = Plan::new(timing, &record.time_zone, record.since.to_jiff()).ok()?;
                let after = record.last_time.map_or(now, |last| last.max(now));
                plan.next_after(after.to_jiff()).map(Timestamp::truncate)
            }
            Trigger::Change { every_minutes, .. } => {
                let due = Timestamp::truncate(self.watch_due(id, record, *every_minutes));
                // At its limit it waits for the next day.
                Some(match limit_reached(record, now) {
                    Some(tomorrow) => tomorrow.max(due),
                    None => due,
                })
            }
            // Neither fires at a time of its own.
            Trigger::Url {} | Trigger::Done { .. } => None,
        };
        next.filter(|next| record.ends_at.is_none_or(|end| *next < end))
    }

    /// When a change watch next runs its command: an interval after its
    /// last try, recorded or not, and at once before its first.
    pub(crate) fn watch_due(&self, id: &ScheduleId, record: &Record, every_minutes: u32) -> jiff::Timestamp {
        let recorded = record.watch.as_ref().map(|watch| watch.checked_at);
        let tried = self.tried.borrow().get(id).copied();
        match recorded.max(tried) {
            Some(last) => Plan::every(every_minutes, last.to_jiff())
                .next_after(last.to_jiff())
                .unwrap_or(last.to_jiff()),
            None => record.since.to_jiff(),
        }
    }

    /// `jush schedule create`: a new schedule of `conversation` that wakes
    /// its subagent `agent`, or the main agent for none, from its defaults,
    /// with `patch` over them, which the agent's turn `by` made, with the
    /// labels and the assignment of its work.
    ///
    /// The defaults are *New Schedule*, on, every day with one task at 09:00
    /// in `zone` and no message, which waits while the conversation is busy.
    /// A URL trigger gets its secret at once; the answer carries it when
    /// there is one.
    pub(crate) async fn create(
        &self,
        port: &PluginPort,
        conversation: &ConversationId,
        agent: Option<NodeId>,
        patch: SchedulePatch,
        by: Option<(AgentTurn, Attribution)>,
        zone: String,
    ) -> Result<(ScheduleDto, Option<String>), ScheduleError> {
        let (by, created_for) = by.map_or((None, Attribution::default()), |(turn, attribution)| (Some(turn), attribution));
        let held = archived(port, conversation).await?.ok_or(ScheduleError::ConversationNotFound)?;
        let _changing = self.changing.lock().await;
        let now = now();
        let names: HashSet<String> = store::all(port)
            .await?
            .into_iter()
            .filter(|stored| same(&stored.record.conversation, conversation))
            .map(|stored| stored.record.name)
            .collect();
        let name = (1..)
            .map(|number| match number {
                1 => NEW_NAME.to_owned(),
                number => format!("{NEW_NAME} ({number})"),
            })
            .find(|name| !names.contains(name))
            .expect("the numbers run out after the names");
        let record = Record {
            conversation: conversation.clone(),
            agent,
            name,
            trigger: Trigger::Time {
                timing: Timing::Repeat {
                    repeat: Repeat { every: 1, unit: RepeatUnit::Days, start: None },
                    tasks: vec![new_task(String::new())],
                },
            },
            time_zone: match plan::zone(&zone) {
                Ok(_) => zone,
                Err(_) => "UTC".into(),
            },
            max_runs_per_day: None,
            if_busy: IfBusy::Queue,
            prompt: String::new(),
            paused: false,
            archived: held,
            since: now,
            watch: None,
            created_at: now,
            updated_at: now,
            created_in: by,
            labels: created_for.labels,
            assignment: created_for.assignment_id,
            edited_in: None,
            ends_at: None,
            ended: false,
            woke: 0,
            last_woke: None,
            day: None,
            last_time: None,
            last_done: None,
            deliveries: Vec::new(),
            runs: Vec::new(),
        };
        let stored = Stored {
            id: ScheduleId::try_from(random_id()).expect("32 digits are not empty"),
            record,
            revision: 0,
        };
        self.save(port, stored, patch, Save::Create, None).await
    }

    /// `jush schedule edit`, and the menu's switch, by the agent's turn `by`
    /// or the user for none; with `new_secret`, a URL trigger's secret is
    /// replaced, and the old one stops working at once.
    pub(crate) async fn edit(
        &self,
        port: &PluginPort,
        conversation: &ConversationId,
        id: &ScheduleId,
        patch: SchedulePatch,
        new_secret: bool,
        by: Option<AgentTurn>,
    ) -> Result<(ScheduleDto, Option<String>), ScheduleError> {
        let _changing = self.changing.lock().await;
        let stored = self.owned(port, conversation, id).await?;
        self.save(port, stored, patch, Save::Edit { new_secret }, by).await
    }

    /// Applies `patch` to `stored`, checks the whole, and writes it; a
    /// change of what it does, anything but whether it is on, names `by` as
    /// its last editor. The caller holds the lock.
    async fn save(
        &self,
        port: &PluginPort,
        mut stored: Stored,
        patch: SchedulePatch,
        save: Save,
        by: Option<AgentTurn>,
    ) -> Result<(ScheduleDto, Option<String>), ScheduleError> {
        let new = matches!(save, Save::Create);
        let id = stored.id.clone();
        let schedule = &mut stored.record;
        // Turning a schedule off or on changes nothing the checks below read,
        // so a schedule a later time zone or holiday table no longer takes can
        // still be turned off; nor does it change who last said what it does.
        let only_paused = matches!(save, Save::Edit { new_secret: false })
            && patch == SchedulePatch { paused: patch.paused, ..SchedulePatch::default() };
        if !new && !only_paused {
            schedule.edited_in = by;
        }
        let now = now();
        let before = schedule.clone();
        if let Some(name) = patch.name {
            schedule.name = name.into_string();
        }
        if let Some(trigger) = patch.trigger {
            schedule.trigger = trigger;
        }
        if let Some(zone) = patch.time_zone {
            schedule.time_zone = zone;
        }
        // The day's runs are counted again in its new time zone's day.
        if schedule.time_zone != before.time_zone {
            schedule.day = recount(schedule, now);
        }
        if let Some(limit) = patch.max_runs_per_day {
            schedule.max_runs_per_day = limit;
        }
        if let Some(if_busy) = patch.if_busy {
            schedule.if_busy = if_busy;
        }
        if let Some(prompt) = patch.prompt {
            schedule.prompt = prompt;
        }
        if let Some(paused) = patch.paused {
            schedule.paused = paused;
        }
        if let Some(ends_at) = patch.ends_at {
            schedule.ends_at = ends_at;
            // A new end has not run yet.
            schedule.ended = false;
        }
        // A new end is still to come.
        if let Some(Some(end)) = patch.ends_at
            && end <= now
        {
            let zone = plan::zone(&schedule.time_zone)?;
            let local = end.to_jiff().to_zoned(zone).strftime("%Y-%m-%d %H:%M").to_string();
            return Err(ScheduleError::EndPassed(format!("{local} {}", schedule.time_zone)));
        }
        // A once schedule ends when it fires: one given an end is refused,
        // and a trigger changed to once drops the end it had, as a trigger
        // changed to a time drops its daily limit.
        if matches!(schedule.trigger, Trigger::Time { timing: Timing::Once { .. } }) && schedule.ends_at.is_some() {
            if patch.ends_at.flatten().is_some() {
                return Err(ScheduleError::EndNotTaken);
            }
            schedule.ends_at = None;
        }
        // Each part is checked as a whole schedule needs it.
        if !only_paused {
            plan::zone(&schedule.time_zone)?;
            if let Trigger::Time { timing } = &schedule.trigger {
                Plan::new(timing, &schedule.time_zone, now.to_jiff())?;
            }
            // A task's place is checked even while it has no message or no
            // working day, so what the schedule holds is always a place the
            // table has.
            for task in runs::tasks_of(&schedule.trigger).unwrap_or_default() {
                if let Some(place) = &task.holidays
                    && crate::holidays::calendar(place).is_none()
                {
                    return Err(PlanError::Holidays(place.country.clone()).into());
                }
            }
        }
        // A when-done trigger names another conversation of the user that is
        // not archived as it is set, by its id as the conversation spells
        // it; one archived or deleted later runs nothing.
        if let Trigger::Done { conversation } = &schedule.trigger
            && before.trigger != schedule.trigger
        {
            let facts = port.conversation(conversation.clone()).await.map_err(PluginError::from)?;
            let conversation = match facts {
                Some(facts) if !facts.archived => facts.id,
                Some(_) => {
                    return Err(ScheduleError::NotDoneOf(format!(
                        "conversation {conversation} is archived, and only the user restores it"
                    )));
                }
                None => {
                    return Err(ScheduleError::NotDoneOf(format!(
                        "no conversation {conversation} (see `jush conversation list`)"
                    )));
                }
            };
            schedule.trigger = Trigger::Done { conversation: conversation.clone() };
            let conversation = &conversation;
            if same(conversation, &schedule.conversation) {
                return Err(ScheduleError::NotDoneOf(
                    "--when-done names another conversation; this one's end is its own turn's end".into(),
                ));
            }
            if wakes_back(port, &id, &schedule.conversation, conversation).await? {
                return Err(ScheduleError::NotDoneOf(format!(
                    "conversation {conversation} already runs when this one finishes, through when-done schedules, so each would run the other without end"
                )));
            }
        }
        if schedule.max_runs_per_day.is_some() && !schedule.trigger.takes_limit() {
            if patch.max_runs_per_day.flatten().is_some() {
                return Err(ScheduleError::LimitNotTaken);
            }
            // A trigger that changed to a time drops the limit it had.
            schedule.max_runs_per_day = None;
        }
        // A schedule counts from when it was set or turned on, or given a
        // new end after its end came: what it would have fired while it was
        // off, or over, never fires.
        let revived = before.over(now) && !schedule.over(now);
        let resumed = before.paused && !schedule.paused;
        if new || before.trigger != schedule.trigger || before.time_zone != schedule.time_zone || resumed || revived {
            schedule.since = now;
        }
        // A watch whose command changed, or that was turned on or given a
        // new end after its end came, records its output first: a change
        // while it was off fires nothing.
        let command = |trigger: &Trigger| match trigger {
            Trigger::Change { command, .. } => Some(command.clone()),
            _ => None,
        };
        if command(&before.trigger) != command(&schedule.trigger) || resumed || revived {
            schedule.watch = None;
        }
        // A pause or another trigger drops what was pending, before the
        // change is written, so nothing from before it fires.
        let drops = !new && ((schedule.paused && !before.paused) || before.trigger != schedule.trigger);
        if drops {
            self.drop_pending(&id);
        }
        let url = matches!(schedule.trigger, Trigger::Url {});
        let replaced = matches!(save, Save::Edit { new_secret: true });
        if replaced && !url {
            return Err(ScheduleError::NoSecret);
        }
        let has_secret = !new && store::secret(port, &id).await?.is_some();
        schedule.updated_at = now;
        // The server finds the user whose core holds the schedule a URL
        // names before the schedule is written, so its first call finds it.
        if url {
            port.starter(serde_json::to_value(ToServer::Owns { schedule: id.clone() }).expect("a message encodes"))
                .await
                .map_err(PluginError::from)?;
        }
        let mut secret_shown = None;
        if url && (!has_secret || replaced) {
            let secret = new_secret();
            store::set_secret(port, &id, Some(secret.clone())).await?;
            secret_shown = Some(secret);
        } else if !url && has_secret {
            store::set_secret(port, &id, None).await?;
        }
        let revision = (!new).then_some(stored.revision);
        stored.revision = store::write(port, &id, &stored.record, revision).await?;
        if drops {
            store::drop_calls(port, &id).await?;
        }
        self.tried.borrow_mut().remove(&id);
        self.changed(port).await;
        Ok((self.dto_of(port, &stored).await?, secret_shown))
    }

    /// `jush schedule delete`, and the menu's Delete: the schedule goes with
    /// its runs.
    pub(crate) async fn delete(
        &self,
        port: &PluginPort,
        conversation: &ConversationId,
        id: &ScheduleId,
    ) -> Result<Stored, ScheduleError> {
        let stored = {
            let _changing = self.changing.lock().await;
            let stored = self.owned(port, conversation, id).await?;
            self.remove(port, &stored).await?;
            stored
        };
        self.changed(port).await;
        Ok(stored)
    }

    /// Removes the schedule `stored`: what the plugin holds of it in memory
    /// goes, and the server forgets its URL. The caller holds the lock.
    async fn remove(&self, port: &PluginPort, stored: &Stored) -> Result<(), PluginError> {
        self.forget(&stored.id);
        store::remove(port, stored).await?;
        let deleted = serde_json::to_value(ToServer::Deleted { schedule: stored.id.clone() }).expect("a message encodes");
        // A failure leaves a URL the server routes to this core, which
        // refuses its calls.
        if let Err(error) = port.starter(deleted).await {
            tracing::warn!(event = "schedules.owner_kept", schedule = %stored.id, %error, "a deleted schedule's owner was not forgotten");
        }
        Ok(())
    }

    /// What the plugin holds of the schedule `id`, which is deleted: its
    /// burst and its check stop, and its watch's last try goes.
    fn forget(&self, id: &ScheduleId) {
        self.drop_pending(id);
        let gone = self.pending.borrow_mut().remove(id);
        drop(gone);
        self.tried.borrow_mut().remove(id);
    }

    /// Deletes the schedule `id` of `conversation`, as it ends or is spent,
    /// while `still` holds of it as it is then: one set anew meanwhile
    /// stays. A failure is logged, and the schedule stays.
    pub(crate) async fn delete_spent(
        &self,
        port: &PluginPort,
        conversation: &ConversationId,
        id: &ScheduleId,
        still: impl FnOnce(&Record) -> bool,
    ) {
        let deleted = async {
            let _changing = self.changing.lock().await;
            let stored = self.owned(port, conversation, id).await?;
            if !still(&stored.record) {
                return Ok(false);
            }
            self.remove(port, &stored).await?;
            Ok::<_, ScheduleError>(true)
        }
        .await;
        match deleted {
            Ok(true) => self.changed(port).await,
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(event = "schedule.spent_not_deleted", %conversation, schedule = %id, %error, "a spent schedule stays");
            }
        }
    }

    /// `jush schedule run`: a run whatever the timing, the daily limit or
    /// whether the schedule is paused, of the repeat's task `task`, which
    /// may be left out when the repeat has only one. Answers the schedule
    /// and the run as it started.
    pub(crate) async fn run_now(
        &self,
        port: &PluginPort,
        conversation: &ConversationId,
        id: &ScheduleId,
        task: Option<String>,
    ) -> Result<(Stored, Run), ScheduleError> {
        let stored = self.owned(port, conversation, id).await?;
        let task = match (runs::tasks_of(&stored.record.trigger), task) {
            (None, None) => None,
            (None, Some(_)) => return Err(ScheduleError::NoTasks),
            (Some([only]), None) => Some(only),
            (Some(_), None) => return Err(ScheduleError::TaskNeeded),
            (Some(tasks), Some(id)) => {
                Some(tasks.iter().find(|each| each.id == id).ok_or(ScheduleError::NoTask(id))?)
            }
        };
        if task.is_some_and(|task| jush_shared_types::is_blank(&task.prompt)) {
            return Err(ScheduleError::NoMessage);
        }
        let fired = Fired {
            cause: RunCause::Now,
            at: now(),
            task: task.map(|task| task.id.clone()),
            payload: Payload::None,
        };
        let run = self
            .fire(port, &stored.id, fired, |_| Admit::Run)
            .await
            .ok_or(ScheduleError::NotRecorded)?;
        Ok((stored, run))
    }

    /// Fires the schedules of the user as their times come, until the core
    /// closes, which stops `port`'s request.
    ///
    /// It settles the runs a closed core left running, starts again the
    /// bursts of the calls that wait, then fires what is due, starts the
    /// change watches whose time came, ends the schedules whose end came,
    /// and sleeps until the nearest next time or end, or a change of the
    /// schedules. A time that passed while the core was closed fires once,
    /// and an end that did comes after it.
    pub(crate) async fn follow(&self, port: PluginPort) {
        self.opened.send_replace(Some(port.clone()));
        self.settle_left(&port).await;
        self.resume_calls(&port).await;
        loop {
            let next = match self.fire_due(&port).await {
                Ok(next) => next,
                Err(error) => {
                    // The next change or the next start reads them again.
                    tracing::warn!(event = "schedules.read_failed", %error, "the schedules were not read");
                    None
                }
            };
            let wait = next.map(|next| {
                Duration::try_from(next.to_jiff().duration_since(now().to_jiff())).unwrap_or(Duration::ZERO)
            });
            tokio::select! {
                () = async {
                    match wait {
                        Some(wait) => tokio::time::sleep(wait).await,
                        None => std::future::pending().await,
                    }
                } => {}
                () = self.wake.notified() => {}
                () = port.cancelled() => break,
            }
        }
        // The core closes: its bursts' waits and its checks stop.
        self.opened.send_replace(None);
        let pending = std::mem::take(&mut *self.pending.borrow_mut());
        drop(pending);
        self.tried.borrow_mut().clear();
    }

    /// Fires every schedule whose time came, ends every one whose end came,
    /// and answers the nearest next time or end. A schedule whose
    /// conversation is gone goes with it, and one whose conversation was
    /// archived or restored since the last look follows that first.
    async fn fire_due(&self, port: &PluginPort) -> Result<Option<Timestamp>, PluginError> {
        let now = now();
        let mut nearest: Option<Timestamp> = None;
        let mut keep = |at: Timestamp| nearest = Some(nearest.map_or(at, |nearest| nearest.min(at)));
        let mut conversations: HashMap<ConversationId, Option<bool>> = HashMap::new();
        for stored in store::all(port).await? {
            let conversation = &stored.record.conversation;
            let archived = match conversations.get(conversation) {
                Some(archived) => *archived,
                None => {
                    let archived = archived(port, conversation).await?;
                    conversations.insert(conversation.clone(), archived);
                    archived
                }
            };
            let Some(archived) = archived else {
                self.delete_spent(port, conversation, &stored.id, |_| true).await;
                continue;
            };
            // Its next look, which this wakes, reads it as it is now.
            if stored.record.archived != archived {
                self.follow_archive(port, &stored.id, archived).await?;
                continue;
            }
            let record = &stored.record;
            let over = record.over(now);
            // One whose end ran waits for a new end, which `edit` sets.
            if over && record.ended {
                continue;
            }
            if let Some(end) = record.ends_at
                && !over
            {
                keep(end);
            }
            if record.on(archived) {
                self.fire_trigger(port, &stored, now, &mut keep).await?;
            }
            if over {
                self.end_schedule(port, &stored, archived).await?;
            }
        }
        Ok(nearest)
    }

    /// Fires what of the schedule's trigger is due at `now`, before its
    /// end: a time missed before an end that passed while the core was
    /// closed fires before the end. `keep` takes the trigger's next time.
    async fn fire_trigger(
        &self,
        port: &PluginPort,
        stored: &Stored,
        now: Timestamp,
        keep: &mut impl FnMut(Timestamp),
    ) -> Result<(), PluginError> {
        let record = &stored.record;
        let over = record.over(now);
        // A time at its end fires no more than a later one, as its menu's
        // next time says.
        let upto = match record.ends_at {
            Some(end) if over => Timestamp::truncate(end.to_jiff() - jiff::SignedDuration::from_millis(1)),
            _ => now,
        };
        match &record.trigger {
            Trigger::Time { timing } => {
                let Ok(plan) = Plan::new(timing, &record.time_zone, record.since.to_jiff()) else {
                    return Ok(());
                };
                let mut after = record.last_time.unwrap_or(record.since).to_jiff();
                let read = record.set_at();
                // Each task due runs as its own run, once for its latest
                // missed time; in time order, so the last fired is the
                // latest.
                for (due, task) in plan.due(after, upto.to_jiff()) {
                    let fired = Fired::time(Timestamp::truncate(due), task.map(str::to_owned));
                    self.fire(port, &stored.id, fired, |fresh| Admit::when(fresh.set_at() == read)).await;
                    after = after.max(due);
                }
                if !over && let Some(next) = plan.next_after(after) {
                    keep(Timestamp::truncate(next));
                }
            }
            // From its end, its watch runs no more.
            Trigger::Change { .. } if over => {}
            Trigger::Change { every_minutes, .. } => {
                if self.checking(&stored.id) {
                    return Ok(());
                }
                let due = Timestamp::truncate(self.watch_due(&stored.id, record, *every_minutes));
                match limit_reached(record, now) {
                    // The limit holds back the command only once it is
                    // due; until then nothing was skipped.
                    Some(tomorrow) if due <= now => {
                        self.count_held_back(port, &stored.id, 0).await?;
                        keep(tomorrow);
                    }
                    Some(_) => keep(due),
                    None if due <= now => self.start_watch(&stored.id),
                    None => keep(due),
                }
            }
            // A URL fires when it is called, a when-done trigger as its
            // conversation stops running (`Self::done`).
            Trigger::Url {} | Trigger::Done { .. } => {}
        }
        Ok(())
    }

    /// The schedule's end came: what it had under way stops, and a run of
    /// its end tells its conversation, which deletes it once its message
    /// reached the conversation (`end_run`). One that is off at its end,
    /// paused or held while its conversation is archived, is deleted
    /// without waking it.
    ///
    /// The end's message comes after every message of the schedule's runs:
    /// the URL's calls that came before the end, and wait for their burst's
    /// quiet or a run's end, start their run first, and the end waits until
    /// no run of the schedule works, whose end passes the scheduler again.
    async fn end_schedule(&self, port: &PluginPort, stored: &Stored, archived: bool) -> Result<(), PluginError> {
        let record = &stored.record;
        let Some(end) = record.ends_at else {
            return Ok(());
        };
        self.drop_pending(&stored.id);
        let read = record.set_at();
        if !record.on(archived) {
            tracing::info!(event = "schedule.ended_off", schedule = %stored.id, conversation = %record.conversation, "a schedule that was off reached its end");
            self.delete_spent(port, &record.conversation, &stored.id, |fresh| fresh.set_at() == read).await;
            return Ok(());
        }
        if matches!(record.trigger, Trigger::Url {}) {
            let calls = store::take_calls(port, &stored.id).await?;
            if !calls.is_empty() {
                // They came before the end, and run before it.
                let fired = Fired { cause: RunCause::Url, at: now(), task: None, payload: Payload::Calls(calls) };
                self.fire(port, &stored.id, fired, |_| Admit::Run).await;
                return Ok(());
            }
        }
        if record.working() {
            return Ok(());
        }
        let done_of = match &record.trigger {
            Trigger::Done { conversation } => port
                .conversation(conversation.clone())
                .await
                .ok()
                .flatten()
                .map(|facts| conversation_name(conversation, facts.title.as_deref())),
            _ => None,
        };
        let trigger = message::trigger_words(record, done_of.as_deref());
        let fired = Fired { cause: RunCause::End, at: end, task: None, payload: Payload::End { trigger } };
        // A run this pass fired before it, as for a time a closed core
        // missed, holds the end back until that run's end passes here again.
        self.fire(port, &stored.id, fired, |fresh| {
            Admit::when(fresh.set_at() == read && !fresh.ended && !fresh.working())
        })
        .await;
        Ok(())
    }

    /// The schedule's conversation was archived or restored since the
    /// scheduler last looked. Archived, it wakes nothing, which its reads
    /// say by themselves, and what it had under way drops, as a pause drops
    /// it; restored, it counts from now, a watch recording its output first.
    async fn follow_archive(&self, port: &PluginPort, id: &ScheduleId, archived: bool) -> Result<(), PluginError> {
        self.drop_pending(id);
        if archived {
            store::drop_calls(port, id).await?;
        } else {
            self.tried.borrow_mut().remove(id);
        }
        let now = now();
        self.change(port, id, |record| {
            if record.archived == archived {
                return None;
            }
            record.archived = archived;
            if !archived {
                record.since = now;
                record.watch = None;
            }
            Some(())
        })
        .await?;
        self.changed(port).await;
        Ok(())
    }

    /// Counts a trigger the daily limit held back (`hold_back`).
    pub(crate) async fn count_held_back(&self, port: &PluginPort, id: &ScheduleId, calls: u32) -> Result<(), PluginError> {
        let now = now();
        let changed = self.change(port, id, |record| hold_back(record, now, calls).then_some(())).await?;
        if changed.is_some() {
            self.changed(port).await;
        }
        Ok(())
    }

    /// `conversation` started or stopped running: the runs whose message
    /// went there settle, and as it stops after a turn ended, each schedule
    /// that waits for it to finish runs.
    pub(crate) async fn conversation_running(
        &self,
        conversation: &ConversationId,
        running: bool,
        last_turn: Option<EndedTurn>,
        port: &PluginPort,
    ) {
        self.settle(port, conversation).await;
        if !running && let Some(turn) = last_turn {
            if let Err(error) = self.done(port, conversation, turn).await {
                tracing::warn!(event = "schedule.done_not_fired", %conversation, %error, "the schedules waiting for a conversation to finish were not run");
            }
        }
    }

    /// `conversation` finished working, its last turn `turn`: runs each
    /// schedule that waits for it and was set before that turn ended,
    /// unless the day's limit holds it back. A finish told again, as after
    /// the core opened, runs nothing. The finish is recorded with its run,
    /// in one write.
    async fn done(&self, port: &PluginPort, conversation: &ConversationId, turn: EndedTurn) -> Result<(), PluginError> {
        let now = now();
        let waiting: Vec<Stored> = store::all(port)
            .await?
            .into_iter()
            .filter(|stored| matches!(&stored.record.trigger, Trigger::Done { conversation: of } if same(of, conversation)))
            .collect();
        if waiting.is_empty() {
            return Ok(());
        }
        let title = port.conversation(conversation.clone()).await?.and_then(|facts| facts.title);
        let finished = message::Finished { conversation: conversation.clone(), title, end: turn.clone() };
        for stored in waiting {
            let Some(archived) = archived(port, &stored.record.conversation).await? else {
                continue;
            };
            if !stored.record.live(archived, now) {
                continue;
            }
            let fired = Fired {
                cause: RunCause::Done,
                at: now,
                task: None,
                payload: Payload::Done(finished.clone()),
            };
            self.fire(port, &stored.id, fired, |record| {
                let after = record.last_done.map_or(record.since, |last| last.max(record.since));
                if !record.live(archived, now) || turn.at <= after {
                    return Admit::No;
                }
                record.last_done = Some(turn.at);
                if limit_reached(record, now).is_some() {
                    hold_back(record, now, 1);
                    return Admit::Hold;
                }
                Admit::Run
            })
            .await;
        }
        Ok(())
    }

    /// The conversation was deleted: its schedules go with it.
    pub(crate) async fn conversation_deleted(&self, conversation: &ConversationId, port: &PluginPort) -> Result<(), PluginError> {
        {
            let _changing = self.changing.lock().await;
            for stored in store::all(port).await? {
                if same(&stored.record.conversation, conversation) {
                    self.remove(port, &stored).await?;
                }
            }
        }
        self.changed(port).await;
        Ok(())
    }

    /// The agent that worked for the plugin's message of `facts` ran `jush
    /// notify send`: that run notified, and one that already ended Done
    /// ends Notified.
    pub(crate) async fn notified(&self, facts: &Map<String, Value>, port: &PluginPort) -> Result<(), PluginError> {
        let text = |name: &str| facts.get(name).and_then(Value::as_str);
        let (Some(schedule), Some(run)) = (text("scheduleId"), text("runId")) else {
            return Ok(());
        };
        let (Ok(schedule), Ok(run)) = (ScheduleId::try_from(schedule), ScheduleRunId::try_from(run)) else {
            return Ok(());
        };
        let changed = self
            .change(port, &schedule, |record| {
                let run = record.run_mut(&run)?;
                run.notified = true;
                if run.state == RunState::Done {
                    run.state = RunState::Notified;
                }
                Some(())
            })
            .await?;
        if changed.is_some() {
            self.changed(port).await;
        }
        Ok(())
    }
}

/// Whether `watched` runs when `conversation` finishes, through the user's
/// when-done schedules other than `schedule`, paused ones too, which run
/// once turned on.
async fn wakes_back(
    port: &PluginPort,
    schedule: &ScheduleId,
    conversation: &ConversationId,
    watched: &ConversationId,
) -> Result<bool, PluginError> {
    let watches: Vec<(ConversationId, ConversationId)> = store::all(port)
        .await?
        .into_iter()
        .filter(|each| each.id != *schedule)
        .filter_map(|each| match each.record.trigger {
            Trigger::Done { conversation: of } => Some((of, each.record.conversation)),
            _ => None,
        })
        .collect();
    let mut reached = vec![conversation.clone()];
    let mut next = vec![conversation.clone()];
    while let Some(finished) = next.pop() {
        for (of, runs) in &watches {
            if same(of, &finished) && !reached.iter().any(|each| same(each, runs)) {
                if same(runs, watched) {
                    return Ok(true);
                }
                reached.push(runs.clone());
                next.push(runs.clone());
            }
        }
    }
    Ok(false)
}
