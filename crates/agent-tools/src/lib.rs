//! The one tool, `shell`.
//!
//! It reaches its node's device through the product's resolver, a child's own
//! and the conversation's current one for the root, or the device a call names
//! with `device`, and runs in the node's shell environment for that device,
//! which the product makes. A tool never reaches into its session: it returns its outcome, and a
//! call that leaves its command running asks the session to watch it, so the
//! command reports to the node.
//!
//! What the `jush shell` commands and the reports show of a command is made
//! here as well. The product also supplies the context sources, and the rules
//! of the tool are a layer of every node's system prompt.
//!
//! # Why one tool
//!
//! A tool is only what the shell cannot do: start a script and watch it.
//!
//! - Looking at a command, writing to its input and stopping it are shell work,
//!   so they are the `jush shell` commands, which a script combines with
//!   anything else.
//! - Ending a turn needs no tool, and neither does waiting, since the work's
//!   end wakes the node.
//!
//! Two tools were dropped:
//!
//! - One to look at a command, which a command does as well.
//! - A `yield` that ended the turn and set a timer. Models used it to wait for
//!   work that wakes them anyway, and its timer, fired after the work ended,
//!   opened a turn that only said so.
//!
//! # Watching a command
//!
//! A call waits for its command, as Claude Code's Bash tool does, and the
//! command wakes the node only when it ends.
//!
//! - A call returns when its command ends, or after [`CALL_WINDOW_MS`] with
//!   the command still running, which then goes on in the background. Models
//!   wait in their turn, as their training's tools hold a call until its
//!   command ends, so a call holds that long and the tool's text names no
//!   limit, which a model would plan around; a result that moved says why.
//! - The user's send now ends a window at once. A steer, an agent's message,
//!   a command report or another call of the step that returned end it once
//!   the command has run [`ARRIVAL_WINDOW`]; each is read at the next
//!   boundary, after the call's result.
//! - A command in the background wakes the node when it ends, and once when it
//!   has printed nothing for the session's silence limit
//!   (`crates/agent-session/src/reports.rs`); nothing else wakes the node about
//!   it. So no call chooses how it is told, and a hung command still reaches
//!   the node.
//! - `background: true` returns the call at once, for a command the model
//!   works beside, such as a long build: the command is one that moved to
//!   the background, as Claude Code's `run_in_background` makes one. Without
//!   it, models detach a long command themselves and watch its log with a
//!   schedule, where the user cannot see or stop it.
//! - `service: true` is for a command that runs until stopped, such as a
//!   development server: its call returns once its output has been quiet for
//!   [`QUIET`], or after [`SERVICE_WINDOW`], and only its exit wakes the node.
//!
//! # Calls and steps
//!
//! Every call starts a job of its own in its node's working directory, and
//! nothing of an earlier command carries over. A carried directory made `cd
//! ./browse` fail inside `browse`, and models began every script with `cd
//! <directory>` because the context block's directory stopped being true after
//! the first `cd`.
//!
//! Consecutive `shell` calls are one step and start together, each result
//! recorded as its call returns. Each call takes its own lease of the
//! conversation's file gate, so a step's calls never take a lease while holding
//! another.
//!
//! The crate creates no session, node or tree and owns no shell interpreter.

mod capabilities;
mod environments;
mod frames;
mod input;
mod product;
mod prompt;
mod reports;
mod result;
#[cfg(feature = "testing")]
pub mod testing;

use std::{
    cell::RefCell,
    rc::Rc,
    sync::{Arc, LazyLock},
    time::Duration,
};

use jush_agent_session::{
    Arrival, Arrived, CallCommand, StartedCommand, StepOutcomes, ToolEffect, ToolFailure, ToolInvocation,
    ToolOutcome,
};
use jush_agent_store::{AgentTreeStore, Placement, RunningCommand};
use jush_device_interface::{
    CommandSet, CommandState, CommandStatus, ExecRequest, Device, DeviceError, DeviceErrorKind, JobCaller, Numbers,
    PageFeed, ShellEnvironment, ShellError, TakenUp,
};
use jush_command_protocol::Viewable;
use jush_provider_common::{ResultPart, ToolDefinition};
use jush_shared_types::{Attribution, CommandId, NodeId, Sequence, TurnId};
use futures_util::{future::LocalBoxFuture, stream::FuturesUnordered};
use tokio_util::sync::CancellationToken;

