//! The core: everything Jush does for one principal's agents, on one
//! thread. The server runs one core per user; a program's process runs the
//! cores the program opens.
//!
//! A core holds:
//!
//! - the conversations as the agent sees them, their agent trees, idle
//!   watches, forks and lanes;
//! - the devices: the runners connected to it, with their jobs, files,
//!   transfers and pipes;
//! - the plugin host and the product port its plugins ask;
//! - the provider entries, their accounts, model catalogs and media;
//! - the usage ledger and the search index.
//!
//! ```text
//! whoever starts the core: the server, or a program
//!      |  Core::start(user, store, services, starter, extensions)
//!      |  calls on the core's thread       owned data in and out
//!      v
//! Core ---- Starter ------> what only its starter does: starting and
//!   |                       stopping devices, shares, what its plugins ask
//!   |  CoreServices         shared by every core of the process: the
//!   |                       vault, model catalogs, rotation, plugins
//!   v
//! runners, providers, the core store and the conversation stores
//! ```
//!
//! What a core cannot do itself it asks its starter (`Starter`), and what
//! the starter keeps in it for its own work it finds in the core's
//! extensions (`Extensions`). The core never reaches past them.
//!
//! What a product keeps about its conversations, such as their titles, the
//! list they stand in and which are archived, is whoever starts the core's:
//! the core knows a conversation by its id, where it works and what it does.
//!
//! A user's conversations, devices and attachments belong to that user alone
//! in both instance modes. An administrator's role gives no access to
//! another user's conversations or files. Account administration and the shared
//! instance's usage report are the only records the role reaches.
//!
//! # No locks in admission logic
//!
//! A core runs on one thread, so nothing else runs between two of its awaits
//! and admission logic needs no locks: a check and the state change it guards
//! happen with no await between them.
//!
//! A new transfer, for example, checks that the conversation's transfers are not
//! being closed and registers itself in the same synchronous step, so a switch
//! that closes transfers cannot miss it. Such a section carries a comment at the
//! site and a test that interleaves a competitor at that point; an await added
//! inside it reopens the race.
//!
//! # Crossing the boundary
//!
//! The boundary is crossed per request, socket, stream admission or change
//! mark, never per tool call. What crosses is owned data: `Send` pipe ends,
//! leases and marks.
//!
//! - A transfer or user stream returns a lease with its pipe ends. Whoever
//!   asked copies bytes while it holds the lease, and dropping it releases
//!   the admission in the core, which can also end the lease itself, for
//!   example when the conversation is released.
//! - A change a page shows crosses as a mark in the registry of open
//!   synchronization channels, from whoever committed it. The mark adds the part
//!   to each of the user's channels and wakes their tasks to read it in the
//!   core.
//!
//! # Cancellation
//!
//! A call into a core always runs to completion. When the requester leaves,
//! its token is cancelled and only waits observe it, such as the wait for the
//! file gate or for a device to start, never a step after a commit: a target
//! switch that has won its storage write still restarts the conversation's idle
//! watch even if the page disconnected.
//!
//! Transitions such as a switch and a release run as spawned core tasks once
//! they hold the conversation.
//!
//! # Threading
//!
//! Core code uses `Rc`, `RefCell` and local futures, and the traits it calls
//! through (`Device`, `ShellEnvironment`, `RpcHandler`, `ProviderRuntime`) have no
//! `Send` bound; the shared services are `Send + Sync`. Code on another
//! thread reaches a core through `Cores`.
//!
//! # Components
//!
//! Each component owns its state and `Core` combines them, so no component
//! holds a reference back to another. The components are the libraries
//! beneath, which cannot see `Core`.
//!
//! A component whose operations need another's state, such as device access,
//! whose operations hold the user's conversations, defines the narrow trait of
//! what it needs (`DeviceCore`) and writes its operations as methods of `dyn
//! DeviceCore`. This crate implements each such trait for `Core`; whoever starts
//! the core defines its own over the core's public methods.
//!
//! Its own behavior is `impl Core` blocks, one per module. The crate serves no
//! HTTP.

