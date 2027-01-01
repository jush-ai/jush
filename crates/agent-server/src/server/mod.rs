//! The agent server of one user shard.
//!
//! It holds each open conversation's live tree and hands out the connections
//! that attach conversation lanes to them. The backend owns the sockets,
//! decodes each client frame, and passes it to its connection; the connection's
//! outbox carries every server frame back.

pub(crate) mod commands;
mod connection;
mod content;
mod profile_commands;
mod shell_output;
mod tree;
mod workflow_commands;

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use jush_agent_session::{
    Continuation, ForkError, ForkSeed, IdleCompactionDue, ModelSwitch, SessionConfig, fork_seed,
};
use jush_agent_store::media::HeldMedia;
use jush_agent_store::{AgentTreeStore, NodeRecord, Placement, SideOf, StoreError};
use jush_conversation_lane_protocol::{AgentEntry, CacheChart, Version};
use jush_agent_tools::{
    AgentCoordinator, CALL_WINDOW_MS, CapabilityEntry, ContextSource, DeviceResolver, ProfileModel,
    ShellEnvironmentFactory, SubagentSource, Toolset, ToolsetSource, Unavailable,
};
use jush_agent_transcript::{ForkEnd, IdSource};

use jush_provider_common::{Ahead, ProviderRuntime};
use jush_device_interface::{CommandSet, RegisterError};
use jush_shared_gates::{KeyedPermit, KeyedSerialGate};
use jush_shared_types::{BlockId, Clock, CompactionMethod, ModelSelection, NodeId, SessionPhase, UserContentBlock};
use futures_util::future::{LocalBoxFuture, join_all};
use tokio_util::task::{TaskTracker, task_tracker::TaskTrackerToken};

pub use connection::{Connection, Follows, FrameRx, Outgoing};
pub use content::{ContentError, ContentResolver, FileReference, ResolvedFiles, resolve_content};
pub use tree::{AskError, KeptAgents, Limits, Setup, SetupFor, SideCard, Tree, Wake, WakeReceipt, side_instruction};

use tree::OpenError;

use crate::Node;
use crate::node::AssembleError;

/// Where the agent gets a conversation's model selection and the provider
/// runtimes its sessions infer with.
///
/// The backend holds each conversation's selection in its record, resolves the
/// provider entry a selection names and builds the runtime on the shard that
/// will own it. The agent never sees the provider itself.
pub trait ProviderResolver {
    /// The model selection the conversation `root`'s tree opens with: the
    /// one its record holds.
    fn selection<'a>(
        &'a self,
        root: &'a NodeId,
    ) -> LocalBoxFuture<'a, Result<ModelSelection, ResolveError>>;

    /// A runtime for a session of the conversation `root` that infers with
    /// `model`.
    fn runtime<'a>(
        &'a self,
        root: &'a NodeId,
        model: &'a ModelSelection,
    ) -> LocalBoxFuture<'a, Result<Box<dyn ProviderRuntime>, ResolveError>>;

    /// `model` with the facts its entry's catalog states now, which a
    /// session takes before each request (`crates/shared-types/src/model.rs`).
    fn current_model<'a>(&'a self, model: &'a ModelSelection) -> LocalBoxFuture<'a, ModelSelection>;

    /// The compaction method in use for the conversation of `root`.
    fn compaction_method<'a>(
        &'a self,
        _root: &'a NodeId,
    ) -> LocalBoxFuture<'a, Result<CompactionMethod, String>> {
        Box::pin(async { Ok(CompactionMethod::default()) })
    }

    /// The window the token thresholds and the usage of a session that infers
    /// with `model` use.
    ///
    /// It is the model's context window, or the limit the user set on it
    /// (`crates/shared-types/src/context_limit.rs`). For a subagent whose
    /// profile chose a Context `own`, that one replaces the user's
    /// (`crates/agent-server/src/server/tree/profiles.rs`). Either applies
    /// while the window offers it, and the full window otherwise.
    fn context_window<'a>(
        &'a self,
        model: &'a ModelSelection,
        own: Option<u32>,
    ) -> LocalBoxFuture<'a, u32>;

    /// The provider family of the entry that serves `model`, such as
    /// `anthropic`, which the system prompt's model identity names.
    fn family<'a>(
        &'a self,
        model: &'a ModelSelection,
    ) -> LocalBoxFuture<'a, Result<String, ResolveError>>;

    /// The model selection a child of a profile with the model settings `model`
    /// infers with.
    ///
    /// It is built from the entry's current catalog as a conversation's is on a
    /// model switch (`crates/agent-server/src/server/tree/profiles.rs`). The
    /// error says what is missing when the entry, the model, its effort or its
    /// tier is gone. Nothing falls back.
    fn profile_selection<'a>(
        &'a self,
        model: &'a ProfileModel,
    ) -> LocalBoxFuture<'a, Result<ModelSelection, Unavailable>>;
}

