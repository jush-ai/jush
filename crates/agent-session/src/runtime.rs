//! What a session calls in its node: the admission of an action, the prompts
//! and context, and the tools.
//!
//! The node assembly implements it, so a session never reaches its node
//! otherwise, and a tool never reaches into its session: it returns its
//! outcome.

use std::{
    cell::RefCell,
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use jush_agent_transcript::TextBudget;
use jush_provider_common::{RequestLimits, ResultPart, ToolDefinition};
use jush_shared_gates::{GateLease, Reservation};
use jush_shared_types::{
    BlockId, CapabilityRecord, CommandId, CommandReport, CompactionMethod, InstructionEntry, ModelSelection, NodeId,
    ShellToolView, ToolView, TurnId,
};
use futures_util::{FutureExt as _, future::{LocalBoxFuture, Shared}, stream::LocalBoxStream};
use jush_device_interface::{CommandStatus, ShellError};
use serde_json::Value;
use tokio::sync::{oneshot, watch};

/// A system prompt by its layers: a request carries their texts joined,
/// and the context card weighs the capability index apart from the rest.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemPrompt {
    /// The layers in their order.
    pub layers: Vec<PromptLayer>,
}

/// One layer of a system prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptLayer {
    Text(String),
    /// The capability index, as the prompt holds it with its heading.
    Commands(String),
}

impl PromptLayer {
    /// The layer's text as the prompt holds it.
    pub fn text(&self) -> &str {
        match self {
            Self::Text(text) | Self::Commands(text) => text,
        }
    }
}

impl SystemPrompt {
    /// A prompt of one layer, as a test's runtime gives.
    pub fn identity(text: impl Into<String>) -> Self {
        Self {
            layers: vec![PromptLayer::Text(text.into())],
        }
    }

    /// The text a request carries: the layers, a blank line between two.
    pub fn text(&self) -> String {
        let texts: Vec<&str> = self.layers.iter().map(PromptLayer::text).collect();
        texts.join("\n\n")
    }
}

/// Why an accepted action asks to run. An append or automatic report
/// continues an assignment but cannot start one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnSource {
    Dispatch,
    User,
    Wake,
    Reply(jush_agent_store::ReplyAddress),
    /// No address is valid only for a local turn. A member needs the
    /// exact round, not just a generation that still accepts replies.
    AfterFailure(Option<jush_agent_store::ReplyAddress>),
    Continuation,
}

/// Who admitted the turn. A local turn has no assignment to continue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnAdmission {
    Local,
    Assignment(jush_agent_store::ReplyAddress),
}

pub trait SessionRuntime {
    /// Only the coordinator's turn, and for a report this node's path
    /// lease, can authorize assignment input. A session copy has neither.
    fn holds_assignment(&self, _turn: &super::AssignmentPermit, _path: Option<&GateLease>) -> bool { false }

