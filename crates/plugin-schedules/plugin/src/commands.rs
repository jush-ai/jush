//! The `jush schedule` group.
//!
//! The agent lists, shows, creates, changes and deletes the schedules of the
//! conversation it works in, and runs one now. It acts on this conversation's
//! schedules only, any of them, as the user does in the menu. A schedule
//! wakes the agent that created it, as a command's end does; a side
//! question's wakes the main agent, whose aside it is.

use garde::Validate;
use jiff::civil::DateTime;
use jush_conversation_list_protocol::listed;
use jush_device_interface::{GroupBuilder, LeafBuilder, RpcInvocation};
use jush_plugin_interface::{CommandPlugin, Placement, PluginError, PluginPort, PortHandled, conversation_name};
use jush_shared_types::output::{Cell, Fields, Table, warning};
use jush_shared_types::{NodeId, ScheduleId, Timestamp};
use jush_web_api_protocol::ids::ConversationId;
use jush_web_api_protocol::text::Trimmed;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::protocol::{
    AgentTurn, FirstOrLast, HolidayPlace, IfBusy, MonthDay, Repeat, RepeatUnit, RunState, ScheduleDto, SchedulePatch,
    Task, Timing, Trigger, WeekOfMonth, Weekday,
};
use crate::scheduler::{ScheduleError, new_task};
use crate::store::Record;
use crate::{State, ToServer, now};

const SUMMARY: &str = "This conversation's schedules, each of which wakes the agent that created it: once, on a repeating cycle with tasks in it, every interval, by cron, when a command's output changes, when a URL is called, or each time another conversation finishes working. List, show, create, change, run now and delete them.";

/// The group's entry in the model's capability index.
const ENTRY: &str = "Wakes you once, on a repeating cycle, every interval, by cron, when a command's output changes, on a URL call, or when another conversation finishes.";

const LIST_SUMMARY: &str = "List this conversation's schedules: id, whether it is on, its trigger's kind, its next run, its end, its last run, the number of the agent it wakes (0 for the main agent), and its name; show gives the timing and the tasks.";
const SHOW_SUMMARY: &str = "Show one schedule: its trigger, a repeat's tasks with their ids, its prompt, state and latest runs; a URL trigger's address.";
const CREATE_SUMMARY: &str = "Create a schedule, on at once, with the message each run sends on stdin. One trigger: --repeat with --task-at for its first task, --at, --every, --cron, --watch with --every for a change, --url, or --when-done. It wakes you, also after you end: a subagent goes on with the run's message, and its parent gets its next report. --for or --until ends it: its end wakes you once, saying so, and deletes it.";
const EDIT_SUMMARY: &str = "Change the parts the options name and keep the others. --repeat changes a repeat's cycle and keeps its tasks; another trigger option replaces the trigger. A repeat's task: --task picks one by its id (the only one by default) for --task-at, --holidays and stdin; --add-task adds one; --delete-task removes one. Without tasks, stdin replaces the message. --for or --until sets a new end, --no-end removes it. --paused pauses it, --on turns it on.";
const RUN_SUMMARY: &str = "Run a schedule now, whatever its timing, its limit or whether it is paused; --task picks a repeat's task when it has several.";
const DELETE_SUMMARY: &str = "Delete a schedule and its runs' records.";

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct IdArgs {
    id: String,
}

