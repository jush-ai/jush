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
use jush_conversation_list_protocol::listed;
use jush_plugin_interface::{AgentFacts, SavedRest, PluginError, PluginPort, Scope, conversation_name};
use jush_shared_types::{Attribution, NodeId, ScheduleId, ScheduleRunId, Timestamp};
use jush_web_api_protocol::ids::ConversationId;
use rand::RngCore;
use serde_json::{Map, Value};

use crate::message;
use crate::plan::{self, Plan, PlanError};
use crate::protocol::{
    AgentTurn, ConversationSchedule, LastRun, MonthDay, NEW_NAME, Repeat, RepeatUnit, RunCause, RunNote,
    RunState, ScheduleAgent, ScheduleDto, SchedulePatch, ScheduleRunDto, SchedulesState, Task, Timing, Trigger,
    Weekday,
};
use crate::runs::{self, retry};
use crate::store::{self, Body, DayCount, PendingFinish, Record, Run, Stored};
use crate::{State, Target, ToServer, now};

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
pub fn new_secret() -> String {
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
    Ok(listed(port, conversation).await?.map(|facts| facts.archived))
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
    let (start, until) = today(record, now)?;
    let ran = record
        .runs
        .iter()
        .filter(|run| run.at >= start && run.at < until && run.state != RunState::Skipped)
        .count();
    Some(DayCount { start, ran: u32::try_from(ran).unwrap_or(u32::MAX) })
}

