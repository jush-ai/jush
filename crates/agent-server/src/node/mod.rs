//! A node of a conversation's tree and its assembly.
//!
//! A tree has a root and its side questions. Each uses the same assembly
//! path with a separate session, provider runtime and command selection.
//! The system prompt indexes the node's own commands. Context sources
//! announce the plugins' commands and changes to them.

mod reply_files;

pub use reply_files::{CODE_PATHS_MAX, ReplyFiles, code_path};

use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    sync::Arc,
};

use jush_agent_session::{
    AgentSession, CommandLook, Continuation, ForkSeed, NewContext, RestoreError, RunningWork, SeenContext,
    SessionConfig, SessionDeps, SessionInit, SessionRuntime, StepOutcomes, SystemPrompt,
    ToolInvocation, TurnAdmission,
};
use jush_agent_store::{
    AgentTreeStore, Checkpoint, ExecutionInput, NodeRecord, Placement, RunningCommand, StoreError,
    StoredCommand, StoredOutput,
    media::store_result,
};
use jush_agent_tools::{
    CallError, ContextSources, EndOf, Environments, DeviceResolver, ModelIdentity, NodeContext, OwnPlacement,
    SeenBlock, ShellAccess, ShellEnvironmentFactory, Stopper, StoreNumbers, definitions,
    end_report, fill_output, interrupted_look, progress_report, report_media, runs_together,
    stored_running_commands, system_prompt, whole_status,
};
use jush_agent_transcript::{IdSource, TextBudget};
use jush_device_interface::{
    CapabilityIndex, CommandSet, CommandState, CommandStatus, Ending, DeviceError, Numbers, PageFeed, PageState, PageView, Seen,
    ShellEnvironment,
};
use jush_provider_common::{ProviderRuntime, RequestLimits, ToolDefinition};
use jush_shared_gates::{ActivityGate, GateLease, Purpose, Reservation};
use jush_shared_types::{
    Attribution, Clock, CommandEnd, CommandId, CommandReport, ContextBlockKind, ContextPlace, ModelSelection,
    NodeId, QueuedMessage, ReportEvent, TurnId, WORKING_DIRECTORY_SOURCE,
};
use futures_util::{FutureExt, future::LocalBoxFuture};

use crate::server::{AgentServer, ExecutionSetup, ProductPrompt, ProviderResolver};

/// A node's place in its tree, which sets its lifecycle policy.
///
/// - The root leaves restart resumption and closing to its client / product.
/// - A side question closes once it is quiescent, and its interrupted turn is
///   its card's to retry, as the root's is its client's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NodeRole {
    Root,
    Side,
}

/// One live node: its role, its session, and its runtime, which holds its
/// record.
pub struct Node<H: DeviceResolver> {
    session: AgentSession,
    runtime: Rc<NodeRuntime<H>>,
    /// Keeps with each text it completes which of its code spans name
    /// files ([`reply_files`]).
    _reply_files: reply_files::Following,
}

impl<H: DeviceResolver> Node<H> {
    pub fn id(&self) -> &NodeId {
        &self.runtime.node
    }

    /// The node's record as it is now.
    pub fn record(&self) -> NodeRecord {
        self.runtime.record.borrow().clone()
    }

    pub(crate) fn command_number(&self) -> u64 { self.runtime.number.get() }

    pub fn session(&self) -> &AgentSession {
        &self.session
    }

    /// Keep a caller's path stable from checking the dispatch site until
    /// the session accepts a report. An edit already in progress wins.
    pub fn hold_path(&self) -> Option<GateLease> {
        self.runtime.lifecycle.try_enter(Purpose::Demand)
    }

    /// Where the conversation works now.
    pub(crate) async fn conversation_placement(&self) -> Result<Placement, DeviceError> {
        self.runtime.conversation_placement().await
    }

    pub(crate) fn apply_root_setup(&self, setup: Option<ExecutionSetup>) {
        match setup {
            Some(setup) => {
                self.runtime.instructions.borrow_mut().added = setup.instructions.as_deref().map(Rc::from);
                self.runtime.preamble.replace((!setup.preamble.is_empty()).then_some(setup.preamble));
                let mut record = self.runtime.record.borrow_mut();
                self.runtime.number.set(setup.number);
                record.web_search = setup.web_search;
                record.context_limit = setup.context_limit;
            }
            None => {
                self.runtime.instructions.borrow_mut().added = None;
                self.runtime.preamble.replace(None);
                let mut record = self.runtime.record.borrow_mut();
                self.runtime.number.set(0);
                record.web_search = true;
                record.context_limit = None;
            }
        }
    }

    pub fn commands(&self) -> Rc<CommandSet> {
        self.runtime.commands.borrow().clone()
    }

    /// Keep the index and live shells on the same commands as a new shell.
    pub(crate) fn replace_commands(
        &self,
        inherited: Rc<CommandSet>,
        commands: Rc<CommandSet>,
    ) -> bool {
        self.runtime.inherited.replace(inherited);
        let previous = self.runtime.commands.replace(commands.clone());
        if !Rc::ptr_eq(&previous, &commands) {
            self.runtime.index.replace(commands.render_index());
        }
        if let Err(error) = self.runtime.environments.replace_commands(&commands) {
            // The catalog serves every set the product composes, so this is a
            // defect; the shell keeps the commands it had.
            tracing::error!(
                event = "node_commands.replace_failed",
                conversation = %self.runtime.root,
                node = %self.runtime.node,
                %error,
                "a shell refused the node's new commands"
            );
            return false;
        }
        true
    }

    /// Stops a running command through the node's environment that runs it,
    /// on whichever device, as a page's `shell_abort` asks.
    pub(crate) async fn shell_abort(&self, command: &CommandId) -> Result<(), CallError> {
        self.runtime.shell_access().abort(command).await
    }

    /// `stopper` stops `command`, which one of the node's environments
    /// holds; its end's report says who (`crates/agent-session/src/reports.rs`).
    pub(crate) fn stopped_by(&self, command: &CommandId, stopper: Stopper) {
        self.runtime.environments.stopped_by(command, stopper);
    }