    /// A read, safe to abandon when the session no longer needs the answer.
    fn reply_scope(&self) -> LocalBoxFuture<'_, Result<jush_agent_store::ReplyScope, String>> {
        Box::pin(async { Ok(jush_agent_store::ReplyScope::Closed) })
    }

    /// Enter the turn before running it. Only the assignment owner can
    /// admit a member's turn for a requested reply.
    fn begin_turn(&self, _turn: TurnId, _source: TurnSource) -> LocalBoxFuture<'_, Result<TurnAdmission, String>> {
        Box::pin(async { Ok(TurnAdmission::Local) })
    }

    /// Waits for the tree's admission and holds it while one action runs.
    fn enter_action(&self) -> LocalBoxFuture<'_, GateLease>;

    /// Holds off every change of the node's children while an edit is prepared
    /// and committed.
    ///
    /// It is refused while a child lives, starts or closes, or its completion
    /// awaits delivery. Dropping the reservation ends the hold.
    fn reserve_edit(&self) -> LocalBoxFuture<'_, Result<Option<Reservation>, String>>;

    /// The system prompt of a request that infers with `model`, whose
    /// last line names that model; why it could not be rendered, such as a
    /// provider entry that is gone.
    fn system_prompt<'a>(
        &'a self,
        model: &'a ModelSelection,
    ) -> LocalBoxFuture<'a, Result<SystemPrompt, String>>;

    /// `model` with the facts its provider entry states for it now: its
    /// window, output limit, thinking capabilities and file types, while the
    /// thinking and tier stay `model`'s.
    fn current_model<'a>(&'a self, model: &'a ModelSelection) -> LocalBoxFuture<'a, ModelSelection>;

    /// Resolve at the start of a pass so a running turn follows a changed choice.
    fn compaction_method(&self) -> LocalBoxFuture<'_, Result<CompactionMethod, String>> {
        Box::pin(async { Ok(CompactionMethod::default()) })
    }

    /// The window the session's token thresholds use for `model`: the model's
    /// context window, or the limit the user set on it
    /// (`crates/shared-types/src/context_limit.rs`).
    ///
    /// Asked at each check, so a changed limit counts from the next one.
    fn context_window<'a>(&'a self, model: &'a ModelSelection) -> LocalBoxFuture<'a, u32>;

    /// The text before the content of a user turn.
    fn preamble(&self) -> LocalBoxFuture<'_, Option<String>>;

    /// What the context sources tell the node before a request, in the sources'
    /// order.
    ///
    /// `seen` is each context block the model receives, from the last
    /// compaction boundary on, oldest first, and `turn` the input turn the
    /// request belongs to.
    fn context<'a>(
        &'a self,
        seen: &'a [SeenContext<'a>],
        turn: &'a TurnId,
        meta: ContextMeta<'a>,
    ) -> LocalBoxFuture<'a, Vec<NewContext>>;

    /// The tools the model may call.
    fn tools(&self) -> Arc<[ToolDefinition]>;

    /// The node's number in the conversation's tree, 0 for the root, which its
    /// requests carry to the usage ledger
    /// (`crates/backend-database/src/usage.rs`).
    ///
    /// None for a side question, which is no agent and counts under its
    /// conversation alone.
    fn agent(&self) -> Option<u64>;

    /// Whether `node` is below this node in the conversation's tree: its
    /// child or any descendant of one, live or closed.
    ///
    /// It places an agent's message the node receives in its transcript: one
    /// from below is a step of the run it arrives in, and one from above or
    /// beside ends it (`crates/agent-store/src/changes.rs`). It changes
    /// neither what the model is sent nor when a turn ends.
    fn is_below(&self, node: &NodeId) -> bool;

    /// The span the session's own work logs in, which holds the IDs of its
    /// conversation, node and user: a session's work outlives the request that
    /// started it, so it never logs in that request's span. None by default,
    /// as for a session copy, whose work logs nothing.
    fn log_span(&self) -> tracing::Span {
        tracing::Span::none()
    }

    /// The session the node's requests name to their provider for its prompt
    /// cache and its routing, when it is not the node's own.
    ///
    /// A side question's is its conversation's root, whose cache its first
    /// request reads. None by default.
    fn affinity(&self) -> Option<String> {
        None
    }

    /// The conversation the node's requests serve, whose ID a provider
    /// entry's headers fill in: its tree's root's. None by default.
    fn conversation(&self) -> Option<String> {
        None
    }

    /// Whether vendor-hosted web search is allowed for this session's requests.
    /// True by default; a subagent profile may turn it off.
    fn web_search(&self) -> bool {
        true
    }

    /// The node's working directory now, where its `shell` calls start.
    ///
    /// It is read as a step starts without reaching its device: the files a call
    /// of the step changed outside it are left out of what the conversation
    /// shows (`crates/agent-store/src/changes.rs`). None when it cannot be
    /// read, as by default, and then the step's files all show.
    fn directory(&self) -> LocalBoxFuture<'_, Option<String>> {
        Box::pin(async { None })
    }

    /// What the node has running now, which a compaction pass names after
    /// its marker: its commands that run and its live subagents. Nothing by
    /// default.
    fn running_work(&self) -> LocalBoxFuture<'_, RunningWork> {
        Box::pin(async { RunningWork::default() })
    }

    /// Whether the user recovers the node's unfinished turns (a root's), or its
    /// parent decides for it (a child's).
    ///
    /// For a root:
    ///
    /// - A turn left undone because a call's device was offline ends unfinished,
    ///   with an error block that offers Resume.
    /// - A failed turn holds its waiting input until the user acts.
    ///
    /// For a child, its result says what it could not do.
    fn user_recovers_turns(&self) -> bool {
        false
    }

    /// Whether consecutive calls of `tool` in one round run together as one
    /// step (`crates/agent-tools/src/lib.rs`); a call of any other tool
    /// is a step of its own.
    fn runs_together(&self, tool: &str) -> bool {
        let _ = tool;
        false
    }

    /// Runs one step: its calls, each of a tool that [`tools`](Self::tools)
    /// names, together.
    ///
    /// Yields each call's outcome, by its index in `calls`, as the call
    /// returns, and ends once every call has returned. Dropping the stream
    /// stops the calls still running.
    fn invoke_step(&self, calls: Vec<ToolInvocation>) -> StepOutcomes<'_>;

    /// Resolves once `command`, which a `shell` call of the node left running,
    /// has ended.
    ///
    /// It resolves at once when the command has ended already, or when the
    /// node's shells do not hold it and the conversation does not record it
    /// running. One the conversation records running is taken up first
    /// (`crates/agent-session/src/reports.rs`). It holds nothing of the
    /// session.
    ///
    /// A node without shells has no commands, so by default it never resolves.
    fn command_ended<'a>(&'a self, command: &'a CommandId) -> LocalBoxFuture<'a, ()> {
        let _ = command;
        Box::pin(std::future::pending())
    }

    /// How long `command` has printed nothing, while its node's shells hold
    /// it; none when they do not, and by default.
    fn quiet(&self, command: &CommandId) -> Option<Duration> {
        let _ = command;
        None
    }

    /// What `command` tells the node now, named by the title its record keeps.
    ///
    /// The command is one a `shell` call left running, which reports its
    /// silence once and its end (`crates/agent-session/src/reports.rs`). The
    /// report is one of:
    ///
    /// - that it still runs and has printed nothing for the silence limit,
    ///   which moves the node's place in its output as a look does;
    /// - its end, with the media its job viewed as a result for `model`, whose
    ///   vendor takes requests within `limits`, attaches them.
    ///
    /// None when it has nothing to tell: the node saw its end in a result
    /// already and its job viewed no media, or the node stopped it itself.
    fn report<'a>(
        &'a self,
        command: &'a CommandId,
        model: &'a ModelSelection,
        limits: RequestLimits,
    ) -> LocalBoxFuture<'a, Option<CommandReport>> {
        let _ = (command, model, limits);
        Box::pin(async { None })
    }

    /// Whether a look showed the node `command`'s end: a `jush shell status` or
    /// a `shell` result that reported it
    /// (`crates/agent-session/src/reports.rs`). None by default.
    fn end_seen(&self, command: &CommandId) -> bool {
        let _ = command;
        false
    }

    /// A look at `command` as the call that watched it shows it, when something
    /// other than its tool ended the call (`crates/agent-session/src/core.rs`).
    ///
    /// It is the command's output since the node's last look, as a result shows
    /// it within `budget`, which moves the node's place in it, and the user's
    /// view of the call. None when the node's shells do not hold the command,
    /// and by default. A handoff already read `snapshot`: use it rather
    /// than moving the same reader a second time.
    fn look(&self, command: &CommandId, snapshot: Option<CommandStatus>, budget: TextBudget) -> Option<CommandLook> {
        let _ = (command, snapshot, budget);
        None
    }

    /// Readies `report` as it is written into the transcript.
    ///
    /// It reads the output the report carries, or marks the place what it read,
    /// so that a report dropped before then moves no place in its command's
    /// output (`crates/agent-session/src/reports.rs`). Nothing by default.
    fn write_report(&self, report: &mut CommandReport) {
        let _ = report;
    }

    /// Releases what the node's tools hold, such as its shell environments
    /// and the commands they run, once its session is disposed; the session's
    /// dispose finishes only after it. Nothing by default.
    fn dispose(&self) -> LocalBoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