/// Why no runtime could be built.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ResolveError {
    /// No provider entry has this id.
    #[error("Provider \"{0}\" is not available")]
    Unknown(String),
    /// The entry exists but could not build a runtime.
    #[error("{0}")]
    Failed(String),
}

/// Why a conversation's tree could not be restored without a connection.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RestoreError {
    /// The tree did not open, with why.
    #[error("the tree did not open: {0}")]
    Open(String),
    #[error("the tree did not open: {0}")]
    Read(StoreError),
    #[error("the restored tree did not continue: {0}")]
    Continue(#[from] StoreError),
}

fn fork_store(error: StoreError) -> ForkError {
    ForkError::Store(error.to_string())
}

/// A Fork's seed from the committed checkpoint of the stored node `source`,
/// through the completed text `end` names: a closed conversation's root.
pub(crate) async fn stored_fork_seed(
    store: &dyn AgentTreeStore,
    source: &NodeId,
    end: ForkEnd<'_>,
) -> Result<ForkSeed, ForkError> {
    let session = store.session_store(source);
    let checkpoint = session.load().await.map_err(fork_store)?.ok_or(ForkError::NoCheckpoint)?;
    // The load reads the window; the blocks before it stay rows.
    fork_seed(&*session, checkpoint.start, &checkpoint.transcript, checkpoint.state, end).await
}

/// The tree store of each conversation, by its root.
pub type TreeStores = Rc<dyn Fn(&NodeId) -> Rc<dyn AgentTreeStore>>;

/// How the server's trees and connections behave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerConfig {
    pub session: SessionConfig,
    /// The most steps a connection's outbox holds, each the frames of one
    /// change; a connection whose client lags this far is closed. Bounded
    /// because a client that never reads would grow the outbox without end.
    pub outbox_steps: usize,
    /// How long a tree stays live once it is detached and quiescent.
    pub idle_tree: Duration,
    /// The longest a `shell` call watches a command that is not a service,
    /// in milliseconds (`crates/agent-tools/src/lib.rs`): [`CALL_WINDOW_MS`] in the
    /// product, which a test shortens to see a call return within its time.
    pub call_window_ms: u32,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            session: SessionConfig::default(),
            outbox_steps: 4_096,
            idle_tree: Duration::from_secs(600),
            call_window_ms: CALL_WINDOW_MS,
        }
    }
}

/// What a product gives the agent server: what every node is assembled
/// from, and the answers it asks for while a node runs.
pub struct ServerDeps<H: DeviceResolver> {
    /// What a tree opens with: the commands every node starts from, on
    /// which the server grafts its own groups per node.
    pub toolsets: Rc<dyn ToolsetSource>,
    /// The user's Subagents switch, limits and profiles, read at each spawn
    /// and each `jush agent profiles`.
    pub subagents: Rc<dyn SubagentSource>,
    /// The instructions of every node's system prompt, its identity, which a
    /// profile's replace.
    pub instructions: Rc<str>,
    /// The harness guide every node's system prompt carries after its
    /// identity, which no profile replaces.
    pub guide: Rc<str>,
    /// Where a node's shell tools run.
    pub devices: Rc<H>,
    /// What the model must learn before each request, in this order.
    pub context: Rc<[Rc<dyn ContextSource>]>,
    /// What only an agent that answers the user can do.
    pub root_capabilities: Rc<dyn RootCapabilities>,
    pub providers: Rc<dyn ProviderResolver>,
    /// Makes each node's shell environment on each device it uses.
    pub shells: Rc<dyn ShellEnvironmentFactory<H::Device>>,
    pub stores: TreeStores,
    pub clock: Arc<dyn Clock>,
    pub ids: Rc<dyn IdSource>,
    pub config: ServerConfig,
    /// Told the root of a live tree that started or stopped working, whose
    /// root's phase changed, or that was disposed: a product that shows each
    /// conversation's status reads it again.
    pub status_changed: Rc<dyn Fn(&NodeId)>,
    /// Told the root of a live tree whose path was cut (by an edit, a
    /// Regenerate, a branch switch, or a retry), so the product can recompute
    /// `onPath` for subagent conversations spawned from it.
    pub path_changed: Rc<dyn Fn(&NodeId)>,
    /// Told when the root of a live tree compacts while idle changed
    /// (`SessionEvent::IdleCompactionDue`): the product keeps the time, starts
    /// the pass at it and reopens the tree for it.
    pub idle_compaction_due: Rc<dyn Fn(&NodeId, Option<IdleCompactionDue>)>,
    /// What the product keeps of a conversation's agents that the tree
    /// shows, read once as a tree opens; the product tells each change after
    /// that ([`Tree::cost_changed`], [`Tree::side_card_changed`]).
    pub agents: Rc<dyn AgentsSource>,
    /// Which paths a complete text's code spans name are files on the
    /// conversation's device (`crates/agent-server/src/node/reply_files.rs`).
    pub reply_files: Rc<dyn crate::node::ReplyFiles>,
}

