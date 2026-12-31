//! A conversation's live tree: its root and its side questions, the connections
//! attached to it, the frames its sessions' events become, and its eviction
//! once it has stayed detached and quiescent.
//!
//! Subagents are independent conversations orchestrated by the product's
//! [`jush_agent_tools::AgentCoordinator`], each running its own single-root
//! `Tree`. Only side questions live beside the root inside one conversation's
//! database because they share the root's `path_runs` zero-copy.
//!
//! A connection that closes only detaches. After `ServerConfig::idle_tree`
//! detached and quiescent, the tree can go only if no one holds admission
//! and its checkpoint is on disk. The next open restores that checkpoint.
//! A running command or side question is not quiescent.

mod agents;
mod following;
mod live;
pub(crate) mod profiles;
mod reading;
mod sides;
mod told;

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap, HashSet},
    rc::{Rc, Weak},
    sync::Arc,
    time::Duration,
};

use jush_agent_session::{
    AgentMessageDelivery, AgentMessageError, AgentSession, Continuation, LatestPage, ModelSwitch, Notice,
    SessionEvent, Settle, Status, SteerError, Subscription,
};
use jush_agent_store::{AgentTreeStore, NodeRecord, StoreError};
use jush_agent_tools::{AgentRound, DeviceResolver, shell_status};
use jush_agent_transcript::IdSource;
use jush_conversation_lane_protocol::{
    AgentCost, AgentCode, AgentRole, CacheChart, RequestOutput, STORED_EPOCH, ServerFrame, ShellStatus, TranscriptPatch, Version,
};
use jush_device_interface::{PageState, PageView, RegisterError, ShellEnvironment};
use jush_provider_common::{
    InferenceRequest, ProviderEvent, ProviderFailure, ProviderRun, ProviderRuntime, RequestLimits,
};
use jush_shared_gates::{ActivityGate, KeyedSerialGate, Reservation};
use jush_shared_types::{
    Timestamp,
    AgentMessage, Clock, CommandId, Model, ModelSelection, NodeId, QueuedMessage, SessionPhase, TurnId, UserContentBlock,
};
use futures_util::future::join_all;
use tokio::sync::watch;
use tokio_util::task::{AbortOnDropHandle, TaskTracker};

pub use self::agents::{KeptAgents, SideCard};
pub(crate) use self::following::{Following, compare_stored};
pub use self::profiles::{Limits, Setup, SetupFor};
pub(crate) use self::profiles::{Deleted, ListedProfile, ProfileAnswer};
pub use self::sides::{AskError, side_instruction};
use self::{agents::Agents, live::LiveOutput, reading::OutputReadings, sides::Side};
use super::{AgentServer, ResolveError, connection::{Follows, Outbox}};
use crate::{
    Node,
    node::{self, AssembleError, Instructions, NodeRole, NodeSpec, Origin},
};

/// The original selection must survive a failed switch and another
/// restore. Its provider may be gone; no request for that selection can
/// use the new provider's runtime, even for compaction.
struct Unavailable(String);

impl ProviderRuntime for Unavailable {
    fn run(&mut self, _: InferenceRequest) -> ProviderRun<'_> {
        let failure = ProviderFailure {
            message: self.0.clone(),
            code: None,
            diagnostics: None,
            retry_after: None,
        };
        Box::pin(futures_util::stream::iter([ProviderEvent::Error(failure)]))
    }

    fn fresh(&self) -> Box<dyn ProviderRuntime> {
        Box::new(Self(self.0.clone()))
    }

    fn close(&mut self) -> futures_util::future::LocalBoxFuture<'_, ()> {
        Box::pin(std::future::ready(()))
    }

    fn request_limits(&self, _: &Model) -> RequestLimits {
        RequestLimits::default()
    }
}

/// Message used when an operation arrives while the tree is disposing.
pub(super) const OWNER_CLOSING: &str = "the conversation is closing";

/// Loops `session.abort()` until no running turn or queued message remains.
/// The steers that wait go first: each would open a turn after the stop.
pub(super) async fn stop_all(session: &AgentSession) {
    session.clear_pending_steers();
    session.clear_message_queue();
    while session.abort().await.target.is_some() {}
}

/// A committed stop wins over a checkpoint written before it. Do not
/// replay that queue, even when the next open is for a new assignment.
/// Keep command results as context, not as a reason to run the model.
pub(super) async fn cancel_input(
    session: &dyn jush_agent_store::SessionStore, checkpoint: &mut jush_agent_store::Checkpoint,
) -> Result<(), StoreError> {
    let state = &mut checkpoint.state;
    if state.queue.is_empty() && state.agent_inputs.is_empty() && state.reports.is_empty() {
        return Ok(());
    }
    let withdrawn_schedules = state.queue.drain(..)
        .filter(|message| message.schedule.is_some()).map(|message| message.id).collect();
    state.agent_inputs.clear();
    state.next_turn_reports.append(&mut state.reports);
    session.save(jush_agent_store::CheckpointUpdate {
        state: state.clone(), block_count: checkpoint.block_count(), withdrawn_schedules, command_kinds: Vec::new(),
        changed_blocks: Vec::new(), moved_from: None, version: false,
    }).await
}

/// Result of delivering a wake message to a conversation's tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeReceipt {
    /// The node that received the message.
    pub node: NodeId,
    /// The message was written into the node's failed turn, whose failure has
    /// not passed yet, and started nothing.
    pub held: bool,
}

/// What wakes a conversation's root agent from outside its own turn (such as a
/// schedule run, a cross-conversation send, or a subagent completion notice).
pub enum Wake<'a> {
    /// A message that is no agent's, such as a schedule's run's or the one a
    /// subagent starts with: a running turn takes it at its next step.
    Message(QueuedMessage),
    /// An agent message addressed to this tree's root.
    Notice(Notice<'a>, AgentMessage),
}

/// A conversation's live tree (its root session and any side questions).
pub struct Tree<H: DeviceResolver> {
    server: Weak<AgentServer<H>>,
    root: Rc<Node<H>>,
    /// Whether this conversation is itself a subagent conversation (applied from
    /// `AgentCoordinator::root_setup`).
    is_subagent: Cell<bool>,
    /// Even a failed refresh must not admit a local turn on an old role.
    role_pending: Cell<Option<u64>>,
    /// Timestamp of the most recent session event on the root node (for `idle (s)`).
    last_event_at: Rc<Cell<Timestamp>>,
    /// Timestamp when the root node entered its current `Execution` state.
    execution_since: Rc<Cell<(jush_agent_session::Execution, Timestamp)>>,
    /// Every live side question, by its node.
    sides: RefCell<HashMap<NodeId, Rc<Side<H>>>>,
    /// What each closed side question asked, which the conversation's agent
    /// learns of.
    closed_sides: RefCell<HashMap<NodeId, sides::ClosedSide>>,
    /// Every agent of the conversation (root and side questions) as its
    /// metadata lists it.
    agents: Rc<Agents>,
    /// Bumped whenever a side question starts or closes.
    changes: watch::Sender<u64>,
    /// Serializes the starts of side questions.
    starts: KeyedSerialGate<NodeId>,
    /// Serializes refreshes of the tree's installed command sets so concurrent
    /// plugin, subagent, or workflow switches never install stale commands.
    commands_refresh: tokio::sync::Mutex<()>,
    /// Lifecycle tasks awaited at disposal.
    lifecycle: TaskTracker,
    /// Every action of the tree holds a lease on it; a target switch or an
    /// archive reserves it.
    admission: ActivityGate,
    store: Rc<dyn AgentTreeStore>,
    clock: Arc<dyn Clock>,
    ids: Rc<dyn IdSource>,
    disposing: Cell<bool>,
    sink: Rc<FrameSink>,
    /// The commands whose new output waits for the pages.
    live: Rc<LiveOutput>,
    /// The shells of closed side questions while a command of theirs still stops.
    stopping: RefCell<HashMap<u64, StoppingShells>>,
    next_stopping: Cell<u64>,
    /// The root session's events as frames, until the tree is dropped.
    _frames: Subscription,
    /// Changes when a path of the tree is cut, by an edit, a Regenerate, a
    /// switch of versions, a retry or any other rewrite.
    pub(super) paths: watch::Sender<u64>,
    /// Notifies the product when the root's path is cut.
    _paths: AbortOnDropHandle<()>,
    /// Disposes the tree once it has stayed detached and quiescent.
    _eviction: AbortOnDropHandle<()>,
    /// Tells the product when the tree starts or stops working.
    _working: AbortOnDropHandle<()>,
    /// Sends the commands' new output to the attached connections.
    _live: AbortOnDropHandle<()>,
    /// Each node's request output, which its pages are sent as it changes.
    readings: Rc<OutputReadings>,
    _reading: AbortOnDropHandle<()>,
}