    /// The node's place in the whole output of `command`, which it looks at
    /// without holding it (`crates/agent-server/src/server/shell_output.rs`).
    ///
    /// It is the place as the node keeps it, or, for a running command it has
    /// not looked at since the backend started, as the command's record keeps
    /// it.
    pub(crate) async fn place(&self, command: &CommandId) -> Seen {
        if let Some(seen) = self.runtime.environments.known_place(command) {
            return seen;
        }
        self.runtime
            .store
            .place(command, &self.runtime.node)
            .await
            .unwrap_or_else(|error| {
                // The look shows the output from its start.
                tracing::warn!(
                    event = "command_place.read_failed",
                    conversation = %self.runtime.root,
                    node = %self.runtime.node,
                    %command,
                    %error,
                    "a place in a command's output could not be read"
                );
                None
            })
            .unwrap_or_default()
    }

    /// Moves the node's place in `command`'s whole output to `seen`, in the
    /// command's record too while it runs
    /// (`crates/core-store/src/command_outputs.rs`).
    pub(crate) async fn set_place(&self, command: &CommandId, seen: Seen) {
        self.runtime.environments.set_place(command, seen);
        if let Err(error) = self.runtime.store.record_place(command, &self.runtime.node, seen).await {
            // The node keeps its place; a backend that starts again shows
            // it the output from its last recorded place.
            tracing::warn!(
                event = "command_place.record_failed",
                conversation = %self.runtime.root,
                node = %self.runtime.node,
                %command,
                %error,
                "a place in a command's output was not recorded"
            );
        }
    }

    /// A look showed the node `command`'s end, and all of its output, which
    /// one of its environments held: its handle is released, and its end
    /// tells the node nothing more.
    pub(crate) async fn saw_end(&self, command: &CommandId) {
        self.runtime.environments.saw_end(command);
        if let Some(environment) = self.runtime.environments.owning(command) {
            // A command the environment already forgot has nothing to
            // release.
            environment.release_command(command).await;
        }
    }

    /// Whether one of the node's environments holds `command`.
    pub(crate) fn holds(&self, command: &CommandId) -> bool {
        self.runtime.environments.owning(command).is_some()
    }

    /// The node's environment that holds `command`.
    pub(crate) fn environment_of(&self, command: &CommandId) -> Option<Rc<dyn ShellEnvironment>> {
        self.runtime.environments.owning(command)
    }

    /// The pages' view of each live command of the node
    /// (`crates/agent-server/src/server/tree/live.rs`), oldest first.
    ///
    /// The commands are each one its shells run, and each one the transcript
    /// last saw running that they still hold.
    pub(crate) fn live_views(&self) -> Vec<PageView> {
        let stored = self.session.with_window(|transcript| stored_running_commands(transcript.blocks()));
        let mut views: Vec<PageView> = self
            .runtime
            .environments
            .page_views()
            .into_iter()
            .filter(|view| {
                matches!(view.state, PageState::Running | PageState::Waiting { .. } | PageState::Stopping)
                    || stored.contains(&view.command_id)
            })
            .collect();
        views.sort_by_key(|view| std::cmp::Reverse(view.running_ms));
        views
    }

    /// Takes up the node's command whose job is `job`, as its job's `rpc` call
    /// asks (`crates/agent-session/src/reports.rs`).
    ///
    /// None when the node ran no command the conversation records running with
    /// that job. Otherwise it answers why the command could not be taken up.
    pub(crate) async fn take_up_job(&self, job: &str) -> Option<Result<(), String>> {
        match self.runtime.take_up(|running| running.job == job).await {
            Ok(false) => None,
            Ok(true) => Some(Ok(())),
            Err(error) => Some(Err(error)),
        }
    }

    /// Ends each of the node's commands whose start still waits for its
    /// device, as the user's Stop does.
    pub(crate) async fn stop_waiting(&self) {
        self.runtime.environments.stop_waiting().await;
    }

    pub(crate) async fn end_shells(&self, until: jush_device_interface::CommandWait) {
        self.runtime.environments.end_all(until).await;
    }

    /// Asks the commands the node runs to end, and waits for none.
    pub(crate) fn end_commands(&self) {
        self.runtime.environments.end_commands();
    }

    /// Takes up the commands that the closed node `closed` ran and the
    /// conversation records running.
    ///
    /// Commands that `held` says shells hold already are excepted. The rest are
    /// taken up in shells made for it with this node's means and telling the
    /// pages through `feed`. It asks each to stop again and hands the shells
    /// over. A command
    /// whose device cannot be reached now stays recorded running for the next
    /// restore.
    pub(crate) async fn take_up_closed(
        &self,
        closed: &NodeRecord,
        feed: Rc<dyn PageFeed>,
        held: impl Fn(&CommandId) -> bool,
    ) -> Vec<Rc<dyn ShellEnvironment>> {
        let runtime = &self.runtime;
        let running = match runtime.store.running_commands(&closed.id).await {
            Ok(running) => running,
            Err(error) => {
                tracing::warn!(
                    event = "closed_node_commands.read_failed",
                    conversation = %runtime.root,
                    node = %closed.id,
                    %error,
                    "a closed node's running commands could not be read"
                );
                return Vec::new();
            }
        };
        let running: Vec<RunningCommand> = running.into_iter().filter(|command| !held(&command.command)).collect();
        if running.is_empty() {
            return Vec::new();
        }
        let environments = Environments::default();
        let access = ShellAccess {
            devices: runtime.devices.as_ref(),
            shells: runtime.shells.as_ref(),
            environments: &environments,
            node: &closed.id,
            root: &runtime.root,
            placement: &closed.placement,
            number: closed.number,
            agent: closed.agent(),
            commands: &runtime.commands,
            feed: &feed,
            numbers: &runtime.numbers,
            call_window_ms: runtime.call_window_ms,
        };
        // One left recorded running is tried again at the next restore.
        let _ = adopt_all(access, &running, runtime.clock.now().as_millisecond(), |_| true).await;
        environments.forget_all()
    }

