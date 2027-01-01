//! Conversations on the user's shard (`crates/backend/src/lib.rs`).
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
//! - when the failure of a turn passes, and what the turn does then;
//! - their deletion, and the search index that follows them.

pub(crate) mod agents;
pub use agents::PoolSwitchError;
mod announcement;
pub mod subscription_cli;
mod choices;
mod cloud_project;
pub use cloud_project::CloudProject;
mod connection_test;
pub mod cost;
mod cost_report;
mod creation;
mod deletion;
pub(crate) mod delegation;
mod delegation_host;
pub(crate) mod rest;
mod ended_output;
mod attachment_facts;
mod failure_facts;
mod history;
pub(crate) mod idle_compaction;
pub(crate) mod failure_waits;
mod fork;
mod instructions;
mod live_reads;
pub(crate) mod notifications;
pub(crate) mod project_files;
mod project_peers;
pub(crate) mod organize;
mod persistent_mode;
pub(crate) mod board;
pub(crate) mod pins;
pub(crate) mod product;
mod providers;
pub(crate) mod restart_resume;
mod runs_on;
pub mod side_questions;
pub mod search;
pub mod settings;
pub mod shares;
mod lane;
mod metadata_changes;
pub(crate) mod starting;
mod summary;
mod turn_timing;
mod user_time;
mod wakes;
pub(crate) mod small_requests;
pub(crate) mod suggested_replies;
pub(crate) mod titles;
pub mod transition;
pub mod workflows;

use std::rc::{Rc, Weak};
use std::sync::Arc;

use jush_agent_server::{AgentServer, ServerConfig, ServerDeps, TreeStores};
use jush_agent_store::AgentTreeStore;
use jush_agent_tools::ContextSource;
use instructions::Instructions;
use jush_agent_transcript::RandomIds;
use jush_agent_store::media::BlobStore;
use jush_backend_database::search::TranscriptChange;
use jush_backend_database::tree::SqliteTreeStore;
use jush_backend_device_access::shells::ShardShellEnvironments;
use jush_backend_device_access::{DeviceShard, conversation_of};
use jush_backend_page_sync::Part;
use jush_runner_client::CommandCatalog;
use jush_shared_types::NodeId;
use jush_web_api_protocol::ids::UserId;

pub use self::deletion::finish_deletions;
pub use self::attachment_facts::{attachment_facts, named_blocks, replies, reply_block_facts};
pub use self::failure_facts::failure_facts;
pub use self::failure_waits::arm_failure_waits;
pub use self::fork::{ForkRefusal, recover_forks};
pub use self::idle_compaction::arm_idle_compactions;
pub use self::restart_resume::resume_after_restart;
pub use self::announcement::AgentsError;
pub(crate) use self::lane::{ConversationFiles, LaneAnswer};
pub(crate) use self::product::ShardDevices;
pub(crate) use self::providers::{lent_limits, lent_runtime};
use self::product::{
    ExecutionContext, HARNESS_GUIDE, INSTRUCTIONS, PluginContext, ShardAgents, ShardReplyFiles,
    ShardSubagents, ShardToolsets, UserCapabilities,
};
use self::providers::ConversationProviders;
use self::small_requests::SmallRequests;
use self::choices::QuestionsWithChoices;
use self::suggested_replies::SuggestedReplies;
use self::titles::Titles;
use crate::services::Services;
use crate::shard::Shard;

/// What a shard's conversations run on: the agent server, and the title and
/// suggested replies requests, small requests that infer with the same
/// providers.
pub(crate) struct ConversationParts {
    pub agent: Rc<AgentServer<ShardDevices>>,
    pub titles: Titles,
    pub suggested_replies: SuggestedReplies,
}

