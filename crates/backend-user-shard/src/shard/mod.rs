//! Shard threads and calls into a user's shard. A shard thread is a single-threaded `LocalRuntime`
//! hosting the shards of every user pinned to it; a stable hash of the user id pins each user to
//! one thread. The edge reaches a user's shard with `shards.of(user).call(..)`: the closure is
//! `Send`, the future it starts runs on the shard and need not be, and the answer is `Send`.
//!
//! The pool is Jush's own small set of `LocalRuntime` threads fed by a job
//! channel. tokio-util's `LocalPoolHandle` is not used: it gives each worker a
//! runtime of its own, which a test's paused clock cannot reach.

mod accounts;
mod adoption;
pub(crate) mod agent_profiles;
pub(crate) mod credential_commands;
pub(crate) mod notify_commands;
pub mod credentials;
pub mod cloud;
pub mod instructions;
mod device;
pub mod lane;
mod credential_requests;
pub(crate) mod media;
pub mod media_listings;
pub(crate) mod media_jobs;
pub mod lent_media;
pub(crate) mod provider_commands;

pub use self::adoption::{EPHEMERAL_OFFLINE_GRACE, KeptJobs, start_ephemeral_expiry};
pub use self::media_jobs::start_media_followers;
mod plugins;

pub mod device_requests;
mod policy;
pub mod port_forwards;
pub(crate) mod publication_commands;
pub mod publications;
mod realtime;
pub mod storage;
pub mod subagents;
mod worktrees;
pub mod workspaces;

pub(crate) use self::lane::{Lane, LaneClose, LaneEnd, LaneGone, LaneMessage, LaneReader};

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::num::NonZeroUsize;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use jush_agent_server::AgentServer;
use jush_backend_cloud::machine::Cloud;
use jush_plugin_host::UserPlugins;
use jush_runner_client::{ARRIVAL, CommandCatalog, Pipes};
use jush_backend_runners::devices::Devices;
use jush_backend_runners::router::CommandRouter;
use jush_shared_gates::{KeyedSerialGate, SerialGate};
use jush_web_api_protocol::ids::{DeviceId, UserId};
use futures_util::future::LocalBoxFuture;
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use tokio_util::task::{TaskTracker, task_tracker::TaskTrackerToken};
use tracing::Instrument as _;

use crate::conversation::subscription_cli::{SubscriptionCli, SubscriptionsMachine};
use crate::conversation::project_files::ProjectFiles;
use crate::conversation::notifications::Notifications;
use crate::conversation::restart_resume::RestartResumes;
use crate::conversation::failure_waits::FailureWaits;
use crate::conversation::idle_compaction::IdleCompactions;
use crate::conversation::search::SearchIndexer;
use crate::conversation::suggested_replies::SuggestedReplies;
use crate::conversation::titles::Titles;
use crate::conversation::{self, ConversationParts, ShardDevices};
use crate::lifecycle::collection::BlobCollection;
use crate::lifecycle::conversations::ConversationWatches;
use crate::services::Services;
use jush_backend_device_access::access::Conversations;
use jush_backend_device_access::plugin_files::PluginInstalls;

/// Where the shards run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShardPlacement {
    /// This many shard threads, each a `LocalRuntime` of its own.
    Threads(NonZeroUsize),
    /// On the runtime that starts the backend, which must then be a
    /// `LocalRuntime`: a test's paused clock reaches the shards.
    Inline,
}

/// Calls waiting for a shard thread before its callers wait to send more.
///
/// Bounded so a shard thread that falls behind makes its callers wait instead
/// of growing the queue without end.
const QUEUE: usize = 256;