    /// Asks the node's commands on every device to stop and hands over its
    /// shells.
    ///
    /// The shells follow the commands until their runners report their ends;
    /// the node's disposal lets none of them go.
    pub(crate) async fn stop_shells(&self) -> Vec<Rc<dyn ShellEnvironment>> {
        self.runtime.environments.stop_all().await
    }

    pub(crate) fn instructions(&self) -> Instructions {
        self.runtime.instructions.borrow().clone()
    }

    /// Restore the committed opening before releasing the rest of the queue.
    pub(crate) async fn continue_from(&self, continuation: Continuation) -> Result<(), StoreError> {
        let session = &self.session;
        let ending = session.ending_commands();
        let _ = adopt_all(self.runtime.shell_access(), &continuation.running,
            self.runtime.clock.now().as_millisecond(), |command| ending.contains(command)).await;
        if let Some(ExecutionInput::Planned(first)) = &continuation.first_input { session.restore_opening(first) }
        for message in continuation.queued {
            // A restored session is live and has run nothing, so it admits
            // them; the actions report their course as events.
            if matches!(&continuation.first_input, Some(ExecutionInput::Required(first)) if first == &message.id) {
                drop(session.send_opening(message));
            } else {
                drop(session.send_message(message));
            }
        }
        session.wake();
        session.flush().await
    }
}

/// Takes up each of `running` in `access`'s shells, counting the time each
/// has run from its start to `now`, in milliseconds since the epoch; answers
/// why the last one that failed stays recorded running.
async fn adopt_all<H: DeviceResolver>(
    access: ShellAccess<'_, H>,
    running: &[RunningCommand],
    now: i64,
    ending: impl Fn(&CommandId) -> bool,
) -> Option<String> {
    let mut left = None;
    let mut failed = 0_u64;
    let began = std::time::Instant::now();
    for command in running {
        // A clock that went back counts no time.
        let ran = u64::try_from(now - command.started.as_millisecond()).unwrap_or(0);
        if let Err(error) = access.adopt(command, std::time::Duration::from_millis(ran), ending(&command.command)).await {
            tracing::warn!(
                event = "command.adopt_failed",
                conversation = %access.root,
                node = %access.node,
                command = %command.command,
                %error,
                "a running command was not taken up"
            );
            left = Some(error.to_string());
            failed += 1;
        }
    }
    if !running.is_empty() {
        let taken = u64::try_from(running.len()).unwrap_or(u64::MAX) - failed;
        tracing::info!(
            event = "commands.taken_up",
            conversation = %access.root,
            node = %access.node,
            running = running.len(),
            taken,
            failed,
            ms = crate::millis(began.elapsed()),
            "a node's running commands were taken up"
        );
    }
    left
}

/// What the session calls in its node: the tree's admission, the system
/// prompt, the preamble, the context sources, the tools, the window its
/// model is used with, and the hold on its children that an edit needs.
pub(crate) struct NodeRuntime<H: DeviceResolver> {
    node: NodeId,
    root: NodeId,
    role: NodeRole,
    /// The server whose tree the node is in; weak, since the tree holds the
    /// node.
    server: Weak<AgentServer<H>>,
    /// Where the window in use for a model comes from.
    providers: Rc<dyn ProviderResolver>,
    record: RefCell<NodeRecord>,
    devices: Rc<H>,
    /// The instructions of its system prompt: a child's added ones change
    /// with its setup.
    instructions: RefCell<Instructions>,
    /// Render once per command set, not once per request.
    index: RefCell<CapabilityIndex>,
    /// The command environment can name this root differently outside
    /// the conversation. Its own ledger and transcript still use 0.
    number: Cell<u64>,
    preamble: RefCell<Option<String>>,
    /// The product's context sources, in their order.
    context: Rc<dyn ContextSources>,
    inherited: RefCell<Rc<CommandSet>>,
    commands: RefCell<Rc<CommandSet>>,
    admission: ActivityGate,
    lifecycle: ActivityGate,
    store: Rc<dyn AgentTreeStore>,
    shells: Rc<dyn ShellEnvironmentFactory<H::Device>>,
    /// The node's shell environment on each device its tools used.
    environments: Environments,
    /// Where its environments tell the pages of its commands.
    feed: Rc<dyn PageFeed>,
    /// The conversation's command numbers, from the tree store.
    numbers: Rc<dyn Numbers>,
    /// The longest a call watches a command that is not a service,
    /// in milliseconds.
    call_window_ms: u32,
    /// Where the time a command taken up again has run comes from.
    clock: Arc<dyn Clock>,
}

/// The child's placement as its record holds it now.
impl<H: DeviceResolver> OwnPlacement for NodeRuntime<H> {
    fn own_placement(&self) -> Option<Placement> {
        self.record.borrow().placement.clone()
    }
}

/// What a child's `working_directory` block tells it: its directory, and
/// `device`, the name of its device, when that is not the conversation's.
fn working_directory_text(cwd: &str, device: Option<&str>) -> String {
    let on = device.map(|device| format!(" on {device}")).unwrap_or_default();
    format!(
        "Your working directory is {cwd}{on}: your shell calls start there, and the relative paths you write are read against it."
    )
}

