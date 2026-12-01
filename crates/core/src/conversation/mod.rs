//! Conversations on the user's core (`crates/backend/src/lib.rs`).
//!
//! The module holds:
//!
//! - the agent server that hosts each conversation's tree over the
//!   conversation's database;
//! - the conversation lane;
//! - the provider runtimes the sessions infer with;
//! - the subscriptions' CLIs' work on the Subscriptions machine, and the
//!   provider test;
//! - the conversations' summaries and the failure facts of their history;
//! - the resume of a failed turn at its retry time;
//! - their deletion, and the search index that follows them.

mod announcement;
pub mod subscription_cli;
mod cloud_project;
pub use cloud_project::CloudProject;
mod connection_test;
pub mod cost;
mod cost_report;
mod creation;
mod deletion;
pub mod earlier_history;
mod ended_output;
mod attachment_facts;
mod failure_facts;
mod history;
pub(crate) mod idle_compaction;
mod fork;
mod instructions;
mod live_reads;
pub(crate) mod notifications;
pub(crate) mod project_files;
pub(crate) mod organize;
mod persistent_mode;
pub(crate) mod board;
pub(crate) mod pins;
pub(crate) mod product;
pub mod providers;
pub(crate) mod restart_resume;
pub(crate) mod retry_resume;
mod runs_on;
pub mod side_questions;
pub mod search;
pub mod settings;
pub mod subagent_messages;
mod lane;
mod metadata_changes;
pub mod starting;
mod summary;
mod turn_timing;
mod user_time;
mod wakes;
pub(crate) mod small_requests;
pub(crate) mod suggested_replies;
pub(crate) mod titles;
pub mod transition;
pub mod workflows;

use jush_core_store::store::CoreStore;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use jush_agent_server::{AgentServer, ServerConfig, ServerDeps, TreeStores};
use jush_agent_store::AgentTreeStore;
use jush_agent_tools::{ContextSource, ContextSources};
use jush_plugin_host::{Plugins, Registry};
use std::cell::RefCell;
use instructions::Instructions;
use jush_agent_transcript::RandomIds;
use jush_agent_store::media::BlobStore;
use jush_core_store::search::TranscriptChange;
use jush_core_store::tree::SqliteTreeStore;
use jush_core_device_access::shells::CoreShellEnvironments;
use jush_core_device_access::{DeviceCore, conversation_of};
use jush_core_sync::Part;
use jush_runner_client::CommandCatalog;
use jush_shared_types::NodeId;
use jush_web_api_protocol::ids::UserId;

pub use self::attachment_facts::{attachment_facts, named_blocks, replies, reply_block_facts};
pub use self::failure_facts::failure_facts;
pub use self::fork::{ForkRefusal, recover_forks};
pub use jush_core_store::forks::ForkPoint;
pub use self::announcement::AgentsError;
pub use self::lane::LaneGate;
pub(crate) use self::lane::{ConversationFiles, LaneAnswer, TreeRefusal};
pub(crate) use self::product::CoreDevices;
pub use self::providers::{lent_limits, lent_runtime};
use self::product::{
    ExecutionContext, PluginContext, CoreAgents, CorePrompts, CoreReplyFiles, CoreSubagents, CoreToolsets,
    UserCapabilities,
};
use self::providers::ConversationProviders;
use self::small_requests::SmallRequests;
use self::suggested_replies::SuggestedReplies;
use self::titles::Titles;
use crate::services::CoreServices;
use crate::Core;

/// What a core's conversations run on: the agent server, and the title and
/// suggested replies requests, small requests that infer with the same
/// providers.
pub(crate) struct ConversationParts {
    pub agent: Rc<AgentServer<CoreDevices>>,
    pub titles: Titles,
    pub suggested_replies: SuggestedReplies,
}