mod accounts;
mod adoption;
pub mod control;
pub mod model_scope;
pub mod builtins;
pub mod conversation;
pub mod cores;
mod verbs;
mod waits;
pub mod device_requests;
pub mod extensions;
pub mod holds;
mod device;
pub mod lane;
pub mod lifecycle;
pub mod media;
pub(crate) mod media_jobs;
pub mod media_listings;
mod plugin_conversations;
mod plugins;
mod policy;
pub mod pool;
pub mod port_forwards;
pub mod provider_settings;
pub mod services;
pub mod settings;
pub mod start_passes;
pub mod starter;
pub mod storage;
mod realtime;
pub mod tuning;
pub mod uploads;
pub mod usage;
mod worktrees;

pub use self::adoption::{KeptJobs, PairedRunner};
pub use self::device::ReachedDevice;
pub use self::plugin_conversations::{DeliveryFailure, DeliveryReceipt};
pub use self::plugins::web_client;
pub use self::lane::{Lane, LaneClose, LaneEnd, LaneGone, LaneMessage, LaneReader};

use std::future::Future;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use jush_agent_server::AgentServer;
use jush_core_store::store::CoreStore;
use jush_plugin_host::UserPlugins;
use jush_runner_client::{ARRIVAL, CommandCatalog, Pipes};
use jush_core_devices::devices::Devices;
use jush_core_devices::router::CommandRouter;
use jush_shared_gates::{KeyedSerialGate, SerialGate};
use jush_web_api_protocol::ids::{ConversationId, DeviceId, UserId};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::conversation::subscription_cli::{CliDevices, SubscriptionCli};
use crate::conversation::project_files::ProjectFiles;
use crate::conversation::rest::Rest;
use crate::conversation::restart_resume::RestartResumes;
use crate::conversation::failure_waits::FailureWaits;
use crate::conversation::idle_compaction::IdleCompactions;
use crate::conversation::search::SearchIndexer;
use crate::conversation::small_requests::SmallRequests;
use crate::conversation::titles::Titles;
use crate::conversation::{ConversationParts, CoreDevices};
use crate::lifecycle::collection::BlobCollection;
use crate::lifecycle::conversations::ConversationWatches;
use crate::extensions::Extensions;
use crate::services::CoreServices;
use crate::starter::Starter;
use jush_core_device_access::access::Conversations;
use jush_core_device_access::plugin_files::PluginInstalls;