/// The `working_directory` block a child's next request needs, given the
/// context blocks it receives, `seen`.
///
/// It is one naming `cwd`, the child's directory, and `device`, the name of its
/// device when that is not the conversation's, unless the newest it receives
/// says so already. A child has one before its first request, after each
/// change, after each move of the conversation that changes whether its device
/// is the conversation's, and after each compaction; the root, whose place
/// the execution context names, none.
fn working_directory(cwd: Option<String>, device: Option<&str>, seen: &[SeenContext<'_>]) -> Option<NewContext> {
    let cwd = cwd?;
    let text = working_directory_text(&cwd, device);
    let newest = seen
        .iter()
        .rev()
        .find(|seen| seen.source == WORKING_DIRECTORY_SOURCE)
        .map(|seen| seen.text);
    (newest != Some(text.as_str())).then(|| NewContext {
        source: WORKING_DIRECTORY_SOURCE.to_owned(),
        text,
        kind: ContextBlockKind::default(),
        facts: None,
        cwd: Some(cwd),
        capabilities: None,
    })
}

impl<H: DeviceResolver> NodeRuntime<H> {
    /// Where the conversation works now, read through its resolver.
    async fn conversation_placement(&self) -> Result<Placement, DeviceError> {
        self.devices.placement(self.context_in(None)).await
    }

    /// The node's place while the conversation works at `conversation`.
    fn placement_at(&self, conversation: &Placement) -> Placement {
        self.record.borrow().placement.clone().unwrap_or_else(|| conversation.clone())
    }

    /// The node's working directory now; none, with the failure logged, when
    /// where the conversation works cannot be read.
    async fn directory_now(&self) -> Option<String> {
        match self.conversation_placement().await {
            Ok(now) => Some(self.placement_at(&now).directory),
            Err(error) => {
                tracing::warn!(
                    event = "node_directory.read_failed",
                    conversation = %self.root,
                    node = %self.node,
                    %error,
                    "where the conversation works could not be read"
                );
                None
            }
        }
    }

    /// The name of a child's device when it is not the conversation's; none
    /// for the root, for a child on the conversation's device, and, with the
    /// failure logged, when where the conversation works cannot be read.
    async fn device_elsewhere(&self) -> Option<String> {
        let placement = self.record.borrow().placement.clone()?;
        let device = placement.device?;
        let now = self.conversation_placement().await;
        let now = match now {
            Ok(now) => now,
            Err(error) => {
                tracing::warn!(
                    event = "node_directory.read_failed",
                    conversation = %self.root,
                    node = %self.node,
                    %error,
                    "where the conversation works could not be read"
                );
                return None;
            }
        };
        if now.device.as_deref() == Some(device.as_str()) {
            return None;
        }
        Some(self.devices.device_name(&device).await.unwrap_or(device))
    }

    /// Takes up the commands the node ran that the conversation records
    /// running, that `which` picks and its environments do not hold
    /// (`crates/runner-client/src/device_jobs.rs`).
    ///
    /// Answers whether `which` picked one, or why one stays recorded running
    /// without being taken up. A watch retries a failed handoff.
    async fn take_up(&self, which: impl Fn(&RunningCommand) -> bool) -> Result<bool, String> {
        let running = self.store.running_commands(&self.node).await.map_err(|error| {
            tracing::warn!(
                event = "node_commands.read_failed",
                conversation = %self.root,
                node = %self.node,
                %error,
                "the node's running commands could not be read"
            );
            error.to_string()
        })?;
        let mut picked: Vec<_> = running.into_iter().filter(which).collect();
        if picked.is_empty() { return Ok(false) }
        picked.retain(|command| self.environments.owning(&command.command).is_none());
        if picked.is_empty() { return Ok(true) }
        let ending = self.server.upgrade().and_then(|server| server.node(&self.root, &self.node))
            .map(|node| node.session().ending_commands()).unwrap_or_default();
        let left = adopt_all(self.shell_access(), &picked, self.clock.now().as_millisecond(),
            |command| ending.contains(command)).await;
        left.map_or(Ok(true), Err)
    }

    /// The node as its context sources and resolver see it, with
    /// `placement`, a child's own as the caller read it: a change made
    /// meanwhile shows at the next read.
    fn context_in<'a>(&'a self, placement: Option<&'a Placement>) -> NodeContext<'a> {
        NodeContext {
            node: &self.node,
            root: &self.root,
            side: self.role == NodeRole::Side,
            placement,
            thinking_effort: None,
            persistent_budget_seconds: None,
            turn_started_at: None,
        }
    }

    /// What the `shell` tool reaches the node's shells through.
    fn shell_access(&self) -> ShellAccess<'_, H> {
        ShellAccess {
            devices: &self.devices,
            shells: self.shells.as_ref(),
            environments: &self.environments,
            node: &self.node,
            root: &self.root,
            placement: self,
            number: self.number.get(),
            agent: SessionRuntime::agent(self),
            commands: &self.commands,
            feed: &self.feed,
            numbers: &self.numbers,
            call_window_ms: self.call_window_ms,
        }
    }

    /// What `command`, which ended and no environment holds any more, shows of
    /// its output since the node's last look.
    ///
    /// It is read from `stored`, the output the conversation stored; reading it
    /// moves no place. None when the conversation keeps no output of it.
    fn stored_status(&self, command: &CommandId, stored: StoredCommand) -> Option<CommandStatus> {
        let StoredOutput::Stored { output, .. } = stored.output else {
            return None;
        };
        let state = match stored.end {
            CommandEnd::Exited { exit_code } => CommandState::Exited {
                exit_code,
                binary_stdout: None,
                media: Vec::new(),
            },
            CommandEnd::Lost { reason } => CommandState::Lost {
                reason,
                media: Vec::new(),
            },
            // A record without its end shows its output as a stopped
            // command's.
            CommandEnd::Stopped | CommandEnd::Unrecorded => CommandState::Aborted,
        };
        let place = self.environments.place(command);
        Some(whole_status(command, state, 0, 0, Arc::new(output), place))
    }
}

impl<H: DeviceResolver> SessionRuntime for NodeRuntime<H> {
    fn holds_input(&self, turn: &jush_agent_session::InputPermit, path: Option<&GateLease>) -> bool {
        self.node == self.root && turn.key() == &self.root
            && path.is_none_or(|lease| self.lifecycle.issued(lease))
            && self.server.upgrade().is_some_and(|server| server.control().issued(turn))
    }