/// One user's shard: everything the backend decides for that user. Its
/// components arrive with the conversations, devices and Cloud that need
/// them.
pub struct Shard {
    user: UserId,
    /// The shard itself, for the tasks its methods start.
    this: Weak<Shard>,
    services: Arc<Services>,
    /// The HTTP client of the shard's thread, which the runtimes built here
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
    /// The native command packages and artifact resolver of this shard.
    catalog: CommandCatalog,
    /// Every task the shard spawns, which its close waits for.
    tasks: TaskTracker,
    /// Cancelled when the shard starts closing: it takes no new runner.
    closing: CancellationToken,
    /// The user's conversation trees.
    agent: Rc<AgentServer<ShardDevices>>,
    /// The title requests of the user's conversations.
    titles: Titles,
    /// The suggested replies of the user's conversations.
    suggested_replies: SuggestedReplies,
    /// What keeps the user's search index in step with the conversations.
    search: SearchIndexer,
    /// Operations that span more than opening a tree: a lane, a first
    /// send, or taking up work after a restart. Drain them while they can
    /// still open the trees they need.
    tree_users: TaskTracker,
    /// The pages' synchronization channels being served, which the close
    /// ends first, so no page is sent what the steps after it change.
    sync_channels: TaskTracker,
    /// Hold the list through reading, sending, and removing a saved
    /// message. Different conversations can show the same project list.
    pub(crate) saved_lists: KeyedSerialGate<String>,
    /// Fork requests, one at a time per destination id in lowercase.
    forks: KeyedSerialGate<String>,
    /// The forks and deletions of the user's conversations, one at a time:
    /// a fork holds it from reading its source until its plugins learn of
    /// it, and a deletion from its records' end until its plugins learn of
    /// that, so a plugin never removes what a fork of the deleted
    /// conversation keeps.
    lifecycle: SerialGate,
    /// Workspace deletions, one at a time, so two cannot each find another
    /// workspace left and delete the last's conversations.
    workspace_deletions: SerialGate,
    /// The user's Cloud machine.
    cloud: Cloud,
    /// Each conversation's idle watch.
    idle_watches: ConversationWatches,
    /// The collections of the user's blob namespace.
    blob_collection: BlobCollection,
    /// The user's work of the subscriptions' CLIs, which runs on the
    /// Subscriptions machine.
    subscription_cli: SubscriptionCli,
    /// An instance of every plugin for the user.
    plugins: UserPlugins,
    /// What the shard remembers of its devices' plugin directories.
    plugin_installs: PluginInstalls,
    /// How many times each conversation's credential requests changed
    /// since the shard started.
    credential_request_revisions: jush_backend_page_sync::Revisions,
    /// The project files its conversations use, kept current by the
    /// runner's file watch.
    project_files: ProjectFiles,
    /// The commands that wait for the answers to their credential requests.
    credential_waits: jush_backend_credential_requests::Waits,
    /// What rearms the expiry of the user's credentials.
    credential_expiry: credentials::CredentialExpiry,
    /// What the user's runners announced of their forwards, and the peers
    /// introduced between two of them.
    forwards: port_forwards::ForwardsHeld,
    /// What the user's runners were told of their projects, and the store of
    /// what they reported of their worktrees.
    worktrees: worktrees::WorktreesHeld,
    /// The user's schedules' scheduler, change watches and URL calls.
    schedules: crate::schedules::Schedules,
    /// The conversations whose failed turn waits for its vendor.
    failure_waits: FailureWaits,
    /// The conversations whose turn a restart interrupted that it resumes.
    restart_resumes: RestartResumes,
    /// Runtime state for independent subagent conversations.
    subagents: crate::conversation::agents::SubagentRuntime,
    profile_updates: subagents::ProfileUpdates,
    idle_compactions: IdleCompactions,
    /// The turns its conversations' trees work on, and the agents' own
    /// notifications, for the user's push notifications.
    pub(crate) notifications: Notifications,
    pub(crate) rest: crate::conversation::rest::Rest,
    pub(crate) delegation: crate::conversation::delegation::State,
    /// The messages ACP clients sent, whose turns' ends they show.
    pub(crate) shown_turns: crate::acp::ShownTurns,
    /// The videos' jobs borrowers of the user's lent entries asked for.
    lent_jobs: lent_media::LentJobs,
    /// The media jobs the user's calls asked for, while they run.
    media_jobs: media_jobs::MediaJobs,
    /// Pending auto-revocation timers for offline ephemeral paired devices.
    ephemeral_expiry: adoption::EphemeralExpiry,
    job_openings: adoption::JobOpenings,
    /// Per-device lifecycle serialization across runner reconnect, in-place
    /// replacement, revocation, and ephemeral auto-revocation.
    device_gates: KeyedSerialGate<DeviceId>,
}

