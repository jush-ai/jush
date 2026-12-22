//! The agent server of one user core.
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

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use jush_agent_session::{
    Continuation, ForkError, ForkSeed, IdleCompactionDue, ModelSwitch, SessionConfig, fork_seed,
};
use jush_agent_store::media::HeldMedia;
use jush_agent_store::{
    AgentTreeStore, CheckpointState, CheckpointUpdate, NodeRecord, Placement, SideOf, StoreError,
};
use jush_conversation_lane_protocol::{AgentEntry, CacheChart, Version};
use jush_agent_tools::{
    CALL_WINDOW_MS, ContextSources, DeviceResolver, ProfileModel, ShellEnvironmentFactory,
    SubagentSource, Toolset, ToolsetSource, Unavailable,
};
use jush_agent_transcript::{CutError, ForkEnd, IdSource};

use jush_provider_common::{Ahead, ProviderRuntime};
use jush_device_interface::{CommandSet, RegisterError};
use jush_shared_gates::KeyedSerialGate;
use jush_shared_types::{Attribution, Block, BlockId, Clock, ModelSelection, NodeId, TurnId, UserContentBlock};
use futures_util::future::{LocalBoxFuture, join_all};
use tokio_util::task::TaskTracker;

pub use connection::{Connection, Follows, FrameRx, Outgoing, Taken};
pub use content::{ContentError, ContentResolver, FileReference, ResolvedFiles, resolve_content};
pub use tree::{AskError, KeptAgents, SideCard, Tree, Wake, side_instruction};

use tree::{OpenError, Reach};

use crate::Node;

/// Where the agent gets a conversation's model selection and the provider
/// runtimes its sessions infer with.
///
/// The backend holds each conversation's selection in its record, resolves the
/// provider entry a selection names and builds the runtime on the core that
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

    /// The window the token thresholds and the usage of a session of
    /// `root`'s conversation that infers with `model` use.
    ///
    /// It is the model's context window, or the limit set on the
    /// conversation or on the model
    /// (`crates/shared-types/src/context_limit.rs`). For a subagent whose
    /// profile chose a Context `own`, that one replaces them
    /// (`crates/agent-server/src/server/tree/profiles.rs`). Each applies
    /// while the window offers it, and the full window otherwise.
    fn context_window<'a>(
        &'a self,
        root: &'a NodeId,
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

/// Why a subagent did not take a message of the user's.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SubagentMessageError {
    #[error("the conversation has no such subagent")]
    NoSubagent,
    #[error("the main agent takes messages as the conversation's")]
    MainAgent,
    /// It refused the message, as one that is stopping or whose parent
    /// ended does, or its start refused it, as it would refuse a resume.
    #[error("{0}")]
    Refused(String),
    /// What decides the delivery could not be read.
    #[error("{0}")]
    Failed(String),
}

/// Why a conversation's tree could not be restored without a connection.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RestoreError {
    /// The tree did not open, with why.
    #[error("the tree did not open: {0}")]
    Open(String),
    #[error("the restored tree did not continue: {0}")]
    Continue(#[from] StoreError),
}

fn fork_store(error: StoreError) -> ForkError {
    ForkError::Store(error.to_string())
}

/// A Fork's seed from the committed checkpoint of the stored node `source`,
/// ending where `end` says: a closed conversation's root, or
/// an archived child (`crates/agent-server/src/server/tree/supervisor.rs`).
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
    /// The identity and the harness guide that open every node's system
    /// prompt, by the conversation ([`PromptSource`]).
    pub prompts: Rc<dyn PromptSource>,
    /// Where a node's shell tools run.
    pub devices: Rc<H>,
    /// What the model must learn before each request, in this order.
    pub context: Rc<dyn ContextSources>,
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