/// The conversation parts of `core`, the user's.
///
/// The agent server's trees keep their state in the conversations' databases.
/// Their sessions infer with the user's providers under the user's rate limit,
/// as the title requests do, and their nodes' shells run on the conversations'
/// devices through the core's device access.
pub(crate) fn conversation_parts(
    core: Weak<Core>,
    user: UserId,
    store: CoreStore,
    services: Arc<CoreServices>,
    catalog: CommandCatalog,
    http: reqwest::Client,
) -> ConversationParts {
    let marks = services.sync.of(&user);
    let stores: TreeStores = {
        let services = services.clone();
        let marks = marks.clone();
        let core = core.clone();
        let databases = store.databases().clone();
        // The core's user owns every conversation it hosts.
        let blobs: Arc<dyn BlobStore> = Arc::new(services.blobs.for_user(&user));
        Rc::new(move |root: &NodeId| {
            let conversation = conversation_of(root);
            let db = databases.db(&conversation);
            // The summary reads the root's checkpoint, which each save of it
            // changes, and the search index follows what each save of any
            // agent wrote.
            let saved = {
                let marks = marks.clone();
                let root = root.clone();
                let core = core.clone();
                Rc::new(move |node: &NodeId, change: Option<TranscriptChange>| {
                    if let (Some(change), Some(core)) = (change, core.upgrade()) {
                        core.follow_save(conversation.clone(), change);
                    }
                    if *node == root {
                        marks.mark(Part::Conversation(conversation.clone()));
                    }
                })
            };
            Rc::new(SqliteTreeStore::new(db, blobs.clone(), saved)) as Rc<dyn AgentTreeStore>
        })
    };
    let config = ServerConfig {
        outbox_steps: services.conversation_tuning.outbox_steps,
        call_window_ms: services.conversation_tuning.call_window_ms,
        session: jush_agent_session::SessionConfig {
            silence: services.conversation_tuning.silence,
            ..jush_agent_session::SessionConfig::default()
        },
        ..ServerConfig::default()
    };
    let providers = Rc::new(ConversationProviders::new(
        core.clone(),
        user.clone(),
        store.clone(),
        services.clone(),
        http,
    ));
    let small_requests = Rc::new(SmallRequests::new(providers.clone(), user.clone(), services.clone()));
    let suggested_replies = SuggestedReplies::new(small_requests.clone(), store.clone(), marks.clone());
    let titles = Titles::new(
        small_requests,
        store.clone(),
        marks.clone(),
        services.conversation_tuning.titles,
    );
    let devices: Weak<dyn DeviceCore> = core.clone();
    let agent = AgentServer::new(ServerDeps {
        toolsets: Rc::new(CoreToolsets {
            core: core.clone(),
        }),
        subagents: Rc::new(CoreSubagents {
            core: core.clone(),
        }),
        prompts: Rc::new(CorePrompts {
            core: core.clone(),
        }),
        devices: Rc::new(CoreDevices {
            core: core.clone(),
        }),
        context: context_sources(&core, &services),
        providers,
        shells: Rc::new(CoreShellEnvironments::new(devices, catalog)),
        stores,
        clock: services.clock.clone(),
        ids: Rc::new(RandomIds),
        config,
        status_changed: {
            let core = core.clone();
            Rc::new(move |root: &NodeId| {
                let conversation = conversation_of(root);
                if let Some(core) = core.upgrade() {
                    core.follow_runs(&conversation);
                    core.follow_failed_turn(&conversation);
                    core.follow_turn_end(&conversation);
                    core.follow_suggested_replies(&conversation);
                    let tree = core.agent().tree(root);
                    // A conversation no longer loaded runs no more.
                    let running = tree.as_ref().is_some_and(|tree| tree.is_running());
                    core.plugins().conversation_running(&conversation, running);
                    // A conversation no longer loaded keeps no project files.
                    if tree.is_none() {
                        core.project_files().release(&conversation);
                    }
                    // Its tree opened, or its subagents may have left a
                    // device it no longer reaches.
                    let devices = core.device_core().this();
                    let conversation = conversation.clone();
                    core.tasks().spawn_local(async move {
                        devices.release_unreached(&conversation).await;
                    });
                }
                marks.mark(Part::Conversation(conversation));
            })
        },
        subagent_phase_changed: {
            let core = core.clone();
            // A schedule's run that woke a subagent ends with its turn.
            Rc::new(move |root: &NodeId| {
                if let Some(core) = core.upgrade() {
                    core.follow_runs(&conversation_of(root));
                }
            })
        },
        agents: Rc::new(CoreAgents { core: core.clone() }),
        reply_files: Rc::new(CoreReplyFiles { core: core.clone() }),
        idle_compaction_due: {
            let core = core.clone();
            Rc::new(move |root: &NodeId, due| {
                if let Some(core) = core.upgrade() {
                    core.follow_idle_compaction(&conversation_of(root), due);
                }
            })
        },
    });
    ConversationParts { agent, titles, suggested_replies }
}

/// The context sources a node asks before each provider request.
fn context_sources(core: &Weak<Core>, services: &CoreServices) -> Rc<dyn ContextSources> {
    Rc::new(CoreContexts {
        core: core.clone(),
        stable: [
            Rc::new(UserCapabilities { core: core.clone() }),
            Rc::new(Instructions::new(core.clone())),
            Rc::new(ExecutionContext { core: core.clone() }),
            Rc::new(pins::Pins { core: core.clone() }),
            Rc::new(side_questions::Told::new(core.clone())),
        ],
        volatile: [
            Rc::new(persistent_mode::PersistentMode),
            Rc::new(user_time::UserTime { core: core.clone() }),
        ],
        plugins: services.plugins.clone(),
        made: RefCell::new(None),
    })
}

/// The context sources, ordered from most stable to most volatile so shared
/// prefixes stay cacheable: the user's capabilities, the instructions, the
/// product's execution context, the pinned documents, the side questions,
/// then each plugin that is one, in registration order, as the program's
/// plugins are now, then persistent mode and the user's time last.
struct CoreContexts {
    core: Weak<Core>,
    stable: [Rc<dyn ContextSource>; 5],
    volatile: [Rc<dyn ContextSource>; 2],
    plugins: Arc<Plugins>,
    /// The sources of the registry they were made of last.
    made: RefCell<Option<(Arc<Registry>, Rc<[Rc<dyn ContextSource>]>)>>,
}

impl ContextSources for CoreContexts {
    fn sources(&self) -> Rc<[Rc<dyn ContextSource>]> {
        let registry = self.plugins.current();
        if let Some((of, sources)) = &*self.made.borrow()
            && Arc::ptr_eq(of, &registry)
        {
            return sources.clone();
        }
        let plugins = registry.context_sources().into_iter().map(|plugin| {
            Rc::new(PluginContext {
                core: self.core.clone(),
                plugin,
            }) as Rc<dyn ContextSource>
        });
        let sources: Rc<[Rc<dyn ContextSource>]> = self
            .stable
            .iter()
            .cloned()
            .chain(plugins)
            .chain(self.volatile.iter().cloned())
            .collect();
        self.made.replace(Some((registry, sources.clone())));
        sources
    }
}