/// The options `create` and `edit` share.
#[derive(Deserialize, JsonSchema, Default)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct PartsArgs {
    name: Option<String>,
    repeat: Option<String>,
    start: Option<String>,
    task_at: Option<String>,
    holidays: Option<String>,
    at: Option<String>,
    every: Option<String>,
    cron: Option<String>,
    tz: Option<String>,
    watch: Option<String>,
    url: Option<bool>,
    when_done: Option<String>,
    max_runs_per_day: Option<u32>,
    no_limit: Option<bool>,
    #[serde(rename = "for")]
    for_: Option<String>,
    until: Option<String>,
    no_end: Option<bool>,
    if_busy: Option<String>,
    prompt: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct EditArgs {
    id: String,
    #[serde(flatten)]
    parts: PartsArgs,
    task: Option<String>,
    add_task: Option<bool>,
    delete_task: Option<String>,
    paused: Option<bool>,
    on: Option<bool>,
    new_secret: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct RunArgs {
    id: String,
    task: Option<String>,
}

/// `show --json`, and the answer of `create` and `edit`: the schedule
/// with its URL trigger's address and secret.
#[derive(Serialize, JsonSchema)]
struct Shown {
    #[serde(flatten)]
    schedule: ScheduleDto,
    /// A URL trigger's secret.
    #[serde(skip_serializing_if = "Option::is_none")]
    secret: Option<String>,
    /// A URL trigger's address.
    #[serde(skip_serializing_if = "Option::is_none")]
    address: Option<String>,
}

/// The plugin's commands: the `jush schedule` group.
pub(crate) fn commands() -> CommandPlugin {
    CommandPlugin::new(Placement::Jush, vec![schedule_group()]).expect("the schedule group is a valid declaration")
}

fn schedule_group() -> GroupBuilder {
    let parts = |leaf: LeafBuilder| {
        leaf.describe("name", "A line the user reads in the list, such as \"Failed payments every weekday\".")
            .describe("repeat", "A repeating cycle: day, week, month or year, or a count of them such as \"2 weeks\" or \"3 months\". Its tasks run in each cycle's first unit.")
            .describe("start", "With a cycle of several units: the day of its first cycle, such as 2026-01-05; today by default.")
            .describe("task-at", "A task's moment in the cycle, its time last: \"09:00\" (days); \"mon-fri 09:00\" or \"mon,wed 10:00\" (weeks); \"15 09:00\", \"last 17:00\", \"second-tue 10:00\", \"last-fri 10:00\", \"first-working 09:00\" or \"last-working 17:00\" (months); the month first for years, \"mar 15 09:00\" or \"dec last-working 17:00\". A date a month lacks is skipped that month.")
            .describe("holidays", "A task's working days follow a country's working week and skip its public holidays: a country code such as CN, or a country and a region such as DE/BY; none for Monday to Friday.")
            .describe("at", "Once, at a local time in --tz, such as \"2026-10-18 08:00\".")
            .describe("every", "An interval of 1 minute or more, such as 10m, 2h or 1d; with --watch, how often the command runs.")
            .describe("cron", "Five cron fields, such as \"0 9 * * 1-5\", for what the others cannot say.")
            .describe("tz", "An IANA time zone such as Asia/Shanghai; the user's own by default.")
            .describe("watch", "A command whose output change triggers a run, run every --every where your commands run, in your directory, as your shell runs it. Its first run only records the output; one over 60 seconds fails.")
            .describe("url", "A URL trigger: another system calls its address with its secret, which create prints once; edit --new-secret makes a new one.")
            .describe("when-done", "Another conversation, by its id from `jush conversation list`: a run each time it finishes working, whoever asked for the work, carrying how its last turn ended and its last answer. One message's turn alone: `jush conversation send --wake-when-done`.")
            .describe("max-runs-per-day", "With --watch, --url or --when-done: at most this many runs a day, counted from midnight in --tz.")
            .describe("no-limit", "Remove the limit on runs a day.")
            .describe("for", "Ends it this long from now, such as 30m, 24h or 7d: nothing fires it after, and its end wakes you once, saying it ended, and deletes it. Not with --at.")
            .describe("until", "Ends it at a local time in --tz, such as \"2026-10-25 18:00\", as --for does.")
            .describe("no-end", "Remove its end.")
            .describe("if-busy", "While the agent it wakes works: queue, the default, waits for its running turn to end; steer reaches the running turn, as the composer's Steer does.")
            .describe("prompt", "The message each run sends, a repeat's task's or a single trigger's, written as the user would write it; stdin.")
            .stdin_field("prompt")
    };
    GroupBuilder::new("schedule", SUMMARY)
        .index_entry(ENTRY)
        .leaf(
            LeafBuilder::rpc("list", LIST_SUMMARY)
                .input::<NoArgs>()
                .json_output::<Vec<ScheduleDto>>()
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("show", SHOW_SUMMARY)
                .input::<IdArgs>()
                .describe("id", "The schedule's id, as `list` prints it.")
                .positionals(["id"])
                .json_output::<Shown>()
                .bind(PortHandled),
        )
        .leaf(
            parts(LeafBuilder::rpc("create", CREATE_SUMMARY).input::<PartsArgs>())
                .json_output::<Shown>()
                .bind(PortHandled),
        )
        .leaf(
            parts(LeafBuilder::rpc("edit", EDIT_SUMMARY).input::<EditArgs>())
                .describe("id", "The schedule's id.")
                .describe("task", "The repeat's task, by its id as show prints it, that --task-at, --holidays and stdin change.")
                .describe("add-task", "Add a task to the repeat at --task-at, Monday 09:00 by default, with stdin as its message.")
                .describe("delete-task", "Remove the repeat's task of this id; the last one stays.")
                .describe("paused", "Pause it: it runs only when run now.")
                .describe("on", "Turn it on.")
                .describe("new-secret", "Make a new secret for a URL trigger and print it once; the old one stops working at once.")
                .positionals(["id"])
                .json_output::<Shown>()
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("run", RUN_SUMMARY)
                .input::<RunArgs>()
                .describe("id", "The schedule's id.")
                .describe("task", "The repeat's task to run, by its id as show prints it.")
                .positionals(["id"])
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("delete", DELETE_SUMMARY)
                .input::<IdArgs>()
                .describe("id", "The schedule's id.")
                .positionals(["id"])
                .bind(PortHandled),
        )
}

/// Runs the leaf `invocation` names, which [`CommandPlugin::check`] passed.
pub(crate) async fn run(state: &State, invocation: RpcInvocation, port: &PluginPort) -> Result<u8, PluginError> {
    let leaf = invocation.path.last().cloned().unwrap_or_default();
    match leaf.as_str() {
        "list" => {
            let NoArgs {} = args(&invocation)?;
            list(state, &invocation, port).await
        }
        "show" => show(state, args(&invocation)?, &invocation, port).await,
        "create" => create(state, args(&invocation)?, &invocation, port).await,
        "edit" => edit(state, args(&invocation)?, &invocation, port).await,
        "run" => run_now(state, args(&invocation)?, &invocation, port).await,
        "delete" => delete(state, args(&invocation)?, &invocation, port).await,
        leaf => Err(PluginError::failed(format!("the plugin has no command \"{leaf}\""))),
    }
}

fn args<A: DeserializeOwned>(invocation: &RpcInvocation) -> Result<A, PluginError> {
    serde_json::from_value(Value::Object(invocation.args.clone()))
        .map_err(|error| PluginError::failed(format!("the arguments do not decode as declared: {error}")))
}

fn failed(message: impl ToString) -> PluginError {
    PluginError::failed(message)
}

fn conversation_of(invocation: &RpcInvocation) -> Result<ConversationId, PluginError> {
    ConversationId::try_from(invocation.context.conversation.as_str())
        .map_err(|_| failed("the call names no conversation"))
}

async fn print_json(port: &PluginPort, value: &impl Serialize) -> Result<u8, PluginError> {
    let text = serde_json::to_string(value).map_err(failed)?;
    port.rpc().stdout(format!("{text}\n")).await?;
    Ok(0)
}

fn id_of(text: &str) -> Result<ScheduleId, PluginError> {
    ScheduleId::try_from(text).map_err(|_| failed("give the schedule's id, as `list` prints it"))
}

/// A trigger's kind, as `list` and `show` print it: `once`, `repeat`,
/// `every`, `cron`, `watch`, `url` or `when-done`.
fn trigger_kind(trigger: &Trigger) -> &'static str {
    match trigger {
        Trigger::Time { timing } => match timing {
            Timing::Once { .. } => "once",
            Timing::Repeat { .. } => "repeat",
            Timing::Every { .. } => "every",
            Timing::Cron { .. } => "cron",
        },
        Trigger::Change { .. } => "watch",
        Trigger::Url {} => "url",
        Trigger::Done { .. } => "when-done",
    }
}

