//! The `conversations` plugin: an agent's reach beyond its own conversation.
//! Jush's server registers it; a program's process does not.
//!
//! Every conversation of a core belongs to one user. Agents can list the
//! roots, read histories, send messages to a root or a member,
//! start new ones and read what each cost.
//!
//! ```text
//!  jush conversation list, projects, rename, new, cost
//!        |
//!        +--> ToServer --> the server, which holds the conversation list
//!        |      ^          and reads the usage ledger
//!        |      |
//!        |  what the core tells of a conversation that the list shows: its
//!        |  making, work about to start, a turn's end, another directory
//!  jush conversation send, new
//!        |
//!        +--> Post --> the other conversation's agent
//!                                        |
//!               --wake-when-done         v
//!        wake (wakes.rs) <-- ConversationRunning: it stopped
//!          |
//!          +--> Reply --> the work that requested it
//! ```
//!
//! The plugin holds:
//!
//! - the `jush conversation` group (`commands.rs`), with the report of a
//!   conversation's cost (`cost.rs`);
//! - a message as the agent that takes it reads it, and what the page draws
//!   above it (`message.rs`);
//! - a wake for each message that asked for one, as a value (`wakes.rs`);
//! - the answer that any conversation's history may be read, which gives the
//!   core's `jush history` its `--conversation`.
//!
//! The plugin is fixed: every user has it on.

mod commands;
mod cost;
mod message;
mod peers;
pub mod protocol;
pub mod wakes;

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use futures_util::future::LocalBoxFuture;
use jush_plugin_interface::{
    CommandPlugin, ContextBlockKind, Manifest, Plugin, PluginError, PluginFactory, PluginId, PluginPort, Reply, Request, RunAction, UserId,
};
use jush_web_api_protocol::ids::ConversationId;
use jush_shared_gates::KeyedSerialGate;

use crate::protocol::ToServer;

/// The plugin's id, which the server's messages and the messages between
/// conversations name.
pub const PLUGIN: &str = "conversations";

/// The plugin's factory.
pub struct Conversations {
    manifest: Manifest,
}

impl Conversations {
    pub fn new() -> Self {
        let mut manifest = Manifest::new(
            PluginId::try_from(PLUGIN).expect("a valid plugin id"),
            "Conversations",
            "Lets an agent list the user's conversations, read, message and start others, and see what each cost.",
        );
        manifest.commands = commands::commands().manifest_commands();
        manifest.context = Some(ContextBlockKind::default());
        manifest.fixed = true;
        manifest.opened = true;
        manifest.conversations = true;
        manifest.running = true;
        manifest.before_run = true;
        manifest.readable_history = true;
        Self { manifest }
    }
}