pub use capabilities::{CapabilityEntry, capability_record, diff_capabilities};
pub use environments::{Environments, Stopper};
use environments::Handle;
pub use frames::{shell_output, shell_status, stored_running_commands};
use input::{Hold, ShellInput, parse};
pub use reports::{EndOf, end_report, fill_output, progress_report};
pub use jush_agent_transcript::duration;
use jush_agent_transcript::{REPLAY_CHARS, TextBudget};
pub use result::{
    Look, Moved, VIEW_CHARS, interrupted_look, look_text, report_media, report_output, whole_look_text, whole_status,
};
pub use product::{
    ContextAnswer, ContextSource, ContextSources, DeviceResolver, Named, NodeContext,
    SeenBlock, Toolset, ToolsetSource,
};
pub use prompt::{ModelIdentity, system_prompt};

/// The most characters a page of `jush shell output` takes, so that a tool
/// result printing one is never cut.
///
/// A page goes into the model's context window, which the vendor limits.
pub const PAGE_CHARS: usize = 12_000;

/// The budget of a page of `jush shell output` for an agent whose tool
/// results have the budget `result`, or a part of it: the room a result's
/// own lines take beside a page of [`PAGE_CHARS`] stays free, so the page is
/// never cut.
pub fn page_budget(result: TextBudget) -> TextBudget {
    result.whole().less(REPLAY_CHARS - PAGE_CHARS)
}

/// The conversation's command numbers, as its tree store gives
/// them out.
pub struct StoreNumbers(pub Rc<dyn AgentTreeStore>);

impl Numbers for StoreNumbers {
    fn next(&self, sequence: Sequence) -> LocalBoxFuture<'_, Result<u64, DeviceError>> {
        Box::pin(async move {
            self.0
                .next_number(sequence)
                .await
                .map_err(|error| DeviceError::failed(None, error.to_string()))
        })
    }
}

/// The node an environment is made for.
#[derive(Clone, Copy)]
pub struct EnvironmentScope<'a> {
    /// The conversation's root node.
    pub root: &'a NodeId,
    pub node: &'a NodeId,
    /// The node's number in its tree, as the model and its commands'
    /// context know it.
    pub number: u64,
    /// The node's agent, by its number, as the usage ledger and the command
    /// history count its work: none for a side question, which is no agent.
    pub agent: Option<u64>,
    /// Whether the environment is on the device where the node works, which
    /// for the root and a side question moves with the conversation; one on
    /// a device a call named, or a subagent's, stays on its device.
    pub follows: bool,
    /// The name of the device a call named, which the pages' view of its
    /// commands carries; none for the node's own device.
    pub named: Option<&'a str>,
    /// The commands the environment's jobs offer: the node's.
    pub commands: &'a Rc<CommandSet>,
    /// Where the environment tells the pages of its commands, and learns
    /// whether a page watches: the node's feed of its tree
    /// (`crates/agent-server/src/server/tree/live.rs`).
    pub feed: &'a Rc<dyn PageFeed>,
    /// Where the environment's command numbers come from: the
    /// conversation's sequences, which the tree store gives out.
    pub numbers: &'a Rc<dyn Numbers>,
}

/// Where a node's shell environments come from. The product makes the
/// environment of one node on one of its devices, such as runner-client's over
/// the device's runner; the agent never knows which shell engine runs.
pub trait ShellEnvironmentFactory<H> {
    fn create<'a>(
        &'a self,
        scope: EnvironmentScope<'a>,
        device: Rc<H>,
    ) -> LocalBoxFuture<'a, Result<Rc<dyn ShellEnvironment>, DeviceError>>;

    /// Records `call`, which returned an error before its command started,
    /// as the environments' keepers record the commands that end. By
    /// default nothing.
    fn not_started<'a>(&'a self, call: NotStarted<'a>) -> LocalBoxFuture<'a, ()> {
        let _ = call;
        Box::pin(async {})
    }
}

/// A `shell` call that returned an error before its command started.
pub struct NotStarted<'a> {
    /// The conversation's root node.
    pub root: &'a NodeId,
    /// The call's agent ([`EnvironmentScope::agent`]).
    pub agent: Option<u64>,
    pub turn: &'a TurnId,
    /// The labels and the assignment of the call's work.
    pub attribution: &'a Attribution,
    /// The call's title and script, as far as its input held them.
    pub title: &'a str,
    pub script: &'a str,
    /// The error the call returned.
    pub reason: &'a str,
}

