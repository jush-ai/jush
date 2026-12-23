//! The `conversations` plugin: an agent's reach beyond its own conversation.
//! Jush's server registers it; a program's process does not.
//!
//! Every conversation of a core belongs to its user, who sees each in the
//! sidebar, so the agents list them, read their histories, send them messages,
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
//!        +--> PortMessage::Send --> the other conversation's agent
//!                                        |
//!               --wake-when-done         v
//!        wake (wakes.rs) <-- ConversationRunning: it stopped
//!          |
//!          +--> PortMessage::Send --> the agent that sent the message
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
pub mod protocol;
pub mod wakes;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use futures_util::future::LocalBoxFuture;
use jush_plugin_interface::{
    CommandPlugin, Manifest, Plugin, PluginError, PluginFactory, PluginId, PluginPort, Reply, Request, RunAction, UserId,
};
use jush_web_api_protocol::ids::ConversationId;
use tokio::sync::{Mutex, watch as signal};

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
            opened: signal::Sender::new(None),
            settling: RefCell::default(),
            delivering: Mutex::new(()),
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
    opened: signal::Sender<Option<PluginPort>>,
    /// By the conversation a message went to: held while the message is on
    /// its way with its wake, and while the conversation's wakes settle, so a
    /// stop that comes as the message is sent finds the wake once it is.
    settling: RefCell<HashMap<ConversationId, Weak<Mutex<()>>>>,
    /// Held while the notices that are due go out, so each goes once.
    delivering: Mutex<()>,
}

impl State {
    /// The port of the open core, once it opened. The value is let go of
    /// before the caller goes on: the core's close writes it.
    async fn port(&self) -> PluginPort {
        let mut opened = self.opened.subscribe();
        let port = opened.wait_for(Option::is_some).await.expect("the state holds the sender");
        port.clone().expect("the port is there")
    }

    /// Runs `work` in a task of its own, through the port of the open core.
    fn spawn(&self, work: impl AsyncFnOnce(Rc<State>, PluginPort) + 'static) {
        let state = self.this.upgrade().expect("the state lives while it is used");
        tokio::task::spawn_local(async move {
            let port = state.port().await;
            work(state, port).await;
        });
    }

    /// The lock of the wakes that wait for `conversation`.
    fn settling(&self, conversation: &ConversationId) -> Rc<Mutex<()>> {
        let mut settling = self.settling.borrow_mut();
        settling.retain(|_, held| held.strong_count() > 0);
        if let Some(held) = settling.get(conversation).and_then(Weak::upgrade) {
            return held;
        }
        let lock = Rc::new(Mutex::new(()));
        settling.insert(conversation.clone(), Rc::downgrade(&lock));
        lock
    }
}

impl Plugin for Instance {
    fn call(&self, request: Request, port: PluginPort) -> LocalBoxFuture<'_, Result<Reply, PluginError>> {
        Box::pin(async move {
            let state = &*self.0;
            match request {
                Request::Opened { .. } => {
                    state.opened.send_replace(Some(port.clone()));
                    state.settle_left(&port).await;
                    port.cancelled().await;
                    state.opened.send_replace(None);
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
                Request::ConversationRunning { conversation, running, last_turn, asked_turn, .. } => {
                    let told = ToServer::Running {
                        conversation: conversation.clone(),
                        running,
                        last_turn: last_turn.clone(),
                        asked_turn,
                    };
                    let () = protocol::ask(&port, told).await?;
                    if !running {
                        state.spawn(async move |state, port| state.stopped(&port, &conversation, last_turn).await);
                    }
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
                Request::Context { .. } => Err(PluginError::undeclared("context source")),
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