    fn input_policy(&self) -> LocalBoxFuture<'_, Result<jush_agent_session::InputPolicy, String>> {
        Box::pin(async move {
            if self.node != self.root {
                return Ok(jush_agent_session::InputPolicy::Local);
            }
            let server = self.server.upgrade().ok_or("the server is closing")?;
            server.control().input_policy(&self.root).await
        })
    }

    fn begin_turn(
        &self, turn: TurnId, source: jush_agent_session::TurnSource,
    ) -> LocalBoxFuture<'_, Result<TurnAdmission, String>> {
        Box::pin(async move {
            if self.node != self.root {
                return Ok(TurnAdmission::Local);
            }
            let server = self.server.upgrade().ok_or("the server is closing")?;
            server.control().begin_turn(&self.root, turn, source).await
        })
    }

    fn enter_action(&self) -> LocalBoxFuture<'_, GateLease> {
        Box::pin(self.admission.enter(Purpose::Demand))
    }

    /// The root's is where the conversation works, a child's its own while
    /// the conversation works where it was set.
    fn directory(&self) -> LocalBoxFuture<'_, Option<String>> {
        Box::pin(self.directory_now())
    }

    fn user_recovers_turns(&self) -> bool {
        self.node == self.root || self.record.borrow().side.is_some()
    }

    fn reserve_edit(&self) -> LocalBoxFuture<'_, Result<Option<Reservation>, String>> {
        Box::pin(async move {
            let reservation = self.lifecycle.try_reserve().ok_or_else(|| {
                "Cannot edit while a lifecycle operation is in progress".to_owned()
            })?;
            let server = self.server.upgrade().ok_or("the server is closing")?;
            server.control().check_edit(&self.root).await?;
            Ok(Some(reservation))
        })
    }

    /// The tree's product prompt as it is now, the node's capability index,
    /// the instructions a child's setup adds now, and the line naming
    /// `model` with the family of the entry that serves it.
    fn system_prompt<'a>(
        &'a self,
        model: &'a ModelSelection,
    ) -> LocalBoxFuture<'a, Result<SystemPrompt, String>> {
        Box::pin(async move {
            let family = self
                .providers
                .family(model)
                .await
                .map_err(|error| error.to_string())?;
            let identity = ModelIdentity {
                name: &model.model.name,
                family: &family,
                id: &model.model.id,
            };
            let instructions = self.instructions.borrow();
            let product = instructions.product.get();
            Ok(system_prompt(
                &product.identity,
                &product.guide,
                &self.index.borrow(),
                identity,
                instructions.added.as_deref(),
            ))
        })
    }

    fn current_model<'a>(&'a self, model: &'a ModelSelection) -> LocalBoxFuture<'a, ModelSelection> {
        self.providers.current_model(model)
    }

    /// The window the product gives `model`, with the Context the node's
    /// profile chose in place of the conversation's and the model's limits.
    fn context_window<'a>(&'a self, model: &'a ModelSelection) -> LocalBoxFuture<'a, u32> {
        let own = self.record.borrow().context_limit;
        self.providers.context_window(&self.root, model, own)
    }

    fn preamble(&self) -> LocalBoxFuture<'_, Option<String>> {
        let text = self.preamble.borrow().clone();
        Box::pin(async move { text })
    }

    /// Asks every source at once, each with its own blocks, and takes their
    /// answers by their places, in the sources' order within each.
    ///
    /// A source that reads a device does not make the others wait. A source that
    /// fails adds nothing: it is asked again before the next request.
    fn context<'a>(
        &'a self,
        seen: &'a [SeenContext<'a>],
        turn: &'a TurnId,
        meta: jush_agent_session::ContextMeta<'a>,
    ) -> LocalBoxFuture<'a, Vec<NewContext>> {
        Box::pin(async move {
            let placement = self.record.borrow().placement.clone();
            let device = self.device_elsewhere().await;
            let node = NodeContext {
                thinking_effort: meta.thinking_effort,
                persistent_budget_seconds: meta.persistent_budget_seconds,
                turn_started_at: Some(meta.turn_started_at),
                ..self.context_in(placement.as_ref())
            };
            let sources = self.context.sources();
            let asked = sources.iter().map(|source| async move {
                let name = source.name();
                let own: Vec<SeenBlock<'_>> = seen
                    .iter()
                    .filter(|seen| seen.source == name)
                    .map(|seen| SeenBlock {
                        text: seen.text,
                        facts: seen.facts,
                        current: seen.current,
                        created_at: seen.created_at,
                        capabilities: seen.capabilities,
                    })
                    .collect();
                (name, source.context(node, turn, &own).await)
            });
            let mut news = Vec::new();
            for (name, answer) in futures_util::future::join_all(asked).await {
                match answer {
                    Ok(Some(answer)) => news.push(NewContext {
                        source: name.to_owned(),
                        text: answer.text,
                        kind: answer.kind,
                        facts: answer.facts,
                        cwd: None,
                        capabilities: answer.capabilities,
                    }),
                    Ok(None) => {}
                    Err(error) => tracing::warn!(
                        event = "context_source.failed",
                        conversation = %self.root,
                        node = %self.node,
                        source = name,
                        %error,
                        retry = "before_next_request",
                        "a context source failed"
                    ),
                }
            }
            news.sort_by_key(|news| news.kind.place);
            if let Some(cwd) = working_directory(
                placement.map(|placement| placement.directory),
                device.as_deref(),
                seen,
            ) {
                let before_turn = news
                    .iter()
                    .take_while(|item| item.kind.place != ContextPlace::Turn)
                    .count();
                news.insert(before_turn, cwd);
            }
            news
        })
    }

    /// The `shell` tool, and only it, with its field `device` while the
    /// product names other devices.
    fn tools(&self) -> Arc<[ToolDefinition]> {
        definitions(self.devices.names_devices())
    }

    /// None for a side question, which is no agent.
    fn agent(&self) -> Option<u64> {
        self.record.borrow().agent()
    }

    /// Answered from the tree's children, live and closed, so a child that
    /// closed after it sent its message is still below. A tree that is gone
    /// has no node below any other.
    fn is_below(&self, node: &NodeId) -> bool {
        self.server
            .upgrade()
            .is_some_and(|server| server.control().is_response(&self.node, node))
    }

    /// The node's lines name its conversation and itself; its work outlives
    /// the request that started it, so the span has no parent.
    fn log_span(&self) -> tracing::Span {
        tracing::info_span!(parent: None, "node", conversation = %self.root, node = %self.node)
    }

    /// Cache routing affinity for the node's requests:
    ///
    /// - root: none (uses its own conversation ID);
    /// - side question or inherit-profile subagent: the root conversation ID;
    /// - named-profile subagent: scoped to `(root, profile)` so sibling
    ///   subagents with identical profile instructions share their Call-1
    ///   prefix cache while distinct profiles spread across shards.
    fn affinity(&self) -> Option<String> {
        (self.node != self.root).then(|| self.root.to_string())
    }

    fn conversation(&self) -> Option<String> {
        Some(self.root.to_string())
    }

    fn web_search(&self) -> bool {
        self.record.borrow().web_search
    }

    /// The commands the node's shells run, oldest first, each with its
    /// call's title, and the node's live children in spawn order.
    fn running_work(&self) -> LocalBoxFuture<'_, RunningWork> {
        let mut views: Vec<PageView> = self
            .environments
            .page_views()
            .into_iter()
            .filter(|view| matches!(view.state, PageState::Running | PageState::Waiting { .. }))
            .collect();
        views.sort_by_key(|view| std::cmp::Reverse(view.running_ms));
        let commands = views
            .into_iter()
            .map(|view| {
                let title = self
                    .environments
                    .owning(&view.command_id)
                    .and_then(|environment| environment.title(&view.command_id))
                    .unwrap_or_default();
                (view.command_id, title)
            })
            .collect();
        Box::pin(async move {
            let notes = match self.server.upgrade() {
                Some(server) => server.control().running_notes(&self.node).await,
                None => Vec::new(),
            };
            RunningWork { commands, notes }
        })
    }

    fn runs_together(&self, tool: &str) -> bool {
        runs_together(tool)
    }

    fn invoke_step(&self, calls: Vec<ToolInvocation>) -> StepOutcomes<'_> {
        self.shell_access().invoke_step(calls)
    }

    /// Waits on the environment that holds `command`.
    ///
    /// One no environment holds is taken up when the conversation records it
    /// running. Otherwise it has ended, with the node's shells or before the
    /// node was restored.
    fn command_ended<'a>(&'a self, command: &'a CommandId) -> LocalBoxFuture<'a, ()> {
        Box::pin(async move {
            // The watch ends with the session. A failed read or device
            // resolution isn't an end and must not strand the watch.
            if self.environments.owning(command).is_none() {
                jush_shared_gates::retry_handoff(std::future::pending(), || {
                    self.take_up(|running| running.command == *command)
                }, |_| {}).await;
            }
            if let Some(environment) = self.environments.owning(command) {
                // An environment that forgot the command answers an error:
                // it has ended either way.
                let _ = environment.ended(command).await;
            }
        })
    }

    fn quiet(&self, command: &CommandId) -> Option<std::time::Duration> {
        self.environments.owning(command)?.quiet(command).ok()
    }

    /// A running command's silence, or its end, unless a look showed it the
    /// node already or the node stopped it itself.
    ///
    /// The output of a command an environment holds is read when the report is
    /// written ([`SessionRuntime::write_report`]). A command none holds any
    /// more is read from its stored output now, which moves no place.
    fn report<'a>(
        &'a self,
        command: &'a CommandId,
        model: &'a ModelSelection,
        limits: RequestLimits,
    ) -> LocalBoxFuture<'a, Option<CommandReport>> {
        Box::pin(async move {
            // The media the job viewed, which only its end report attaches:
            // a look that showed the end attached none.
            let mut media = self
                .environments
                .owning(command)
                .and_then(|environment| environment.media(command).ok())
                .unwrap_or_default();
            // A report the node has nothing to tell of is dropped, and why
            // is all that says a command did not wake it.
            let dropped = |kind: &'static str, reason: &'static str| {
                tracing::info!(
                    event = "command_report.dropped",
                    conversation = %self.root,
                    node = %self.node,
                    %command,
                    kind,
                    reason,
                    "a command report was dropped"
                );
            };
            if self.environments.end_seen(command) && media.is_empty() {
                dropped("end", "seen_in_look");
                return None;
            }
            if let Some(environment) = self.environments.owning(command)
                && environment.ended(command).now_or_never().is_none()
            {
                // A command whose device's connection is away reports nothing
                // until it is back: the silence is the connection's
                // (`crates/agent-session/src/reports.rs`). So does one whose
                // start waits for its device, which never ran
                // (`crates/core-device-access/src/access.rs`).
                if environment.unreachable(command).is_some() {
                    dropped("silence", "device_away");
                    return None;
                }
                let view = environment
                    .page_views()
                    .into_iter()
                    .find(|view| &view.command_id == command);
                if view.as_ref().is_some_and(|view| matches!(view.state, PageState::Waiting { .. })) {
                    dropped("silence", "awaiting_user");
                    return None;
                }
                let running_ms = view.map_or(0, |view| view.running_ms);
                let idle_ms = environment
                    .quiet(command)
                    .map_or(0, |quiet| u64::try_from(quiet.as_millis()).unwrap_or(u64::MAX));
                let title = environment.title(command).unwrap_or_default();
                return Some(progress_report(command, &title, environment.attribution(command), running_ms, idle_ms));
            }
            let stopper = self.environments.stopper(command);
            if stopper == Some(Stopper::Itself) {
                dropped("end", "stopped_by_node");
                return None;
            }
            // A live environment publishes only saved results. Without it,
            // read the end, output and media together. A failed read isn't
            // an empty result: keep the watch until it can deliver one.
            let (title, attribution, end, status) = match self.environments.owning(command) {
                Some(environment) => {
                    let end = match environment.ended(command).await {
                        Ok(Ending::Exited(code)) => EndOf::Exited(code),
                        Ok(Ending::Aborted) => EndOf::Stopped(stopper),
                        Ok(Ending::Lost(reason)) => EndOf::Lost(reason),
                        Err(_) => EndOf::Unrecorded,
                    };
                    (environment.title(command).unwrap_or_default(), environment.attribution(command), end, None)
                }
                None => {
                    let saved = jush_shared_gates::retry_handoff(std::future::pending(), || {
                        self.store.command_output(command)
                    }, |error| {
                        tracing::warn!(event = "command_output.read_failed", conversation = %self.root,
                            node = %self.node, %command, %error);
                    }).await?;
                    match saved {
                        Some(stored) => {
                            let end = match &stored.end {
                                CommandEnd::Exited { exit_code } => EndOf::Exited(*exit_code),
                                CommandEnd::Stopped => EndOf::Stopped(stopper),
                                CommandEnd::Lost { reason } => EndOf::Lost(reason.clone()),
                                CommandEnd::Unrecorded => EndOf::Unrecorded,
                            };
                            media.clone_from(&stored.media);
                            let attribution = Attribution {
                                labels: stored.labels.clone(), assignment_id: stored.assignment_id.clone(),
                            };
                            (stored.title.clone(), attribution, end, self.stored_status(command, stored))
                        }
                        None => (String::new(), Attribution::default(), EndOf::Unrecorded, None),
                    }
                }
            };
            let mut report = end_report(command, &title, attribution, end, status.as_ref());
            if !media.is_empty() {
                let parts = report_media(&media, &model.model, limits).await;
                let session = self.store.session_store(&self.node);
                // The held bytes are read again before a request needs
                // them.
                let (stored, _held) = store_result(parts, session.blobs()).await;
                report.media = stored;
            }
            Some(report)
        })
    }

    fn end_seen(&self, command: &CommandId) -> bool {
        self.environments.end_seen(command)
    }

    /// Looks at a command an environment holds as a result shows it,
    /// which moves the node's place in its output.
    fn look(&self, command: &CommandId, budget: TextBudget) -> Option<CommandLook> {
        let status = self.environments.owning(command)?.status(command).ok()?;
        let (output, view) = interrupted_look(&status, budget);
        Some(CommandLook { output, view })
    }

    /// Reads the output of a command an environment holds now, which moves
    /// the node's place in it; an end report's end is the model's from then
    /// on, as a look's is.
    fn write_report(&self, report: &mut CommandReport) {
        let command = report.command_id.clone();
        if let Some(status) = self
            .environments
            .owning(&command)
            .and_then(|environment| environment.status(&command).ok())
        {
            fill_output(report, &status);
        }
        if !matches!(report.event, ReportEvent::Running { .. }) {
            self.environments.saw_end(&command);
        }
    }

    /// Lets go of the node's shells on every device; their running commands
    /// run on.
    fn dispose(&self) -> LocalBoxFuture<'_, ()> {
        Box::pin(self.environments.dispose())
    }
}