/// The shells of a node that closed while its commands still ran.
///
/// The pages see each command stopping, any agent can look at it or stop it,
/// and its environment records its end when its runner reports it.
pub(crate) struct StoppingShells {
    /// The closed child whose commands they are.
    subagent: NodeId,
    environments: Vec<Rc<dyn ShellEnvironment>>,
    /// Forgets them once each of their commands ended.
    _ends: AbortOnDropHandle<()>,
}

/// The pages' view of each command `environment` holds that has not ended.
fn unended_views(environment: &dyn ShellEnvironment) -> impl Iterator<Item = PageView> + use<> {
    environment
        .page_views()
        .into_iter()
        .filter(|view| matches!(view.state, PageState::Running | PageState::Waiting { .. } | PageState::Stopping))
}

/// Where a tree's frames go: the outbox of every attached connection. The
/// turns of a tree with none keep running; their events go nowhere.
pub(crate) struct FrameSink {
    attachments: watch::Sender<Vec<Attachment>>,
    /// Whether any connection is attached, which the nodes' jobs follow
    /// (`crates/agent-server/src/server/tree/live.rs`).
    attached: watch::Sender<bool>,
    /// The frames of the step being delivered, by connection, which go into
    /// its outbox as one step when the step ends ([`FrameSink::step`]).
    step: RefCell<Vec<(u64, Vec<ServerFrame>)>>,
    /// How deep the steps being delivered nest: a listener of one session may
    /// change another, whose step joins the one under way.
    depth: Cell<usize>,
    /// The latest patches of the root and of each node that runs, by node,
    /// for a page that follows a transcript it holds at an older version
    /// ([`following::RecentPatches`]).
    recent: RefCell<HashMap<NodeId, following::RecentPatches>>,
}

#[derive(Clone)]
pub(crate) struct Attachment {
    pub(crate) connection: u64,
    pub(crate) outbox: Rc<Outbox>,
    /// What the connection follows.
    pub(crate) follows: Rc<Follows>,
}

impl FrameSink {
    fn new() -> Self {
        Self {
            attachments: watch::Sender::new(Vec::new()),
            attached: watch::Sender::new(false),
            step: RefCell::default(),
            depth: Cell::new(0),
            recent: RefCell::default(),
        }
    }

    /// Runs `deliver`, the delivery of one step of a session, and sends each
    /// connection the frames it emitted as one step, which the page applies
    /// as one change.
    pub(crate) fn step(&self, deliver: impl FnOnce()) {
        self.depth.set(self.depth.get() + 1);
        deliver();
        self.depth.set(self.depth.get() - 1);
        if self.depth.get() > 0 {
            return;
        }
        let steps = std::mem::take(&mut *self.step.borrow_mut());
        let refused: Vec<u64> = steps
            .into_iter()
            .filter_map(|(connection, frames)| {
                let outbox = self
                    .attachments
                    .borrow()
                    .iter()
                    .find(|attachment| attachment.connection == connection)
                    .map(|attachment| attachment.outbox.clone())?;
                (!outbox.push_step(frames)).then_some(connection)
            })
            .collect();
        self.detach_refused(&refused);
    }

    /// Sends the event `frame` to every attached connection. A connection
    /// whose outbox is full, or whose socket is gone, is detached; the
    /// others keep receiving.
    pub(crate) fn emit(&self, frame: ServerFrame) {
        self.emit_where(|_| true, frame);
    }

    /// Sends the node `node`'s frame `frame` to every attached connection
    /// that follows the node, and to no other.
    pub(crate) fn emit_to(&self, node: &NodeId, frame: ServerFrame) {
        self.emit_where(|attachment| attachment.follows.follows_node(node), frame);
    }

    /// Sends the agents' change `frame`, an agent's entry or the root's
    /// request output, to every attached connection that follows the agents,
    /// and to no other.
    pub(crate) fn emit_to_agents(&self, frame: ServerFrame) {
        self.emit_where(|attachment| attachment.follows.follows_agents(), frame);
    }

    /// Sends the patches of the node `node`'s transcript, at `version`, to
    /// the connections that follow it, and keeps them with the node's recent
    /// patches when it `keeps` them; one that does not keeps none.
    pub(crate) fn patched(&self, node: &NodeId, patches: &[TranscriptPatch], version: &Version, keeps: bool) {
        if keeps {
            self.recent
                .borrow_mut()
                .entry(node.clone())
                .or_default()
                .keep(version.clone(), patches);
        } else {
            self.recent.borrow_mut().remove(node);
        }
        self.emit_to(
            node,
            ServerFrame::TranscriptPatch {
                node: node.clone(),
                patches: patches.to_vec(),
                version: version.clone(),
                failures: None,
                attachments: Vec::new(),
                reply_blocks: Vec::new(),
            },
        );
    }

    /// Frees the recent patches of the node `node`, which stopped running.
    pub(crate) fn stopped(&self, node: &NodeId) {
        self.recent.borrow_mut().remove(node);
    }

    /// Sends `frame` to the attached connections `to` picks, as a step of its
    /// own, or as part of the step being delivered.
    fn emit_where(&self, to: impl Fn(&Attachment) -> bool, frame: ServerFrame) {
        if self.depth.get() > 0 {
            let mut step = self.step.borrow_mut();
            for attachment in self.attachments.borrow().iter().filter(|attachment| to(attachment)) {
                match step.iter_mut().find(|(connection, _)| *connection == attachment.connection) {
                    Some((_, frames)) => frames.push(frame.clone()),
                    None => step.push((attachment.connection, vec![frame.clone()])),
                }
            }
            return;
        }
        let refused: Vec<u64> = self
            .attachments
            .borrow()
            .iter()
            .filter(|attachment| to(attachment))
            .filter(|attachment| !attachment.outbox.push(frame.clone()))
            .map(|attachment| attachment.connection)
            .collect();
        self.detach_refused(&refused);
    }

    /// Detaches the connections `refused`, whose outbox lagged or is gone.
    fn detach_refused(&self, refused: &[u64]) {
        if refused.is_empty() {
            return;
        }
        self.change(|attachments| {
            attachments.retain(|attachment| !refused.contains(&attachment.connection));
            true
        });
    }