/// A schedule's status: `on` or `paused`.
fn status(schedule: &ScheduleDto) -> &'static str {
    if schedule.paused { "paused" } else { "on" }
}

fn state_words(state: RunState) -> &'static str {
    match state {
        RunState::Running => "running",
        RunState::Done => "done",
        RunState::Notified => "notified",
        RunState::Skipped => "skipped",
        RunState::Failed => "failed",
    }
}

/// A URL trigger's address, as the server serves it; none for another
/// trigger, and while no address serves the calls.
async fn address(port: &PluginPort, schedule: &ScheduleDto) -> Result<Option<String>, PluginError> {
    if !matches!(schedule.trigger, Trigger::Url {}) {
        return Ok(None);
    }
    let asked = serde_json::to_value(ToServer::Address { schedule: schedule.id.clone() }).expect("a message encodes");
    Ok(port.starter(asked).await?.as_str().map(str::to_owned))
}

async fn list(state: &State, invocation: &RpcInvocation, port: &PluginPort) -> Result<u8, PluginError> {
    let conversation = conversation_of(invocation)?;
    let schedules = state.list(port, &conversation).await?;
    if invocation.json {
        return print_json(port, &schedules).await;
    }
    let mut table = Table::new(["id", "status", "trigger", "next run", "ends", "last run", "agent", "name"]);
    for schedule in &schedules {
        table.row::<Cell>([
            schedule.id.to_string().into(),
            status(schedule).into(),
            trigger_kind(&schedule.trigger).into(),
            schedule.next_at.into(),
            schedule.ends_at.into(),
            schedule.runs.first().map(|run| run.at).into(),
            schedule.agent.as_ref().map_or(0, |agent| agent.number).into(),
            schedule.name.as_str().into(),
        ]);
    }
    port.rpc().stdout(table.render()).await?;
    Ok(0)
}