impl Shard {
    /// What this shard holds now.
    fn census(&self) -> Census {
        let mut census = Census {
            shards: 1,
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

    /// The shard of `user`, whose agent server reaches it through `shard`.
    fn new(
        shard: Weak<Shard>,
        user: UserId,
        services: Arc<Services>,
        http: reqwest::Client,
        web: reqwest::Client,
    ) -> Self {
        let plugins = UserPlugins::new(
            services.plugins.clone(),
            user.clone(),
            Rc::new(plugins::ShardPort {
                shard: shard.clone(),
                services: services.clone(),
                web,
            }),
            Rc::new(services.control.clone()),
            Rc::new(services.sync.of(&user)),
        );
        let catalog = services.native.catalog(&services.public_url);
        let ConversationParts { agent, titles, suggested_replies } = conversation::conversation_parts(
            shard.clone(),
            user.clone(),
            services.clone(),
            catalog.clone(),
            http.clone(),
        );
        let devices = Devices::new(
            services.returning.clone(),
            services.runners.returning,
            services.sync.of(&user),
        );
        let project_files = ProjectFiles::new(&shard);
        Self {
            search: SearchIndexer::new(&services, &user),
            user,
            this: shard,
            conversations: Conversations::new(services.lifecycle.idle_window),
            services,
            http,
            saved_lists: KeyedSerialGate::new(),
            devices,
            pipes: Pipes::new(ARRIVAL),
            commands: CommandRouter::default(),
            catalog,
            tasks: TaskTracker::new(),
            closing: CancellationToken::new(),
            agent,
            titles,
            suggested_replies,
            tree_users: TaskTracker::new(),
            sync_channels: TaskTracker::new(),
            forks: KeyedSerialGate::new(),
            lifecycle: SerialGate::new(),
            workspace_deletions: SerialGate::new(),
            cloud: Cloud::default(),
            idle_watches: ConversationWatches::default(),
            blob_collection: BlobCollection::default(),
            subscription_cli: SubscriptionCli::default(),
            plugins,
            plugin_installs: PluginInstalls::default(),
            credential_request_revisions: jush_backend_page_sync::Revisions::default(),
            project_files,
            credential_waits: jush_backend_credential_requests::Waits::default(),
            credential_expiry: credentials::CredentialExpiry::default(),
            forwards: port_forwards::ForwardsHeld::default(),
            worktrees: worktrees::WorktreesHeld::default(),
            schedules: crate::schedules::Schedules::default(),
            failure_waits: FailureWaits::default(),
            restart_resumes: RestartResumes::default(),
            subagents: crate::conversation::agents::SubagentRuntime::default(),
            profile_updates: subagents::ProfileUpdates::default(),
            idle_compactions: IdleCompactions::default(),
            notifications: Notifications::default(),
            rest: Default::default(),
            delegation: Default::default(),
            shown_turns: crate::acp::ShownTurns::default(),
            lent_jobs: lent_media::LentJobs::default(),
            media_jobs: media_jobs::MediaJobs::default(),
            ephemeral_expiry: adoption::EphemeralExpiry::default(),
            job_openings: adoption::JobOpenings::default(),
            device_gates: KeyedSerialGate::new(),
        }
    }

    /// The user's plugins.
    pub fn plugins(&self) -> &UserPlugins {
        &self.plugins
    }

    /// The shard, for a task that outlives the call that starts it. A
    /// method of the shard runs while its caller holds it.
    pub fn this(&self) -> Rc<Shard> {
        self.this
            .upgrade()
            .expect("a shard's method runs while the shard lives")
    }

    pub(crate) fn subscription_cli(&self) -> &SubscriptionCli {
        &self.subscription_cli
    }

    pub(crate) fn schedules(&self) -> &crate::schedules::Schedules {
        &self.schedules
    }

    pub(crate) fn failure_waits(&self) -> &FailureWaits {
        &self.failure_waits
    }

    pub(crate) fn restart_resumes(&self) -> &RestartResumes {
        &self.restart_resumes
    }

    pub(crate) fn subagents(&self) -> &crate::conversation::agents::SubagentRuntime {
        &self.subagents
    }

    pub(crate) fn idle_compactions(&self) -> &IdleCompactions {
        &self.idle_compactions
    }

    pub(crate) fn ephemeral_expiry(&self) -> &adoption::EphemeralExpiry {
        &self.ephemeral_expiry
    }

    pub(crate) fn device_gates(&self) -> &KeyedSerialGate<DeviceId> {
        &self.device_gates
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

    pub fn services(&self) -> &Services {
        &self.services
    }

    /// The services, for work the shard builds that keeps them.
    pub(crate) fn shared_services(&self) -> Arc<Services> {
        self.services.clone()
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

    /// The Subscriptions machine, through the master's shard; none in a
    /// backend whose shards never started.
    pub(crate) fn subscriptions_machine(&self) -> Option<SubscriptionsMachine> {
        self.services().subscriptions_machine.get()
    }

    /// Whether the shard is closing and starts no new work.
    pub(crate) fn is_closing(&self) -> bool {
        self.closing.is_cancelled()
    }

    /// Resolves once the shard starts closing.
    pub fn closed(&self) -> tokio_util::sync::WaitForCancellationFuture<'_> {
        self.closing.cancelled()
    }

    pub(crate) fn agent(&self) -> &Rc<AgentServer<ShardDevices>> {
        &self.agent
    }

    pub(crate) fn project_files(&self) -> &ProjectFiles {
        &self.project_files
    }

    pub(crate) fn titles(&self) -> &Titles {
        &self.titles
    }

    pub(crate) fn suggested_replies(&self) -> &SuggestedReplies {
        &self.suggested_replies
    }

    pub(crate) fn search_indexer(&self) -> &SearchIndexer {
        &self.search
    }

    /// Checking and registering are one step on the shard thread. A
    /// tracker alone would still accept a token after its wait returned.
    pub(crate) fn use_trees(&self) -> Option<TaskTrackerToken> {
        (!self.is_closing()).then(|| self.tree_users.token())
    }

    pub(crate) fn sync_channels(&self) -> &TaskTracker {
        &self.sync_channels
    }

    pub fn forks(&self) -> &KeyedSerialGate<String> {
        &self.forks
    }

    pub(crate) fn lifecycle(&self) -> &SerialGate {
        &self.lifecycle
    }

    pub(crate) fn workspace_deletions(&self) -> &SerialGate {
        &self.workspace_deletions
    }

    /// Ends the user's work in order.
    ///
    /// 1. The synchronization channels close.
    /// 2. The idle watches stop, and a retirement already running finishes.
    /// 3. Title requests are aborted.
    /// 4. The conversation lanes and admitted sends end. Then the agent
    ///    server finishes opening trees, including those without a page.
    /// 5. Open file transfers and user streams end, and stay closed.
    /// 6. The agent turns are aborted, and the commands they watched run on.
    /// 7. A reset or transition of the Cloud finishes, and a running Cloud keeps
    ///    running.
    /// 8. The runner connections close, and then the pipes fail.
    ///
    /// Nothing on a device stops.
    ///
    /// The order has reasons:
    ///
    /// - The channels go first, so no page is sent what the steps below change; a
    ///   page reads the state again from the next backend.
    /// - The lanes end before the agents, so no tree opens and no frame reaches a
    ///   tree after its shutdown.
    /// - A root's running turn, or a resting root's working subagents, are
    ///   marked in `interrupted_turns` before they are aborted, so the next
    ///   start resumes them however far the shutdown got.
    /// - Transfers and user streams end before the Cloud stops, so the Cloud can
    ///   still save.
    async fn close(&self) {
        self.closing.cancel();
        self.sync_channels.close();
        closed("the sync channels ended", self.sync_channels.wait()).await;
        self.services.sync.forget(self.user());
        self.stop_idle_watches();
        self.failure_waits.clear();
        self.idle_compactions.clear();
        self.ephemeral_expiry.clear();
        self.cloud.stop();
        self.titles.close();
        self.suggested_replies.abort_all();
        closed("the tree openings ended", async {
            self.tree_users.close();
            self.tree_users.wait().await;
            self.agent.close_openings().await;
        }).await;
        let _transfers_closed = closed("the transfers ended", self.conversations.end_transfers()).await;
        closed("the working trees were marked", self.mark_working_trees()).await;
        closed("the agents were disposed", self.agent.shutdown()).await;
        self.conversations.finish_checkpoints();
        closed("the Cloud closed", self.cloud_shard().close_cloud()).await;
        closed("the devices were shut down", self.devices.shut_down(&self.services.control)).await;
        self.tasks.close();
        closed("the tasks ended", self.tasks.wait()).await;
        closed("the pipes closed", self.pipes.close()).await;
    }
}

/// Awaits `step` of a shard's close and logs how long it took, so the journal
/// of a close that hangs names the step after the last it logged.
async fn closed<T>(step: &'static str, work: impl Future<Output = T>) -> T {
    let started = std::time::Instant::now();
    let output = work.await;
    tracing::info!(event = "shard_close.step_ended", step, ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX), "a step of the shard's close ended");
    output
}

/// What the shards hold now, as the backend's resource sample and its stopping
/// line count it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Census {
    /// The users with a shard.
    pub shards: u64,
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
        self.shards += other.shards;
        self.live_trees += other.live_trees;
        self.live_sessions += other.live_sessions;
        self.held_blocks += other.held_blocks;
        self.conversation_slots += other.conversation_slots;
        self.running_turns += other.running_turns;
        self.trees_running_commands += other.trees_running_commands;
        self.runners_online += other.runners_online;
    }
}