impl Default for Conversations {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginFactory for Conversations {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn instance(&self, _: &UserId) -> Rc<dyn Plugin> {
        Rc::new(Instance(Rc::new_cyclic(|this| State {
            commands: commands::commands(),
            this: this.clone(),
            opened: RefCell::default(),
            settling: KeyedSerialGate::new(),
            delivering: KeyedSerialGate::new(),
        })))
    }
}

/// One user's conversations plugin.
struct Instance(Rc<State>);

/// What the instance keeps in memory, for its user only.
pub(crate) struct State {
    commands: CommandPlugin,
    this: Weak<State>,
    /// The port of the request that says the core opened, while the core is
    /// open: a wake settles and is delivered through it.
    opened: RefCell<Option<PluginPort>>,
    settling: KeyedSerialGate<ConversationId>,
    delivering: KeyedSerialGate<String>,
}

impl State {
    /// A handoff outlives the command. Anything left before `Opened`, or
    /// after shutdown, is picked up by the opening scan.
    fn spawn(&self, work: impl AsyncFnOnce(Rc<State>, PluginPort) + 'static) {
        let Some(port) = self.opened.borrow().clone() else { return };
        let state = self.this.upgrade().expect("the state lives while it is used");
        tokio::task::spawn_local(async move { work(state, port).await });
    }
}

impl Plugin for Instance {
    fn call(&self, request: Request, port: PluginPort) -> LocalBoxFuture<'_, Result<Reply, PluginError>> {
        Box::pin(async move {
            let state = &*self.0;
            match request {
                Request::Opened { .. } => {
                    state.opened.replace(Some(port.clone()));
                    state.settle_left(&port).await;
                    port.cancelled().await;
                    state.opened.replace(None);
                    Ok(Reply::Done)
                }
                Request::Command { invocation, .. } => {
                    state.commands.check(&invocation)?;
                    let code = commands::run(state, *invocation, &port).await?;
                    Ok(Reply::Exit { code })
                }
                // Every conversation of the core is its user's.
                Request::ReadableHistory { .. } => Ok(Reply::ReadableHistory { readable: true }),
                Request::ShellDevice { .. } => Err(PluginError::undeclared("shell device")),
                Request::ConversationRunning { conversation, running, last_turn, asked_turn, saved, .. } => {
                    if let Some(rest) = &saved {
                        state.bind(&port, &conversation, &rest.end).await;
                    }
                    let told = ToServer::Running {
                        conversation, running, last_turn,
                        asked_turn: asked_turn.zip(saved.map(|rest| rest.revision)),
                    };
                    let () = protocol::ask(&port, told).await?;
                    Ok(Reply::Done)
                }
                Request::BeforeRun { conversation, action, agent, message, .. } => {
                    // What the user says to the main agent; a side question
                    // and a message to a subagent are no part of it.
                    let message = message
                        .filter(|message| action == RunAction::Message && agent.is_none() && message.sent_by.is_none())
                        .map(|message| message.text);
                    let refusal = protocol::ask(&port, ToServer::Starting { conversation, message }).await?;
                    Ok(Reply::RunDecision { refusal })
                }
                Request::ConversationMoved { conversation, device, directory, .. } => {
                    let () = protocol::ask(&port, ToServer::Moved { conversation, device, directory }).await?;
                    Ok(Reply::Done)
                }
                Request::ConversationDeleted { conversation, .. } => {
                    state.deleted(&port, &conversation).await?;
                    Ok(Reply::Done)
                }
                Request::ConversationCreated { conversation, .. } => {
                    let () = protocol::ask(&port, ToServer::Made { conversation }).await?;
                    Ok(Reply::Done)
                }
                // A fork's history names the messages its own did not send:
                // their wakes stay with the conversation that sent them.
                Request::ConversationForked { .. } => Ok(Reply::Done),
                Request::BeforeCommand { .. } => Err(PluginError::undeclared("before command")),
                Request::Subagents { .. } => Err(PluginError::undeclared("subagents")),
                Request::Context { conversation, seen, .. } => {
                    let peers: Option<protocol::ProjectPeers> = protocol::ask(&port, ToServer::Peers { conversation }).await?;
                    Ok(Reply::Context { text: peers.and_then(|peers| peers::context(peers, &seen)), facts: None })
                }
                Request::ProjectSearch { .. } => Err(PluginError::undeclared("project search")),
                Request::WorkingDirectorySearch { .. } => Err(PluginError::undeclared("working directory search")),
                Request::HomeSearch { .. } => Err(PluginError::undeclared("home search")),
                Request::PageState { .. } | Request::PageCall { .. } => Err(PluginError::undeclared("page")),
                Request::TabClosed { .. } => Err(PluginError::undeclared("tab kind")),
                Request::Starter { .. } => Err(PluginError::undeclared("starter messages")),
                Request::ReplyBlocks { .. } | Request::ReplyBlockDocument { .. } | Request::SourceBlock { .. } => {
                    Err(PluginError::undeclared("reply blocks"))
                }
                Request::PackageMessage { .. } | Request::PackageLost { .. } => {
                    Err(PluginError::undeclared("package messages"))
                }
            }
        })
    }
}