/// One principal's core: everything Jush decides for that user's agents.
/// Its components arrive with the conversations and devices that need
/// them.
pub struct Core {
    user: UserId,
    /// The user's core store.
    store: CoreStore,
    /// The core itself, for the tasks its methods start.
    this: Weak<Core>,
    services: Arc<CoreServices>,
    /// What whoever runs the core gives it.
    starter: Rc<dyn Starter>,
    control: Rc<dyn control::Control>,
    /// The HTTP client of the core's thread, which the runtimes built here
    /// send with: hyper ties a pooled connection to the runtime that made it.
    http: reqwest::Client,
    /// The user's conversations, each with its file gate and transfers.
    conversations: Conversations,
    /// The user's devices, each with its runner connection.
    devices: Devices,
    /// The pipes of the user's devices.
    pipes: Pipes,
    /// Each agent node's commands, for the rpc calls of its jobs.
    commands: CommandRouter,
    /// The native command packages and artifact resolver of this core.
    catalog: CommandCatalog,
    /// Every task the core spawns, which its close waits for.
    tasks: TaskTracker,
    /// The pages' synchronization channels, which the core's close ends
    /// first, so none reads what the close changes.
    channels: TaskTracker,
    /// Cancelled when the core starts closing: it takes no new runner.
    closing: CancellationToken,
    /// The user's conversation trees.
    agent: Rc<AgentServer<CoreDevices>>,
    /// The title requests of the side questions' cards.
    titles: Titles,
    /// What runs the small requests beside the user's conversations.
    small_requests: Rc<SmallRequests>,
    /// What keeps the user's search index in step with the conversations.
    search: SearchIndexer,
    /// What opens a conversation's tree: the conversation lanes being
    /// served and the restores of trees with no page attached. The close
    /// ends them before the agent shuts down, so no tree opens and no frame
    /// reaches one after.
    tree_openers: TaskTracker,
    job_openings: adoption::JobOpenings,
    /// The creations of conversations, a Fork's and one with a history among
    /// them, one at a time per id in lowercase: each lasts until the plugins
    /// took the conversation or it is taken back.
    creations: KeyedSerialGate<String>,
    /// The forks and deletions of the user's conversations, one at a time:
    /// a fork holds it from reading its source until its plugins learn of
    /// it, and a deletion from its records' end until its plugins learn of
    /// that, so a plugin never removes what a fork of the deleted
    /// conversation keeps.
    lifecycle: SerialGate,
    /// Each conversation's idle watch.
    idle_watches: ConversationWatches,
    /// The collections of the user's blob namespace.
    blob_collection: BlobCollection,
    /// The user's work of the subscriptions' CLIs on the devices the core
    /// holds.
    subscription_cli: SubscriptionCli,
    /// An instance of every plugin for the user.
    plugins: UserPlugins,
    /// What the core remembers of its devices' plugin directories.
    plugin_installs: PluginInstalls,
    /// The project files its conversations use, kept current by the
    /// runner's file watch.
    project_files: ProjectFiles,
    /// What the user's runners announced of their forwards, and the peers
    /// introduced between two of them.
    forwards: port_forwards::ForwardsHeld,
    /// What the user's runners were told of the directories the starter
    /// follows, and what they reported of their worktrees.
    worktrees: worktrees::WorktreesHeld,
    /// The commands the user's plugins run where agents work.
    plugin_commands: plugin_conversations::PluginCommands,
    /// The conversations being deleted, whose work stops for it.
    deleting: std::cell::RefCell<std::collections::HashSet<ConversationId>>,
    /// The root failures waiting for their providers to take requests again.
    failure_waits: FailureWaits,
    /// The conversations whose turn a restart interrupted that it resumes.
    restart_resumes: RestartResumes,
    idle_compactions: IdleCompactions,
    /// The turns a message asked for that its conversations' trees work on,
    /// whose ends are told.
    pub(crate) rest: Rest,
    /// What whoever started the core keeps in it.
    extensions: Extensions,
    /// The media jobs the user's calls asked for, while they run.
    media_jobs: media_jobs::MediaJobs,
    /// One gate per device, which orders its runner's reconnection, its
    /// replacement and its removal.
    device_gates: KeyedSerialGate<DeviceId>,
}

impl Core {
    /// What this core holds now.
    pub fn census(&self) -> Census {
        let mut census = Census {
            cores: 1,
            conversation_slots: u64::try_from(self.conversations.slot_count()).unwrap_or(u64::MAX),
            runners_online: u64::try_from(self.devices.links().len()).unwrap_or(u64::MAX),
            ..Census::default()
        };
        for root in self.agent.live_roots() {
            let Some(tree) = self.agent.tree(&root) else {
                continue;
            };
            census.live_trees += 1;
            for node in tree.nodes() {
                census.live_sessions += 1;
                let held = node.session().with_window(|log| log.blocks().len());
                census.held_blocks += u64::try_from(held).unwrap_or(u64::MAX);
            }
            census.running_turns += u64::from(tree.works());
            census.trees_running_commands += u64::from(tree.runs_commands());
        }
        census
    }