/// The outcomes of a step's calls as they return, each by the call's index
/// in the step.
pub type StepOutcomes<'a> = LocalBoxStream<'a, (usize, Result<ToolOutcome, ToolFailure>)>;

/// What a node has running.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunningWork {
    /// Each command of the node that runs, by its number, with the title of
    /// the call that started it, in the order the commands started.
    pub commands: Vec<(CommandId, String)>,
    /// Each live subagent the node spawned, by its agent number, with its
    /// description, in spawn order.
    pub subagents: Vec<(u64, String)>,
}

/// Turn-level facts passed to context sources before each request.
#[derive(Debug, Clone, Copy)]
pub struct ContextMeta<'a> {
    /// Active thinking effort for the request about to be sent.
    pub thinking_effort: Option<&'a str>,
    /// Persistent-mode turn time budget advertised by the catalog, in seconds.
    pub persistent_budget_seconds: Option<u32>,
    /// When the active turn started (preserved across mid-turn compaction).
    pub turn_started_at: jush_shared_types::Timestamp,
}

/// A context block the model receives, as its source sees it.
#[derive(Debug, Clone, Copy)]
pub struct SeenContext<'a> {
    pub source: &'a str,
    pub text: &'a str,
    /// What an instructions block's text holds, in order; empty for other
    /// sources.
    pub instructions: &'a [InstructionEntry],
    /// Written by the running action: since the turn started, or since it
    /// last resumed, was retried or ran again.
    pub current: bool,
    /// When the block was written.
    pub created_at: jush_shared_types::Timestamp,
    /// The capability snapshot recorded by a capability context block.
    pub capabilities: Option<&'a [CapabilityRecord]>,
}