/// A node's own placement as its `shell` calls read it when each starts
/// (`crates/agent-server/src/node/mod.rs`): `jush agent cwd` changes it while
/// a call of the node runs, from the next start on.
pub trait OwnPlacement {
    /// A child's own device and working directory; none for the root, whose
    /// jobs start where the conversation works.
    fn own_placement(&self) -> Option<Placement>;
}

/// A placement that does not change, such as a closed node's.
impl OwnPlacement for Option<Placement> {
    fn own_placement(&self) -> Option<Placement> {
        self.clone()
    }
}

/// The tool's name, by which a transcript's `tool_call` block names it.
pub const SHELL: &str = "shell";

/// What the `shell` tool does, as the model is told, after where it runs.
const SHELL_DESCRIPTION: &str = "The call returns the output when the script ends; a command that moves to the background wakes you when it ends. background: true starts a command you do not wait for, such as a long build: the call returns at once, and its end wakes you. service: true runs a command until it is stopped, such as a server: the call returns once its output is quiet for 2 s, and only its exit wakes you. Calls in one response run in parallel.";

/// Where the `shell` tool runs, as the model is told, while the product names
/// other devices.
const SHELL_DEVICES: &str = "Run a shell script on the conversation's device, or with device on another one.";

/// Where the `shell` tool runs, as the model is told, while it names none.
const SHELL_OWN: &str = "Run a shell script on the conversation's device.";

/// The definitions the model receives, each made once: the `shell` tool
/// alone, with its field `device` while the product `names_devices`
/// ([`DeviceResolver::names_devices`]).
pub fn definitions(names_devices: bool) -> Arc<[ToolDefinition]> {
    fn made(names_devices: bool) -> Arc<[ToolDefinition]> {
        let schema = input::schema::<ShellInput>();
        let (lead, schema) = if names_devices {
            (SHELL_DEVICES, schema)
        } else {
            (SHELL_OWN, input::schema_without(schema, input::DEVICE_FIELD))
        };
        Arc::new([ToolDefinition {
            name: SHELL.to_owned(),
            description: format!("{lead} {SHELL_DESCRIPTION}"),
            input_schema: schema,
        }])
    }
    static NAMING: LazyLock<Arc<[ToolDefinition]>> = LazyLock::new(|| made(true));
    static OWN: LazyLock<Arc<[ToolDefinition]>> = LazyLock::new(|| made(false));
    if names_devices { NAMING.clone() } else { OWN.clone() }
}

/// Whether consecutive calls of `tool` in one round run together as one
/// step: `shell`'s do.
pub fn runs_together(tool: &str) -> bool {
    tool == SHELL
}

/// How long a service's call waits for its output to be quiet.
const QUIET: Duration = Duration::from_secs(2);
/// The longest a service's call watches it.
const SERVICE_WINDOW: Duration = Duration::from_secs(30);
/// The longest a call watches a command that is not a service, in
/// milliseconds: ten minutes, the most Claude Code's Bash tool holds a call,
/// so a model that waits in its turn waits once.
pub const CALL_WINDOW_MS: u32 = 600_000;
/// How long a command runs before what arrives moves it to the background, in
/// milliseconds: long enough that most commands end within it and return
/// whole, short enough that the user's steer reads as sent.
const ARRIVAL_WINDOW: u32 = 10_000;

/// A node's access to its shell environments: the resolver that names the
/// current device, the product's factory, the environments made so far, and
/// the node they belong to.
pub struct ShellAccess<'a, H: DeviceResolver> {
    pub devices: &'a H,
    pub shells: &'a dyn ShellEnvironmentFactory<H::Device>,
    pub environments: &'a Environments,
    pub node: &'a NodeId,
    /// The conversation's root node.
    pub root: &'a NodeId,
    /// Where the node's jobs run, read as each starts.
    pub placement: &'a dyn OwnPlacement,
    /// The node's number in its tree ([`EnvironmentScope::number`]).
    pub number: u64,
    /// The node's agent ([`EnvironmentScope::agent`]).
    pub agent: Option<u64>,
    /// The node's commands, which an environment made now offers; a change
    /// reaches the environments made before through
    /// [`Environments::replace_commands`].
    pub commands: &'a RefCell<Rc<CommandSet>>,
    /// The node's feed, which its environments are made with.
    pub feed: &'a Rc<dyn PageFeed>,
    /// The conversation's numbers, which its environments are made with.
    pub numbers: &'a Rc<dyn Numbers>,
    /// The longest a call watches a command that is not a service, in
    /// milliseconds: [`CALL_WINDOW_MS`] in the product.
    pub call_window_ms: u32,
}