/// Why a call produced no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ShardUnavailable {
    /// The backend is shutting down and starts no new work.
    #[error("the backend is shutting down")]
    Closing,
    /// The call panicked; its shard goes on serving.
    #[error("the shard call failed")]
    Failed,
}

/// The way into every user's shard. Cloning it is cheap.
#[derive(Clone)]
pub struct Shards {
    queues: Arc<[mpsc::Sender<Message>]>,
}

/// The way into one user's shard.
pub struct ShardRef<'a> {
    queue: &'a mpsc::Sender<Message>,
    user: &'a UserId,
}

impl Shards {
    pub fn of<'a>(&'a self, user: &'a UserId) -> ShardRef<'a> {
        let digest = Sha256::digest(user.as_str().as_bytes());
        let hash = u64::from_be_bytes(
            digest[..8]
                .try_into()
                .expect("a SHA-256 digest has 8 bytes"),
        );
        let count = u64::try_from(self.queues.len()).expect("the shard count fits u64");
        let index = usize::try_from(hash % count).expect("a shard index fits usize");
        ShardRef {
            queue: &self.queues[index],
            user,
        }
    }
}

impl Shards {
    /// What every shard holds now; a shard thread that has closed counts
    /// nothing.
    pub async fn census(&self) -> Census {
        let mut asked = Vec::new();
        for queue in self.queues.iter() {
            let (answer, answered) = oneshot::channel();
            if queue.send(Message::Census(answer)).await.is_ok() {
                asked.push(answered);
            }
        }
        let mut census = Census::default();
        for answered in futures_util::future::join_all(asked).await {
            census += answered.unwrap_or_default();
        }
        census
    }
}