    pub(crate) fn is_attached_to(&self, connection: u64) -> bool {
        self.attachments
            .borrow()
            .iter()
            .any(|attachment| attachment.connection == connection)
    }

    /// Whether any connection is attached.
    pub(crate) fn attached(&self) -> bool {
        *self.attached.borrow()
    }

    /// Whether any connection is attached, now and at each change.
    pub(crate) fn watch_attached(&self) -> watch::Receiver<bool> {
        self.attached.subscribe()
    }

    /// Attaches a connection beside the others.
    fn attach(&self, attachment: Attachment) {
        self.change(|attachments| {
            attachments.push(attachment);
            true
        });
    }

    pub(crate) fn detach(&self, connection: u64) {
        self.change(|attachments| {
            let before = attachments.len();
            attachments.retain(|attachment| attachment.connection != connection);
            attachments.len() != before
        });
    }

    /// Detaches every connection, each with `closed`.
    fn close_all(&self) {
        let mut detached = Vec::new();
        self.change(|attachments| {
            detached = std::mem::take(attachments);
            !detached.is_empty()
        });
        for attachment in detached {
            // A connection that lagged or lost its socket is detached
            // either way; its `closed` goes nowhere.
            attachment.outbox.push(ServerFrame::Closed);
        }
    }

    /// Changes the attachments with `modify`, which says whether it changed
    /// them, and whether any is attached with them.
    fn change(&self, modify: impl FnOnce(&mut Vec<Attachment>) -> bool) {
        if !self.attachments.send_if_modified(modify) {
            return;
        }
        let attached = !self.attachments.borrow().is_empty();
        self.attached
            .send_if_modified(|current| std::mem::replace(current, attached) != attached);
    }
}