/// What one context source answered: a new block's source and text, for
/// the instructions source what the text holds, for the working directory
/// source the directory it names, and for capability sources the active
/// capability snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewContext {
    pub source: String,
    pub text: String,
    pub instructions: Vec<InstructionEntry>,
    pub cwd: Option<String>,
    pub capabilities: Option<Vec<CapabilityRecord>>,
}

/// One call of a tool.
#[derive(Debug, Clone)]
pub struct ToolInvocation {
    /// The executing block saved before dispatch, unique across requests.
    pub block: BlockId,
    /// The provider's id of the call, which the pages' view of a command
    /// the call starts names.
    pub tool_use_id: String,
    pub tool_name: String,
    /// The turn the call belongs to.
    pub turn: TurnId,
    /// The input as the JSON value the provider supplied, or its text when
    /// that is not valid JSON; the tool validates it.
    pub input: Value,
    /// The model of the request that asked for the call: the media it
    /// accepts are what a result may attach.
    pub model: ModelSelection,
    /// What that model's vendor takes in one request, which bounds the video
    /// a result may attach.
    pub request_limits: RequestLimits,
    /// What ends the window a shell tool watches its command in before its
    /// time passes (`crates/agent-tools/src/lib.rs`).
    pub arrival: Arrival,
    /// Where the call tells its session the command it started, and learns
    /// whether something other than its tool that ends it leaves the
    /// command running (`crates/agent-session/src/core.rs`).
    pub command: CallCommand,
}

/// The command a running call started, as its session knows it.
///
/// It is what the session names when something other than the tool ends the
/// call, and whether that end leaves the command running, as the backend's
/// shutdown does (`crates/agent-session/src/core.rs`).
#[derive(Debug, Clone, Default)]
pub struct CallCommand(Rc<CallCommandState>);

type Registration = Shared<LocalBoxFuture<'static, Result<StartedCommand, ShellError>>>;

#[derive(Debug, Default)]
struct CallCommandState {
    registration: RefCell<Option<Registration>>,
    hold: RefCell<CommandHold>,
}

/// What dropping a running call does with its command. A handoff releases
/// the wait with the result as it was then, even if the command exits before
/// the tool is polled again.
#[derive(Debug, Default)]
enum CommandHold {
    #[default]
    Call,
    Waiting(oneshot::Sender<()>),
    HandedOff { service: bool, snapshot: Option<Box<CommandStatus>> },
    Shutdown,
}

/// A command a call started: its number and how it wakes the node. Its
/// reports name it by the title its record keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartedCommand {
    pub command: CommandId,
    pub service: bool,
}

/// What a call that something other than its tool ended shows of the
/// command it watched (`crates/agent-session/src/core.rs`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandLook {
    /// Its output since the node's last look, as a result shows it.
    pub output: String,
    /// The user's view of the call, which names the command.
    pub view: ShellToolView,
}

impl CallCommand {
    /// A stop or shutdown can interrupt the call before it hears its
    /// command number. Share the registration, never the execution.
    pub async fn register(
        &self, start: impl Future<Output = Result<StartedCommand, ShellError>> + 'static,
    ) -> Result<CommandId, ShellError> {
        let registration = start.boxed_local().shared();
        self.0.registration.replace(Some(registration.clone()));
        Ok(registration.await?.command)
    }

    /// The command the call started, once it did.
    pub fn command(&self) -> Option<StartedCommand> {
        let mut started = self.0.registration.borrow().as_ref()?.peek()?.as_ref().ok().cloned()?;
        if let CommandHold::HandedOff { service, .. } = *self.0.hold.borrow() {
            started.service = service;
        }
        Some(started)
    }

    /// Signals that the running result is ready. The call and Stop race
    /// for the result, not the receiver: Stop can drop a ready receiver.
    pub fn handoff(&self) -> oneshot::Receiver<()> {
        let (send, receive) = oneshot::channel();
        self.0.hold.replace(CommandHold::Waiting(send));
        receive
    }

    pub(crate) fn hand_off(&self, service: bool, snapshot: impl FnOnce() -> CommandStatus) {
        let mut hold = self.0.hold.borrow_mut();
        let snapshot = match &mut *hold {
            CommandHold::HandedOff { service: current, .. } => {
                *current = service;
                return;
            }
            // A completed call can still be listing files for its result.
            // It already took its own snapshot.
            CommandHold::Waiting(send) if !send.is_closed() => Some(Box::new(snapshot())),
            _ => None,
        };
        if let CommandHold::Waiting(send) = std::mem::replace(&mut *hold, CommandHold::HandedOff { service, snapshot }) {
            let _ = send.send(());
        }
    }