/// The conversation parts of `shard`, the user's.
///
/// The agent server's trees keep their state in the conversations' databases.
/// Their sessions infer with the user's providers under the user's rate limit,
/// as the title requests do, and their nodes' shells run on the conversations'
/// devices through the shard's device access.
pub(crate) fn conversation_parts(
    shard: Weak<Shard>,
    user: UserId,
    services: Arc<Services>,
    catalog: CommandCatalog,
    http: reqwest::Client,
) -> ConversationParts {
    let marks = services.sync.of(&user);
    let stores: TreeStores = {
        let services = services.clone();
        let marks = marks.clone();
        let shard = shard.clone();
        // The shard's user owns every conversation it hosts.
        let blobs: Arc<dyn BlobStore> = Arc::new(services.blobs.for_user(&user));
        Rc::new(move |root: &NodeId| {
            let conversation = conversation_of(root);
            let db = services.conversations.db(&conversation);
            // The summary reads the root's checkpoint, which each save of it
            // changes, and the search index follows what each save of any
            // agent wrote.
            let saved = {
                let marks = marks.clone();
                let root = root.clone();
                let shard = shard.clone();
                Rc::new(move |node: &NodeId, change: Option<TranscriptChange>| {
                    if let Some(shard) = shard.upgrade() {
                        shard.conversations().checkpoint_changed(&conversation);
                        if let Some(change) = change {
                            shard.follow_save(conversation.clone(), change);
                        }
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
        shard.clone(),
        user.clone(),
        services.clone(),
        http,
    ));
    let small_requests = Rc::new(SmallRequests::new(providers.clone(), user.clone(), services.clone()));
    let suggested_replies = SuggestedReplies::new(small_requests.clone(), services.control.clone(), marks.clone(), user);
    let titles = Titles::new(
        small_requests,
        services.control.clone(),
        marks.clone(),
        services.conversation_tuning.titles,
    );
    let devices: Weak<dyn DeviceShard> = shard.clone();
    let agent = AgentServer::new(ServerDeps {
        toolsets: Rc::new(ShardToolsets {
            shard: shard.clone(),
        }),
        subagents: Rc::new(ShardSubagents {
            shard: shard.clone(),
        }),
        instructions: Rc::from(INSTRUCTIONS),
        guide: Rc::from(HARNESS_GUIDE),
        devices: Rc::new(ShardDevices {
            shard: shard.clone(),
        }),
        context: context_sources(&shard, &services),
        root_capabilities: Rc::new(QuestionsWithChoices { shard: shard.clone() }),
        providers,
        shells: Rc::new(ShardShellEnvironments::new(devices, catalog)),
        stores,
        clock: services.clock.clone(),
        ids: Rc::new(RandomIds),
        config,
        status_changed: {
            let shard = shard.clone();
            let marks = marks.clone();
            Rc::new(move |root: &NodeId| {
                let conversation = conversation_of(root);
                if let Some(shard) = shard.upgrade() {
                    shard.follow_runs(&conversation);
                    shard.follow_failed_turn(&conversation);
                    shard.follow_turn_end(&conversation);
                    let tree = shard.agent().tree(root);
                    let is_subagent = tree.as_ref().is_some_and(|t| t.is_subagent())
                        || shard.subagents().parents_of(&conversation).is_some();
                    // A conversation no longer loaded runs no more.
                    let running = tree.as_ref().is_some_and(|tree| tree.is_running());
                    if is_subagent && !running && tree.is_some() {
                        shard.delegation().recheck(conversation.clone());
                    }
                    // Skip suggested replies on subagents and on roots that still
                    // have live subagents working.
                    if !is_subagent && !shard.subagents().has_live_children_sync(&conversation) {
                        shard.follow_suggested_replies(&conversation);
                    }
                    shard.plugins().conversation_running(&conversation, running);
                    // A conversation no longer loaded keeps no project files.
                    if tree.is_none() {
                        shard.project_files().release(&conversation);
                    }
                    // When a live pool worker changes phase (starts or stops
                    // working), refresh the project's pool breathing indicator
                    // and live Board cells.
                    if let Some(project_id) = shard.subagents().pool_project_of(&conversation) {
                        marks.mark(Part::Projects);
                        shard.mark_project_pool_metadata_async(project_id);
                    }
                    // When a subagent conversation changes phase, update its
                    // root/spawner metadata & sidebar status as well.
                    if let Some((root_id, spawner_id)) = shard.subagents().parents_of(&conversation) {
                        if let Some(root_id) = root_id {
                            shard.follow_runs(&root_id);
                            marks.mark(Part::Metadata(root_id.clone()));
                            marks.mark(Part::Conversation(root_id));
                        }
                        if let Some(spawner_id) = spawner_id {
                            marks.mark(Part::Metadata(spawner_id));
                        }
                    }
                    // Its tree opened, or its session may have left a device
                    // it no longer reaches.
                    let devices = shard.device_shard().this();
                    let conv_for_release = conversation.clone();
                    shard.tasks().spawn_local(async move {
                        devices.release_unreached(&conv_for_release).await;
                    });
                    if is_subagent {
                        marks.mark(Part::Metadata(conversation.clone()));
                        if shard.subagents().pool_project_of(&conversation).is_some() {
                            marks.mark(Part::Conversation(conversation));
                        }
                    } else {
                        marks.mark(Part::Conversation(conversation));
                    }
                    return;
                }
                marks.mark(Part::Conversation(conversation));
            })
        },
        path_changed: {
            let marks = marks.clone();
            // A path cut (edit/regenerate/branch switch) can move spawned
            // subagents on or off the root conversation's current path.
            Rc::new(move |root: &NodeId| {
                marks.mark(Part::Metadata(conversation_of(root)));
            })
        },
        agents: Rc::new(ShardAgents { shard: shard.clone() }),
        reply_files: Rc::new(ShardReplyFiles { shard: shard.clone() }),
        idle_compaction_due: {
            let shard = shard.clone();
            Rc::new(move |root: &NodeId, due| {
                if let Some(shard) = shard.upgrade() {
                    let conv = conversation_of(root);
                    let is_sub = shard.agent().tree(root).is_some_and(|t| t.is_subagent())
                        || shard.subagents().parents_of(&conv).is_some();
                    if !is_sub && !shard.subagents().has_live_children_sync(&conv) {
                        shard.follow_idle_compaction(&conv, due);
                    }
                }
            })
        },
    });
    ConversationParts { agent, titles, suggested_replies }
}

/// The context sources a node asks before each provider request, ordered from
/// most stable to most volatile so shared prefixes stay cacheable:
/// user capabilities, instructions, execution context, pinned documents, side
/// questions, plugins in registration order, persistent mode, and the user's
/// time last.
fn context_sources(shard: &Weak<Shard>, services: &Services) -> Rc<[Rc<dyn ContextSource>]> {
    let capabilities = Rc::new(UserCapabilities {
        shard: shard.clone(),
    }) as Rc<dyn ContextSource>;
    let execution = Rc::new(ExecutionContext {
        shard: shard.clone(),
    }) as Rc<dyn ContextSource>;
    let instructions = Rc::new(Instructions::new(shard.clone())) as Rc<dyn ContextSource>;
    let side_questions = Rc::new(side_questions::Told::new(shard.clone())) as Rc<dyn ContextSource>;
    let pinned = Rc::new(pins::Pins { shard: shard.clone() }) as Rc<dyn ContextSource>;
    let project_peers = Rc::new(project_peers::ProjectPeers { shard: shard.clone() }) as Rc<dyn ContextSource>;
    let persistent = Rc::new(persistent_mode::PersistentMode) as Rc<dyn ContextSource>;
    let time = Rc::new(user_time::UserTime { shard: shard.clone() }) as Rc<dyn ContextSource>;
    let plugins = services
        .plugins
        .context_sources()
        .into_iter()
        .map(|plugin| {
            Rc::new(PluginContext {
                shard: shard.clone(),
                plugin,
            }) as Rc<dyn ContextSource>
        });
    [capabilities, instructions, execution, pinned, side_questions, project_peers]
        .into_iter()
        .chain(plugins)
        .chain([persistent, time])
        .collect()
}