/// The product's capabilities of a root whose replies the user reads, beside
/// those every node has: its `node_capabilities` block announces them, so the
/// prefix it shares with its subagents stays the same.
pub trait RootCapabilities {
    /// The capabilities on now, or why they cannot be read, which announces
    /// no change before that request.
    fn current(&self) -> LocalBoxFuture<'_, Result<Vec<CapabilityEntry>, String>>;
}

/// A server whose roots have no capability of their own.
impl RootCapabilities for () {
    fn current(&self) -> LocalBoxFuture<'_, Result<Vec<CapabilityEntry>, String>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// What the product keeps of a conversation's agents: what each has cost and
/// its cache chart, from its usage ledger, and each side question's card.
///
/// The charts are read apart from the rest: a tree's start needs them, while
/// a read of the agents of a conversation that is not live needs only their
/// entries, and counting every agent's chart would be work it throws away.
pub trait AgentsSource {
    /// What the product keeps of the agents of the conversation `root` that
    /// their entries show; what it cannot read it leaves out, having logged
    /// why.
    fn kept<'a>(&'a self, root: &'a NodeId) -> LocalBoxFuture<'a, KeptAgents>;

    /// The cache chart of each agent of the conversation `root` that made a
    /// turn call, by its number; what it cannot read it leaves out, having
    /// logged why.
    fn charts<'a>(&'a self, root: &'a NodeId) -> LocalBoxFuture<'a, HashMap<u64, CacheChart>>;

    /// Whether the product resumes by itself the turn of the conversation
    /// `root` a restart interrupted, which the root's entry tells until the
    /// root works. The product says when it changes for a live tree
    /// (`AgentServer::resuming_changed`).
    fn resuming(&self, _root: &NodeId) -> bool {
        false
    }
}

/// The agent server of one user shard.
pub struct AgentServer<H: DeviceResolver> {
    deps: ServerDeps<H>,
    /// Each open conversation's live tree, by its root.
    trees: RefCell<HashMap<NodeId, Rc<Tree<H>>>>,
    /// Serializes opening, closing and evicting a conversation's tree, so two
    /// opens of one conversation build one tree.
    opening: KeyedSerialGate<NodeId>,
    /// The opens that must finish restoring their work before shutdown
    /// can take a snapshot. Includes both connections and headless opens.
    openings: TaskTracker,
    next_connection: Cell<u64>,
    /// The command sets the nodes of every tree share.
    command_sets: commands::NodeCommandSets,
    /// Bumped whenever plugin, subagent, profile, or workflow state that
    /// affects node commands changes, so trees/children/sides assembling in
    /// flight reconcile once attached.
    commands_epoch: Cell<u64>,
    /// Live roots whose last command refresh was incomplete. A later
    /// settings save retries just these, not every idle conversation.
    incomplete_commands: RefCell<HashSet<NodeId>>,
}

impl<H: DeviceResolver> AgentServer<H> {
    pub fn new(deps: ServerDeps<H>) -> Rc<Self> {
        Rc::new(Self {
            deps,
            trees: RefCell::new(HashMap::new()),
            opening: KeyedSerialGate::new(),
            openings: TaskTracker::new(),
            next_connection: Cell::new(0),
            command_sets: commands::NodeCommandSets::default(),
            commands_epoch: Cell::new(0),
            incomplete_commands: RefCell::default(),
        })
    }

    pub(crate) fn commands_epoch(&self) -> u64 {
        self.commands_epoch.get()
    }

    fn bump_commands_epoch(&self) {
        self.commands_epoch.set(self.commands_epoch.get().wrapping_add(1));
    }