/// Where a node comes from: created now, empty or from a Fork's seed, or
/// restored from what the tree store holds of it.
pub(crate) enum Origin {
    New {
        record: NodeRecord,
        model: ModelSelection,
        /// Its first message, queued in its create commit, so that a node
        /// the process loses before its first save still has it.
        first_message: Option<QueuedMessage>,
    },
    /// A side question (`crates/agent-server/src/server/tree/sides.rs`).
    ///
    /// Its first checkpoint is the seed of the root's history, with its first
    /// message queued. It is created in one commit and then restored as a
    /// stored node is.
    Forked {
        record: NodeRecord,
        seed: ForkSeed,
    },
    Stored {
        record: NodeRecord,
        checkpoint: Checkpoint,
    },
}

impl Origin {
    /// What the tree store holds of the node `id`; none when it holds no
    /// such node.
    pub(crate) async fn stored(
        store: &dyn AgentTreeStore,
        id: &NodeId,
    ) -> Result<Option<Self>, StoreError> {
        let Some(record) = store.node(id).await? else {
            return Ok(None);
        };
        let checkpoint = store
            .session_store(id)
            .load()
            .await?
            .ok_or_else(|| StoreError::Corrupt(format!("node {id} has no checkpoint")))?;
        Ok(Some(Self::Stored { record, checkpoint }))
    }