async fn print_shown(
    port: &PluginPort,
    invocation: &RpcInvocation,
    schedule: ScheduleDto,
    secret: Option<String>,
) -> Result<u8, PluginError> {
    let address = address(port, &schedule).await?;
    if secret.is_some() {
        let command = invocation.path.join(" ");
        port.rpc()
            .stderr(warning(&command, "the secret is printed once; edit --new-secret makes a new one"))
            .await?;
    }
    if invocation.json {
        return print_json(port, &Shown { schedule, secret, address }).await;
    }
    // The conversation a when-done trigger names, by its title now.
    let done_of = match &schedule.trigger {
        Trigger::Done { conversation } => Some(match listed(port, conversation).await {
            Ok(Some(facts)) => conversation_name(conversation, facts.title.as_deref()),
            _ => format!("{conversation}, deleted"),
        }),
        _ => None,
    };
    let mut fields = Fields::new();
    fields
        .field("ID", schedule.id.to_string())
        .field("Name", schedule.name.as_str())
        .field("Status", status(&schedule))
        .field("Agent", schedule.agent.as_ref().map_or(0, |agent| agent.number))
        .field("Trigger", trigger_kind(&schedule.trigger));
    match &schedule.trigger {
        Trigger::Time { timing } => match timing {
            Timing::Once { at } => fields.field("At", *at),
            Timing::Repeat { repeat, .. } => fields
                .field("Repeat", format!("every {} {}", repeat.every, repeat.unit.as_str()))
                .field("First cycle", repeat.start.as_deref()),
            Timing::Every { minutes } => fields.field("Every (min)", *minutes),
            Timing::Cron { expression } => fields.field("Cron", expression.as_str()),
        },
        Trigger::Change { command, every_minutes } => {
            fields.field("Command", command.as_str()).field("Every (min)", *every_minutes)
        }
        Trigger::Url {} => fields
            .field("Address", address.as_deref())
            .field("Secret", secret.as_deref()),
        Trigger::Done { .. } => fields.field("When done", done_of.as_deref()),
    };
    fields
        .field("Time zone", schedule.time_zone.as_str())
        .field("Max runs per day", schedule.max_runs_per_day);
    fields
        .field("If busy", match schedule.if_busy {
            IfBusy::Queue => "queue",
            IfBusy::Steer => "steer",
        })
        .field("Next run", schedule.next_at)
        .field("Ends", schedule.ends_at)
        .field("Created", schedule.created_at);
    let mut runs = Table::new(["at", "task", "state", "line"]);
    // Ten of the runs, because the table goes into the agent's context window.
    for run in schedule.runs.iter().take(10) {
        runs.row::<Cell>([
            run.at.into(),
            run.task_id.as_deref().into(),
            state_words(run.state).into(),
            run.line.as_deref().into(),
        ]);
    }
    if let Trigger::Time {
        timing: Timing::Repeat { repeat, tasks },
    } = &schedule.trigger
    {
        // Each task by its id, its moment as --task-at takes it, and its message.
        let mut table = Table::new(["id", "task at", "holidays", "message"]);
        for task in tasks {
            table.row::<Cell>([
                task.id.as_str().into(),
                task_at_text(task, repeat.unit).into(),
                task.holidays
                    .as_ref()
                    .map(|place| match &place.region {
                        Some(region) => format!("{}/{region}", place.country),
                        None => place.country.clone(),
                    })
                    .into(),
                task.prompt.as_str().into(),
            ]);
        }
        fields.table("Tasks", &table).table("Runs", &runs);
    } else {
        fields.table("Runs", &runs).text("Prompt", &schedule.prompt);
    }
    port.rpc().stdout(fields.render()).await?;
    Ok(0)
}

/// A refusal of the schedule `id`, its own words for one the conversation
/// does not have.
fn refused(id: &ScheduleId, error: ScheduleError) -> PluginError {
    match error {
        ScheduleError::NotFound => failed(format!("{id}: this conversation has no schedule of that id")),
        other => other.into(),
    }
}

async fn show(state: &State, args: IdArgs, invocation: &RpcInvocation, port: &PluginPort) -> Result<u8, PluginError> {
    let id = id_of(&args.id)?;
    let conversation = conversation_of(invocation)?;
    let schedule = state.show(port, &conversation, &id).await.map_err(|error| refused(&id, error))?;
    print_shown(port, invocation, schedule, None).await
}

/// The local time `text` names in `zone`, as the option `option` gives it:
/// `2026-10-18 08:00`, or an instant with its offset.
fn moment(option: &str, text: &str, zone: &str) -> Result<Timestamp, PluginError> {
    if let Ok(at) = text.parse::<jiff::Timestamp>() {
        return Ok(Timestamp::truncate(at));
    }
    let local: DateTime = text
        .replacen(' ', "T", 1)
        .parse()
        .map_err(|_| failed(format!("{option} {text:?}: give a local time such as \"2026-10-18 08:00\"")))?;
    let zone = crate::plan::zone(zone).map_err(failed)?;
    let zoned = local.to_zoned(zone).map_err(failed)?;
    Ok(Timestamp::truncate(zoned.timestamp()))
}

/// `10m`, `2h`, `1d` or a number of minutes, in minutes, as the option
/// `option` gives it.
fn minutes(option: &str, text: &str) -> Result<u32, PluginError> {
    let usage = || failed(format!("{option} {text:?}: give an interval such as 10m, 2h or 1d"));
    let text = text.trim();
    let (number, unit) = match text.find(|character: char| !character.is_ascii_digit()) {
        Some(index) => text.split_at(index),
        None => (text, "m"),
    };
    let number: u32 = number.parse().map_err(|_| usage())?;
    let factor = match unit.trim() {
        "m" | "min" | "minute" | "minutes" => 1,
        "h" | "hour" | "hours" => 60,
        "d" | "day" | "days" => 24 * 60,
        _ => return Err(usage()),
    };
    number.checked_mul(factor).filter(|minutes| *minutes >= 1).ok_or_else(usage)
}