    /// A connection for a socket of the conversation `root`, whose frames'
    /// files `resolver` resolves, and the receiving end of its outbox.
    pub fn connect(
        self: &Rc<Self>,
        root: NodeId,
        resolver: Rc<dyn ContentResolver>,
    ) -> (Connection<H>, FrameRx) {
        let id = self.next_connection.get();
        self.next_connection.set(id + 1);
        Connection::new(self.clone(), id, root, resolver)
    }

    /// Refreshes every live tree's commands from the latest product toolset
    /// and subagent state. Queue one tree's reads at a time so a change
    /// can't put every idle conversation ahead of a foreground request.
    pub async fn adopt_toolset(self: &Rc<Self>) -> Result<(), String> {
        self.refresh_roots(self.live_roots()).await
    }

    /// Whether a settings save has an incomplete command pass to retry.
    pub fn commands_need_retry(&self) -> bool {
        !self.incomplete_commands.borrow().is_empty()
    }

    /// Retries the live trees that could not read or install their commands.
    pub async fn retry_commands(self: &Rc<Self>) -> Result<(), String> {
        let roots = self.incomplete_commands.borrow().iter().cloned().collect();
        self.refresh_roots(roots).await
    }

    async fn refresh_roots(self: &Rc<Self>, roots: Vec<NodeId>) -> Result<(), String> {
        self.bump_commands_epoch();
        let mut result = Ok(());
        for root in roots {
            if let Some(tree) = self.tree(&root)
                && let Err(error) = tree.refresh_commands(self).await
            {
                result = Err(format!("{root}: {error}"));
            }
        }
        result
    }

    /// Mark the old command set and local-turn permission unusable before
    /// releasing admission. A failed refresh retries the read, not the move.
    pub fn invalidate_role(&self, root: &NodeId) {
        self.bump_commands_epoch();
        if let Some(tree) = self.tree(root) {
            tree.invalidate_role(self.commands_epoch());
            self.incomplete_commands.borrow_mut().insert(root.clone());
        }
    }

    /// Re-evaluates commands on `root`'s live tree after its workflow, target,
    /// or workflow files change.
    pub async fn adopt_tree_commands(self: &Rc<Self>, root: &NodeId) -> Result<(), String> {
        self.bump_commands_epoch();
        let Some(tree) = self.tree(root) else {
            return Ok(());
        };
        tree.refresh_commands(self).await
    }

    /// The product's toolset now: the one a node holds of the product's
    /// current revision, else the product's, composed once and kept while
    /// a node holds it.
    async fn toolset(&self) -> Result<Toolset, String> {
        let revision = self.deps.toolsets.revision().await?;
        if let Some(held) = self.command_sets.toolset(&revision) {
            return Ok(held);
        }
        let composed = self.deps.toolsets.current().await?;
        Ok(self.command_sets.hold_toolset(composed))
    }

    /// Returns the product's subagent coordinator, if configured.
    pub(crate) fn coordinator(&self) -> Option<Rc<dyn AgentCoordinator>> {
        self.deps.subagents.coordinator()
    }

    /// Whether `root` currently has any live child subagent conversations.
    pub(crate) async fn has_live_children(&self, root: &NodeId) -> bool {
        match self.coordinator() {
            Some(coordinator) => coordinator.has_live_children(root).await,
            None => false,
        }
    }

    /// Whether `root` owns any subagent conversations (live or ended).
    pub(crate) async fn has_subagents(&self, root: &NodeId) -> bool {
        match self.coordinator() {
            Some(coordinator) => coordinator.has_subagents(root).await,
            None => false,
        }
    }

    /// What only a root whose replies the user reads can do.
    pub(crate) fn root_capabilities(&self) -> &dyn RootCapabilities {
        &*self.deps.root_capabilities
    }

    /// Whether `root`'s project currently runs in project worker pool mode.
    pub(crate) async fn is_pool_mode(&self, root: &NodeId) -> bool {
        match self.coordinator() {
            Some(coordinator) => coordinator.is_pool_mode(root).await,
            None => false,
        }
    }

    /// Resolves the spawn/send setup for a profile in the context of `root`.
    #[allow(clippy::too_many_arguments)]
    pub async fn resolve_spawn_setup(
        &self,
        root: &NodeId,
        parent_model: ModelSelection,
        parent_context_limit: Option<u32>,
        parent_instructions: Option<String>,
        parent_web_search: bool,
        profile: Option<&str>,
        purpose: SetupFor,
    ) -> Result<Setup, String> {
        tree::profiles::resolve_setup(
            self,
            root,
            parent_model,
            parent_context_limit,
            parent_instructions,
            parent_web_search,
            profile,
            purpose,
        )
        .await
    }