// Every field is a reference or a number, so a step's tasks each hold a
// copy; derived, the copy would ask the same of the resolver `H`.
impl<H: DeviceResolver> Clone for ShellAccess<'_, H> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<H: DeviceResolver> Copy for ShellAccess<'_, H> {}

impl<'a, H: DeviceResolver> ShellAccess<'a, H> {
    /// The environment for the node's device now, which `handle` must belong
    /// to: a child's own `placement`'s, the conversation's for the root.
    async fn environment(
        &self,
        handle: Handle<'_>,
        placement: Option<&Placement>,
    ) -> Result<(Rc<environments::Slot>, Rc<dyn ShellEnvironment>), CallError> {
        self.environment_on(handle, placement, false).await
    }

    /// The environment for the node's device now, which `adopting` reaches
    /// without admitting it ([`DeviceResolver::adopted_device`]).
    async fn environment_on(
        &self,
        handle: Handle<'_>,
        placement: Option<&Placement>,
        adopting: bool,
    ) -> Result<(Rc<environments::Slot>, Rc<dyn ShellEnvironment>), CallError> {
        let context = NodeContext {
            node: self.node,
            root: self.root,
            side: false,            placement,
            thinking_effort: None,
            persistent_budget_seconds: None,
            turn_started_at: None,
        };
        let device = if adopting {
            self.devices.adopted_device(context).await
        } else {
            self.devices.device(context).await
        }
        .map_err(|error| CallError::Failed(error.to_string()))?;
        self.environment_of(handle, device, None).await
    }

    /// The node's environment on `device`: its own, which moves with the
    /// conversation for the root and a side question, or, with `named`, the
    /// one on a device a call named, which stays there
    /// ([`EnvironmentScope::follows`]).
    async fn environment_of(
        &self,
        handle: Handle<'_>,
        device: Rc<H::Device>,
        named: Option<&str>,
    ) -> Result<(Rc<environments::Slot>, Rc<dyn ShellEnvironment>), CallError> {
        let commands = self.commands.borrow().clone();
        let follows = named.is_none() && self.node == self.root;
        let scope = EnvironmentScope {
            root: self.root,
            node: self.node,
            number: self.number,
            agent: self.agent,
            follows,
            named,
            commands: &commands,
            feed: self.feed,
            numbers: self.numbers,
        };
        let key = device.key();
        self.environments
            .resolve(key, follows, handle, self.shells.create(scope, device))
            .await
            .map_err(CallError::Failed)
    }

    /// Where a child's next job runs: its own placement. None for the
    /// root, whose jobs start where the conversation's device starts its work.
    fn placement_now(&self) -> Option<Placement> {
        self.placement.own_placement()
    }