    /// The result to deliver, once, through the call or its interruption.
    pub fn take_handoff(&self) -> Option<CommandStatus> {
        let mut hold = self.0.hold.borrow_mut();
        let CommandHold::HandedOff { snapshot, .. } = &mut *hold else { return None };
        snapshot.take().map(|status| *status)
    }

    pub(crate) fn handed_off(&self) -> bool {
        matches!(*self.0.hold.borrow(), CommandHold::HandedOff { .. })
    }

    /// The command outlives its call on shutdown or after a handoff.
    pub fn keeps_running(&self) -> bool {
        matches!(*self.0.hold.borrow(), CommandHold::Shutdown | CommandHold::HandedOff { .. })
    }

    pub(crate) fn keep_running(&self) {
        if !self.handed_off() {
            self.0.hold.replace(CommandHold::Shutdown);
        }
    }

    pub(crate) async fn registered(&self) {
        let registration = self.0.registration.borrow().clone();
        if let Some(registration) = registration {
            let _ = registration.await;
        }
    }
}

/// What arrives for a call while it watches its command
/// (`crates/agent-tools/src/lib.rs`): the user's send now, which moves the
/// command to the background at once, and what waits for the turn's next
/// boundary or another call of the step that has returned, which move it
/// once it has run a while.
#[derive(Debug, Clone)]
pub struct Arrival {
    send_now: watch::Receiver<bool>,
    /// How many inputs arrived in the session, a steer, an agent's message
    /// or a command report; the call counts those after `since`, the count
    /// when the model was last asked.
    arrivals: watch::Receiver<u64>,
    since: u64,
    /// Whether a call of the call's step has returned.
    step: watch::Receiver<bool>,
}

/// What arrived for a call, besides the user's send now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arrived {
    /// A steer, an agent's message or a command report, which waits for the
    /// turn's next boundary.
    Input,
    /// Another call of the step returned.
    Call,
}

impl Arrival {
    pub(crate) fn new(
        send_now: watch::Receiver<bool>,
        arrivals: watch::Receiver<u64>,
        since: u64,
        step: watch::Receiver<bool>,
    ) -> Self {
        Self {
            send_now,
            arrivals,
            since,
            step,
        }
    }

    /// Resolves once the user sent a message now.
    pub async fn sent_now_arrived(&self) {
        let mut send_now = self.send_now.clone();
        if send_now.wait_for(|sent| *sent).await.is_err() {
            // The session is gone, and nothing will arrive.
            std::future::pending::<()>().await;
        }
    }

    /// Resolves once an input arrived since the model was last asked, or
    /// another call of the step returned.
    pub async fn other_arrived(&self) -> Arrived {
        let since = self.since;
        let mut arrivals = self.arrivals.clone();
        let mut step = self.step.clone();
        let input = async {
            if arrivals.wait_for(|count| *count > since).await.is_err() {
                std::future::pending::<()>().await;
            }
        };
        let call = async {
            if step.wait_for(|returned| *returned).await.is_err() {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            () = input => Arrived::Input,
            () = call => Arrived::Call,
        }
    }

    /// Whether the user sent a message now: a call that has not started
    /// then never starts, and completes as [`ToolOutcome::not_run`].
    pub fn sent_now(&self) -> bool {
        *self.send_now.borrow()
    }
}

/// How a tool call completed.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolOutcome {
    /// The result, with its media's bytes, which the session stores before
    /// the result enters the transcript.
    pub output: Vec<ResultPart>,
    pub is_error: bool,
    pub view: Option<ToolView>,
    /// What the session does beyond recording the result.
    pub effect: Option<ToolEffect>,
}

impl ToolOutcome {
    /// A call that completed as an error with this text.
    pub fn error(text: String) -> Self {
        Self {
            output: vec![ResultPart::Text(text)],
            is_error: true,
            view: None,
            effect: None,
        }
    }

    /// A requested call that had not started when the user sent a message
    /// now.
    pub fn not_run() -> Self {
        Self::error("Tool call not run: the user sent a message".to_owned())
    }
}

/// What a tool asks of its session beside its result
/// (`crates/agent-tools/src/lib.rs`): a tool never reaches into its session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolEffect {
    /// The call returned while its command still runs.
    ///
    /// The session watches it: its end wakes the node, and so does its silence
    /// once unless it is a `service`
    /// (`crates/agent-session/src/reports.rs`).
    Running { command: CommandId, service: bool },
}

/// A tool that failed; its call completes as `Tool failed: <message>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolFailure(pub String);