    pub(crate) fn record(&self) -> &NodeRecord {
        match self {
            Self::New { record, .. } | Self::Forked { record, .. } | Self::Stored { record, .. } => {
                record
            }
        }
    }

    /// The model selection the node's history was last requested with: a new
    /// node's, or the one its checkpoint saved, which its runtime serves
    /// until a switch lands.
    pub(crate) fn model(&self) -> &ModelSelection {
        match self {
            Self::New { model, .. } => model,
            Self::Forked { seed, .. } => &seed.checkpoint.state.model,
            Self::Stored { checkpoint, .. } => &checkpoint.state.model,
        }
    }

}

/// The instructions of a node's system prompt: the product's identity and
/// harness guide, which every node of its tree has, and the text its
/// subagent profile added after the model identity, if any.
#[derive(Debug, Clone)]
pub(crate) struct Instructions {
    pub(crate) product: TreePrompt,
    pub(crate) added: Option<Rc<str>>,
}

/// The product's layers that open the system prompt of every node of a
/// tree: one per tree, which its children and side questions share with its
/// root, so a change the product makes reaches each node from its next
/// request.
#[derive(Debug, Clone)]
pub(crate) struct TreePrompt(Rc<RefCell<ProductPrompt>>);

impl TreePrompt {
    pub(crate) fn new(prompt: ProductPrompt) -> Self {
        Self(Rc::new(RefCell::new(prompt)))
    }

    pub(crate) fn get(&self) -> ProductPrompt {
        self.0.borrow().clone()
    }

    pub(crate) fn replace(&self, prompt: ProductPrompt) {
        *self.0.borrow_mut() = prompt;
    }
}