/// A weekly task's days: `mon-fri`, `sat,sun` or `mon,wed,fri`.
fn days(text: &str) -> Result<Vec<Weekday>, PluginError> {
    let usage = || failed(format!("--task-at {text:?}: give days such as mon-fri, sat,sun or mon,wed,fri"));
    let mut days = Vec::new();
    for part in text.split(',') {
        let part = part.trim().to_ascii_lowercase();
        match part.split_once('-') {
            Some((from, to)) => {
                let index = |day: &str| Weekday::ALL.iter().position(|each| each.as_str() == day);
                let (from, to) = (index(from).ok_or_else(usage)?, index(to).ok_or_else(usage)?);
                if from > to {
                    return Err(usage());
                }
                days.extend(&Weekday::ALL[from..=to]);
            }
            None => days.push(Weekday::named(&part).ok_or_else(usage)?),
        }
    }
    days.sort();
    days.dedup();
    Ok(days)
}

/// What `edit` does to a repeat's tasks.
#[derive(Default)]
struct TaskOps {
    /// The task --task-at, --holidays and stdin change.
    task: Option<String>,
    add: bool,
    delete: Option<String>,
}

impl TaskOps {
    fn any(&self) -> bool {
        self.task.is_some() || self.add || self.delete.is_some()
    }
}