/// Why a conversation could not be opened.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum OpenError {
    #[error("The agent server is shutting down")]
    Closing,
    #[error(transparent)]
    Resolve(#[from] ResolveError),
    #[error(transparent)]
    Assemble(#[from] AssembleError),
    /// The product's commands cannot take the `jush agent` group.
    #[error("the jush agent commands cannot be added: {0}")]
    Commands(#[from] RegisterError),
    /// The product could not say what the tree opens with.
    #[error("the commands the conversation opens with cannot be read: {0}")]
    Toolset(String),
}

/// Where one of the conversation's commands is.
pub(crate) enum CommandPlace<H: DeviceResolver> {
    /// A node's shells hold it.
    Held(Rc<Node<H>>),
    /// The shells of a node that closed while it ran hold it until its
    /// runner reports its end.
    Stopping(Rc<dyn ShellEnvironment>),
    /// It ended, its end was given, and the store keeps how it ended.
    Stored,
    /// No command of the conversation has the number.
    Unknown,
}

impl<H: DeviceResolver> Tree<H> {
    /// Whether this conversation is itself a subagent conversation.
    pub fn is_subagent(&self) -> bool {
        self.is_subagent.get()
    }

    pub(super) fn invalidate_role(&self, epoch: u64) {
        self.role_pending.set(Some(epoch));
    }

    pub(crate) async fn ensure_role(&self, server: &Rc<AgentServer<H>>) -> Result<(), String> {
        if self.role_pending.get().is_some() { self.refresh_commands(server).await?; }
        if self.role_pending.get().is_some() {
            return Err("the conversation's role has not finished refreshing".into());
        }
        Ok(())
    }

    /// Timestamp of the most recent session event observed on this tree's root.
    pub fn last_event_at(&self) -> Timestamp {
        self.last_event_at.get()
    }

    /// Current execution state and the timestamp when the root entered it.
    pub fn execution_since(&self) -> (jush_agent_session::Execution, Timestamp) {
        self.execution_since.get()
    }

    /// Resolves the active [`super::commands::SubagentCapability`] for a node
    /// of this tree.
    pub(crate) async fn subagent_capability(
        &self,
        server: &AgentServer<H>,
        role: NodeRole,
        node_can_spawn: bool,
    ) -> super::commands::SubagentCapability {
        let spawning = server.spawning_allowed(self.root.id()).await.unwrap_or(false);
        let has_subagents = server.has_subagents(self.root.id()).await;
        let in_pool = server.is_pool_mode(self.root.id()).await;
        super::commands::SubagentCapability::for_node(
            role,
            self.is_subagent.get(),
            node_can_spawn,
            spawning,
            has_subagents,
            in_pool,
        )
    }

    /// Re-reads the latest product toolset, root subagent setup, and subagent
    /// permission state under a per-tree lock and applies the resulting command
    /// set synchronously to the root and every live side question.
    pub(crate) async fn refresh_commands(
        &self,
        server: &Rc<AgentServer<H>>,
    ) -> Result<(), String> {
        let _guard = self.commands_refresh.lock().await;
        let pending = self.role_pending.get();
        let result = self.install_commands(server).await;
        let root = self.root.id();
        if self.listed(server) {
            let mut incomplete = server.incomplete_commands.borrow_mut();
            if matches!(result, Ok(true)) && self.role_pending.get() == pending {
                self.role_pending.set(None);
                incomplete.remove(root);
            } else {
                incomplete.insert(root.clone());
            }
        }
        result.map(|_| ())
    }

    /// A tree can be evicted and replaced while a settings read awaits.
    fn listed(&self, server: &AgentServer<H>) -> bool {
        server.trees.borrow().get(self.root.id()).is_some_and(|tree| std::ptr::eq(&**tree, self))
    }

    /// An edit can commit before an opening tree is listed. Reconcile
    /// the member's model with its settings even on that first refresh.
    async fn follow_model(&self, server: &AgentServer<H>, model: &ModelSelection) -> bool {
        if *model == self.root.session().latest_model() {
            return true;
        }
        let root = self.root.id();
        match server.prepare_switch(root, model.clone()).await {
            Ok(Some(switch)) => {
                if self.listed(server) {
                    server.switch_model(root, switch).await;
                } else {
                    switch.discard().await;
                }
                true
            }
            Ok(None) => true,
            Err(error) => {
                tracing::warn!(
                    event = "subagent.model_switch_failed", conversation = %root, %error,
                    "could not prepare the subagent's model"
                );
                false
            }
        }
    }

    /// A partial read still installs the commands safe to offer now.
    async fn install_commands(&self, server: &Rc<AgentServer<H>>) -> Result<bool, String> {
        let mut complete = true;
        if let Some(coordinator) = server.coordinator() {
            match coordinator.root_setup(self.root.id()).await {
                Ok(setup) => {
                    if let Some(model) = setup.as_ref().and_then(|setup| setup.model.as_ref()) {
                        complete = self.follow_model(server, model).await;
                    } else if setup.is_none() && (self.is_subagent.get() || self.role_pending.get().is_some()) {
                        let model = server.deps.providers.selection(self.root.id()).await.map_err(|error| error.to_string())?;
                        complete = self.follow_model(server, &model).await;
                    }
                    self.is_subagent.set(setup.is_some());
                    self.root.apply_root_setup(setup);
                }
                Err(error) => {
                    complete = false;
                    tracing::warn!(
                        event = "subagent.root_setup_failed",
                        conversation = %self.root.id(),
                        %error,
                        "could not refresh subagent root setup"
                    );
                }
            }
        }
        let toolset = server.toolset().await?;
        let inherited = toolset.commands;
        let spawning = server.spawning_allowed(self.root.id()).await;
        let has_subagents = server.has_subagents(self.root.id()).await;
        let in_pool = server.is_pool_mode(self.root.id()).await;
        let sides = self
            .sides
            .borrow()
            .values()
            .map(|side| side.node().clone())
            .collect::<Vec<_>>();
        let root_can_spawn = self.root.record().can_spawn_subagents;
        let nodes = std::iter::once((self.root.clone(), NodeRole::Root, root_can_spawn)).chain(
            sides
                .into_iter()
                .map(|node| (node, NodeRole::Side, false)),
        );
        for (node, role, can_spawn) in nodes {
            let capability = super::commands::SubagentCapability::for_node(
                role,
                self.is_subagent.get(),
                can_spawn,
                spawning.unwrap_or(false),
                has_subagents,
                in_pool,
            );
            let commands = server
                .runtime_commands(&inherited, capability)
                .map_err(|error| error.to_string())?;
            complete &= node.replace_commands(inherited.clone(), commands, capability);
        }
        Ok(complete && spawning.is_some())
    }

    /// Opens the conversation's tree from its store, or creates it, with the
    /// model selection its record holds and a runtime for it.
    ///
    /// A restored root switches to that selection at its next provider request.
    /// The caller holds the root's opening order and then hands the
    /// continuation to [`continue_restored`](Self::continue_restored).
    pub(crate) async fn open(
        server: &Rc<AgentServer<H>>,
        root: &NodeId,
    ) -> Result<(Rc<Self>, Option<Continuation>), OpenError> {
        let deps = &server.deps;
        let commands_epoch = server.commands_epoch();
        let toolset = server.toolset().await.map_err(OpenError::Toolset)?;
        let inherited = toolset.commands.clone();
        let store = (deps.stores)(root);
        let admission = ActivityGate::new();
        let root_setup = match server.coordinator() {
            Some(coordinator) => coordinator
                .root_setup(root)
                .await
                .map_err(OpenError::Toolset)?,
            None => None,
        };
        let is_subagent = root_setup.is_some();
        let root_can_spawn = root_setup.as_ref().map_or(true, |setup| setup.can_spawn);
        let model = match root_setup.as_ref().and_then(|setup| setup.model.clone()) {
            Some(profile_model) => profile_model,
            None => deps.providers.selection(root).await?,
        };
        let mut stored = Origin::stored(store.as_ref(), root)
            .await
            .map_err(AssembleError::from)?;
        if root_setup.as_ref().is_some_and(|setup| matches!(setup.round, AgentRound::Stopped))
            && let Some(Origin::Stored { checkpoint, .. }) = &mut stored
        {
            cancel_input(&*store.session_store(root), checkpoint).await.map_err(AssembleError::from)?;
        }
        let spawning = server.spawning_allowed(root).await;
        let has_subagents = server.has_subagents(root).await;
        let in_pool = server.is_pool_mode(root).await;
        let capability = super::commands::SubagentCapability::for_node(
            NodeRole::Root,
            is_subagent,
            root_can_spawn,
            spawning.unwrap_or(false),
            has_subagents,
            in_pool,
        );
        let commands = server.runtime_commands(&inherited, capability)?;
        let origin = stored.unwrap_or_else(|| Origin::New {
            record: NodeRecord::root(root.clone(), deps.clock.now()),
            model: model.clone(),
            first_message: None,
        });
        let mut runtime = deps.providers.runtime(root, &model).await?;
        // The stored model still serves the session until the switch lands: it
        // compacts a history the new one cannot take, as in a tree that was
        // live when the user switched. Without its provider, which the user
        // may have removed, the new model does.
        let mut switched = None;
        if origin.model().provider_id != model.provider_id {
            let current = deps.providers.runtime(root, origin.model()).await
                .unwrap_or_else(|error| Box::new(Unavailable(error.to_string())));
            switched = Some(std::mem::replace(&mut runtime, current));
        }
        let sink = Rc::new(FrameSink::new());
        let live = LiveOutput::new(sink.clone(), root.clone());
        let agents = Agents::new(deps.ids.next_id(), sink.clone());
        let added_instructions = root_setup
            .as_ref()
            .and_then(|setup| setup.instructions.as_deref())
            .map(Rc::from);
        let preamble = root_setup
            .as_ref()
            .filter(|setup| !setup.preamble.is_empty())
            .map(|setup| setup.preamble.clone());
        let mut assembled = node::assemble(NodeSpec {
            origin,
            role: NodeRole::Root,
            root: root.clone(),
            server: Rc::downgrade(server),
            runtime,
            providers: deps.providers.clone(),
            devices: deps.devices.clone(),
            instructions: Instructions {
                identity: deps.instructions.clone(),
                added: added_instructions,
            },
            guide: deps.guide.clone(),
            preamble,
            context: deps.context.clone(),
            inherited,
            commands,
            subagent_capability: capability,
            store: store.clone(),
            shells: deps.shells.clone(),
            feed: live.feed(None),
            admission: admission.clone(),
            ids: deps.ids.clone(),
            clock: deps.clock.clone(),
            config: deps.config.session,
            call_window_ms: deps.config.call_window_ms,
            reply_files: deps.reply_files.clone(),
        })
        .await?;
        let session = assembled.node.session().clone();
        if let Some(setup) = &root_setup && let Some(continuation) = &mut assembled.continuation {
            session.restore_inbox().await.map_err(OpenError::Toolset)?;
            let running = continuation.running.iter();
            session.end_with_work(match &setup.round {
                AgentRound::Running { commands, first_input } => {
                    continuation.first_input = first_input.clone();
                    running.filter(|command| !commands.includes(&command.job, command.started))
                        .map(|command| command.command.clone()).chain(commands.previous().cloned()).collect()
                }
                AgentRound::Available | AgentRound::Ended | AgentRound::Stopped => running.map(|command| command.command.clone())
                    .chain(session.pending_commands()).collect(),
            });
        }
        if assembled.continuation.is_some() {
            // A session just restored is not closing, so it takes the switch.
            let _ = session.update_model(ModelSwitch {
                model: Box::new(model),
                runtime: switched,
            });
        }
        let paths = watch::Sender::new(0);
        agents.set_resuming(deps.agents.resuming(root));
        agents.put(agents::resting(root.clone(), AgentRole::Root));
        agents.change(root, |entry| {
            entry.phase = session.phase();
            entry.waited_ms = session.waited_ms();
            entry.pending_calls = session.pending_calls();
            entry.queue = session.queued_messages();
            entry.pending_steers = session.pending_steers();
            entry.starting = session.starting();
        });
        let readings = OutputReadings::new(sink.clone());
        let opened_at = deps.clock.now();
        let last_event_at = Rc::new(Cell::new(opened_at));
        let execution_since = Rc::new(Cell::new((session.execution(), opened_at)));
        let frames = session.subscribe_steps({
            let sink = sink.clone();
            let agents = agents.clone();
            let readings = readings.clone();
            let status_changed = deps.status_changed.clone();
            let idle_compaction_due = deps.idle_compaction_due.clone();
            let root = root.clone();
            let paths = paths.clone();
            let clock = deps.clock.clone();
            let last_event_at = last_event_at.clone();
            let execution_since = execution_since.clone();
            let observed_session = session.clone();
            // A step's frames go to each page as one change.
            move |step: &[SessionEvent]| agents.step(|| {
                let now = clock.now();
                last_event_at.set(now);
                let exec = observed_session.execution();
                if execution_since.get().0 != exec {
                    execution_since.set((exec, now));
                }
                for event in step {
                cut_path(&paths, event);
                note_agent(&agents, &root, event);
                if let SessionEvent::OutputChanged { output } = event {
                    readings.changed(&root, output);
                }
                if let SessionEvent::TranscriptChanged { patches, version } = event {
                    // The root keeps its recent patches after its turn ends:
                    // a page whose connection dropped while the turn ended
                    // comes back by them, not by a read.
                    sink.patched(&root, patches, version, true);
                } else if let Some(frame) = frame_of(event) {
                    sink.emit(frame);
                }
                if let SessionEvent::PhaseChanged { .. } = event {
                    status_changed(&root);
                }
                if let SessionEvent::IdleCompactionDue { due } = event {
                    idle_compaction_due(&root, *due);
                }
            }
            })
        });
        let changes = watch::Sender::new(0);
        let idle = deps.config.idle_tree;
        let tree = Rc::new_cyclic(|tree: &Weak<Self>| {
            let eviction = tokio::task::spawn_local(evict_when_idle(
                tree.clone(),
                idle,
                sink.attachments.subscribe(),
                session.status_watch(),
                changes.subscribe(),
                live.watch_running(),
            ));
            let working = tokio::task::spawn_local(report_working(
                tree.clone(),
                session.status_watch(),
                changes.subscribe(),
                live.watch_running(),
                deps.status_changed.clone(),
            ));
            let sending = tokio::task::spawn_local(live::send_changes(live.clone()));
            let reading = tokio::task::spawn_local(reading::send_changes(readings.clone()));
            let following = tokio::task::spawn_local(follow_paths(
                tree.clone(),
                paths.subscribe(),
                deps.path_changed.clone(),
            ));
            let root_node = Rc::new(assembled.node);
            if let Some(setup) = root_setup {
                root_node.apply_root_setup(Some(setup));
            }
            Self {
                server: Rc::downgrade(server),
                root: root_node,
                is_subagent: Cell::new(is_subagent),
                role_pending: Cell::new(None),
                last_event_at,
                execution_since,
                sides: RefCell::new(HashMap::new()),
                closed_sides: RefCell::new(HashMap::new()),
                agents,
                changes,
                starts: KeyedSerialGate::new(),
                commands_refresh: tokio::sync::Mutex::new(()),
                lifecycle: TaskTracker::new(),
                admission,
                store,
                clock: deps.clock.clone(),
                ids: deps.ids.clone(),
                disposing: Cell::new(false),
                sink,
                live,
                stopping: RefCell::new(HashMap::new()),
                next_stopping: Cell::new(0),
                _frames: frames,
                _eviction: AbortOnDropHandle::new(eviction),
                _working: AbortOnDropHandle::new(working),
                _live: AbortOnDropHandle::new(sending),
                readings,
                _reading: AbortOnDropHandle::new(reading),
                paths,
                _paths: AbortOnDropHandle::new(following),
            }
        });
        server.trees.borrow_mut().insert(root.clone(), tree.clone());
        if spawning.is_none() {
            server.incomplete_commands.borrow_mut().insert(root.clone());
        }
        if server.commands_epoch() != commands_epoch
            && let Err(error) = tree.refresh_commands(server).await
        {
            tracing::error!(
                event = "tree_commands.open_reconcile_failed",
                conversation = %root,
                %error,
                "could not reconcile tree commands after concurrent switch during open"
            );
        }
        tree.placement().await;
        // Read once the tree is listed, so a ledger row announced meanwhile
        // reaches it, and what was kept before it stays behind it.
        let (kept, charts) = tokio::join!(deps.agents.kept(root), deps.agents.charts(root));
        tree.agents.adopt(kept);
        tree.agents.adopt_charts(charts);
        Ok((tree, assembled.continuation))
    }

    /// Whether the product resumes the root's turn a restart interrupted
    /// changed: the root's entry says so beside its phase.
    pub(crate) fn resuming_changed(&self, resuming: bool) {
        self.agents.resuming_changed(self.root.id(), resuming);
    }

    pub fn root(&self) -> &Rc<Node<H>> {
        &self.root
    }

    /// The live node `id`: the root or a side question.
    pub fn node(&self, id: &NodeId) -> Option<Rc<Node<H>>> {
        if id == self.root.id() {
            return Some(self.root.clone());
        }
        self.side(id).map(|side| side.node().clone())
    }

    /// Takes each live node's context usage into its entry, as its session
    /// estimates it now: an open asks for the window in use.
    ///
    /// None for a node whose session cannot tell it without reading a blob, so
    /// the page shows no figure from before.
    pub(crate) async fn refresh_context(&self) {
        for node in self.nodes() {
            let usage = node.session().held_context_usage().await;
            self.agents.change(node.id(), |entry| entry.context = usage);
        }
    }

    /// The conversation's agents as its metadata lists them, and the version
    /// they are at.
    /// Each live agent's wait is how long it has waited now, which the page
    /// counts from the answer.
    pub fn agents(&self) -> (Version, Vec<jush_conversation_lane_protocol::AgentEntry>) {
        let waits = |id: &NodeId| self.node(id).and_then(|node| node.session().waited_ms());
        (self.agents.version(), self.agents.all(waits))
    }

    /// Changes whenever a child starts or closes; closed once the tree is.
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    /// The tree's live nodes, the root first, then its side questions.
    pub fn nodes(&self) -> Vec<Rc<Node<H>>> {
        let sides = self.sides.borrow();
        std::iter::once(self.root.clone())
            .chain(sides.values().map(|side| side.node().clone()))
            .collect()
    }

    /// Reads the root's placement and caches it in `agents`.
    pub(crate) async fn placement(&self) {
        if let Ok(placement) = self.root.conversation_placement().await {
            self.agents.set_placement(Some(placement));
        }
    }

    /// Re-reads the root's placement after a conversation target move.
    pub(crate) async fn placement_changed(&self) {
        self.placement().await;
    }

    /// Keeps shells of a closing side question alive until its commands end.
    pub(super) fn keep_stopping(
        self: &Rc<Self>,
        record: &NodeRecord,
        environments: Vec<Rc<dyn ShellEnvironment>>,
    ) {
        let commands: Vec<(Rc<dyn ShellEnvironment>, CommandId)> = environments
            .iter()
            .flat_map(|environment| {
                unended_views(environment.as_ref()).map(|view| (environment.clone(), view.command_id))
            })
            .collect();
        if commands.is_empty() {
            return;
        }
        let key = self.next_stopping.get();
        self.next_stopping.set(key + 1);
        let tree = Rc::downgrade(self);
        let ends = tokio::task::spawn_local(async move {
            join_all(
                commands
                    .iter()
                    .map(|(environment, command)| environment.ended(command)),
            )
            .await;
            if let Some(tree) = tree.upgrade() {
                let shells = tree.stopping.borrow_mut().remove(&key);
                drop(shells);
            }
        });
        self.stopping.borrow_mut().insert(
            key,
            StoppingShells {
                subagent: record.id.clone(),
                environments,
                _ends: AbortOnDropHandle::new(ends),
            },
        );
    }

    /// Aborts the root session completely (clearing queued messages and stopping
    /// all running commands), used when stopping a subagent conversation.
    pub async fn abort_root_completely(&self) {
        self.root.session().retain_replies(&jush_agent_store::ReplyScope::Closed);
        stop_all(self.root.session()).await;
        self.root.stop_waiting().await;
        self.end_commands_with_work();
    }

    /// Ends the commands the root left running because its work ended, as an
    /// ended subagent's does: none is waited for, and no end wakes the root.
    pub fn end_commands_with_work(&self) {
        let session = self.root.session();
        session.end_with_work(self.live.running().chain(session.pending_commands()).collect());
        self.root.end_commands();
    }

    /// Builds a queued user message with a fresh turn ID.
    pub(super) fn content_message(&self, content: Vec<UserContentBlock>) -> QueuedMessage {
        QueuedMessage {
            comments: Vec::new(),
            id: TurnId::try_from(self.ids.next_id()).expect("an id source never gives an empty id"),
            content,
            schedule: None,
        }
    }

    /// Nodes in this conversation's store whose commands are still recorded running.
    pub(super) async fn stopping_subtrees(&self) -> HashSet<NodeId> {
        match self.store.running_nodes().await {
            Ok(running) => running.into_iter().collect(),
            Err(error) => {
                self.report(format!("the commands of closed nodes were not read: {error}"));
                HashSet::new()
            }
        }
    }

    /// Adopts shells of a closed side question whose commands are still stopping.
    pub(super) async fn take_up_stopping(
        self: &Rc<Self>,
        record: &NodeRecord,
        stopping: &HashSet<NodeId>,
    ) {
        if !stopping.contains(&record.id) {
            return;
        }
        let feed = self.live.feed(Some(record.id.clone()));
        let shells = self
            .root
            .take_up_closed(record, feed, |command| self.environment_of(command).is_some())
            .await;
        self.keep_stopping(record, shells);
    }

    /// Delivers `wake` to this tree's root session.
    pub(crate) async fn wake(&self, wake: Wake<'_>) -> Result<WakeReceipt, String> {
        let root_id = self.root.id().clone();
        let session = self.root.session();
        match wake {
            Wake::Message(message) => match session.steer_message(message) {
                Ok(()) => Ok(WakeReceipt {
                    node: root_id,
                    held: false,
                }),
                Err(SteerError::Closed) => Err(OWNER_CLOSING.to_owned()),
            },
            Wake::Notice(notice, message) => {
                match session.accept_agent_message(notice, message).await {
                    Ok(delivery) => Ok(WakeReceipt {
                        node: root_id,
                        held: delivery == AgentMessageDelivery::HeldByFailure,
                    }),
                    Err(AgentMessageError::Closed) => Err(OWNER_CLOSING.to_owned()),
                    Err(error) => Err(error.to_string()),
                }
            }
        }
    }

    /// The provider entries the tree's live nodes infer with, the root's
    /// first: a child's profile may name another entry than its parent's
    /// (`crates/agent-server/src/node/mod.rs`).
    pub fn providers(&self) -> Vec<String> {
        let mut providers: Vec<String> = Vec::new();
        for node in self.nodes() {
            let provider = node.session().model().provider_id;
            if !providers.contains(&provider) {
                providers.push(provider);
            }
        }
        providers
    }

    /// The tree's admission: every action of its nodes holds a lease, and a
    /// target switch or an archive reserves the idle tree through it.
    pub fn admission(&self) -> &ActivityGate {
        &self.admission
    }

    /// Interrupts the tree for a transition of a device it cannot work without,
    /// such as a Cloud reset (`crates/backend-cloud/src/uses.rs`).
    ///
    /// - Its admission is reserved, so no action starts.
    /// - The root's running action is stopped as the user's Stop would stop it.
    /// - Every live child is aborted.
    /// - The root's shells end.
    ///
    /// The reservation is answered once every action has let go of the
    /// admission; what waits to run stays queued and runs once it is dropped.
    /// `hold` names the transition, as the stopped calls' results say it
    /// (`crates/agent-session/src/core.rs`), such as "the Cloud is being
    /// reset".
    pub async fn interrupt(self: &Rc<Self>, hold: &str, until: jush_device_interface::CommandWait) -> Reservation {
        let stop = async {
            self.root.session().stop_running(hold).await;
            self.interrupt_sides(hold, until).await;
            self.root.end_shells(until).await;
        };
        // The reservation is polled first: it takes the free permits before
        // the stopped action gives its lease back, so no waiting action
        // slips in between.
        let (reservation, ()) = tokio::join!(biased; self.admission.reserve(), stop);
        reservation
    }

    /// Whether any connection is attached.
    pub fn is_attached(&self) -> bool {
        self.sink.attached()
    }

    /// The agent `number`, the root's 0, costs `cost` now, as the product's
    /// latest ledger row of it made it, and its cache chart is `chart`, for
    /// a row of a turn call.
    pub fn cost_changed(&self, number: u64, cost: AgentCost, chart: Option<CacheChart>) {
        self.agents.cost_changed(number, cost, chart);
    }

    /// The side question `id`'s card is `card` now, as the product keeps it.
    pub fn side_card_changed(&self, id: &NodeId, card: SideCard) {
        self.agents.card_changed(id, card);
    }

    /// Stops the conversation's command `command` as a page's stop does,
    /// through the shells of the live node that holds it, or of the closed
    /// node it stays with while it stops. The root's
    /// shells refuse a command nothing holds.
    pub(crate) async fn shell_abort(&self, command: &CommandId) -> Result<(), String> {
        match (self.holder(command), self.stopping_shell(command)) {
            (None, Some(environment)) => environment
                .abort(command)
                .await
                .map_err(|error| error.to_string()),
            (holder, _) => holder
                .unwrap_or_else(|| self.root.clone())
                .shell_abort(command)
                .await
                .map_err(|error| error.to_string()),
        }
    }

    /// Only the independent root can change its own command's lifetime.
    /// Finishing a delegated round stops all its services, including the
    /// command that kept the round from finishing until this request.
    pub(crate) async fn shell_service(&self, command: &CommandId, service: bool) -> Result<(), String> {
        if self.is_subagent() || self.role_pending.get().is_some() || self.disposing.get() {
            return Err("only an independent conversation can change a command's kind".to_owned());
        }
        // Never queue a command's own RPC behind a reservation that may
        // itself be waiting for the command's turn to finish.
        let _lease = self.admission.try_enter(jush_shared_gates::Purpose::Demand)
            .ok_or_else(|| "the conversation is busy".to_owned())?;
        let Some(environment) = self.root.environment_of(command) else {
            return Err("no such running command of this conversation's main agent".to_owned());
        };
        self.root.session().set_service(environment.as_ref(), command, service).await
    }

    /// The node whose shells hold `command`, the root, a live child or a
    /// live side question.
    pub(crate) fn holder(&self, command: &CommandId) -> Option<Rc<Node<H>>> {
        self.nodes().into_iter().find(|node| node.holds(command))
    }

    /// The shells that hold the conversation's command `command`: a live
    /// node's, or a closed child's while the command stops.
    pub(crate) fn environment_of(&self, command: &CommandId) -> Option<Rc<dyn ShellEnvironment>> {
        self.holder(command)
            .and_then(|node| node.environment_of(command))
            .or_else(|| self.stopping_shell(command))
    }

    /// The shells of a closed child that hold `command` while it stops.
    fn stopping_shell(&self, command: &CommandId) -> Option<Rc<dyn ShellEnvironment>> {
        self.stopping
            .borrow()
            .values()
            .flat_map(|shells| &shells.environments)
            .find(|environment| environment.owns_command(command))
            .cloned()
    }

    /// Where the conversation's command `command` is, whichever agent ran it.
    ///
    /// It is held by a node's shells while it runs and until its end is given,
    /// then by a closed child's while it stops, then known to the store, which
    /// keeps its output.
    pub(crate) async fn command_place(&self, command: &CommandId) -> Result<CommandPlace<H>, String> {
        if let Some(node) = self.holder(command) {
            return Ok(CommandPlace::Held(node));
        }
        if let Some(environment) = self.stopping_shell(command) {
            return Ok(CommandPlace::Stopping(environment));
        }
        match self.store.command_end(command).await {
            Ok(Some(_)) => Ok(CommandPlace::Stored),
            Ok(None) => Ok(CommandPlace::Unknown),
            Err(error) => Err(format!("command {command} could not be found: {error}")),
        }
    }

    /// The conversation's store.
    pub(crate) fn store(&self) -> &Rc<dyn AgentTreeStore> {
        &self.store
    }

    pub(crate) fn sink(&self) -> &FrameSink {
        &self.sink
    }

    /// Whether the tree will go on working by itself: the root runs or waits to run.
    pub fn works(&self) -> bool {
        !quiescent(&self.root.session().status())
    }

    /// Whether the conversation's own tree is running: the root works, or a
    /// command whose end it waits for still runs or has an unhandled end
    /// report.
    pub fn is_running(&self) -> bool {
        let session = self.root.session();
        let status = session.status();
        (session.phase() != SessionPhase::CompactingIdle && !quiescent(&status))
            || self.live.awaits_commands(&session.ending_commands())
            || status.input
            || session.awaited_commands().iter().any(|command| self.live.has_ended(command))
    }

    /// Whether the root model is actively working (as opposed to only awaiting commands).
    pub fn agents_work(&self) -> bool {
        let session = self.root.session();
        let status = session.status();
        (session.phase() != SessionPhase::CompactingIdle && !quiescent(&status))
            || status.input
            || session.awaited_commands().iter().any(|command| self.live.has_ended(command))
    }

    /// Ends every command of the root whose start still waits for its device.
    pub async fn stop_waiting(&self) {
        self.root.stop_waiting().await;
    }

    pub fn runs_commands(&self) -> bool {
        self.live.runs_commands()
    }

    /// A watch can still be retrying a result read after the process exits.
    pub fn is_quiescent(&self) -> bool {
        let status = self.root.session().status();
        quiescent(&status) && !status.commands && self.sides_quiescent() && !self.live.runs_commands()
    }

    /// Attaches a connection beside the others and sends it `opened`, which
    /// carries no data: the page read what it shows by the conversation's
    /// routes, and follows it by the versions it holds
    /// ([`Connection::follow`]).
    pub(crate) fn attach(&self, connection: u64, outbox: Rc<Outbox>, follows: Rc<Follows>) {
        self.sink.attach(Attachment {
            connection,
            outbox: outbox.clone(),
            follows,
        });
        // A frame the fresh outbox refuses belongs to a socket that is gone;
        // the next emit detaches the connection.
        outbox.push(ServerFrame::Opened { confirms_stops: true, supports_shell_service: true });
    }

    /// The agents' version now.
    pub fn agents_version(&self) -> Version {
        self.agents.version()
    }

    /// The latest `count` blocks, a page at most, of the live node `id`'s
    /// transcript, read from its window now, with the version the window is at, the view of each of its
    /// live commands, with those a closed child's shells hold while they stop,
    /// and the output of the request its agent runs; none for a node that is
    /// not live.
    ///
    /// Read at once, nothing awaited, so the page's patches begin at the
    /// version it names.
    pub fn latest_page(&self, id: &NodeId, count: usize) -> Option<(LatestPage, Vec<ShellStatus>, Option<RequestOutput>)> {
        let node = self.node(id)?;
        let page = node.session().latest_page(count);
        Some((page, self.live_commands_of(id), node.session().request_output()))
    }

    /// The node `id`'s cache chart, an empty chart for an agent that made no
    /// turn call; none for a side question or a node the collection does not
    /// hold.
    pub fn cache_chart(&self, id: &NodeId) -> Option<CacheChart> {
        self.agents.chart(id)
    }

    /// The view of each live command of the node `id`
    /// (`crates/agent-server/src/server/tree/live.rs`), with those a closed
    /// child's shells hold while they stop.
    fn live_commands_of(&self, id: &NodeId) -> Vec<ShellStatus> {
        let mut statuses: Vec<ShellStatus> = self
            .node(id)
            .map(|node| node.live_views())
            .unwrap_or_default()
            .into_iter()
            .map(shell_status)
            .collect();
        statuses.extend(self.stopping_commands(id));
        statuses
    }

    /// The view of each command that a closed child `id`'s shells hold while
    /// they stop, which its stored page cannot tell.
    pub fn stopping_commands(&self, id: &NodeId) -> Vec<ShellStatus> {
        self.stopping
            .borrow()
            .values()
            .filter(|shells| &shells.subagent == id)
            .flat_map(|shells| shells.environments.iter())
            .flat_map(|environment| unended_views(environment.as_ref()))
            .map(shell_status)
            .collect()
    }

    /// Continues a restored tree's root and side questions.
    pub(crate) async fn continue_restored(
        self: &Rc<Self>,
        continuation: Continuation,
    ) -> Result<(), StoreError> {
        let continued = self.root.continue_from(continuation).await;
        self.restore_sides().await;
        continued
    }

    /// Stops the root and every side question without waiting.
    pub(crate) fn stop(&self) {
        self.disposing.set(true);
        self.root.session().stop();
        for side in self.sides.borrow().values() {
            side.node().session().stop();
        }
    }

    /// Disposes the tree, saving checkpoints and detaching connections.
    pub(crate) async fn dispose(&self) {
        self.stop();
        for side in self.sides.borrow().values() {
            side.stop_supervision();
        }
        self.lifecycle.close();
        self.lifecycle.wait().await;
        let stopping: Vec<StoppingShells> = self
            .stopping
            .borrow_mut()
            .drain()
            .map(|(_, shells)| shells)
            .collect();
        join_all(
            stopping
                .iter()
                .flat_map(|shells| &shells.environments)
                .map(|environment| environment.detach_all()),
        )
        .await;
        self.dispose_sides().await;
        if let Err(error) = self.root.session().dispose().await {
            tracing::error!(
                event = "checkpoint.save_failed",
                conversation = %self.root.id(),
                node = %self.root.id(),
                stage = "root",
                %error,
                "the final checkpoint was not saved"
            );
            self.sink.emit(ServerFrame::Error {
                message: error.to_string(),
                code: Some(AgentCode::SaveFailed.to_string()),
                diagnostics: None,
                request_id: None,
            });
        }
        self.sink.close_all();
    }

    fn bump(&self) {
        self.changes
            .send_modify(|changes| *changes = changes.wrapping_add(1));
    }

    /// Reports a failure of the tree's own work, which no action answers.
    fn report(&self, message: String) {
        tracing::error!(
            event = "subagent.lifecycle_failed",
            conversation = %self.root.id(),
            reason = %message,
            "a subagent's lifecycle failed"
        );
        self.sink.emit(ServerFrame::Error {
            message,
            code: Some(AgentCode::SubagentFailed.to_string()),
            diagnostics: None,
            request_id: None,
        });
    }
}

/// The frame of the conversation's own that an event of the root's session
/// becomes: a retry and an error; its transcript goes to its subscribers and
/// the rest is its agent entry's. An action's failure was already reported as
/// its `error`.
fn frame_of(event: &SessionEvent) -> Option<ServerFrame> {
    Some(match event {
        SessionEvent::RetryScheduled {
            attempt,
            delay_ms,
            code,
            diagnostics,
        } => ServerFrame::RetryScheduled {
            attempt: *attempt,
            delay_ms: *delay_ms,
            code: code.clone(),
            diagnostics: diagnostics.clone(),
        },
        SessionEvent::Error { report } => ServerFrame::Error {
            message: report.message.clone(),
            code: report.code.clone(),
            diagnostics: report.diagnostics.clone(),
            request_id: None,
        },
        // The rest change the agent's entry (`note_agent`) or its transcript,
        // or are a request's output, which the tree's reading sends (`reading`).
        _ => return None,
    })
}

/// Takes what `event` of the node `id`'s session changes of its agent entry
/// into it: its phase, its wait, the calls being written, its context and its
/// waiting inputs.
pub(super) fn note_agent(agents: &Agents, id: &NodeId, event: &SessionEvent) {
    match event {
        SessionEvent::QueueChanged { queue } => agents.change(id, |entry| entry.queue = queue.clone()),
        SessionEvent::PendingSteersChanged { pending_steers } => {
            agents.change(id, |entry| entry.pending_steers = pending_steers.clone());
        }
        SessionEvent::StartingChanged { starting } => agents.change(id, |entry| entry.starting = starting.clone()),
        SessionEvent::PhaseChanged { phase } => agents.change(id, |entry| entry.phase = *phase),
        SessionEvent::WaitingChanged { waited_ms } => agents.change(id, |entry| entry.waited_ms = *waited_ms),
        SessionEvent::PendingCallsChanged { pending_calls } => {
            agents.change(id, |entry| entry.pending_calls = pending_calls.clone());
        }
        SessionEvent::ContextUsageChanged { usage } => agents.change(id, |entry| entry.context = Some(usage.clone())),
        _ => {}
    }
}

/// Follows whether the subagent or side question `node` runs by its phase
/// events: one that stops running frees its recent patches
/// (`following::RecentPatches`).
pub(super) fn note_running(sink: &FrameSink, node: &NodeId, running: &Cell<bool>, event: &SessionEvent) {
    if let SessionEvent::PhaseChanged { phase } = event {
        running.set(*phase != SessionPhase::Idle);
        if *phase == SessionPhase::Idle {
            sink.stopped(node);
        }
    }
}

/// Whether a root in this status does nothing by itself.
fn quiescent(status: &Status) -> bool {
    status.settle == Settle::Settled
}

/// Marks a cut of a node's path in `paths` when `event` tells one: a
/// rewrite starts with a truncate.
pub(super) fn cut_path(paths: &watch::Sender<u64>, event: &SessionEvent) {
    if let SessionEvent::TranscriptChanged { patches, .. } = event
        && patches.iter().any(|patch| matches!(patch, TranscriptPatch::Truncate { .. }))
    {
        paths.send_modify(|cuts| *cuts = cuts.wrapping_add(1));
    }
}

/// Tells the product after each cut of the root's path so `onPath` on
/// independent subagent conversations is recomputed and pushed.
async fn follow_paths<H: DeviceResolver>(
    tree: Weak<Tree<H>>,
    mut paths: watch::Receiver<u64>,
    path_changed: Rc<dyn Fn(&NodeId)>,
) {
    while paths.changed().await.is_ok() {
        let Some(live) = tree.upgrade() else {
            return;
        };
        path_changed(live.root.id());
    }
}

/// Tells the product, through `status_changed`, that the tree opened, each
/// time its conversation starts or stops running, and each time a turn begins
/// while it runs already, such as one whose message came while the turn before
/// it saved its end.
async fn report_working<H: DeviceResolver>(
    tree: Weak<Tree<H>>,
    mut status: watch::Receiver<Status>,
    mut changes: watch::Receiver<u64>,
    mut running: watch::Receiver<BTreeMap<CommandId, bool>>,
    status_changed: Rc<dyn Fn(&NodeId)>,
) {
    let mut reported = None;
    loop {
        status.mark_unchanged();
        changes.mark_unchanged();
        running.mark_unchanged();
        let Some(live) = tree.upgrade() else {
            return;
        };
        let (runs, turn) = (live.is_running(), live.root.session().status().turn_goes_on);
        if reported.replace((runs, turn)).is_none_or(|(ran, had_turn)| ran != runs || (turn && !had_turn)) {
            status_changed(live.root.id());
        }
        drop(live);
        // The senders live as long as the tree, whose drop aborts this task.
        tokio::select! {
            changed = status.changed() => if changed.is_err() { return },
            changed = changes.changed() => if changed.is_err() { return },
            changed = running.changed() => if changed.is_err() { return },
        }
    }
}

/// The watch belongs to this tree, not to its ID. Losing the opening
/// turn or finding work at the deadline must not end the watch.
async fn evict_when_idle<H: DeviceResolver>(
    tree: Weak<Tree<H>>,
    idle: Duration,
    mut attachments: watch::Receiver<Vec<Attachment>>,
    mut status: watch::Receiver<Status>,
    mut changes: watch::Receiver<u64>,
    mut running: watch::Receiver<BTreeMap<CommandId, bool>>,
) {
    loop {
        attachments.mark_unchanged();
        status.mark_unchanged();
        changes.mark_unchanged();
        running.mark_unchanged();
        let Some(live) = tree.upgrade() else {
            return;
        };
        if live.disposing.get() { return }
        let idle_now = !live.is_attached() && live.is_quiescent();
        drop(live);
        let since = tokio::time::Instant::now();
        tokio::select! {
            // Even a page that came and went in one step breaks the window.
            biased;
            changed = attachments.changed() => if changed.is_err() { return },
            changed = status.changed() => if changed.is_err() { return },
            changed = changes.changed() => if changed.is_err() { return },
            changed = running.changed() => if changed.is_err() { return },
            () = tokio::time::sleep(idle), if idle_now => {
                let Some(live) = tree.upgrade() else { return };
                let Some(server) = live.server.upgrade() else { return };
                let root = live.root.id();
                let Some(_turn) = server.opening.try_acquire(root.clone()) else { continue };
                if !server.tree(root).is_some_and(|current| Rc::ptr_eq(&current, &live)) { return }
                let Some(_alone) = live.admission.try_reserve() else { continue };
                if live.admission.state().last_demand_end.is_some_and(|end| end > since)
                    || live.is_attached() || !live.is_quiescent() || !live.lifecycle.is_empty()
                    || !live.root.session().prepare_unload()
                {
                    continue;
                }
                // Disposal stops admission before its first await.
                server.dispose_tree(root, &live).await;
                return;
            }
        }
    }
}

/// The agents of a conversation whose tree is not live, as its store keeps
/// them: its `subagents` with what each runs on, its `sides`, and what the
/// product `kept`, and whether it is `resuming` the root's turn, while the
/// conversation works at `placement`, at the stored version, which a
/// collection no live session runs keeps.
pub(super) fn stored_agents(
    root: &NodeId,
    sides: Vec<NodeRecord>,
    placement: Option<jush_agent_store::Placement>,
    kept: KeptAgents,
    resuming: bool,
    saved: u64,
) -> (Version, Vec<jush_conversation_lane_protocol::AgentEntry>) {
    // No connection is attached to the sink, so the puts announce nothing.
    let agents = Agents::new(STORED_EPOCH.to_owned(), Rc::new(FrameSink::new()));
    agents.set_placement(placement.clone());
    agents.set_resuming(resuming);
    agents.put(agents::resting(root.clone(), AgentRole::Root));
    for record in sides {
        if let Some(of) = record.side {
            agents.put(agents::resting(record.id, agents::side_role(of)));
        }
    }
    agents.adopt(kept);
    let stored = Version {
        epoch: STORED_EPOCH.to_owned(),
        revision: saved,
    };
    (stored, agents.all(|_| None))
}