impl ShardRef<'_> {
    /// Runs `work` on the user's shard and answers its result. The call runs
    /// to completion even when this future is dropped; dropping it cancels
    /// the token `work` receives, which only its waits observe, never a step
    /// after a commit.
    pub async fn call<F, Fut, T>(&self, work: F) -> Result<T, ShardUnavailable>
    where
        F: FnOnce(Rc<Shard>, CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = T> + 'static,
        T: Send + 'static,
    {
        self.run(work, false).await
    }

    /// A call the shard also serves while it closes, such as a runner's pipe
    /// request, which the shard's own shutdown steps may need.
    pub async fn call_while_closing<F, Fut, T>(&self, work: F) -> Result<T, ShardUnavailable>
    where
        F: FnOnce(Rc<Shard>, CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = T> + 'static,
        T: Send + 'static,
    {
        self.run(work, true).await
    }

    async fn run<F, Fut, T>(&self, work: F, while_closing: bool) -> Result<T, ShardUnavailable>
    where
        F: FnOnce(Rc<Shard>, CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = T> + 'static,
        T: Send + 'static,
    {
        let cancel = CancellationToken::new();
        let _requester = cancel.clone().drop_guard();
        let (answer, answered) = oneshot::channel();
        let job = CallJob {
            user: self.user.clone(),
            work,
            cancel,
            answer,
            while_closing,
            span: tracing::Span::current(),
        };
        self.queue
            .send(Message::Call(Box::new(job)))
            .await
            .map_err(|_| ShardUnavailable::Closing)?;
        // An answer dropped unsent means the call panicked.
        answered.await.unwrap_or(Err(ShardUnavailable::Failed))
    }

    /// Moves `work`, such as serving a page's lane, into the user's
    /// shard, where it runs as the shard's task until it ends. It answers
    /// once the work is queued; a closing shard refuses it, and dropping the
    /// work drops what it holds.
    pub async fn adopt<F, Fut>(&self, work: F) -> Result<(), ShardUnavailable>
    where
        F: FnOnce(Rc<Shard>) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + 'static,
    {
        let job = AdoptJob {
            user: self.user.clone(),
            work,
            span: tracing::Span::current(),
        };
        self.queue
            .send(Message::Call(Box::new(job)))
            .await
            .map_err(|_| ShardUnavailable::Closing)
    }
}

enum Message {
    Call(Box<dyn Job>),
    /// Answered with what the thread's shards hold now.
    Census(oneshot::Sender<Census>),
    /// Answered once every shard closed.
    Close(oneshot::Sender<()>),
}

/// Work on its way to a shard, which either runs it or refuses it.
trait Job: Send {
    fn user(&self) -> &UserId;
    /// Whether the shard runs it while it closes.
    fn while_closing(&self) -> bool;
    fn run(self: Box<Self>, shard: Rc<Shard>) -> LocalBoxFuture<'static, ()>;
    fn refuse(self: Box<Self>);
}

struct CallJob<F, T> {
    user: UserId,
    work: F,
    cancel: CancellationToken,
    answer: oneshot::Sender<Result<T, ShardUnavailable>>,
    while_closing: bool,
    /// The caller's span, such as its request's, which the work logs in.
    span: tracing::Span,
}

impl<F, Fut, T> Job for CallJob<F, T>
where
    F: FnOnce(Rc<Shard>, CancellationToken) -> Fut + Send + 'static,
    Fut: Future<Output = T> + 'static,
    T: Send + 'static,
{
    fn user(&self) -> &UserId {
        &self.user
    }

    fn while_closing(&self) -> bool {
        self.while_closing
    }

    fn run(self: Box<Self>, shard: Rc<Shard>) -> LocalBoxFuture<'static, ()> {
        let CallJob {
            work,
            cancel,
            answer,
            span,
            ..
        } = *self;
        Box::pin(async move {
            let value = work(shard, cancel).instrument(span).await;
            // A requester that went away reads no answer; the call ran to
            // completion all the same.
            let _ = answer.send(Ok(value));
        })
    }

    fn refuse(self: Box<Self>) {
        // A requester that went away needs no refusal either.
        let _ = self.answer.send(Err(ShardUnavailable::Closing));
    }
}

struct AdoptJob<F> {
    user: UserId,
    work: F,
    /// The adopter's span, such as a lane's open's, which the
    /// work logs in for its whole life.
    span: tracing::Span,
}

impl<F, Fut> Job for AdoptJob<F>
where
    F: FnOnce(Rc<Shard>) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + 'static,
{
    fn user(&self) -> &UserId {
        &self.user
    }

    fn while_closing(&self) -> bool {
        false
    }

    fn run(self: Box<Self>, shard: Rc<Shard>) -> LocalBoxFuture<'static, ()> {
        let AdoptJob { work, span, .. } = *self;
        Box::pin(async move {
            // The work belongs to the shard, whose close waits for it.
            let tasks = shard.tasks.clone();
            tasks.spawn_local(work(shard).instrument(span));
        })
    }

    fn refuse(self: Box<Self>) {
        // Dropping the work drops what it holds, such as a lane, which
        // ends it.
    }
}