/// What the options change, as a page's patch would, on `current` when
/// they edit one.
fn patch(args: PartsArgs, zone: String, current: Option<&Record>, ops: TaskOps) -> Result<SchedulePatch, PluginError> {
    let creating = current.is_none();
    let zone = args.tz.clone().unwrap_or(zone);
    let mut prompt = args.prompt.map(|prompt| prompt.trim().to_owned()).filter(|prompt| !prompt.is_empty());
    let mut chosen = Vec::new();
    if let Some(at) = &args.at {
        chosen.push(Trigger::Time {
            timing: Timing::Once { at: moment("--at", at, &zone)? },
        });
    }
    if let Some(expression) = &args.cron {
        chosen.push(Trigger::Time {
            timing: Timing::Cron {
                expression: expression.trim().to_owned(),
            },
        });
    }
    match (&args.watch, &args.every) {
        (Some(command), Some(every)) => chosen.push(Trigger::Change {
            command: command.clone(),
            every_minutes: minutes("--every", every)?,
        }),
        (Some(_), None) => return Err(failed("--watch needs --every, how often its command runs")),
        (None, Some(every)) => chosen.push(Trigger::Time {
            timing: Timing::Every { minutes: minutes("--every", every)? },
        }),
        (None, None) => {}
    }
    if args.url == Some(true) {
        chosen.push(Trigger::Url {});
    }
    if let Some(conversation) = &args.when_done {
        let conversation = ConversationId::try_from(conversation.trim())
            .map_err(|_| failed("--when-done takes a conversation's id, as `jush conversation list` prints it"))?;
        chosen.push(Trigger::Done { conversation });
    }
    let cycle = args.repeat.as_deref().map(cycle).transpose()?;
    let triggers = chosen.len() + usize::from(cycle.is_some());
    if triggers > 1 {
        return Err(failed("give one trigger: --repeat, --at, --every, --cron, --watch with --every, --url or --when-done"));
    }
    if creating && triggers == 0 {
        return Err(failed("give a trigger: --repeat, --at, --every, --cron, --watch with --every, --url or --when-done"));
    }

    // The repeat the change leaves, with its tasks: a new or changed cycle,
    // or the current one while no single trigger replaces it.
    let current_repeat = current.and_then(|schedule| match &schedule.trigger {
        Trigger::Time {
            timing: Timing::Repeat { repeat, tasks },
        } => Some((repeat.clone(), tasks.clone())),
        _ => None,
    });
    let current_prompt = current.map(|schedule| schedule.prompt.clone()).unwrap_or_default();
    let today = || {
        let zone = crate::plan::zone(&zone).map_err(failed)?;
        Ok::<_, PluginError>(now().to_jiff().to_zoned(zone).date().to_string())
    };
    let start = |every: u32, kept: Option<&str>| -> Result<Option<String>, PluginError> {
        match (&args.start, every > 1) {
            (Some(day), true) => {
                let day = day.trim();
                day.parse::<jiff::civil::Date>()
                    .map_err(|_| failed(format!("--start {day:?}: give a day such as 2026-01-05")))?;
                Ok(Some(day.to_owned()))
            }
            (Some(_), false) => Err(failed("--start goes with a cycle of several units, such as --repeat \"2 weeks\"")),
            (None, true) => Ok(Some(match kept {
                Some(kept) => kept.to_owned(),
                None => today()?,
            })),
            (None, false) => Ok(None),
        }
    };
    let mut repeat = match (cycle, &current_repeat) {
        (Some((every, unit)), Some((kept, tasks))) => Some((
            Repeat { every, unit, start: start(every, kept.start.as_deref())? },
            tasks.clone(),
        )),
        // A single trigger's message becomes the repeat's one task's.
        (Some((every, unit)), None) => Some((
            Repeat { every, unit, start: start(every, None)? },
            vec![new_task(prompt.take().unwrap_or(current_prompt.clone()))],
        )),
        (None, Some((kept, tasks))) if chosen.is_empty() => {
            let repeat = match &args.start {
                Some(_) => Repeat { start: start(kept.every, kept.start.as_deref())?, ..kept.clone() },
                None => kept.clone(),
            };
            Some((repeat, tasks.clone()))
        }
        _ => None,
    };
    let task_parts = args.task_at.is_some() || args.holidays.is_some();
    let mut trigger = chosen.pop();
    let mut schedule_prompt = None;
    match &mut repeat {
        Some((cycle_now, tasks)) => {
            if let Some(id) = &ops.delete {
                if !tasks.iter().any(|task| task.id == *id) {
                    return Err(failed(format!("--delete-task {id}: the repeat has no task of that id")));
                }
                if tasks.len() == 1 {
                    return Err(failed("--delete-task: a schedule keeps at least one task"));
                }
                tasks.retain(|task| task.id != *id);
            }
            let chosen_task = if ops.add {
                let task = new_task(prompt.take().unwrap_or_default());
                let id = task.id.clone();
                tasks.push(task);
                Some(id)
            } else if let Some(id) = &ops.task {
                if !tasks.iter().any(|task| task.id == *id) {
                    return Err(failed(format!("--task {id}: the repeat has no task of that id")));
                }
                Some(id.clone())
            } else if tasks.len() == 1 {
                Some(tasks[0].id.clone())
            } else if task_parts || prompt.is_some() {
                return Err(failed("the repeat has several tasks: give --task with one's id, as show prints it, or --add-task"));
            } else {
                None
            };
            if let Some(id) = chosen_task {
                let task = tasks.iter_mut().find(|task| task.id == id).expect("the task was found");
                if let Some(text) = &args.task_at {
                    task_at(task, text, cycle_now.unit)?;
                }
                if let Some(text) = &args.holidays {
                    task.holidays = holidays(text)?;
                }
                if let Some(text) = prompt.take() {
                    task.prompt = text;
                }
            }
            let changed = cycle.is_some() || args.start.is_some() || task_parts || ops.any() || current_repeat.as_ref()
                .is_some_and(|(_, kept)| kept != tasks);
            if changed {
                trigger = Some(Trigger::Time {
                    timing: Timing::Repeat {
                        repeat: cycle_now.clone(),
                        tasks: tasks.clone(),
                    },
                });
                // A repeat's tasks hold the messages.
                if current.is_none_or(|schedule| !schedule.prompt.is_empty()) {
                    schedule_prompt = Some(String::new());
                }
            }
        }
        None => {
            if task_parts || ops.any() || args.start.is_some() {
                return Err(failed("--task-at, --holidays, --start and the task options go with a repeat (--repeat)"));
            }
            // A repeat replaced by a single trigger keeps its first task's
            // message, unless stdin gives another.
            schedule_prompt = prompt.take().or_else(|| {
                current_repeat
                    .as_ref()
                    .filter(|_| trigger.is_some())
                    .and_then(|(_, tasks)| tasks.first())
                    .map(|task| task.prompt.clone())
            });
        }
    }

    let if_busy = args.if_busy.as_deref().map(if_busy).transpose()?;
    let max_runs_per_day = match (args.max_runs_per_day, args.no_limit == Some(true)) {
        (Some(_), true) => return Err(failed("--max-runs-per-day and --no-limit contradict each other")),
        (Some(limit), false) => Some(Some(limit)),
        (None, true) => Some(None),
        (None, false) => None,
    };
    let ends_at = match (args.for_, args.until, args.no_end == Some(true)) {
        (None, None, false) => None,
        (Some(span), None, false) => {
            let span = jiff::SignedDuration::from_mins(i64::from(minutes("--for", &span)?));
            let end = now().to_jiff().checked_add(span).map_err(failed)?;
            Some(Some(Timestamp::truncate(end)))
        }
        (None, Some(until), false) => Some(Some(moment("--until", &until, &zone)?)),
        (None, None, true) => Some(None),
        _ => return Err(failed("--for, --until and --no-end contradict each other; give one")),
    };
    let patch = SchedulePatch {
        name: args.name.map(Trimmed::from),
        trigger,
        time_zone: args.tz.or(creating.then_some(zone)),
        max_runs_per_day,
        if_busy,
        prompt: schedule_prompt,
        paused: None,
        ends_at,
    };
    patch
        .validate()
        .map_err(|report| failed(jush_web_api_protocol::error::problems(&report)))?;
    Ok(patch)
}