/// What makes a node itself, and what it is built with.
pub(crate) struct NodeSpec<H: DeviceResolver> {
    pub(crate) origin: Origin,
    pub(crate) role: NodeRole,
    pub(crate) root: NodeId,
    /// The server whose tree the node is in, which knows its live children.
    pub(crate) server: Weak<AgentServer<H>>,
    /// A runtime that serves the origin's model selection's provider entry.
    pub(crate) runtime: Box<dyn ProviderRuntime>,
    pub(crate) providers: Rc<dyn ProviderResolver>,
    pub(crate) devices: Rc<H>,
    pub(crate) instructions: Instructions,
    /// A child's identity, the text before each of its user turns.
    pub(crate) preamble: Option<String>,
    pub(crate) context: Rc<dyn ContextSources>,
    /// The product's commands before the `jush agent` graft: what the
    /// node's own children inherit.
    pub(crate) inherited: Rc<CommandSet>,
    /// `inherited` with the node's `jush agent` group grafted.
    pub(crate) commands: Rc<CommandSet>,
    /// The subagent capability installed in `commands`.
    pub(crate) store: Rc<dyn AgentTreeStore>,
    pub(crate) shells: Rc<dyn ShellEnvironmentFactory<H::Device>>,
    /// Where the node's environments tell the pages of its commands: the
    /// node's feed of its tree.
    pub(crate) feed: Rc<dyn PageFeed>,
    pub(crate) admission: ActivityGate,
    pub(crate) ids: Rc<dyn IdSource>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) config: SessionConfig,
    /// The longest a call watches a command that is not a service,
    /// in milliseconds.
    pub(crate) call_window_ms: u32,
    /// What the product says of the paths a complete text names.
    pub(crate) reply_files: Rc<dyn ReplyFiles>,
}

/// A node, and what it has yet to run: what its restore handed back, or a new
/// node's first message.
pub(crate) struct Assembled<H: DeviceResolver> {
    pub(crate) node: Node<H>,
    pub(crate) continuation: Option<Continuation>,
}

/// Why a node could not be assembled.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum AssembleError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Restore(#[from] RestoreError),
}

/// The one way a node comes to exist: restored from what the tree store holds
/// of it, or created, its record and first checkpoint in one commit.
///
/// When assembly fails, the provider runtime it was given served no run, and
/// dropping it releases what it holds, the provider contract's fallback for a
/// runtime that is not closed.
pub(crate) async fn assemble<H: DeviceResolver>(
    spec: NodeSpec<H>,
) -> Result<Assembled<H>, AssembleError> {
    let NodeSpec {
        origin,
        role,
        root,
        server,
        runtime,
        providers,
        devices,
        instructions,
        preamble,
        context,
        inherited,
        commands,
        store,
        shells,
        feed,
        admission,
        ids,
        clock,
        config,
        call_window_ms,
        reply_files,
    } = spec;
    let record = origin.record().clone();
    let session_store = store.session_store(&record.id);
    let index = commands.render_index();
    let node_runtime = Rc::new(NodeRuntime {
        node: record.id.clone(),
        root,
        role,
        server,
        providers,
        record: RefCell::new(record.clone()),
        devices,
        instructions: RefCell::new(instructions),
        index: RefCell::new(index),
        number: Cell::new(record.number),
        preamble: RefCell::new(preamble),
        context,
        inherited: RefCell::new(inherited),
        commands: RefCell::new(commands),
        admission,
        lifecycle: ActivityGate::new(),
        numbers: Rc::new(StoreNumbers(store.clone())),
        call_window_ms,
        store: store.clone(),
        shells,
        environments: Environments::default(),
        feed,
        clock: clock.clone(),
    });
    let deps = SessionDeps {
        runtime: node_runtime.clone(),
        store: session_store,
        ids,
        clock,
        config,
    };
    let (session, continuation) = match origin {
        Origin::Stored { mut checkpoint, .. } => {
            let running = store.running_commands(&record.id).await?;
            // A report that waited in the checkpoint for a command whose shells
            // were let go carries what the command's stored output holds since
            // the node's place, as a report of a command no shells hold does
            // (`crates/agent-session/src/reports.rs`).
            let state = &mut checkpoint.state;
            for report in state.reports.iter_mut().chain(&mut state.next_turn_reports) {
                let ended = !matches!(report.event, ReportEvent::Running { .. });
                let recorded = running.iter().any(|running| running.command == report.command_id);
                if ended && report.output.is_empty() && !recorded
                    && let Some(stored) = store.command_output(&report.command_id).await?
                    && let Some(status) = node_runtime.stored_status(&report.command_id, stored)
                {
                    fill_output(report, &status);
                }
            }
            let (session, continuation) =
                AgentSession::restore(checkpoint, record.id.clone(), runtime, deps, running).await?;
            (session, Some(continuation))
        }
        Origin::Forked { seed, .. } => {
            // Its rows before the seed's blocks are its tree's own, which its
            // path starts with.
            seed.create(&*store, record.clone(), None).await?;
            // It restores as a stored node does: the rows before the seed's
            // blocks are the store's, and its window starts at its last
            // boundary.
            let checkpoint = match seed.prefix {
                None => seed.checkpoint,
                Some(_) => store
                    .session_store(&record.id)
                    .load()
                    .await?
                    .ok_or_else(|| StoreError::Failed(format!("node {} has no checkpoint", record.id)))?,
            };
            // A new node has no commands of its own yet.
            let (session, continuation) =
                AgentSession::restore(checkpoint, record.id.clone(), runtime, deps, Vec::new()).await?;
            (session, Some(continuation))
        }
        Origin::New {
            model,
            first_message,
            ..
        } => {
            let init = SessionInit {
                id: record.id.clone(),
                model,
                runtime,
            };
            let session = AgentSession::create(init, deps);
            let mut initial = session.first_checkpoint();
            initial.state.queue.extend(first_message.clone());
            store.create_node(record.clone(), initial).await?;
            let continuation = first_message.map(|message| Continuation {
                interrupted: false,
                first_input: None,
                queued: vec![message],
                running: Vec::new(),
            });
            (session, continuation)
        }
    };
    let following = reply_files::follow(&session, Rc::downgrade(&node_runtime), reply_files);
    Ok(Assembled {
        node: Node {
            session,
            runtime: node_runtime,
            _reply_files: following,
        },
        continuation,
    })
}