    /// A missing answer withholds spawning, like Off, but needs another
    /// read when settings are saved again.
    pub async fn spawning_allowed(&self, root: &NodeId) -> Option<bool> {
        use jush_agent_tools::ConversationProfiles;
        let settings = self.deps.subagents.current().await.ok()?;
        match self.deps.subagents.conversation_profiles(root).await.ok()? {
            ConversationProfiles::Unavailable { .. } => None,
            ConversationProfiles::Off => Some(false),
            ConversationProfiles::Settings => Some(settings.enabled),
            ConversationProfiles::Workflow(workflow) => Some(
                !workflow.profiles.is_empty()
                    || (workflow.user_profiles
                        && settings.enabled
                        && settings.profiles.iter().any(|profile| profile.enabled)),
            ),
        }
    }

    /// `inherited` with the server's `jush shell` and (when active) `jush agent`
    /// groups for `subagents`: the set another node of the same two holds, or a
    /// new one that later nodes share.
    fn runtime_commands(
        self: &Rc<Self>,
        inherited: &Rc<CommandSet>,
        subagents: commands::SubagentCapability,
    ) -> Result<Rc<CommandSet>, RegisterError> {
        if let Some(held) = self.command_sets.grafted(inherited, subagents) {
            return Ok(held);
        }
        let commands = Rc::new(commands::with_runtime_groups(inherited, self, subagents)?);
        self.command_sets.hold_grafted(inherited, subagents, &commands);
        Ok(commands)
    }

    /// The conversation's live tree, if it has one.
    pub fn tree(&self, root: &NodeId) -> Option<Rc<Tree<H>>> {
        self.trees.borrow().get(root).cloned()
    }

    /// Waits for any open or restore of `root` in flight to finish, then
    /// answers its live tree if one is open.
    pub async fn ready_tree(&self, root: &NodeId) -> Option<Rc<Tree<H>>> {
        let _turn = self.opening.acquire(root.clone()).await;
        self.tree(root)
    }

    /// `AgentsSource::resuming` changed for the conversation `root`: the live
    /// tree's root entry says so at once, beside its phase. A tree not live
    /// reads it at its next open.
    pub fn resuming_changed(&self, root: &NodeId) {
        if let Some(tree) = self.tree(root) {
            tree.resuming_changed(self.deps.agents.resuming(root));
        }
    }

    /// The agents of the conversation `root` as its metadata lists them, and
    /// their version: the live tree's own, or, with no tree live, as its store
    /// keeps them while the conversation works at `placement`, at the stored
    /// version, which a collection no live session runs keeps.
    pub async fn agents(
        &self,
        root: &NodeId,
        placement: Option<Placement>,
    ) -> Result<(Version, Vec<AgentEntry>), StoreError> {
        if let Some(tree) = self.tree(root) {
            return Ok(tree.agents());
        }
        let store = (self.deps.stores)(root);
        let sides = store.sides().await?;
        let saved = store.saved_versions().await?.agents;
        let kept = self.deps.agents.kept(root).await;
        // A tree opened meanwhile answers instead, so the answer never
        // disagrees with an open made before it.
        if let Some(tree) = self.tree(root) {
            return Ok(tree.agents());
        }
        Ok(tree::stored_agents(
            root,
            sides,
            placement,
            kept,
            self.deps.agents.resuming(root),
            saved,
        ))
    }

    /// The cache chart of the node `node` of the conversation `root`: the live
    /// tree's, or as the product kept it while none is live; an empty chart
    /// for an agent that made no turn call, none for a node that has no chart,
    /// such as a side question or a node the conversation does not have.
    pub async fn cache_chart(&self, root: &NodeId, node: &NodeId) -> Result<Option<CacheChart>, StoreError> {
        if let Some(tree) = self.tree(root) {
            return Ok(tree.cache_chart(node));
        }
        if node != root {
            return Ok(None);
        }
        let number = 0u64;
        let mut charts = self.deps.agents.charts(root).await;
        // A tree opened meanwhile answers instead, as `agents` does.
        if let Some(tree) = self.tree(root) {
            return Ok(tree.cache_chart(node));
        }
        Ok(Some(charts.remove(&number).unwrap_or_default()))
    }