/// `week`, `month`, `2 weeks` or `3months`: a repeat's count and unit.
fn cycle(text: &str) -> Result<(u32, RepeatUnit), PluginError> {
    let usage = || failed(format!("--repeat {text:?}: give day, week, month or year, or a count such as \"2 weeks\""));
    let text = text.trim().to_ascii_lowercase();
    let split = text.find(|character: char| !character.is_ascii_digit()).unwrap_or(text.len());
    let (count, unit) = text.split_at(split);
    let every = if count.is_empty() { 1 } else { count.parse().map_err(|_| usage())? };
    let unit = match unit.trim().trim_end_matches('s') {
        "day" => RepeatUnit::Days,
        "week" => RepeatUnit::Weeks,
        "month" => RepeatUnit::Months,
        "year" => RepeatUnit::Years,
        _ => return Err(usage()),
    };
    Ok((every, unit))
}

/// Sets `task`'s moment from `--task-at`, as the repeat's `unit` reads one.
fn task_at(task: &mut Task, text: &str, unit: RepeatUnit) -> Result<(), PluginError> {
    let usage = || {
        failed(format!(
            "--task-at {text:?}: give {}",
            match unit {
                RepeatUnit::Days => "a time such as 09:00",
                RepeatUnit::Weeks => "days and a time such as \"mon-fri 09:00\"",
                RepeatUnit::Months => "a day and a time such as \"15 09:00\", \"last-working 17:00\" or \"second-tue 10:00\"",
                RepeatUnit::Years => "a month, a day and a time such as \"mar 15 09:00\"",
            }
        ))
    };
    let words: Vec<&str> = text.split_whitespace().collect();
    let (time, rest) = words.split_last().ok_or_else(usage)?;
    let valid_time = time.len() == 5 && jiff::civil::Time::strptime("%H:%M", time).is_ok();
    if !valid_time {
        return Err(usage());
    }
    match (unit, rest) {
        (RepeatUnit::Days, []) => {}
        (RepeatUnit::Weeks, [spec]) => task.days = days(spec)?,
        (RepeatUnit::Months, [day]) => task.day = month_day(day).ok_or_else(usage)?,
        (RepeatUnit::Years, [month, day]) => {
            task.month = MONTHS.iter().position(|name| month.eq_ignore_ascii_case(name)).ok_or_else(usage)? as u8 + 1;
            task.day = month_day(day).ok_or_else(usage)?;
        }
        _ => return Err(usage()),
    }
    task.time = (*time).to_owned();
    Ok(())
}

const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
const WEEKS: [(&str, WeekOfMonth); 5] = [
    ("first", WeekOfMonth::First),
    ("second", WeekOfMonth::Second),
    ("third", WeekOfMonth::Third),
    ("fourth", WeekOfMonth::Fourth),
    ("last", WeekOfMonth::Last),
];

/// `15`, `last`, `second-tue` or `last-working`.
fn month_day(text: &str) -> Option<MonthDay> {
    let text = text.to_ascii_lowercase();
    if let Ok(date) = text.parse::<u8>() {
        return (1..=31).contains(&date).then_some(MonthDay::Date { date });
    }
    match text.as_str() {
        "last" => return Some(MonthDay::LastDay {}),
        "first-working" => return Some(MonthDay::WorkingDay { which: FirstOrLast::First }),
        "last-working" => return Some(MonthDay::WorkingDay { which: FirstOrLast::Last }),
        _ => {}
    }
    let (week, weekday) = text.split_once('-')?;
    let week = WEEKS.iter().find(|(name, _)| *name == week)?.1;
    Some(MonthDay::Weekday {
        week,
        weekday: Weekday::named(weekday)?,
    })
}

/// A task's moment as `--task-at` takes it: what `show` prints.
fn task_at_text(task: &Task, unit: RepeatUnit) -> String {
    let day = match task.day {
        MonthDay::Date { date } => date.to_string(),
        MonthDay::LastDay {} => "last".into(),
        MonthDay::WorkingDay { which: FirstOrLast::First } => "first-working".into(),
        MonthDay::WorkingDay { which: FirstOrLast::Last } => "last-working".into(),
        MonthDay::Weekday { week, weekday } => {
            let week = WEEKS.iter().find(|(_, each)| *each == week).expect("every week is listed").0;
            format!("{week}-{}", weekday.as_str())
        }
    };
    match unit {
        RepeatUnit::Days => task.time.clone(),
        RepeatUnit::Weeks => format!(
            "{} {}",
            task.days.iter().map(|day| day.as_str()).collect::<Vec<_>>().join(","),
            task.time
        ),
        RepeatUnit::Months => format!("{day} {}", task.time),
        RepeatUnit::Years => format!("{} {day} {}", MONTHS[usize::from(task.month) - 1], task.time),
    }
}