/// The shard threads, or the inline shard loop, owned by the backend.
pub struct ShardPool {
    shards: Shards,
    workers: Vec<Worker>,
}

enum Worker {
    Thread(std::thread::JoinHandle<()>),
    Inline(tokio::task::JoinHandle<()>),
}

impl ShardPool {
    pub async fn start(placement: ShardPlacement, services: Arc<Services>) -> io::Result<Self> {
        let shared = services.clone();
        let mut queues = Vec::new();
        let mut workers = Vec::new();
        match placement {
            ShardPlacement::Inline => {
                let (queue, receiver) = mpsc::channel(QUEUE);
                queues.push(queue);
                workers.push(Worker::Inline(tokio::task::spawn_local(serve(
                    receiver, services,
                ))));
            }
            ShardPlacement::Threads(count) => {
                for index in 0..count.get() {
                    let (queue, receiver) = mpsc::channel(QUEUE);
                    match spawn_thread(index, receiver, services.clone()).await {
                        Ok(thread) => {
                            queues.push(queue);
                            workers.push(Worker::Thread(thread));
                        }
                        Err(error) => {
                            // The threads already running stop again.
                            drop(queue);
                            Self::stop(queues, workers).await;
                            return Err(error);
                        }
                    }
                }
            }
        }
        let shards = Shards {
            queues: queues.into(),
        };
        // The master's shard holds the Subscriptions machine, which every
        // shard and the providers' sign-ins and probes reach through it
        // (`crates/backend-cloud/src/lib.rs`).
        let machine = SubscriptionsMachine::new(shards.clone(), shared.control.clone());
        if !shared.subscriptions_machine.set(machine) {
            tracing::error!(event = "subscriptions_machine.set_twice", "the Subscriptions machine was set twice; the first is kept");
        }
        // A provider entry's request through one of its owner's devices goes
        // through the owner's shard (`crates/backend-user-shard/src/shard/device_requests.rs`).
        shared.provider_registry.set_devices(device_requests::DeviceRequests::new(shards.clone()));
        Ok(Self { shards, workers })
    }