    /// Restores the conversation `root`'s tree with no connection attached, as
    /// an `open` does.
    ///
    /// It continues as a restored tree does, and once it is quiescent the idle
    /// rule evicts it. A tree that is live already is left as it is.
    pub async fn restore(self: &Rc<Self>, root: &NodeId) -> Result<(), RestoreError> {
        let _turn = self.open_turn(root).await.map_err(|error| RestoreError::Open(error.to_string()))?;
        let (tree, continuation) = self.live_or_open(root).await.map_err(|error| match error {
            OpenError::Assemble(AssembleError::Store(error)
                | AssembleError::Restore(jush_agent_session::RestoreError::Store(error))) => RestoreError::Read(error),
            other => RestoreError::Open(other.to_string()),
        })?;
        if let Some(continuation) = continuation {
            tree.continue_restored(continuation).await?;
        }
        Ok(())
    }

    /// Takes up the command of the conversation `root`'s live tree whose job is
    /// `job`, as the job's `rpc` call asks once the tree is restored
    /// (`crates/agent-session/src/reports.rs`).
    ///
    /// The error says why it could not be taken up, when it could not.
    pub async fn take_up_job(&self, root: &NodeId, job: &str) -> Result<(), String> {
        let unknown = || "rpc requires a live job dispatched to this device".to_owned();
        let tree = self.tree(root).ok_or_else(unknown)?;
        for node in tree.nodes() {
            if let Some(taken) = node.take_up_job(job).await {
                return taken;
            }
        }
        Err(unknown())
    }

    /// No await separates checking admission from joining the openers on
    /// this shard. Count the wait for the previous opener as well.
    async fn open_turn(&self, root: &NodeId) -> Result<(TaskTrackerToken, KeyedPermit<NodeId>), OpenError> {
        if self.openings.is_closed() {
            return Err(OpenError::Closing);
        }
        let opening = self.openings.token();
        Ok((opening, self.opening.acquire(root.clone()).await))
    }

    /// The conversation `root`'s live tree, or its tree opened from the store.
    ///
    /// An opened tree comes with what the restored tree does next, which the
    /// caller hands to [`Tree::continue_restored`] once it attached what it
    /// attaches. The caller holds the root's opening order.
    async fn live_or_open(
        self: &Rc<Self>,
        root: &NodeId,
    ) -> Result<(Rc<Tree<H>>, Option<Continuation>), OpenError> {
        match self.tree(root) {
            Some(tree) => Ok((tree, None)),
            None => Tree::open(self, root).await,
        }
    }

    /// Readies ahead the next request of every conversation a page has open
    /// whose model is of the provider entry `provider_id`, as when the
    /// entry's active account changed (`crates/provider-claude-code/src/prepared.rs`)
    /// or its agents may take another account
    /// (`crates/provider-registry/src/rotation.rs`); of every one with none,
    /// as when such changes were missed.
    pub fn prepare_open(&self, provider_id: Option<&str>) {
        let trees: Vec<Rc<Tree<H>>> = self.trees.borrow().values().cloned().collect();
        for tree in trees {
            let session = tree.root().session();
            let of_entry = provider_id
                .is_none_or(|provider_id| session.latest_model().provider_id == provider_id);
            if tree.sink().attached() && of_entry {
                session.prepare_ahead(Ahead::Chosen);
            }
        }
    }

    /// Prepares a switch of the conversation `root`'s live tree to `model`.
    ///
    /// A model of another provider than the root's latest selection gets its
    /// runtime now, so one that cannot run fails before anything changes. None
    /// when no tree is live, since a tree opens with the selection the
    /// conversation's record holds.
    pub async fn prepare_switch(
        &self,
        root: &NodeId,
        model: ModelSelection,
    ) -> Result<Option<ModelSwitch>, ResolveError> {
        let Some(tree) = self.tree(root) else {
            return Ok(None);
        };
        let runtime = if tree.root().session().needs_runtime_for(&model) {
            Some(self.deps.providers.runtime(root, &model).await?)
        } else {
            None
        };
        Ok(Some(ModelSwitch {
            model: Box::new(model),
            runtime,
        }))
    }

    /// Switches the conversation `root`'s live tree to a prepared switch; it
    /// lands at the root's next provider request, and at each inheriting
    /// subagent's next (`crates/backend-user-shard/src/conversation/agents.rs`).
    ///
    /// With no tree live, or one that is closing, the switch's runtime is
    /// closed: the conversation's next open takes the selection from its
    /// record.
    pub async fn switch_model(&self, root: &NodeId, switch: ModelSwitch) {
        let refused = match self.tree(root) {
            Some(tree) => {
                let session = tree.root().session();
                let refused = session.update_model(switch).err();
                if refused.is_none() {
                    // The next request is known but for its input
                    // (`crates/provider-claude-code/src/prepared.rs`).
                    session.prepare_ahead(Ahead::Chosen);
                }
                refused
            }
            None => Some(switch),
        };
        if let Some(switch) = refused {
            switch.discard().await;
        }
    }