/// The product's layers of a conversation's system prompts.
#[derive(Debug, Clone)]
pub struct ProductPrompt {
    /// What the agent is, which opens every node's prompt: Jush's identity,
    /// or a program's whole system prompt; a profile's instructions follow
    /// it, never replace it.
    pub identity: Rc<str>,
    /// The harness guide after it; empty after a program's system prompt.
    pub guide: Rc<str>,
}

/// Where the product's layers of a conversation's system prompts come from,
/// which may differ by conversation, as a program's conversation speaks as
/// its product. A tree reads them as it opens, and its children and side
/// questions carry the root's; the product's change of them reaches every
/// node from its next request ([`AgentServer::adopt_prompt`]).
pub trait PromptSource {
    fn prompt<'a>(&'a self, root: &'a NodeId) -> LocalBoxFuture<'a, Result<ProductPrompt, String>>;
}

/// One prompt for every conversation.
impl PromptSource for ProductPrompt {
    fn prompt<'a>(&'a self, _root: &'a NodeId) -> LocalBoxFuture<'a, Result<ProductPrompt, String>> {
        let prompt = self.clone();
        Box::pin(async move { Ok(prompt) })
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

/// The agent server of one user core.
pub struct AgentServer<H: DeviceResolver> {
    deps: ServerDeps<H>,
    /// Each open conversation's live tree, by its root.
    trees: RefCell<HashMap<NodeId, Rc<Tree<H>>>>,
    /// Serializes opening, closing and evicting a conversation's tree, so two
    /// opens of one conversation build one tree.
    opening: KeyedSerialGate<NodeId>,
    /// The disposals of trees that stayed detached and quiescent.
    evictions: TaskTracker,
    next_connection: Cell<u64>,
    /// The command sets the nodes of every tree share.
    command_sets: commands::NodeCommandSets,
    /// Bumped whenever plugin, subagent or profile state that
    /// affects node commands changes, so trees/children/sides assembling in
    /// flight reconcile once attached.
    commands_epoch: Cell<u64>,
}

impl<H: DeviceResolver> AgentServer<H> {
    pub fn new(deps: ServerDeps<H>) -> Rc<Self> {
        Rc::new(Self {
            deps,
            trees: RefCell::new(HashMap::new()),
            opening: KeyedSerialGate::new(),
            evictions: TaskTracker::new(),
            next_connection: Cell::new(0),
            command_sets: commands::NodeCommandSets::default(),
            commands_epoch: Cell::new(0),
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
    /// of its conversation and the subagent state, as a plugin or feature
    /// switch or a program's declaration of a plugin asks
    /// (`crates/plugin-host/src/lib.rs`).
    pub async fn adopt_toolset(self: &Rc<Self>) -> Result<(), String> {
        self.bump_commands_epoch();
        let trees: Vec<_> = self.trees.borrow().values().cloned().collect();
        for tree in trees {
            tree.refresh_commands(self).await?;
        }
        Ok(())
    }

    /// Gives the live tree of the conversation `root`, if it has one, the
    /// product's prompt of it now, from each node's next request.
    pub async fn adopt_prompt(&self, root: &NodeId) -> Result<(), String> {
        // A tree that is opening read the prompt before the change; it is
        // live once the order is ours.
        let _turn = self.opening.acquire(root.clone()).await;
        if let Some(tree) = self.tree(root) {
            tree.adopt_prompt(self.deps.prompts.prompt(root).await?);
        }
        Ok(())
    }

    /// Re-evaluates commands on every live tree after the user's Subagents
    /// settings change.
    pub async fn adopt_subagents(self: &Rc<Self>) -> Result<(), String> {
        self.bump_commands_epoch();
        let trees: Vec<_> = self.trees.borrow().values().cloned().collect();
        for tree in trees {
            tree.refresh_commands(self).await?;
        }
        Ok(())
    }

    /// Re-evaluates commands on `root`'s live tree after its target, the
    /// plugins it names or the subagents one gives it change.
    pub async fn adopt_tree_commands(self: &Rc<Self>, root: &NodeId) -> Result<(), String> {
        self.bump_commands_epoch();
        let Some(tree) = self.tree(root) else {
            return Ok(());
        };
        tree.refresh_commands(self).await
    }

    /// The product's toolset now for the conversation `root`: the one a node
    /// holds of the product's current revision for it, else the product's,
    /// composed once and kept while a node holds it.
    async fn toolset(&self, root: &NodeId) -> Result<Toolset, String> {
        let revision = self.deps.toolsets.revision(root).await?;
        if let Some(held) = self.command_sets.toolset(&revision) {
            return Ok(held);
        }
        let composed = self.deps.toolsets.current(root).await?;
        Ok(self.command_sets.hold_toolset(composed))
    }

    /// Whether new subagents may be spawned in `root`'s conversation now.
    ///
    /// They may while its own cannot be used or read, such as those of a
    /// workflow file with a mistake in it or of a program that does not answer:
    /// the spawn then says why, where a command taken away could not, and the
    /// agents keep one set of commands while a device or a program is away.
    pub(crate) async fn spawning_allowed(&self, root: &NodeId) -> bool {
        let Ok(settings) = self.deps.subagents.current().await else {
            return false;
        };
        let Ok(profiles) = self.deps.subagents.conversation_profiles(root).await else {
            return true;
        };
        match profiles {
            jush_agent_tools::ConversationProfiles::Off => false,
            jush_agent_tools::ConversationProfiles::Unavailable { .. } => true,
            jush_agent_tools::ConversationProfiles::Settings => settings.enabled,
            jush_agent_tools::ConversationProfiles::Offered(offer) => {
                !offer.profiles.is_empty()
                    || (offer.with_settings
                        && settings.enabled
                        && settings.profiles.iter().any(|profile| profile.enabled))
            }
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

    /// The context limit of the conversation `root` changed: the live tree's
    /// entries say at once how full each agent is of the window in use now.
    /// A tree not live reads it at its next open.
    pub async fn context_limit_changed(&self, root: &NodeId) {
        if let Some(tree) = self.tree(root) {
            tree.refresh_context().await;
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
        let subagents = store.subagents().await?;
        let sides = store.sides().await?;
        let saved = store.saved_versions().await?.agents;
        let selections: Vec<ModelSelection> = subagents.iter().map(|stored| stored.model().clone()).collect();
        let models = self.deps.subagents.runs_on(&selections).await;
        let kept = self.deps.agents.kept(root).await;
        // A tree opened meanwhile answers instead, so the answer never
        // disagrees with an open made before it.
        if let Some(tree) = self.tree(root) {
            return Ok(tree.agents());
        }
        Ok(tree::stored_agents(
            root,
            subagents.into_iter().zip(models).collect(),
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
        let number = if node == root {
            Some(0)
        } else {
            let store = (self.deps.stores)(root);
            store
                .subagents()
                .await?
                .into_iter()
                .find(|stored| stored.record.id == *node)
                .map(|stored| stored.record.number)
        };
        let Some(number) = number else {
            return Ok(None);
        };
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
        let _turn = self.opening.acquire(root.clone()).await;
        let (tree, continuation) = self
            .live_or_open(root)
            .await
            .map_err(|error| RestoreError::Open(error.to_string()))?;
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
    /// child's next (`tree/setups.rs`).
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
                    tree.follow_later(root.clone(), Reach::Changed);
                }
                refused
            }
            None => Some(switch),
        };
        if let Some(switch) = refused {
            switch.discard().await;
        }
    }

    /// The user saved, deleted or renamed one of their subagent profiles:
    /// each live child of every open tree takes its setup as it is now
    /// (`tree/setups.rs`), and each open tree refreshes its commands in case
    /// what a plugin offers beside the user's gained or lost its only enabled
    /// profile.
    pub fn profiles_changed(self: &Rc<Self>) {
        self.bump_commands_epoch();
        let trees: Vec<_> = self.trees.borrow().values().cloned().collect();
        for tree in trees {
            tree.follow_later(tree.root().id().clone(), Reach::All);
            let server = self.clone();
            tokio::task::spawn_local(async move {
                if let Err(error) = tree.refresh_commands(&server).await {
                    tracing::error!(
                        event = "subagent_commands.profiles_refresh_failed",
                        conversation = %tree.root().id(),
                        %error,
                        "the open conversation could not refresh its subagent commands after a profile change"
                    );
                }
            });
        }
    }

    /// Moves the subagent `agent` of the conversation `root`'s open tree to
    /// `placement`, a directory checked on that device; the conversation and
    /// its other agents stay where they are.
    pub async fn move_agent(&self, root: &NodeId, agent: &NodeId, placement: Placement) -> Result<(), String> {
        let tree = self.tree(root).ok_or("the conversation's tree is not open")?;
        tree.move_child(agent, placement).await
    }

    /// Whether the agent `agent` of the conversation `root`'s open tree may
    /// move with `jush device move`: a subagent may, a side question may not.
    pub fn may_move_agent(&self, root: &NodeId, agent: &NodeId) -> Result<(), String> {
        let tree = self.tree(root).ok_or("the conversation's tree is not open")?;
        tree.may_move(agent).map(drop)
    }

    /// The agent of `root`'s open tree that [`Self::wake`] would deliver a
    /// message for `agent` to now (`Tree::wake_recipient`).
    pub async fn wake_recipient(&self, root: &NodeId, agent: &NodeId) -> Result<NodeId, String> {
        let tree = self.tree(root).ok_or("the conversation's tree is not open")?;
        tree.wake_recipient(agent).await
    }

    /// Gives `wake` to the agent `agent` of the conversation `root`'s open
    /// tree, which goes on when it ended by itself, or to the nearest live
    /// agent above it (`Tree::wake`). Answers the agent that took it once
    /// its session holds it durably; an error when no tree is open or that
    /// agent refused it.
    pub async fn wake(&self, root: &NodeId, agent: &NodeId, wake: Wake<'_>) -> Result<NodeId, String> {
        let tree = self.tree(root).ok_or("the conversation's tree is not open")?;
        tree.wake(agent, wake).await
    }

    /// Hands the subagent `node` of the conversation `root`, whose tree is
    /// open, the user's message `text` under `id`: a live subagent takes it as
    /// a steer, which starts a turn when it is idle, and an ended one goes on
    /// with it, as its parent's `jush agent send` makes it go on.
    /// One whose history or queue holds `id` took it already and takes
    /// nothing, so a message sent again after its answer was lost runs no
    /// second turn and resumes nothing. `attribution` names its labels and
    /// the assignment it continues when it opens a turn of its own.
    pub async fn message_subagent(
        &self,
        root: &NodeId,
        node: &NodeId,
        id: BlockId,
        text: String,
        attribution: Attribution,
    ) -> Result<(), SubagentMessageError> {
        let tree = self
            .tree(root)
            .ok_or_else(|| SubagentMessageError::Failed("the conversation's tree is not open".to_owned()))?;
        let failed = |error: StoreError| SubagentMessageError::Failed(error.to_string());
        // A side question is no node of the store, and the root has no parent.
        let record = tree
            .store()
            .node(node)
            .await
            .map_err(failed)?
            .ok_or(SubagentMessageError::NoSubagent)?;
        let parent = record.parent.ok_or(SubagentMessageError::MainAgent)?;
        // Before any start, which a closed parent refuses: a subagent that
        // took the message took it whatever its parent did since.
        if let Some(taken) = tree.take_message(node, &id, &text, attribution.clone()).await {
            return taken;
        }
        if &parent != root && !tree.is_live(&parent) {
            let number = tree
                .store()
                .node(&parent)
                .await
                .map_err(failed)?
                .map_or(0, |parent| parent.number);
            return Err(SubagentMessageError::Refused(format!(
                "subagent {number}, which started subagent {}, has ended, and only a running parent resumes its subagent; send subagent {number} a message first",
                record.number
            )));
        }
        let input = tree::StartInput::Message {
            id: node.clone(),
            number: record.number,
            message_id: id,
            text,
            attribution,
        };
        tree.start(&parent, input)
            .await
            .map(drop)
            .map_err(|error| SubagentMessageError::Refused(error.reason()))
    }

    /// The live node `node` of the conversation `root`: where the backend's
    /// command router dispatches a job's `rpc` calls (`Node::commands`). A
    /// job of a node that is not live has none.
    pub fn node(&self, root: &NodeId, node: &NodeId) -> Option<Rc<Node<H>>> {
        self.tree(root)?.node(node)
    }

    /// The commands of `node` in the conversation `root`: the live node's own
    /// when it is open, else the conversation's current toolset with the
    /// runtime groups for `can_spawn`, as a change watch of that agent runs
    /// with.
    pub async fn commands_for(
        self: &Rc<Self>,
        root: &NodeId,
        node: &NodeId,
        can_spawn: bool,
    ) -> Result<Rc<CommandSet>, String> {
        if let Some(live) = self.node(root, node) {
            return Ok(live.commands());
        }
        let toolset = self.toolset(root).await?;
        let spawning = self.spawning_allowed(root).await;
        let store = (self.deps.stores)(root);
        let role = if node == root {
            crate::node::NodeRole::Root
        } else if store
            .sides()
            .await
            .is_ok_and(|sides| sides.iter().any(|record| record.id == *node))
        {
            crate::node::NodeRole::Side
        } else {
            crate::node::NodeRole::Child
        };
        let has_subagents = if matches!(role, crate::node::NodeRole::Side)
            || (matches!(role, crate::node::NodeRole::Root) && !spawning)
        {
            store.subagents().await.is_ok_and(|stored| !stored.is_empty())
        } else {
            false
        };
        let subagents = commands::SubagentCapability::for_node(
            role,
            can_spawn,
            spawning,
            has_subagents,
        );
        self.runtime_commands(&toolset.commands, subagents)
            .map_err(|error| error.to_string())
    }

    /// A Fork's seed from the root `source` through its completed text or
    /// before its message `end` names.
    ///
    /// It is captured from the live session in one step when the conversation
    /// is open, else read from its committed checkpoint. The source keeps
    /// running either way.
    pub async fn prepare_fork(
        &self,
        source: &NodeId,
        end: ForkEnd<'_>,
    ) -> Result<ForkSeed, ForkError> {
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

    /// The `user` block of the message that started the turn `turn` of the
    /// main agent of the conversation `root`, where a Fork before that turn
    /// ends. A turn whose message waits in the queue has not started, and
    /// no message started a turn that continued after a command.
    ///
    /// A live session holds its newest blocks before they are stored, and
    /// the store the blocks before its window.
    pub async fn turn_message(&self, root: &NodeId, turn: &TurnId) -> Result<BlockId, ForkError> {
        let tree = self.tree(root);
        let live = tree.as_ref().map(|tree| tree.root().session());
        if let Some(block) = live.and_then(|session| session.turn_message(turn)) {
            return Ok(block);
        }
        let session = (self.deps.stores)(root).session_store(root);
        if let Some(at) = session.turn_position(turn).await.map_err(fork_store)? {
            let read = session.blocks(at..at + 1).await.map_err(fork_store)?;
            if let Some(Block::User(user)) = read.blocks.first() {
                return Ok(user.id.clone());
            }
        }
        let queue = match &live {
            Some(session) => session.queued_messages(),
            None => session.load().await.map_err(fork_store)?.map(|checkpoint| checkpoint.state.queue).unwrap_or_default(),
        };
        Err(ForkError::Target(if queue.iter().any(|message| &message.id == turn) {
            CutError::TurnNotStarted
        } else {
            CutError::NotTurnMessage
        }))
    }

    /// Asks the side question `side` of the conversation `root`, whose tree is
    /// open, about `of`.
    ///
    /// Its history is the root's through `of`'s block, captured from the live
    /// root in one step. The root goes on with whatever it does, and never
    /// learns of it. The same question again under its id asks nothing; answers
    /// whether this call asked it.
    pub async fn ask(
        &self,
        root: &NodeId,
        side: NodeId,
        of: SideOf,
        attribution: Attribution,
        media: HeldMedia,
    ) -> Result<bool, AskError> {
        self.tree(root).ok_or(AskError::NotOpen)?.ask(side, of, attribution, media).await
    }

    /// Sends the follow-up `content` to the side question `side` of the
    /// conversation `root`, whose tree is open, under the id `message` or a
    /// new one, with the labels and in the assignment `attribution` names,
    /// with the bytes of its media.
    pub async fn ask_more(
        &self,
        root: &NodeId,
        side: NodeId,
        message: Option<TurnId>,
        content: Vec<UserContentBlock>,
        attribution: Attribution,
        media: HeldMedia,
    ) -> Result<(), AskError> {
        self.tree(root).ok_or(AskError::NotOpen)?.ask_more(side, message, content, attribution, media).await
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

    /// Stores `seed` as the first checkpoint of the new root `destination`,
    /// in one create commit: a Fork's, or the history a conversation was
    /// created with (`crates/core/src/conversation/earlier_history.rs`).
    /// Opening the conversation assembles its runtime.
    ///
    /// A seed that is not idle, or holds waiting work or edit receipts, is
    /// refused.
    pub async fn initialize_root(
        &self,
        destination: &NodeId,
        seed: ForkSeed,
    ) -> Result<(), ForkError> {
        if !seed.checkpoint.state.is_fresh() {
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

    /// Appends `blocks` at `start`, the end of its transcript, to the root
    /// `destination` [`initialize_root`](Self::initialize_root) stored, its
    /// state then `state`: the next batch of the history a conversation was
    /// created with. No session holds the root, since no record publishes
    /// its conversation yet; a state that is not fresh is refused, as a
    /// seed's is.
    pub async fn extend_root(
        &self,
        destination: &NodeId,
        start: usize,
        blocks: Vec<Block>,
        state: CheckpointState,
    ) -> Result<(), ForkError> {
        if !state.is_fresh() {
            return Err(ForkError::InvalidSeed);
        }
        let block_count = start + blocks.len();
        let update = CheckpointUpdate {
            state,
            changed_blocks: (start..).zip(blocks).collect(),
            block_count,
            moved_from: Some(start),
            version: false,
        };
        (self.deps.stores)(destination)
            .session_store(destination)
            .save(update)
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

    /// Stops every live tree at once, then disposes each and waits for the
    /// evictions under way: no agent runs on while a close waits for another.
    pub async fn shutdown(&self) {
        let trees: Vec<Rc<Tree<H>>> = self.trees.borrow().values().cloned().collect();
        for tree in &trees {
            tree.stop();
        }
        let roots: Vec<NodeId> = self.trees.borrow().keys().cloned().collect();
        join_all(roots.iter().map(|root| self.close_tree(root))).await;
        self.evictions.close();
        self.evictions.wait().await;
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
            }
            live
        };
        if removed {
            (self.deps.status_changed)(root);
        }
    }

    /// Disposes a tree whose idle time ran out, unless it was attached again
    /// or became busy meanwhile.
    fn evict(self: &Rc<Self>, root: NodeId) {
        let server = self.clone();
        self.evictions.spawn_local(async move {
            let _turn = server.opening.acquire(root.clone()).await;
            let Some(tree) = server.tree(&root) else {
                return;
            };
            if tree.is_attached() || !tree.is_quiescent() {
                return;
            }
            server.dispose_tree(&root, &tree).await;
        });
    }
}