/// `CN`, `DE/BY` or `none`.
fn holidays(text: &str) -> Result<Option<HolidayPlace>, PluginError> {
    let text = text.trim();
    if text.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    let (country, region) = match text.split_once('/') {
        Some((country, region)) => (country, Some(region.trim().to_owned())),
        None => (text, None),
    };
    Ok(Some(HolidayPlace {
        country: country.trim().to_ascii_uppercase(),
        region,
    }))
}

/// `queue` or `steer`.
fn if_busy(text: &str) -> Result<IfBusy, PluginError> {
    match text.trim().to_ascii_lowercase().as_str() {
        "queue" => Ok(IfBusy::Queue),
        "steer" => Ok(IfBusy::Steer),
        _ => Err(failed(format!("--if-busy {text:?}: give queue or steer"))),
    }
}

/// The user's time zone, as the command's context reports it; UTC for one
/// this release does not know.
fn user_zone(invocation: &RpcInvocation) -> String {
    let zone = &invocation.context.locale.time_zone;
    match crate::plan::zone(zone) {
        Ok(_) => zone.clone(),
        Err(_) => "UTC".into(),
    }
}

/// The agent's turn whose command `invocation` is; none for a job no agent
/// started, or one recorded before jobs kept their turn.
fn agent_turn(invocation: &RpcInvocation) -> Option<AgentTurn> {
    let caller = invocation.caller.as_ref()?;
    Some(AgentTurn {
        node: caller.node.clone(),
        turn: caller.turn.clone()?,
    })
}

async fn create(state: &State, args: PartsArgs, invocation: &RpcInvocation, port: &PluginPort) -> Result<u8, PluginError> {
    let conversation = conversation_of(invocation)?;
    let agent = schedule_agent(port, &conversation, invocation.caller.as_ref().map(|caller| &caller.node)).await?;
    let zone = user_zone(invocation);
    let patch = patch(args, zone.clone(), None, TaskOps::default())?;
    // The schedule's runs continue the work the turn that made it did.
    let by = agent_turn(invocation).zip(invocation.caller.as_ref().map(|caller| caller.attribution()));
    let (schedule, secret) = state.create(port, &conversation, agent, patch, by, zone).await?;
    print_shown(port, invocation, schedule, secret).await
}

/// The subagent a schedule the agent `caller` creates wakes: the caller
/// itself; none for the main agent and for a side question, whose work is
/// the main agent's and which no agent list names.
async fn schedule_agent(
    port: &PluginPort,
    conversation: &ConversationId,
    caller: Option<&NodeId>,
) -> Result<Option<NodeId>, PluginError> {
    let Some(node) = caller else {
        return Ok(None);
    };
    let agents = port.agents(conversation.clone()).await?;
    Ok(agents
        .iter()
        .skip(1)
        .any(|agent| agent.id == *node)
        .then(|| node.clone()))
}

async fn edit(state: &State, args: EditArgs, invocation: &RpcInvocation, port: &PluginPort) -> Result<u8, PluginError> {
    let conversation = conversation_of(invocation)?;
    let id = id_of(&args.id)?;
    let current = state.owned(port, &conversation, &id).await.map_err(|error| refused(&id, error))?;
    let ops = TaskOps {
        task: args.task,
        add: args.add_task == Some(true),
        delete: args.delete_task,
    };
    let zone = current.record.time_zone.clone();
    let mut patch = patch(args.parts, zone, Some(&current.record), ops)?;
    patch.paused = match (args.paused == Some(true), args.on == Some(true)) {
        (true, true) => return Err(failed("--paused and --on contradict each other; give one")),
        (true, false) => Some(true),
        (false, true) => Some(false),
        (false, false) => None,
    };
    let new_secret = args.new_secret == Some(true);
    if patch == SchedulePatch::default() && !new_secret {
        return Err(failed("nothing to change: give an option, or the message on stdin"));
    }
    let by = agent_turn(invocation);
    let (schedule, secret) = state
        .edit(port, &conversation, &id, patch, new_secret, by)
        .await
        .map_err(|error| refused(&id, error))?;
    print_shown(port, invocation, schedule, secret).await
}

async fn run_now(state: &State, args: RunArgs, invocation: &RpcInvocation, port: &PluginPort) -> Result<u8, PluginError> {
    let conversation = conversation_of(invocation)?;
    let id = id_of(&args.id)?;
    let (schedule, _) = state
        .run_now(port, &conversation, &id, args.task)
        .await
        .map_err(|error| refused(&id, error))?;
    port.rpc()
        .stdout(format!("Started a run of \u{201c}{}\u{201d}.\n", schedule.record.name))
        .await?;
    Ok(0)
}

async fn delete(state: &State, args: IdArgs, invocation: &RpcInvocation, port: &PluginPort) -> Result<u8, PluginError> {
    let conversation = conversation_of(invocation)?;
    let id = id_of(&args.id)?;
    let schedule = state.delete(port, &conversation, &id).await.map_err(|error| refused(&id, error))?;
    port.rpc()
        .stdout(format!("Deleted the schedule \u{201c}{}\u{201d}.\n", schedule.record.name))
        .await?;
    Ok(0)
}