    /// Gives `wake` to the root session of the conversation `root`'s open tree.
    pub async fn wake(&self, root: &NodeId, wake: Wake<'_>) -> Result<WakeReceipt, String> {
        let tree = self.tree(root).ok_or("the conversation's tree is not open")?;
        tree.wake(wake).await
    }

    /// Before replacing a stopped assignment, make its cancellation durable.
    /// A closed tree need not start a provider to drain its old queue.
    pub async fn finish_stop(&self, root: &NodeId) -> Result<(), StoreError> {
        let _turn = self.opening.acquire(root.clone()).await;
        if let Some(tree) = self.tree(root) {
            return tree.root().session().flush().await;
        }
        let store = (self.deps.stores)(root);
        let session = store.session_store(root);
        if let Some(mut checkpoint) = session.load().await? {
            tree::cancel_input(&*session, &mut checkpoint).await?;
        }
        Ok(())
    }

    /// Aborts the root session and all shells of `root`'s open tree, if open.
    pub async fn abort_root_completely(&self, root: &NodeId) {
        // One that is opening read what it goes on with before this.
        if let Some(tree) = self.ready_tree(root).await {
            tree.abort_root_completely().await;
        }
    }

    /// The live node `node` of the conversation `root`: where the backend's
    /// command router dispatches a job's `rpc` calls (`Node::commands`). A
    /// job of a node that is not live has none.
    pub fn node(&self, root: &NodeId, node: &NodeId) -> Option<Rc<Node<H>>> {
        self.tree(root)?.node(node)
    }

    /// The commands of `node` in the conversation `root`: the live node's own
    /// when it is open, else the server's current toolset with the runtime
    /// groups for `can_spawn`, as a change watch of that agent runs with.
    pub async fn commands_for(
        self: &Rc<Self>,
        root: &NodeId,
        node: &NodeId,
        can_spawn: bool,
    ) -> Result<Rc<CommandSet>, String> {
        if let Some(live) = self.node(root, node) {
            return Ok(live.commands());
        }
        let toolset = self.toolset().await?;
        let spawning = self.spawning_allowed(root).await.unwrap_or(false);
        let role = if node == root {
            crate::node::NodeRole::Root
        } else {
            crate::node::NodeRole::Side
        };
        let is_subagent = match self.coordinator() {
            Some(coordinator) => coordinator
                .root_setup(root)
                .await
                .ok()
                .flatten()
                .is_some(),
            None => false,
        };
        let has_subagents = self.has_subagents(root).await;
        let in_pool = self.is_pool_mode(root).await;
        let subagents = commands::SubagentCapability::for_node(
            role,
            is_subagent,
            can_spawn,
            spawning,
            has_subagents,
            in_pool,
        );
        self.runtime_commands(&toolset.commands, subagents)
            .map_err(|error| error.to_string())
    }

    /// A Fork's seed from the root `source` through its completed text
    /// `target`.
    ///
    /// It is captured from the live session in one step when the conversation
    /// is open, else read from its committed checkpoint. The source keeps
    /// running either way.
    pub async fn prepare_fork(
        &self,
        source: &NodeId,
        target: &BlockId,
    ) -> Result<ForkSeed, ForkError> {
        let end = ForkEnd::At(target);
        if let Some(tree) = self.tree(source) {
            return tree.root().session().prepare_fork(end).await;
        }
        let store = (self.deps.stores)(source);
        let stored = store.node(source).await.map_err(fork_store)?;
        if !stored.is_some_and(|record| record.parent.is_none()) {
            return Err(ForkError::NotRoot);
        }
        stored_fork_seed(store.as_ref(), source, end).await
    }

    /// Asks the side question `side` of the conversation `root`, whose tree is
    /// open, about `of`.
    ///
    /// Its history is the root's through `of`'s block, captured from the live
    /// root in one step. The root goes on with whatever it does, and never
    /// learns of it. The same question again under its id asks nothing; answers
    /// whether this call asked it.
    pub async fn ask(&self, root: &NodeId, side: NodeId, of: SideOf, media: HeldMedia) -> Result<bool, AskError> {
        self.tree(root).ok_or(AskError::NotOpen)?.ask(side, of, media).await
    }