    /// Runs one step of a round, yielding each call's outcome, by its index, as
    /// the call returns.
    ///
    /// A step is `shell` calls, which start together, each a job of its own, or
    /// a call of a tool the node does not have, which completes as `Tool not
    /// found`. A refused input completes its call as an error that names the
    /// offending field; a failure of the device or its environment completes it
    /// as `Tool failed: <message>`.
    pub fn invoke_step(self, calls: Vec<ToolInvocation>) -> StepOutcomes<'a> {
        let calls: FuturesUnordered<_> = calls
            .into_iter()
            .enumerate()
            .map(|(index, call)| async move { (index, self.invoke(call).await) })
            .collect();
        Box::pin(calls)
    }

    /// Runs one call. A `shell` call that returns an error before its
    /// command starts is recorded as not started
    /// ([`ShellEnvironmentFactory::not_started`]).
    async fn invoke(self, call: ToolInvocation) -> Result<ToolOutcome, ToolFailure> {
        if call.tool_name != SHELL {
            return Ok(ToolOutcome::error(format!(
                "Tool not found: {}",
                call.tool_name
            )));
        }
        // A call after one that the user's send now returned never starts:
        // it runs nothing and fails nothing.
        if call.arrival.sent_now() {
            return Ok(ToolOutcome::not_run());
        }
        let started = call.command.clone();
        let turn = call.turn.clone();
        let attribution = Attribution {
            labels: call.labels.clone(),
            assignment_id: call.assignment_id.clone(),
        };
        let asked = call.input.clone();
        let ran = match parse::<ShellInput>(SHELL, call.input.clone()) {
            Ok(input) => outcome(self.shell(call, input).await),
            Err(refusal) => Ok(ToolOutcome::error(refusal)),
        };
        let reason = match &ran {
            Ok(outcome) if outcome.is_error => {
                let texts = outcome.output.iter().filter_map(|part| match part {
                    ResultPart::Text(text) => Some(text.as_str()),
                    _ => None,
                });
                Some(texts.collect::<Vec<_>>().join("\n"))
            }
            Ok(_) => None,
            Err(ToolFailure(message)) => Some(message.clone()),
        };
        if let Some(reason) = reason.filter(|_| started.command().is_none()) {
            let field = |name: &str| asked.get(name).and_then(serde_json::Value::as_str).unwrap_or_default();
            let call = NotStarted {
                root: self.root,
                agent: self.agent,
                turn: &turn,
                attribution: &attribution,
                title: field("description"),
                script: field("script"),
                reason: &reason,
            };
            self.shells.not_started(call).await;
        }
        ran
    }

    /// Starts a `shell` call's script and watches it for its window, or not
    /// at all when the call asked for the background; a command
    /// that still runs then wakes the node when it ends, from now on.
    async fn shell(&self, call: ToolInvocation, input: ShellInput) -> Result<ToolOutcome, CallError> {
        let hold = match input.hold() {
            Ok(hold) => hold,
            Err(refusal) => return Ok(ToolOutcome::error(refusal.to_owned())),
        };
        let service = hold == Hold::Service;
        let began = std::time::Instant::now();
        let call_id = call.tool_use_id.clone();
        let turn = call.turn.clone();
        let named = input.device.as_ref().map(|device| device.0.clone());
        let ended = |command: Option<&CommandId>, outcome: &'static str, moved: Option<&'static str>, exit: Option<i32>| {
            tracing::info!(
                event = "shell_call.ended",
                conversation = %self.root,
                node = %self.node,
                turn = %turn,
                device = named.as_deref(),
                call = call_id,
                command = command.map(tracing::field::display),
                outcome,
                moved,
                held_ms = u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX),
                exit,
                "a shell call returned"
            );
        };
        let placement = self.placement_now();
        let named = match &input.device {
            None => Named::Own { directory: None },
            // The model was offered no such field.
            Some(_) if !self.devices.names_devices() => {
                ended(None, "failed_to_start", None, None);
                return Ok(ToolOutcome::error(format!(
                    "{SHELL} input is invalid:\n{}: unknown field",
                    input::DEVICE_FIELD
                )));
            }
            Some(device) => {
                let context = NodeContext {
                    node: self.node,
                    root: self.root,
                    side: false,                    placement: placement.as_ref(),
                    thinking_effort: None,
                    persistent_budget_seconds: None,
                    turn_started_at: None,
                };
                match self.devices.named_device(context, &device.0).await {
                    Ok(named) => named,
                    // A device that is not there, offline or refused runs
                    // nothing: the call's result says why.
                    Err(error) => {
                        ended(None, "failed_to_start", None, None);
                        return Ok(ToolOutcome::error(error.message));
                    }
                }
            }
        };
        let (environment, cwd) = match named {
            Named::Own { directory } => (
                self.environment(Handle::None, placement.as_ref()).await?.1,
                directory.or(placement.map(|placement| placement.directory)),
            ),
            Named::Other { device, directory, name } => (
                self.environment_of(Handle::None, device, Some(&name)).await?.1,
                directory,
            ),
        };
        let request = ExecRequest {
            block: Some(call.block),
            script: input.script,
            cwd,
            caller: JobCaller {
                node: self.node.clone(),
                tool_use_id: call.tool_use_id,
                turn: Some(call.turn),
                labels: call.labels,
                assignment_id: call.assignment_id,
            },
            title: input.description.0.clone(),
            service,
            viewable: Viewable {
                model: call.model.model.id.clone(),
                media_types: call.request_limits.tool_results.viewable(&call.model.model),
            },
        };
        // The command stops with the call while the call watches it: a Stop
        // of the action drops the call with its step, and the call's result
        // says what became of the command. Once the call returned, the
        // command runs on, and a Stop of the action leaves it running.
        let stop = CancellationToken::new();
        let stopping = CallStop {
            stop: Some(stop.clone()),
            call: call.command.clone(),
        };
        let shell = environment.clone();
        let registration = call.command.register(async move {
            let command = shell.start(request, stop).await?;
            Ok(StartedCommand { command, service })
        });
        let command = match registration.await {
            Ok(command) => command,
            // A device that is offline to the environment runs nothing now:
            // the call's result is its offline error as it is, worded for
            // the model (`crates/core-device-access/src/access.rs`).
            Err(ShellError::Device(error)) if error.kind == DeviceErrorKind::Offline => {
                ended(None, "failed_to_start", None, None);
                return Ok(ToolOutcome::error(error.message));
            }
            Err(error) => {
                ended(None, "failed_to_start", None, None);
                return Err(error.into());
            }
        };
        let (status, arrived) = match hold {
            Hold::Background => (environment.status(&command)?, None),
            Hold::UntilEnd | Hold::Service => {
                let window_ms = (!service).then_some(self.call_window_ms);
                watch(environment.as_ref(), &command, window_ms, &call.arrival).await?
            }
        };
        let running = matches!(status.state, CommandState::Running { .. });
        let moved = match (arrived, running, hold) {
            (Some(arrived), _, _) => Some(arrived),
            (None, true, Hold::Background) => Some(Moved::Asked),
            (None, true, Hold::UntilEnd) => Some(Moved::TimePassed),
            _ => None,
        };
        let (outcome_name, exit) = match &status.state {
            CommandState::Running { .. } if service => ("service_running", None),
            CommandState::Running { .. } => ("moved_to_background", None),
            CommandState::Exited { exit_code, .. } => ("exited", Some(*exit_code)),
            CommandState::Aborted => ("stopped", None),
            CommandState::Lost { .. } => ("lost", None),
        };
        ended(
            Some(&command),
            outcome_name,
            moved.map(|moved| match moved {
                Moved::SentNow => "sent_now",
                Moved::Input => "input",
                Moved::Call => "call",
                Moved::TimePassed => "time",
                Moved::Asked => "asked",
            }),
            exit,
        );
        let has_file_view = self.commands.borrow().has_leaf(&["jush", "file", "view"]);
        let mut outcome = result::shell_outcome(
            &status,
            &call.model.model,
            call.request_limits,
            Look {
                moved,
                unreachable: None,
            },
            has_file_view,
        )
        .await;
        if running {
            outcome.effect = Some(ToolEffect::Running { command, service });
        } else {
            self.release(environment.as_ref(), &command).await;
        }
        stopping.disarm();
        Ok(outcome)
    }

    /// Forgets a command whose end a look showed the node: its handle is
    /// released, and `jush shell output` reads its output from then on.
    async fn release(&self, environment: &dyn ShellEnvironment, command: &CommandId) {
        self.environments.saw_end(command);
        // A command the environment already forgot has nothing to release.
        environment.release_command(command).await;
    }

    /// Takes up `running`, a command the node ran that the conversation records
    /// running and that started `ran` ago, in the node's environment for its
    /// device now
    /// (`crates/runner-client/src/device_jobs.rs`).
    pub async fn adopt(&self, running: &RunningCommand, ran: Duration, ending: bool) -> Result<(), CallError> {
        let placement = self.placement_now();
        let context = NodeContext {
            node: self.node,
            root: self.root,
            side: false,            placement: placement.as_ref(),
            thinking_effort: None,
            persistent_budget_seconds: None,
            turn_started_at: None,
        };
        // A command a call ran on a device it named is taken up there.
        let named = self
            .devices
            .adopted_named_device(context, &running.device)
            .await
            .map_err(|error| CallError::Failed(error.to_string()))?;
        let (_, environment) = match named {
            Named::Other { device, name, .. } => self.environment_of(Handle::None, device, Some(&name)).await?,
            Named::Own { .. } => self.environment_on(Handle::None, placement.as_ref(), true).await?,
        };
        environment.adopt(TakenUp {
            command: running.command.clone(),
            job: running.job.clone(),
            caller: JobCaller {
                node: self.node.clone(),
                tool_use_id: running.tool_use_id.clone(),
                turn: running.turn.clone(),
                labels: running.labels.clone(),
                assignment_id: running.assignment_id.clone(),
            },
            title: running.title.clone(),
            script: running.script.clone(),
            service: running.service,
            running: ran,
            seen: running.place,
        });
        // A later command may take time to resolve. Don't let a waiting
        // start of work that already ended run in the meantime.
        if ending {
            let _ = environment.abort(&running.command).await;
        }
        Ok(())
    }

    /// Stops a running command of the node, on whichever device it runs, as a page's stop does:
    /// its end's report says the user stopped it.
    pub async fn abort(&self, command: &CommandId) -> Result<(), CallError> {
        // A command on another device is its own environment's.
        let environment = match self.environments.owning(command) {
            Some(environment) => environment,
            None => {
                let placement = self.placement_now();
                self.environment(Handle::Command(command), placement.as_ref()).await?.1
            }
        };
        self.environments.stopped_by(command, Stopper::User);
        environment.abort(command).await?;
        Ok(())
    }
}