    /// Starts the core of `user` over `store`: the starter `starter_of`
    /// makes for it, and what the starter keeps in it. The core follows its
    /// changes and jobs until it closes.
    pub fn start(
        user: UserId,
        store: CoreStore,
        services: Arc<CoreServices>,
        starter_of: impl FnOnce(Weak<Core>) -> Rc<dyn Starter>,
        extensions: Extensions,
        http: reqwest::Client,
        web: reqwest::Client,
    ) -> Rc<Self> {
        let core = Rc::new_cyclic(|core| {
            Core::new(core.clone(), user, store, services, starter_of(core.clone()), extensions, http, web)
        });
        core.control.started();
        // The search index follows the user's changes from the start until
        // the core closes.
        core.tasks.spawn_local(core.clone().follow_for_search());
        core.tasks.spawn_local(core.clone().follow_search_resets());
        // So does the pages' news of what a call cost.
        core.tasks.spawn_local(core.clone().follow_usage());
        core.tasks.spawn_local(core.clone().follow_failure_waits());
        // So do the processes prepared ahead, the changes of
        // the accounts they were started with.
        let changes = core.services.vault.account_changes();
        core
            .tasks
            .spawn_local(core.clone().follow_account_changes(changes));
        // And the account each open conversation's next
        // request takes under its entry's rotation.
        let changes = core.services.provider_registry.rotation().changes();
        core
            .tasks
            .spawn_local(core.clone().follow_rotation_changes(changes));
        // Whoever runs the core gives it what it keeps for it.
        let started = core.clone();
        core.tasks.spawn_local(async move { started.starter().opened().await });
        // And the plugins that do work of their own while the
        // core runs, which its close stops.
        let opened = core.clone();
        core.tasks.spawn_local(async move {
            opened.plugins().opened(opened.closing.clone()).await;
        });
        // And the media jobs an earlier start kept, which
        // end whether or not their calls come back.
        core
            .tasks
            .spawn_local(core.clone().follow_media_jobs());
        core
    }

    /// The core of `user`, whose agent server reaches it through `core`.
    fn new(
        core: Weak<Core>,
        user: UserId,
        store: CoreStore,
        services: Arc<CoreServices>,
        starter: Rc<dyn Starter>,
        extensions: Extensions,
        http: reqwest::Client,
        web: reqwest::Client,
    ) -> Self {
        let plugins = UserPlugins::new(
            services.plugins.clone(),
            user.clone(),
            Rc::new(plugins::CorePort {
                core: core.clone(),
                services: services.clone(),
                key: store.key().clone(),
                web,
            }),
            Rc::new(store.clone()),
            Rc::new(services.sync.of(&user)),
        );
        let catalog = services.packages.catalog();
        let control = starter.control();
        let ConversationParts { agent, titles, small_requests } = conversation::conversation_parts(
            core.clone(),
            control.clone(),
            user.clone(),
            store.clone(),
            services.clone(),
            catalog.clone(),
            http.clone(),
        );
        let devices = Devices::new(
            user.clone(),
            services.returning.clone(),
            services.runners.returning,
            services.sync.of(&user),
        );
        let project_files = ProjectFiles::new(&core);
        let conversations = Conversations::new(services.lifecycle.idle_window);
        Self {
            search: SearchIndexer::new(&services, &user),
            user,
            store,
            this: core,
            services,
            starter,
            control,
            http,
            conversations,
            devices,
            pipes: Pipes::new(ARRIVAL),
            commands: CommandRouter::default(),
            catalog,
            tasks: TaskTracker::new(),
            channels: TaskTracker::new(),
            closing: CancellationToken::new(),
            agent,
            titles,
            small_requests,
            tree_openers: TaskTracker::new(),
            job_openings: adoption::JobOpenings::default(),
            creations: KeyedSerialGate::new(),
            lifecycle: SerialGate::new(),
            idle_watches: ConversationWatches::default(),
            blob_collection: BlobCollection::default(),
            subscription_cli: SubscriptionCli::default(),
            plugins,
            plugin_installs: PluginInstalls::default(),
            project_files,
            forwards: port_forwards::ForwardsHeld::default(),
            worktrees: worktrees::WorktreesHeld::default(),
            plugin_commands: plugin_conversations::PluginCommands::default(),
            deleting: std::cell::RefCell::default(),
            failure_waits: FailureWaits::default(),
            restart_resumes: RestartResumes::default(),
            idle_compactions: IdleCompactions::default(),
            rest: Rest::default(),
            extensions,
            media_jobs: media_jobs::MediaJobs::default(),
            device_gates: KeyedSerialGate::new(),
        }
    }