/// When the schedule's daily limit is reached, the start of the next day,
/// from which it runs again; none while runs are left today or it has no
/// limit.
pub(crate) fn limit_reached(record: &Record, now: Timestamp) -> Option<Timestamp> {
    let limit = record.max_runs_per_day?;
    let (start, tomorrow) = today(record, now)?;
    let ran = record.day.filter(|day| day.start == start).or_else(|| recount(record, now)).map_or(0, |day| day.ran);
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
    let Some((start, until)) = today(record, now) else {
        return false;
    };
    let held = record
        .runs
        .iter_mut()
        .find(|run| run.at >= start && run.at < until && matches!(run.note, Some(RunNote::Limit { .. })));
    match held {
        Some(run) => {
            let Some(RunNote::Limit { calls: count, .. }) = &mut run.note else {
                return false;
            };
            if calls == 0 {
                return false;
            }
            *count = count.saturating_add(calls);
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
            unread: record.unread,
            prompt: record.prompt.clone(),
            paused: record.paused,
            next_at: self.next_fire(&stored.id, record, archived, now()),
            ends_at: record.ends_at,
            created_at: record.created_at,
            agent: agent_of(record, agents),
            created_in: record.created_in.clone(),
            edited_in: record.edited_in.clone(),
            runs: record.runs.iter().take(crate::protocol::RUNS_KEPT).map(run_dto).collect(),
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
        let tried = self.tried.borrow().get(id).copied().filter(|at| *at >= record.since);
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
            unread: false,
            prompt: String::new(),
            paused: false,
            held,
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
            last_finish: None,
            finishes: Vec::new(),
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
        new_secret: bool,
        by: Option<AgentTurn>,
        edit: impl Fn(&Record) -> Result<SchedulePatch, PluginError>,
    ) -> Result<(ScheduleDto, Option<String>), ScheduleError> {
        // The product can hold or release the trigger on its own writer.
        // Reapply task edits to the winning list, not a stale whole list.
        loop {
            let _changing = self.changing.lock().await;
            let stored = self.owned(port, conversation, id).await?;
            let patch = edit(&stored.record)?;
            let result = self.save(port, stored, patch, Save::Edit { new_secret }, by.clone()).await;
            match result {
                Err(ScheduleError::Plugin(PluginError::Port { refusal: jush_plugin_interface::PortRefusal::Conflict })) => continue,
                result => return result,
            }
        }
    }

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
        if let Some(unread) = patch.unread {
            schedule.unread = unread;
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
            let facts = listed(port, conversation).await.map_err(PluginError::from)?;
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
        if !new && (before.trigger != schedule.trigger || before.time_zone != schedule.time_zone || resumed || revived) {
            schedule.restart(now);
        }
        let drops = !new && ((schedule.paused && !before.paused) || before.since != schedule.since
            || before.trigger != schedule.trigger || before.time_zone != schedule.time_zone);
        if drops {
            schedule.watch = None;
            schedule.finishes.clear();
        }
        let url = matches!(schedule.trigger, Trigger::Url {});
        let replaced = matches!(save, Save::Edit { new_secret: true });
        if replaced && !url {
            return Err(ScheduleError::NoSecret);
        }
        schedule.updated_at = now;
        // The server finds the user whose core holds the schedule a URL
        // names before the schedule is written, so its first call finds it.
        if url {
            port.starter(serde_json::to_value(ToServer::Owns { schedule: id.clone() }).expect("a message encodes"))
                .await
                .map_err(PluginError::from)?;
        }
        let secret = if url || matches!(before.trigger, Trigger::Url {}) {
            store::change_secret(port, &id, url, replaced).await?
        } else { None };
        let show = matches!(secret, Some(crate::SecretChange::Rotate { .. }));
        let calls = if drops && matches!(before.trigger, Trigger::Url {}) {
            store::release(port, &id, None).await?
        } else { vec![] };
        stored.revision = store::save(port, &stored, calls, secret).await?;
        let secret_shown = if show { store::secret(port, &id).await? } else { None };
        if drops { self.drop_pending(&id) }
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
    pub(crate) async fn remove(&self, port: &PluginPort, stored: &Stored) -> Result<(), PluginError> {
        store::remove(port, stored).await?;
        self.forget(&stored.id);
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
        let _changing = self.changing.lock().await;
        let mut stored = self.owned(port, conversation, id).await?;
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
        let task = task.map(|task| task.id.clone());
        let run = stored.record.start_text(RunCause::Now, now(), task, message::Extra::None);
        stored.revision = store::commit(port, &stored, vec![]).await.map_err(|error| {
            tracing::warn!(event = "schedule_run.start_failed", schedule = %id, %error);
            ScheduleError::NotRecorded
        })?;
        drop(_changing);
        self.work(id);
        self.changed(port).await;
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
        let mut first = true;
        loop {
            let Some(next) = retry(&port, "read triggers", || self.fire_due(&port, first)).await else { break };
            first = false;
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
    async fn fire_due(&self, port: &PluginPort, first: bool) -> Result<Option<Timestamp>, PluginError> {
        let now = now();
        let mut nearest: Option<Timestamp> = None;
        let mut keep = |at: Timestamp| nearest = Some(nearest.map_or(at, |nearest| nearest.min(at)));
        let mut targets = HashMap::new();
        for stored in store::all(port).await? {
            let record = &stored.record;
            if !record.finishes.is_empty() || record.runs.iter().any(|run| run.input.is_some()) || (first && record.working()) {
                self.work(&stored.id);
            }
            let attempt = async {
                let to = record.target();
                let target = match targets.get(&to) {
                    Some(target) => *target,
                    None => {
                        let target = record.availability(port).await?;
                        targets.insert(to, target);
                        target
                    }
                };
                if target == Target::Gone || record.held != (target != Target::Active) {
                    return self.follow_target(port, &stored.id).await;
                }
                if record.over(now) && record.ended { return Ok(()) }
                if let Some(end) = record.ends_at.filter(|end| *end > now) { keep(end) }
                if record.on(false) { self.fire_trigger(port, &stored, now, &mut keep).await? }
                if record.over(now) { self.end_schedule(port, &stored).await? }
                Ok(())
            }.await;
            if let Err(error) = attempt {
                tracing::warn!(event = "schedule.deferred", schedule = %stored.id, %error);
                // Retry this occurrence on the next pass. A failed write
                // must not postpone another schedule's earlier deadline.
                keep(Timestamp::truncate(now.to_jiff() + jiff::SignedDuration::from_secs(1)));
            }
        }
        if first { self.resume_calls(port).await? }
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
                let cursor = record.last_time.unwrap_or(record.since).max(record.since);
                let mut after = cursor.to_jiff();
                let due = plan.due(after, upto.to_jiff());
                if !due.is_empty() {
                    let recorded = self.change(port, &stored.id, |fresh| {
                        if !fresh.on(false) || fresh.since != record.since || fresh.trigger != record.trigger
                            || fresh.ends_at != record.ends_at || fresh.time_zone != record.time_zone
                            || fresh.last_time.unwrap_or(fresh.since).max(fresh.since) != cursor
                        { return None }
                        for (at, task) in due {
                            after = after.max(at);
                            fresh.start_text(RunCause::Time, Timestamp::truncate(at), task.map(str::to_owned), message::Extra::None);
                        }
                        Some(())
                    }).await?;
                    if recorded.is_some() {
                        self.work(&stored.id);
                        self.changed(port).await;
                    } else { self.rearm() }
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
                        let changed = self.change(port, &stored.id, |fresh| {
                            (fresh.since == record.since && fresh.live(false, now) && limit_reached(fresh, now).is_some()
                                && hold_back(fresh, now, 0)).then_some(())
                        }).await?;
                        if changed.is_some() { self.changed(port).await }
                        keep(tomorrow);
                    }
                    Some(_) => keep(due),
                    None if due <= now => self.start_watch(&stored.id, record.since),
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
    async fn end_schedule(&self, port: &PluginPort, stored: &Stored) -> Result<(), PluginError> {
        let record = &stored.record;
        let Some(end) = record.ends_at else { return Ok(()) };
        if record.working() || !record.finishes.is_empty() { return Ok(()) }
        if record.on(false) && matches!(record.trigger, Trigger::Url {}) && self.burst(port, &stored.id, None).await? {
            return Ok(());
        }
        let _changing = self.changing.lock().await;
        let Some(mut fresh) = store::read(port, &stored.id).await? else { return Ok(()) };
        // A missed clock batch, a manual run or an edit may have won.
        // Reread instead of letting an earlier end spend the new timing.
        if fresh.revision != stored.revision { self.rearm(); return Ok(()) }
        if !record.on(false) {
            self.remove(port, &fresh).await?;
        } else {
            let done_of = match &record.trigger {
                Trigger::Done { conversation } => listed(port, conversation).await?
                    .map(|facts| conversation_name(conversation, facts.title.as_deref())),
                _ => None,
            };
            let trigger = message::trigger_words(record, done_of.as_deref());
            let extra = message::Extra::End { woke: record.woke, last: record.last_woke, trigger };
            fresh.record.start_text(RunCause::End, end, None, extra);
            store::commit(port, &fresh, vec![]).await?;
            self.drop_pending(&stored.id);
            self.work(&stored.id);
        }
        drop(_changing);
        self.changed(port).await;
        Ok(())
    }

    pub(crate) async fn target_changed(&self, port: &PluginPort, conversation: &ConversationId) -> Result<(), PluginError> {
        for stored in store::all(port).await? {
            if same(&stored.record.target(), conversation) {
                self.follow_target(port, &stored.id).await?;
                if stored.record.working() { self.work(&stored.id) }
            }
        }
        Ok(())
    }

    async fn follow_target(&self, port: &PluginPort, id: &ScheduleId) -> Result<(), PluginError> {
        let _changing = self.changing.lock().await;
        let Some(mut stored) = store::read(port, id).await? else { return Ok(()) };
        let target = stored.record.availability(port).await?;
        if target == Target::Gone {
            self.remove(port, &stored).await?;
        } else {
            let held = target != Target::Active;
            if !stored.record.hold(held, now()) { return Ok(()) }
            let calls = if held && matches!(stored.record.trigger, Trigger::Url {}) {
                store::release(port, id, None).await?
            } else { vec![] };
            store::commit(port, &stored, calls).await?;
            self.drop_pending(id);
            self.tried.borrow_mut().remove(id);
        }
        drop(_changing);
        self.changed(port).await;
        Ok(())
    }

    /// The host serializes saved ends from a conversation. Accept a
    /// reference before returning, never the busy indicator or an answer
    /// copied from memory. Registration and delivery need not hold it up.
    pub(crate) async fn conversation_running(
        &self, conversation: &ConversationId, saved: Option<SavedRest>, port: &PluginPort,
    ) {
        retry(port, "accept saved end", || self.accept(port, conversation, saved.as_ref())).await;
    }

    async fn accept(
        &self, port: &PluginPort, conversation: &ConversationId, saved: Option<&SavedRest>,
    ) -> Result<(), PluginError> {
        let _changing = self.changing.lock().await;
        for mut stored in store::all(port).await? {
            let record = &mut stored.record;
            if record.working() && same(&record.target(), conversation) { self.work(&stored.id) }
            let Some(rest) = saved else { continue };
            if !matches!(&record.trigger, Trigger::Done { conversation: of } if same(of, conversation))
                || !record.live(false, rest.at) || rest.at < record.since
                || record.last_done.is_some_and(|last| last > rest.at)
                || record.last_finish.as_ref() == Some(&rest.end.id)
                || record.finishes.iter().any(|finish| finish.end == rest.end.id)
                || record.availability(port).await? != Target::Active
            { continue }
            record.last_finish = Some(rest.end.id.clone());
            record.last_done = Some(rest.at);
            record.finishes.push(PendingFinish {
                run: runs::new_run_id(), source: conversation.clone(), end: rest.end.id.clone(), since: record.since, at: rest.at,
            });
            store::commit(port, &stored, vec![]).await?;
            self.work(&stored.id);
        }
        Ok(())
    }

    pub(crate) async fn register_finish(&self, port: &PluginPort, id: &ScheduleId) -> Result<(), PluginError> {
        let _changing = self.changing.lock().await;
        let Some(mut stored) = store::read(port, id).await? else { return Ok(()) };
        let record = &mut stored.record;
        if record.finishes.is_empty() { return Ok(()) }
        let finish = record.finishes.remove(0);
        if record.live(false, finish.at) && record.since == finish.since
            && matches!(&record.trigger, Trigger::Done { conversation } if same(conversation, &finish.source))
            && record.availability(port).await? == Target::Active
        {
            if limit_reached(record, finish.at).is_some() {
                hold_back(record, finish.at, 1);
            } else {
                let body = Body::Finish {
                    prompt: record.prompt.clone(), zone: record.time_zone.clone(), source: finish.source, end: finish.end,
                };
                record.start(finish.run, RunCause::Done, finish.at, None, body);
            }
        }
        store::commit(port, &stored, vec![]).await?;
        drop(_changing);
        self.changed(port).await;
        Ok(())
    }

    /// The conversation was deleted: its schedules go with it.
    pub(crate) async fn conversation_deleted(&self, conversation: &ConversationId, port: &PluginPort) -> Result<(), PluginError> {
        {
            let _changing = self.changing.lock().await;
            for stored in store::all(port).await? {
                if same(&stored.record.conversation, conversation) || same(&stored.record.target(), conversation) {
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