/// Stops a call's command when the call is dropped while it watches it,
/// unless the backend's shutdown ends the call, which leaves the command
/// running (`crates/agent-session/src/core.rs`).
struct CallStop {
    stop: Option<CancellationToken>,
    call: CallCommand,
}

impl CallStop {
    /// The call returned: its command runs on.
    fn disarm(mut self) {
        self.stop = None;
    }
}

impl Drop for CallStop {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take()
            && !self.call.keeps_running()
        {
            stop.cancel();
        }
    }
}

/// Watches `command` until the first of these happens:
///
/// - it ends;
/// - `window_ms` passes, or for a service, its output has been quiet
///   for 2 seconds or 30 seconds have passed;
/// - the user sent a message now;
/// - something else waits for the agent, and the command has run
///   [`ARRIVAL_WINDOW`].
///
/// Then returns its status, and what arrived when that ended the watch.
/// Ending the watch never stops the command.
async fn watch(
    environment: &dyn ShellEnvironment,
    command: &CommandId,
    window_ms: Option<u32>,
    arrival: &Arrival,
) -> Result<(CommandStatus, Option<Moved>), ShellError> {
    // What waits once the command has run its while, looked at then, so a
    // steer the user took back meanwhile counts for nothing.
    let other = async {
        tokio::time::sleep(Duration::from_millis(ARRIVAL_WINDOW.into())).await;
        match arrival.other_arrived().await {
            Arrived::Input => Moved::Input,
            Arrived::Call => Moved::Call,
        }
    };
    let mut moved = None;
    tokio::select! {
        ended = environment.ended(command) => {
            ended?;
        }
        watched = window(environment, command, window_ms) => watched?,
        () = arrival.sent_now_arrived() => moved = Some(Moved::SentNow),
        arrived = other => moved = Some(arrived),
    }
    Ok((environment.status(command)?, moved))
}

