//! The schedules of the user's conversations in their shard: what a
//! conversation's metadata lists and `jush schedule` reads and changes, the
//! scheduler that owns every trigger, a run from its trigger to its turn's
//! end, the change watches, and the calls of the URL triggers.
//!
//! A schedule belongs to one conversation and wakes only the agent of it that
//! created it (`AgentServer::wake`); the conversation's deletion deletes it,
//! and while the conversation, or the one a subagent belongs to, is archived,
//! or the conversation is a subagent's that was stopped, it wakes nothing,
//! which is read from the conversation's state and never written to the
//! schedule's own `paused`. A subagent that ended by itself goes on with a
//! run's message.
//!
//! The scheduler is one task per shard. It reads the user's schedules when
//! the shard starts and whenever one changes, fires what is due, and sleeps
//! until the nearest next time or the next change; nothing polls the table.

pub(crate) mod commands;
pub(crate) mod holidays;
mod hooks;
pub(crate) mod message;
mod runs;
pub(crate) mod plan;
mod watch;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use base64::Engine;
use jush_backend_database::StorageError;
use jush_agent_store::Placement;
use jush_backend_database::schedules::{Occurrence, RunCause, StoredRun, StoredSchedule};
use jush_backend_database::tree;
use jush_backend_page_sync::Part;
use jush_backend_providers::vault::seal::Row;
use jush_shared_types::{NodeId, ScheduleId, Timestamp};
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use jush_web_api_protocol::schedules::{
    ConversationSchedule, LastRun, MonthDay, NEW_NAME, RUNS_SHOWN, Repeat, RepeatUnit, ScheduleAgent,
    ScheduleDto, SchedulePatch, ScheduleRunDto, Task, Timing, Trigger, Weekday,
};
use rand::RngCore;
use tokio::sync::Notify;
use tokio::time::Instant;

use crate::shard::Shard;
use plan::{Plan, PlanError};

pub use hooks::{CALLS_PER_MINUTE, HookAnswer, HookCall, HookLimits};

/// What the shard keeps of its schedules between their records' reads.
#[derive(Default)]
pub(crate) struct Schedules {
    /// Rearms the scheduler: a change leaves a permit, so a change made
    /// while it reads is not missed.
    wake: Notify,
    /// What each schedule has under way.
    pending: RefCell<HashMap<ScheduleId, Pending>>,
    /// Active change-watch checks running on a device, keyed by each check's
    /// unique `tool_use_id` so a background process left behind by an earlier
    /// check cannot regain RPC access when a later check starts.
    active_watches: RefCell<HashSet<(ConversationId, DeviceId, NodeId, String)>>,
    /// A change during a check asks for another pass, not another writer.
    checks: RefCell<HashMap<runs::Check, bool>>,
}

/// A committed pause or replacement drops the timer or cancels the check.
enum Pending {
    Burst(hooks::Burst),
    Checking(tokio_util::sync::DropGuard),
    /// Count the interval from the last attempt even on an offline device.
    Tried(Timestamp),
}