    /// The user's plugins.
    pub fn plugins(&self) -> &UserPlugins {
        &self.plugins
    }

    /// The core, for a task that outlives the call that starts it. A
    /// method of the core runs while its caller holds it.
    pub fn this(&self) -> Rc<Core> {
        self.this
            .upgrade()
            .expect("a core's method runs while the core lives")
    }

    pub(crate) fn subscription_cli(&self) -> &SubscriptionCli {
        &self.subscription_cli
    }

    pub(crate) fn failure_waits(&self) -> &FailureWaits {
        &self.failure_waits
    }

    pub(crate) fn restart_resumes(&self) -> &RestartResumes {
        &self.restart_resumes
    }

    pub(crate) fn idle_compactions(&self) -> &IdleCompactions {
        &self.idle_compactions
    }

    pub(crate) fn idle_watches(&self) -> &ConversationWatches {
        &self.idle_watches
    }

    pub(crate) fn blob_collection(&self) -> &BlobCollection {
        &self.blob_collection
    }

    pub fn user(&self) -> &UserId {
        &self.user
    }

    pub fn services(&self) -> &CoreServices {
        &self.services
    }

    /// What whoever runs the core gives it.
    pub fn starter(&self) -> &dyn Starter {
        self.starter.as_ref()
    }

    pub fn control(&self) -> &Rc<dyn control::Control> { &self.control }

    /// Count opening work before its first wait, never after close has
    /// started waiting for the last opener.
    pub fn use_trees(&self) -> Option<tokio_util::task::task_tracker::TaskTrackerToken> {
        (!self.is_closing()).then(|| self.tree_openers.token())
    }

    /// The user's core store.
    pub fn store(&self) -> &CoreStore {
        &self.store
    }

    /// Marks `part` changed on the user's open channels.
    pub fn mark(&self, part: jush_core_sync::Part) {
        self.services().sync.mark(self.user(), part);
    }

    /// The value of type `T` whoever started the core keeps in it.
    pub fn extension<T: std::any::Any>(&self) -> Option<&T> {
        self.extensions.get()
    }

    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    pub fn conversations(&self) -> &Conversations {
        &self.conversations
    }

    pub fn devices(&self) -> &Devices {
        &self.devices
    }

    pub fn pipes(&self) -> &Pipes {
        &self.pipes
    }

    pub fn commands(&self) -> &CommandRouter {
        &self.commands
    }

    pub(crate) fn catalog(&self) -> &CommandCatalog {
        &self.catalog
    }

    pub fn tasks(&self) -> &TaskTracker {
        &self.tasks
    }

    /// The pages' synchronization channels: each holds a token while it
    /// lives.
    pub fn channels(&self) -> &TaskTracker {
        &self.channels
    }

    /// The devices accounts' CLIs run on, each through the core that holds
    /// it; none in a backend whose cores never started.
    pub(crate) fn cli_devices(&self) -> Option<CliDevices> {
        self.services().cli_devices.get()
    }

    /// Whether the core is closing and starts no new work.
    pub fn is_closing(&self) -> bool {
        self.closing.is_cancelled()
    }