    pub fn shards(&self) -> Shards {
        self.shards.clone()
    }

    /// Refuses new calls, waits for the running ones and stops the shard
    /// threads.
    pub async fn close(self) {
        Self::stop(self.shards.queues.to_vec(), self.workers).await;
    }

    /// Tells every shard to close, then waits for them all, so a shard that
    /// takes long to close keeps no other running.
    async fn stop(queues: Vec<mpsc::Sender<Message>>, workers: Vec<Worker>) {
        let mut closing = Vec::new();
        for queue in &queues {
            let (closed, done) = oneshot::channel();
            if queue.send(Message::Close(closed)).await.is_ok() {
                closing.push(done);
            }
        }
        // A shard loop that ended already has nothing left to stop.
        let _ = futures_util::future::join_all(closing).await;
        for worker in workers {
            match worker {
                Worker::Inline(task) => {
                    if let Err(error) = task.await {
                        tracing::error!(
                            event = "shard.loop_failed",
                            error = &error as &dyn std::error::Error,
                            "the shard loop failed"
                        );
                    }
                }
                Worker::Thread(thread) => {
                    let joined = tokio::task::spawn_blocking(move || thread.join()).await;
                    if !matches!(joined, Ok(Ok(()))) {
                        tracing::error!(event = "shard.thread_panicked", "a shard thread panicked");
                    }
                }
            }
        }
    }
}

/// Starts a shard thread and waits until its runtime runs.
async fn spawn_thread(
    index: usize,
    receiver: mpsc::Receiver<Message>,
    services: Arc<Services>,
) -> io::Result<std::thread::JoinHandle<()>> {
    let (started, running) = oneshot::channel();
    // The thread logs where the thread that starts the pool logs: the
    // process's log, or a test's own.
    let log = tracing::dispatcher::get_default(Clone::clone);
    let thread = std::thread::Builder::new()
        .name(format!("shard-{index}"))
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build_local(tokio::runtime::LocalOptions::default());
            match runtime {
                Ok(runtime) => {
                    // The starter waits for this answer; it cannot have gone.
                    let _ = started.send(Ok(()));
                    tracing::dispatcher::with_default(&log, || {
                        runtime.block_on(serve(receiver, services));
                    });
                }
                Err(error) => {
                    let _ = started.send(Err(error));
                }
            }
        })?;
    match running.await {
        Ok(Ok(())) => Ok(thread),
        Ok(Err(error)) => Err(error),
        Err(_) => Err(io::Error::other(
            "a shard thread ended before its runtime started",
        )),
    }
}