/// Why a change of a schedule was refused.
#[derive(Debug, thiserror::Error)]
pub enum ScheduleError {
    #[error("This conversation has no such schedule.")]
    NotFound,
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
    #[error("A subagent's runs report to its parent and mark nothing unread; `jush notify send` tells the user.")]
    UnreadNotTaken,
    #[error("Only a URL trigger has a secret.")]
    NoSecret,
    #[error("{0}")]
    NotDoneOf(String),
    #[error(transparent)]
    Storage(#[from] StorageError),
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
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A new schedule's id.
fn new_schedule_id() -> ScheduleId {
    ScheduleId::try_from(random_id()).expect("32 digits are not empty")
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

impl Shard {
    fn drop_pending(&self, id: &ScheduleId) {
        let pending = self.schedules().pending.borrow_mut().remove(id);
        drop(pending);
    }

    /// The scheduler's wake-up.
    pub(crate) fn rearm_schedules(&self) {
        self.schedules().wake.notify_one();
    }

    /// The conversation's schedules changed: its pages receive them in its
    /// metadata, and the scheduler looks at their times again.
    pub(crate) fn schedules_changed(&self, conversation: &ConversationId) {
        self.mark(Part::Conversation(conversation.clone()));
        self.mark(Part::Metadata(conversation.clone()));
        self.rearm_schedules();
    }

    /// The conversation's schedules as `jush schedule list` shows them,
    /// newest first.
    pub async fn schedule_list(&self, conversation: &ConversationId) -> Result<Vec<ScheduleDto>, StorageError> {
        let stored = self.services().control.conversation_schedules(conversation.clone()).await?;
        let mut listed = Vec::with_capacity(stored.len());
        for schedule in stored {
            listed.push(self.schedule_dto(schedule).await?);
        }
        Ok(listed)
    }

    /// The conversation's schedules as its metadata lists them, newest first.
    pub(crate) async fn conversation_schedules(
        &self,
        conversation: &ConversationId,
    ) -> Result<Vec<ConversationSchedule>, StorageError> {
        let stored = self.services().control.conversation_schedules(conversation.clone()).await?;
        let mut listed = Vec::with_capacity(stored.len());
        for schedule in stored {
            let next_at = self.next_fire(&schedule).await?;
            let last_run = self
                .services()
                .control
                .schedule_runs(schedule.id.clone(), 1)
                .await?
                .into_iter()
                .next()
                .map(|run| LastRun {
                    at: run.at,
                    state: run.state,
                    note: run.note,
                });
            let agent = self.schedule_agent(&schedule).await?;
            listed.push(ConversationSchedule {
                id: schedule.id,
                name: schedule.name,
                trigger: schedule.trigger,
                time_zone: schedule.time_zone,
                paused: schedule.paused,
                next_at,
                last_run,
                agent,
            });
        }
        Ok(listed)
    }

    /// The conversation's schedule `id`, as it is stored, while the shard's
    /// user owns the conversation; any other is not found, so neither the page
    /// nor an agent reaches another user's schedule by its id, which a URL
    /// trigger's address shows.
    pub(crate) async fn stored_schedule(
        &self,
        conversation: &ConversationId,
        id: &ScheduleId,
    ) -> Result<StoredSchedule, ScheduleError> {
        self.services()
            .control
            .owned_schedule(self.user().clone(), conversation.clone(), id.clone())
            .await?
            .ok_or(ScheduleError::NotFound)
    }

    async fn schedule_dto(&self, schedule: StoredSchedule) -> Result<ScheduleDto, StorageError> {
        let runs = self
            .services()
            .control
            .schedule_runs(schedule.id.clone(), RUNS_SHOWN)
            .await?;
        let next_at = self.next_fire(&schedule).await?;
        let agent = match self.schedule_agent(&schedule).await? {
            Some(agent) => Some(agent),
            None => self.conversation_agent(&schedule.conversation).await?,
        };
        Ok(ScheduleDto {
            agent,
            id: schedule.id,
            name: schedule.name,
            trigger: schedule.trigger,
            time_zone: schedule.time_zone,
            max_runs_per_day: schedule.max_runs_per_day,
            prompt: schedule.prompt,
            unread: schedule.unread,
            paused: schedule.paused,
            next_at,
            created_at: schedule.created_at,
            runs: runs.into_iter().map(run_dto).collect(),
        })
    }

    /// The stored node record of the subagent `schedule` wakes; none for the
    /// main agent, or for a subagent the conversation no longer has.
    pub(crate) async fn schedule_agent_record(
        &self,
        schedule: &StoredSchedule,
    ) -> Result<Option<jush_agent_store::NodeRecord>, StorageError> {
        let Some(node) = schedule.agent.clone() else {
            return Ok(None);
        };
        Ok(self
            .services()
            .conversations
            .read(&schedule.conversation, move |connection| tree::node_record(connection, &node))
            .await?
            .flatten())
    }

    /// The subagent `schedule` wakes that is a node of its conversation, by its
    /// number and description; none for the conversation's own agent, and for
    /// one the conversation no longer has.
    async fn schedule_agent(&self, schedule: &StoredSchedule) -> Result<Option<ScheduleAgent>, StorageError> {
        Ok(self.schedule_agent_record(schedule).await?.map(|record| ScheduleAgent {
            number: record.number,
            description: record.description,
        }))
    }

    /// The subagent whose own conversation `conversation` is, by its number
    /// and description; none for a conversation of the user's.
    ///
    /// Only `jush schedule` names it: the page of a subagent's conversation
    /// has its title at the top.
    async fn conversation_agent(&self, conversation: &ConversationId) -> Result<Option<ScheduleAgent>, StorageError> {
        let Some(record) = self.services().control.conversation(conversation.clone()).await? else {
            return Ok(None);
        };
        Ok(record.subagent.map(|subagent| ScheduleAgent {
            number: subagent.number,
            description: record.title.unwrap_or_default(),
        }))
    }

    /// Where the subagent `schedule` wakes works, or last worked once it has
    /// ended: its own placement; none for the main agent, which works where
    /// the conversation does, and for a subagent with no placement of its
    /// own.
    pub(crate) async fn agent_placement(&self, schedule: &StoredSchedule) -> Result<Option<Placement>, StorageError> {
        Ok(self
            .schedule_agent_record(schedule)
            .await?
            .and_then(|record| record.placement))
    }

    /// Whether the specific change-watch check `call` of `conversation`'s
    /// agent `node` is running on `device` right now, so RPC calls from that
    /// check are admitted on a device that only an ended subagent worked on.
    pub(crate) fn watch_active_on(
        &self,
        conversation: &ConversationId,
        device: &DeviceId,
        node: &NodeId,
        call: &str,
    ) -> bool {
        self.schedules().active_watches.borrow().contains(&(
            conversation.clone(),
            device.clone(),
            node.clone(),
            call.to_owned(),
        ))
    }

    /// When the schedule next fires by itself, as its menu says it.
    async fn next_fire(&self, schedule: &StoredSchedule) -> Result<Option<Timestamp>, StorageError> {
        if !schedule.on() {
            return Ok(None);
        }
        let now = self.services().control.now();
        Ok(match &schedule.trigger {
            Trigger::Time { timing } => {
                let Ok(plan) = Plan::new(timing, &schedule.time_zone, schedule.since.to_jiff()) else {
                    return Ok(None);
                };
                let last = self.services().control.schedule_last_fired(schedule.id.clone()).await?;
                let after = last.map_or(now, |last| last.max(now));
                plan.next_after(after.to_jiff()).map(Timestamp::truncate)
            }
            Trigger::Change { every_minutes, .. } => {
                let due = Timestamp::truncate(self.watch_due(schedule, *every_minutes));
                // At its limit it waits for the next day.
                Some(match self.limit_reached(schedule, now).await? {
                    Some(tomorrow) => tomorrow.max(due),
                    None => due,
                })
            }
            // Neither fires at a time of its own.
            Trigger::Url {} | Trigger::Done { .. } => None,
        })
    }

    /// `jush schedule create`: a new schedule of `conversation` that wakes
    /// its subagent `agent`, or the main agent for none, from its defaults,
    /// with `patch` over them.
    ///
    /// The defaults are *New Schedule*, paused, every day with one task at
    /// 09:00 in the user's time zone and no message, which waits while the
    /// conversation is busy. A URL trigger gets its secret at once; the answer
    /// carries it when there is one.
    pub async fn create_schedule(
        &self,
        conversation: &ConversationId,
        agent: Option<NodeId>,
        patch: SchedulePatch,
    ) -> Result<(ScheduleDto, Option<String>), ScheduleError> {
        let control = &self.services().control;
        let now = control.now();
        let names: HashSet<String> = control
            .conversation_schedules(conversation.clone())
            .await?
            .into_iter()
            .map(|schedule| schedule.name)
            .collect();
        let name = (1..)
            .map(|number| match number {
                1 => NEW_NAME.to_owned(),
                number => format!("{NEW_NAME} ({number})"),
            })
            .find(|name| !names.contains(name))
            .expect("the numbers run out after the names");
        let reported = jush_backend_runners::command_context::reported(control, self.user()).await?;
        let defaults = StoredSchedule {
            id: new_schedule_id(),
            conversation: conversation.clone(),
            agent,
            name,
            trigger: Trigger::Time {
                timing: Timing::Repeat {
                    repeat: Repeat {
                        every: 1,
                        unit: RepeatUnit::Days,
                        start: None,
                    },
                    tasks: vec![new_task(String::new())],
                },
            },
            time_zone: match plan::zone(&reported.locale.time_zone) {
                Ok(_) => reported.locale.time_zone,
                Err(_) => "UTC".into(),
            },
            max_runs_per_day: None,
            prompt: String::new(),
            unread: false,
            paused: true,
            since: now,
            hold: None,
            has_secret: false,
            watch: None,
            created_at: now,
            updated_at: now,
        };
        self.save_schedule(defaults, patch, Save::Create).await?.ok_or(ScheduleError::NotFound)
    }

    /// On conflict, replay the edit, not a list of tasks copied from the
    /// losing revision. A page changes only the switch; a command can edit
    /// a particular task or replace the URL secret.
    pub async fn change_schedule<E: From<ScheduleError>>(
        &self,
        conversation: &ConversationId,
        id: &ScheduleId,
        new_secret: bool,
        edit: impl Fn(&StoredSchedule) -> Result<SchedulePatch, E>,
    ) -> Result<(ScheduleDto, Option<String>), E> {
        loop {
            let stored = self.stored_schedule(conversation, id).await?;
            let patch = edit(&stored)?;
            if let Some(saved) = self.save_schedule(stored, patch, Save::Edit { new_secret }).await? {
                return Ok(saved);
            }
        }
    }

    /// Applies `patch` to `schedule`, checks the whole, and writes it.
    async fn save_schedule(
        &self,
        mut schedule: StoredSchedule,
        patch: SchedulePatch,
        save: Save,
    ) -> Result<Option<(ScheduleDto, Option<String>)>, ScheduleError> {
        let new = matches!(save, Save::Create);
        // Turning a schedule off or on changes nothing the checks below read,
        // so a schedule a later time zone or holiday table no longer takes can
        // still be turned off.
        let only_paused = !new && patch == SchedulePatch { paused: patch.paused, ..SchedulePatch::default() };
        let control = &self.services().control;
        let before = schedule.clone();
        let mut now = control.now();
        // Two edits can fit in one clock tick. An old activation must
        // never become current again when a switch goes off and back on.
        if !new {
            let last = before.updated_at.max(before.since);
            if last >= now { now = Timestamp::from_millisecond(last.as_millisecond() + 1).unwrap_or(now); }
        }
        if let Some(name) = patch.name {
            schedule.name = name.into_string();
        }
        if let Some(trigger) = patch.trigger {
            schedule.trigger = trigger;
        }
        if let Some(zone) = patch.time_zone {
            schedule.time_zone = zone;
        }
        if let Some(limit) = patch.max_runs_per_day {
            schedule.max_runs_per_day = limit;
        }
        if let Some(prompt) = patch.prompt {
            schedule.prompt = prompt;
        }
        if let Some(unread) = patch.unread {
            schedule.unread = unread;
        }
        if let Some(paused) = patch.paused {
            schedule.paused = paused;
        }
        // Each part is checked as a whole schedule needs it.
        if !only_paused {
            plan::zone(&schedule.time_zone)?;
            if let Trigger::Time { timing } = &schedule.trigger {
                Plan::new(timing, &schedule.time_zone, now.to_jiff())?;
            }
            // A task's place is checked even while it has no message or no
            // working day, so what the schedule holds is always a place the table has.
            for task in runs::tasks_of(&schedule.trigger).unwrap_or_default() {
                if let Some(place) = &task.holidays
                    && holidays::calendar(place).is_none()
                {
                    return Err(PlanError::Holidays(place.country.clone()).into());
                }
            }
        }
        // The end of a subagent's turn is its parent's to hear of.
        if patch.unread == Some(true)
            && (schedule.agent.is_some() || self.conversation_agent(&schedule.conversation).await?.is_some())
        {
            return Err(ScheduleError::UnreadNotTaken);
        }
        // A when-done trigger names another conversation of the user that is
        // not archived as it is set, by its record's id; one archived or
        // deleted later runs nothing.
        if let Trigger::Done { conversation } = &schedule.trigger
            && before.trigger != schedule.trigger
        {
            let watched = match control.conversation(conversation.clone()).await? {
                Some(record) if record.owner == *self.user() && !record.archived() => record.id,
                Some(record) if record.owner == *self.user() => {
                    return Err(ScheduleError::NotDoneOf(format!(
                        "conversation {conversation} is archived, and only the user restores it"
                    )));
                }
                _ => {
                    return Err(ScheduleError::NotDoneOf(format!(
                        "no conversation {conversation} (see `jush conversation list`)"
                    )));
                }
            };
            if watched == schedule.conversation {
                return Err(ScheduleError::NotDoneOf(
                    "--when-done names another conversation; this one's end is its own turn's end".into(),
                ));
            }
            if self.wakes_back(&schedule.id, &schedule.conversation, &watched).await? {
                return Err(ScheduleError::NotDoneOf(format!(
                    "conversation {watched} already runs when this one finishes, through when-done schedules, so each would run the other without end"
                )));
            }
            schedule.trigger = Trigger::Done { conversation: watched };
        }
        if schedule.max_runs_per_day.is_some() && !schedule.trigger.takes_limit() {
            if patch.max_runs_per_day.flatten().is_some() {
                return Err(ScheduleError::LimitNotTaken);
            }
            // A trigger that changed to a time drops the limit it had.
            schedule.max_runs_per_day = None;
        }
        // A schedule counts from when it was set or turned on: what a paused
        // one would have fired never fires.
        if new || before.trigger != schedule.trigger || before.time_zone != schedule.time_zone
            || (before.paused && !schedule.paused)
        {
            schedule.since = now;
        }
        let url = matches!(schedule.trigger, Trigger::Url {});
        let mut secret_shown = None;
        let replaced = matches!(save, Save::Edit { new_secret: true });
        if replaced && !url {
            return Err(ScheduleError::NoSecret);
        }
        let secret = if url && (!schedule.has_secret || replaced) {
            let secret = new_secret();
            let sealed = self.seal_schedule(&schedule.id, secret.as_bytes());
            secret_shown = Some(secret);
            Some(Some(sealed))
        } else if !url && schedule.has_secret {
            Some(None)
        } else {
            None
        };
        schedule.updated_at = now;
        if !control.put_schedule(schedule.clone(), (!new).then_some(&before), secret).await? { return Ok(None) }
        if !new && (schedule.since != before.since || schedule.paused != before.paused) {
            self.drop_pending(&schedule.id);
        }
        self.schedules_changed(&schedule.conversation);
        let stored = self.stored_schedule(&schedule.conversation, &schedule.id).await?;
        Ok(Some((self.schedule_dto(stored).await?, secret_shown)))
    }

    fn seal_schedule(&self, id: &ScheduleId, plaintext: &[u8]) -> Vec<u8> {
        self.services().vault.key().seal(Row::ScheduleSecret(id.as_str()), plaintext)
    }

    /// Only the creator sees the secret. A call uses it to verify the proof.
    fn open_schedule_secret(&self, id: &ScheduleId, sealed: &[u8]) -> Result<String, StorageError> {
        let corrupt = |reason: String| StorageError::Corrupt {
            table: "schedules",
            column: "secret",
            reason,
        };
        let bytes = self
            .services()
            .vault
            .key()
            .open(Row::ScheduleSecret(id.as_str()), sealed)
            .map_err(|_| corrupt("a sealed secret does not open".into()))?;
        String::from_utf8(bytes).map_err(|error| corrupt(error.to_string()))
    }

    /// `jush schedule delete`, and the user's Delete: the schedule goes with
    /// its runs' records.
    pub async fn delete_schedule(&self, conversation: &ConversationId, id: &ScheduleId) -> Result<(), ScheduleError> {
        let schedule = self.stored_schedule(conversation, id).await?;
        if !self.services().control.delete_schedule(schedule.id.clone()).await? {
            return Err(ScheduleError::NotFound);
        }
        self.forget_schedule(&schedule.id);
        self.schedules_changed(conversation);
        Ok(())
    }

    /// What the shard holds of the schedule `id`, which is deleted: its
    /// burst and its check stop, and its URL's call count and its watch's
    /// last try go.
    fn forget_schedule(&self, id: &ScheduleId) {
        self.drop_pending(id);
        self.services().hook_limits.forget(id);
    }

    /// The ids of the conversation's schedules, which its deletion reads
    /// before its records go, to forget them once they have
    /// ([`Self::conversation_deleted_schedules`]).
    pub(crate) async fn conversation_schedule_ids(&self, conversation: &ConversationId) -> Vec<ScheduleId> {
        match self.services().control.conversation_schedules(conversation.clone()).await {
            Ok(schedules) => schedules.into_iter().map(|schedule| schedule.id).collect(),
            Err(error) => {
                tracing::warn!(event = "schedules.forget_failed", %conversation, %error, "the schedules of a deleted conversation were not read");
                Vec::new()
            }
        }
    }

    /// The conversation is deleted, and its schedules `ids` with it: what the
    /// shard holds of them goes, a watch's check under way among it.
    pub(crate) fn conversation_deleted_schedules(&self, ids: &[ScheduleId]) {
        for id in ids {
            self.forget_schedule(id);
        }
        self.rearm_schedules();
    }

    /// `jush schedule run`: a run whatever the timing, the daily limit or
    /// whether the schedule is paused, of the repeat's task `task`, which may
    /// be left out when the repeat has only one.
    pub async fn run_schedule_now(
        &self,
        conversation: &ConversationId,
        id: &ScheduleId,
        task: Option<String>,
    ) -> Result<StoredSchedule, ScheduleError> {
        let schedule = self.stored_schedule(conversation, id).await?;
        let task = match (runs::tasks_of(&schedule.trigger), task) {
            (None, None) => None,
            (None, Some(_)) => return Err(ScheduleError::NoTasks),
            (Some([only]), None) => Some(only),
            (Some(_), None) => return Err(ScheduleError::TaskNeeded),
            (Some(tasks), Some(id)) => Some(tasks.iter().find(|each| each.id == id).ok_or(ScheduleError::NoTask(id))?),
        };
        if task.is_some_and(|task| jush_shared_types::is_blank(&task.prompt)) {
            return Err(ScheduleError::NoMessage);
        }
        let at = self.services().control.now();
        let due = message::due(&schedule, task.map(|task| task.id.as_str()), RunCause::Now, at);
        if !self.register(&schedule, Occurrence::Now(due)).await? { return Err(ScheduleError::NotFound) }
        Ok(schedule)
    }

    /// The conversation was archived, or its subagent stopped: its schedules
    /// and its subagents' wake nothing while it is, which their reads say by
    /// themselves, and what they had under way drops, as a pause drops it.
    pub(crate) async fn schedules_held(&self, conversation: &ConversationId) {
        for schedule in &self.schedules_held_with(conversation).await {
            if schedule.hold.is_some() { self.drop_pending(&schedule.id); }
            self.schedules_changed(&schedule.conversation);
        }
        self.schedules_changed(conversation);
    }

    /// The conversation was unarchived: its schedules and its subagents' wake
    /// them again, counting from now, which the restore wrote with it.
    pub(crate) async fn schedules_released(&self, conversation: &ConversationId) {
        for schedule in &self.schedules_held_with(conversation).await {
            self.follow_runs(&schedule.conversation);
            self.schedules_changed(&schedule.conversation);
        }
        self.schedules_changed(conversation);
    }

    /// The schedules held back with the conversation's; none when they cannot
    /// be read, which is logged.
    async fn schedules_held_with(&self, conversation: &ConversationId) -> Vec<StoredSchedule> {
        self.services().control.schedules_held_with(conversation.clone()).await.unwrap_or_else(|error| {
            tracing::warn!(event = "schedules.read_failed", %conversation, %error, "the schedules were not read");
            Vec::new()
        })
    }

    /// One clock per user. A failed scan must not sleep forever, and
    /// one bad schedule must not hide another schedule's earlier deadline.
    pub(crate) async fn follow_schedules(self: Rc<Self>) {
        let mut delay = Duration::from_secs(1);
        loop {
            let (mut next, failed) = self.fire_due().await.unwrap_or_else(|error| {
                tracing::warn!(event = "schedules.read_failed", user = %self.user(), %error, "the schedules were not read");
                (None, true)
            });
            if failed {
                let retry = Instant::now() + delay;
                next = Some(next.map_or(retry, |at| at.min(retry)));
                // Like other storage handoffs, check at least once a minute
                // during a long outage. A change always wakes us sooner.
                delay = (delay * 2).min(Duration::from_secs(60));
            } else {
                delay = Duration::from_secs(1);
            }
            tokio::select! {
                () = async {
                    match next {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                } => {}
                () = self.schedules().wake.notified() => {}
                () = self.closed() => {
                    let pending = std::mem::take(&mut *self.schedules().pending.borrow_mut());
                    drop(pending);
                    return;
                }
            }
        }
    }

    async fn fire_due(&self) -> Result<(Option<Instant>, bool), StorageError> {
        let control = &self.services().control;
        let schedules = control.schedules(self.user().clone()).await?;
        let mut failed = false;
        let calls = if schedules.iter().any(|s| s.on() && matches!(s.trigger, Trigger::Url {})) {
            control.waiting_calls(self.user().clone()).await.unwrap_or_else(|error| {
                tracing::warn!(event = "schedule_calls.failed", user = %self.user(), %error, "the waiting calls were not read");
                failed = true;
                HashMap::new()
            })
        } else { HashMap::new() };
        let mut nearest: Option<Instant> = None;
        for schedule in schedules.iter().filter(|s| s.on()) {
            match self.fire_one(schedule, calls.get(&schedule.id).copied()).await {
                Ok(Some(at)) => nearest = Some(nearest.map_or(at, |next| next.min(at))),
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(event = "schedule_run.start_failed", schedule = %schedule.id, %error, "a trigger waits to be checked again");
                    failed = true;
                }
            }
        }
        Ok((nearest, failed))
    }

    async fn fire_one(&self, schedule: &StoredSchedule, calls: Option<i64>) -> Result<Option<Instant>, StorageError> {
        let control = &self.services().control;
        let now = control.now();
        let start = Instant::now();
        let deadline = |at: Timestamp| {
            start + Duration::try_from(at.to_jiff().duration_since(now.to_jiff())).unwrap_or(Duration::ZERO)
        };
        match &schedule.trigger {
            Trigger::Time { timing } => {
                let Ok(plan) = Plan::new(timing, &schedule.time_zone, schedule.since.to_jiff()) else { return Ok(None) };
                let last = control.schedule_last_fired(schedule.id.clone()).await?;
                let after = last.unwrap_or(schedule.since).max(schedule.since);
                let due: Vec<_> = plan.due(after.to_jiff(), now.to_jiff()).into_iter()
                    .map(|(at, task)| message::due(schedule, task, RunCause::Time, Timestamp::truncate(at))).collect();
                let mut through = after;
                if let Some(latest) = due.last() {
                    through = latest.at;
                    self.register(schedule, Occurrence::Time { after, due }).await?;
                }
                Ok(plan.next_after(through.to_jiff()).map(Timestamp::truncate).map(deadline))
            }
            Trigger::Change { every_minutes, .. } => {
                if matches!(self.schedules().pending.borrow().get(&schedule.id), Some(Pending::Checking(_))) {
                    return Ok(None);
                }
                let due = Timestamp::truncate(self.watch_due(schedule, *every_minutes));
                if due > now { return Ok(Some(deadline(due))) }
                if let Some(tomorrow) = self.limit_reached(schedule, now).await? {
                    self.register(schedule, Occurrence::WatchLimit { at: now }).await?;
                    return Ok(Some(deadline(tomorrow)));
                }
                // This scan can predate a pause or replacement. Unlike a
                // clock, the command can have effects before registration.
                if let Some(current) = control.schedule(schedule.id.clone()).await?
                    && current.on() && current.since == schedule.since && current.watch == schedule.watch
                {
                    self.start_watch(current);
                }
                Ok(None)
            }
            Trigger::Url {} => self.url_due(schedule, calls, now).await,
            Trigger::Done { .. } => Ok(None),
        }
    }

    /// Whether `watched` runs when `conversation` finishes, through the
    /// user's when-done schedules other than `schedule`, paused ones too,
    /// which run once turned on.
    async fn wakes_back(
        &self,
        schedule: &ScheduleId,
        conversation: &ConversationId,
        watched: &ConversationId,
    ) -> Result<bool, StorageError> {
        let watches: Vec<(ConversationId, ConversationId)> = self
            .services()
            .control
            .schedules(self.user().clone())
            .await?
            .into_iter()
            .filter(|each| each.id != *schedule)
            .filter_map(|each| match each.trigger {
                Trigger::Done { conversation: of } => Some((of, each.conversation)),
                _ => None,
            })
            .collect();
        let mut reached = std::collections::HashSet::from([conversation.clone()]);
        let mut next = vec![conversation.clone()];
        while let Some(finished) = next.pop() {
            for (of, runs) in &watches {
                if *of == finished && reached.insert(runs.clone()) {
                    if runs == watched {
                        return Ok(true);
                    }
                    next.push(runs.clone());
                }
            }
        }
        Ok(false)
    }

    /// When a change watch next runs its command: an interval after its
    /// last try, recorded or not, and at once before its first.
    fn watch_due(&self, schedule: &StoredSchedule, every_minutes: u32) -> jiff::Timestamp {
        let recorded = schedule.watch.as_ref().map(|watch| watch.checked_at);
        let tried = match self.schedules().pending.borrow().get(&schedule.id) {
            Some(Pending::Tried(at)) => Some(*at),
            _ => None,
        };
        match recorded.max(tried) {
            Some(last) => Plan::every(every_minutes, last.to_jiff())
                .next_after(last.to_jiff())
                .unwrap_or(last.to_jiff()),
            None => schedule.since.to_jiff(),
        }
    }

    /// When the schedule's daily limit is reached, the start of the next
    /// day, from which it runs again; none while runs are left today or it
    /// has no limit.
    async fn limit_reached(
        &self,
        schedule: &StoredSchedule,
        now: Timestamp,
    ) -> Result<Option<Timestamp>, StorageError> {
        let Some(limit) = schedule.max_runs_per_day else {
            return Ok(None);
        };
        let Some(day) = schedule_day(schedule, now) else { return Ok(None) };
        let limited = self.services().control.schedule_limited(schedule.id.clone(), day.clone(), limit).await?;
        Ok(limited.then_some(day.end))
    }
}

fn schedule_day(schedule: &StoredSchedule, at: Timestamp) -> Option<std::ops::Range<Timestamp>> {
    let zone = plan::zone(&schedule.time_zone).ok()?;
    let (today, tomorrow) = plan::day_bounds(at.to_jiff(), &zone);
    Some(Timestamp::truncate(today)..Timestamp::truncate(tomorrow))
}

/// Open users with schedules or outstanding requests for a reply. Neither
/// recovery should have to wait for someone to open a page.
pub async fn start_schedulers(
    control: &jush_backend_database::control::ControlService,
    shards: &crate::shard::Shards,
) -> Result<(), StorageError> {
    for user in control.users_with_schedules_or_wakes().await? {
        // The shard's first call starts its scheduler; a shard that cannot
        // be reached starts it on its next call.
        if let Err(error) = shards.of(&user).call(|_, _| async {}).await {
            tracing::warn!(event = "schedule_scheduler.start_failed", %user, %error, "the schedules' scheduler did not start");
        }
    }
    Ok(())
}

fn run_dto(run: StoredRun) -> ScheduleRunDto {
    ScheduleRunDto {
        id: run.id,
        at: run.at,
        task_id: run.task,
        state: run.state,
        note: run.note,
        line: run.line,
    }
}