/// Resolves when the watch's time has passed (`watch`).
async fn window(
    environment: &dyn ShellEnvironment,
    command: &CommandId,
    window_ms: Option<u32>,
) -> Result<(), ShellError> {
    match window_ms {
        Some(window) => {
            tokio::time::sleep(Duration::from_millis(window.into())).await;
            Ok(())
        }
        None => {
            tokio::select! {
                quiet = quiet(environment, command) => quiet,
                () = tokio::time::sleep(SERVICE_WINDOW) => Ok(()),
            }
        }
    }
}

/// Resolves once `command`'s output has been quiet for [`QUIET`]; it waits
/// for the moment the quiet would be reached, and looks again then.
async fn quiet(environment: &dyn ShellEnvironment, command: &CommandId) -> Result<(), ShellError> {
    loop {
        let quiet = environment.quiet(command)?;
        if quiet >= QUIET {
            return Ok(());
        }
        tokio::time::sleep(QUIET - quiet).await;
    }
}

/// A call's outcome: a failure completes it as `Tool failed: <message>`.
fn outcome(ran: Result<ToolOutcome, CallError>) -> Result<ToolOutcome, ToolFailure> {
    ran.map_err(|CallError::Failed(message)| ToolFailure(message))
}

/// Why a call did not produce a result of its tool.
#[derive(Debug)]
pub enum CallError {
    /// The device or its environment failed.
    Failed(String),
}

impl std::fmt::Display for CallError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Failed(text) => formatter.write_str(text),
        }
    }
}

impl From<ShellError> for CallError {
    fn from(error: ShellError) -> Self {
        Self::Failed(error.to_string())
    }
}