    /// Resolves once the core starts closing.
    pub fn closed(&self) -> tokio_util::sync::WaitForCancellationFuture<'_> {
        self.closing.cancelled()
    }

    pub fn agent(&self) -> &Rc<AgentServer<CoreDevices>> {
        &self.agent
    }

    pub(crate) fn project_files(&self) -> &ProjectFiles {
        &self.project_files
    }

    pub(crate) fn titles(&self) -> &Titles {
        &self.titles
    }

    pub(crate) fn small_requests(&self) -> &SmallRequests {
        &self.small_requests
    }

    pub(crate) fn search_indexer(&self) -> &SearchIndexer {
        &self.search
    }

    pub fn tree_openers(&self) -> &TaskTracker {
        &self.tree_openers
    }

    pub fn creations(&self) -> &KeyedSerialGate<String> {
        &self.creations
    }

    pub(crate) fn lifecycle(&self) -> &SerialGate {
        &self.lifecycle
    }

    /// Ends the user's work in order.
    ///
    /// 1. The synchronization channels close.
    /// 2. The idle watches stop, and a retirement already running finishes.
    /// 3. Title requests are aborted.
    /// 4. The conversation lanes end, and so do the restores of trees with no
    ///    page attached.
    /// 5. Open file transfers and user streams end, and stay closed.
    /// 6. The agent turns are aborted, and the commands they watched run on.
    /// 7. The start or the stop of a device that is under way finishes, and a
    ///    running device keeps running.
    /// 8. The runner connections close, and then the pipes fail.
    ///
    /// Nothing on a device stops.
    ///
    /// The order has reasons:
    ///
    /// - The starter's work goes first, such as the pages' channels, so no page
    ///   is sent what the steps below change; a page reads the state again
    ///   from the next backend.
    /// - The lanes end before the agents, so no tree opens and no frame reaches a
    ///   tree after its shutdown.
    /// - A root's running turn is marked in `interrupted_turns` before it is
    ///   aborted, so the next start resumes it however far the shutdown got.
    /// - Transfers and user streams end before the devices' keeper closes, so
    ///   it can still save what a device holds.
    pub async fn close(&self) {
        self.closing.cancel();
        self.channels.close();
        closed("the channels ended", self.channels.wait()).await;
        closed("the starter's work ended", self.starter.closing()).await;
        self.services.sync.forget(self.user());
        self.stop_idle_watches();
        self.failure_waits.clear();
        self.idle_compactions.clear();
        let keeper = self.starter.keeper();
        if let Some(keeper) = &keeper {
            keeper.stop();
        }
        self.titles.abort_all();
        self.tree_openers.close();
        closed("the tree openings ended", self.tree_openers.wait()).await;
        let _transfers_closed = closed("the transfers ended", self.conversations.end_transfers()).await;
        closed("the running roots were marked", self.mark_working_trees()).await;
        closed("the agents were disposed", self.agent.shutdown()).await;
        self.conversations.finish_checkpoints();
        if let Some(keeper) = &keeper {
            closed("the starts and stops of devices ended", keeper.close()).await;
        }
        closed("the devices were shut down", self.devices.shut_down(&self.store)).await;
        self.tasks.close();
        closed("the tasks ended", self.tasks.wait()).await;
        closed("the pipes closed", self.pipes.close()).await;
    }
}

/// Awaits `step` of a core's close and logs how long it took, so the journal
/// of a close that hangs names the step after the last it logged.
async fn closed<T>(step: &'static str, work: impl Future<Output = T>) -> T {
    let started = std::time::Instant::now();
    let output = work.await;
    tracing::info!(event = "core_close.step_ended", step, ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX), "a step of the core's close ended");
    output
}

/// What the cores hold now, as the backend's resource sample and its stopping
/// line count it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Census {
    /// The users with a core.
    pub cores: u64,
    /// The conversation trees live in memory.
    pub live_trees: u64,
    /// The agent sessions of those trees, the roots' and their children's.
    pub live_sessions: u64,
    /// Transcript blocks in those sessions' windows, not their full paths.
    pub held_blocks: u64,
    /// Conversation slots retained by device access, in use or cached.
    pub conversation_slots: u64,
    /// The trees that work: a turn runs or waits to run, or a child is live.
    pub running_turns: u64,
    /// The trees with a command running.
    pub trees_running_commands: u64,
    /// The runners connected.
    pub runners_online: u64,
}

impl std::ops::AddAssign for Census {
    fn add_assign(&mut self, other: Self) {
        self.cores += other.cores;
        self.live_trees += other.live_trees;
        self.live_sessions += other.live_sessions;
        self.held_blocks += other.held_blocks;
        self.conversation_slots += other.conversation_slots;
        self.running_turns += other.running_turns;
        self.trees_running_commands += other.trees_running_commands;
        self.runners_online += other.runners_online;
    }
}