    /// Sends the follow-up `content` to the side question `side` of the
    /// conversation `root`, whose tree is open, with the bytes of its media.
    pub async fn ask_more(
        &self,
        root: &NodeId,
        side: NodeId,
        content: Vec<UserContentBlock>,
        media: HeldMedia,
    ) -> Result<(), AskError> {
        self.tree(root).ok_or(AskError::NotOpen)?.ask_more(side, content, media).await
    }

    /// Runs the failed turn of the side question `side` of the conversation
    /// `root`, whose tree is open, again.
    pub async fn retry_side(&self, root: &NodeId, side: NodeId) -> Result<(), AskError> {
        self.tree(root).ok_or(AskError::NotOpen)?.retry_side(side).await
    }

    /// Stops the turn and the commands of the side question `side` of the
    /// conversation `root`, whose tree is open.
    pub async fn stop_side(&self, root: &NodeId, side: NodeId) -> Result<(), AskError> {
        self.tree(root).ok_or(AskError::NotOpen)?.stop_side(side).await
    }

    /// Deletes the side question `side` of the conversation `root`, whose tree
    /// is open, with its card.
    pub async fn delete_side(&self, root: &NodeId, side: NodeId) -> Result<(), AskError> {
        self.tree(root).ok_or(AskError::NotOpen)?.delete_side(side).await
    }

    /// Stores a Fork's seed as the first checkpoint of the new root
    /// `destination`, in one create commit; opening the conversation assembles
    /// its runtime.
    ///
    /// A seed that is not idle, or holds waiting work or edit receipts, is
    /// refused.
    pub async fn initialize_fork(
        &self,
        destination: &NodeId,
        seed: ForkSeed,
    ) -> Result<(), ForkError> {
        let state = &seed.checkpoint.state;
        let fresh = state.phase == SessionPhase::Idle
            && state.queue.is_empty()
            && state.agent_inputs.is_empty()
            && state.reports.is_empty()
            && state.next_turn_reports.is_empty()
            && state.watches.is_empty()
            && state.edits.is_empty();
        if !fresh {
            return Err(ForkError::InvalidSeed);
        }
        let record = NodeRecord::root(destination.clone(), self.deps.clock.now());
        // A conversation Fork's source is a root: the prefix's node names
        // the conversation whose tree holds its rows.
        let source = seed.prefix.as_ref().map(|prefix| prefix.node.clone());
        seed.create(&*(self.deps.stores)(destination), record, source.as_ref())
            .await
            .map_err(fork_store)
    }

    /// The conversation `root` works elsewhere now, after a move or a switch of
    /// its device.
    ///
    /// Its children stay where they work (`crates/agent-server/src/node/mod.rs`);
    /// the pages hear which of them now work on another device than the
    /// conversation's, and each such child's next request learns it from its
    /// `working_directory` block.
    pub async fn placement_changed(&self, root: &NodeId) {
        if let Some(tree) = self.tree(root) {
            tree.placement_changed().await;
        }
    }

    pub fn live_roots(&self) -> Vec<NodeId> {
        self.trees.borrow().keys().cloned().collect()
    }

    /// Seals the set of trees whose work the product marks for restart.
    pub async fn close_openings(&self) {
        self.openings.close();
        self.openings.wait().await;
    }

    /// Stops all trees before waiting for any one. An eviction keeps its
    /// tree listed and holds the same opening order until disposal ends.
    pub async fn shutdown(&self) {
        self.close_openings().await;
        let roots = self.live_roots();
        for root in &roots {
            if let Some(tree) = self.tree(root) { tree.stop() }
        }
        join_all(roots.iter().map(|root| self.close_tree(root))).await;
    }

    /// Disposes the conversation's live tree, under its opening order, whatever
    /// it does; its attached connections receive `closed`.
    ///
    /// A conversation that is deleted closes its tree once its work is stopped
    /// (`Tree::interrupt`); with no live tree there is nothing to do.
    pub async fn close_tree(&self, root: &NodeId) {
        let _turn = self.opening.acquire(root.clone()).await;
        let Some(tree) = self.tree(root) else {
            return;
        };
        self.dispose_tree(root, &tree).await;
    }

    /// Disposes `tree` and forgets it. The caller holds the root's opening
    /// order.
    async fn dispose_tree(&self, root: &NodeId, tree: &Rc<Tree<H>>) {
        tree.dispose().await;
        let removed = {
            let mut trees = self.trees.borrow_mut();
            let live = trees.get(root).is_some_and(|live| Rc::ptr_eq(live, tree));
            if live {
                trees.remove(root);
                self.incomplete_commands.borrow_mut().remove(root);
            }
            live
        };
        if removed {
            (self.deps.status_changed)(root);
        }
    }
}