/// A shard thread's loop: it creates each user's shard on the user's first
/// call and runs every call as a task of its own until the pool closes.
/// Closing, it refuses new calls, except those a shard serves while it
/// closes, closes every shard, and waits for the calls still running.
async fn serve(mut queue: mpsc::Receiver<Message>, services: Arc<Services>) {
    let calls = TaskTracker::new();
    let http = reqwest::Client::new();
    let web = plugins::web_client(&services);
    let mut shards: HashMap<UserId, Rc<Shard>> = HashMap::new();
    let mut closer = None;
    while let Some(message) = queue.recv().await {
        match message {
            Message::Call(job) => {
                let shard = shards
                    .entry(job.user().clone())
                    .or_insert_with_key(|user| {
                        let shard = Rc::new_cyclic(|shard| {
                            Shard::new(
                                shard.clone(),
                                user.clone(),
                                services.clone(),
                                http.clone(),
                                web.clone(),
                            )
                        });
                        // Hydrate live subagent runtime indices from SQLite on
                        // first open so restart/cold-start checks stay accurate.
                        let owner = shard.clone();
                        shard.tasks.spawn_local(async move {
                            owner.delegation().recover().await;
                            tokio::join!(owner.recover_wakes(), owner.recover_runs());
                        });
                        // The search index follows the user's changes from
                        // the shard's first call until it closes.
                        shard.tasks.spawn_local(shard.clone().follow_for_search());
                        // So do the failed turns that wait for their vendor,
                        // the changes of the user's providers.
                        shard.tasks.spawn_local(shard.clone().follow_failure_waits());
                        // So do the processes prepared ahead, the changes of
                        // the accounts they were started with.
                        let changes = services.vault.account_changes();
                        shard
                            .tasks
                            .spawn_local(shard.clone().follow_account_changes(changes));
                        // And the account each open conversation's next
                        // request takes under its entry's rotation.
                        let changes = services.provider_registry.rotation().changes();
                        shard
                            .tasks
                            .spawn_local(shard.clone().follow_rotation_changes(changes));
                        // And the expiry of the user's credentials, which
                        // removes at once what is past due.
                        shard
                            .tasks
                            .spawn_local(shard.clone().follow_credential_expiry());
                        // And the user's schedules, which fire what a
                        // backend that was down missed.
                        shard
                            .tasks
                            .spawn_local(shard.clone().follow_schedules());
                        // And the media jobs an earlier start kept, which
                        // end whether or not their calls come back.
                        shard
                            .tasks
                            .spawn_local(shard.clone().follow_media_jobs());
                        // And any offline ephemeral paired devices left over
                        // from an earlier run, which are revoked once their
                        // grace window runs out.
                        shard
                            .tasks
                            .spawn_local(shard.clone().reconcile_ephemeral_devices());
                        shard
                    })
                    .clone();
                calls.spawn_local(job.run(shard));
            }
            Message::Census(answer) => {
                let mut census = Census::default();
                for shard in shards.values() {
                    census += shard.census();
                }
                let _ = answer.send(census);
            }
            Message::Close(done) => {
                closer = Some(done);
                break;
            }
        }
    }
    let closing = futures_util::future::join_all(shards.values().map(|shard| shard.close()));
    tokio::pin!(closing);
    loop {
        tokio::select! {
            _ = &mut closing => break,
            message = queue.recv() => match message {
                // A shard that closes takes no new user.
                Some(Message::Call(job)) => match shards.get(job.user()) {
                    Some(shard) if job.while_closing() => {
                        calls.spawn_local(job.run(shard.clone()));
                    }
                    _ => job.refuse(),
                },
                // Only the pool closes, once.
                Some(Message::Close(done)) => drop(done),
                // A closing shard thread counts nothing.
                Some(Message::Census(answer)) => drop(answer),
                // Every sender is gone: nothing more arrives while the
                // shards close.
                None => {
                    (&mut closing).await;
                    break;
                }
            },
        }
    }
    queue.close();
    while let Some(message) = queue.recv().await {
        match message {
            Message::Call(job) => job.refuse(),
            Message::Close(done) => drop(done),
            Message::Census(answer) => drop(answer),
        }
    }
    calls.close();
    calls.wait().await;
    if let Some(done) = closer {
        // The closer waits for this answer; if it went away, no one is left
        // to tell.
        let _ = done.send(());
    }
}
