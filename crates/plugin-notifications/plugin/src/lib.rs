//! The `notifications` plugin: what notifies the user of Jush's web app.
//! Jush's server registers it; a program's process does not.
//!
//! Two things notify:
//!
//! - the end of a turn that the user asked for, with an answer or an error,
//!   as its conversation stops running;
//! - what the agent sends with `jush notify send`.
//!
//! ```text
//!  the core                  the plugin                      the server
//!  ConversationRunning ────► finished, failed ──┐
//!  jush notify send ───────► the agent's ───────┴─ Notify ─► which browsers,
//!                              ◄── sending, shown, nowhere ─ push
//!  jush notify status ─────► ──────────────────── Reach ───►
//!                            the cards ◄───────── Taken ──── a browser
//!                                                            subscribed
//! ```
//!
//! The plugin decides what notifies and words what the agent reads; the
//! server knows the user's browsers, decides where each notification goes
//! and pushes it ([`ToServer`]).
//!
//! The core says which turn the user asked for, by the same judgment that
//! marks the conversation unread, so a dot in the sidebar and a notification
//! never disagree. A turn that a plugin's message or another conversation
//! started notifies nothing: its agent tells what is worth telling with
//! `jush notify send`. Nor does one the user stopped, since the user was
//! there.
//!
//! The plugin also keeps the card that asks the user to turn notifications
//! on, in each conversation whose agent found that nothing takes them
//! (`cards.rs`). The plugin is fixed: every user has it on.

mod cards;
mod commands;
pub mod protocol;

use std::rc::Rc;

use futures_util::future::LocalBoxFuture;
use jush_conversation_list_protocol::{ListedFacts, listed};
use jush_plugin_interface::{
    CommandPlugin, EndedTurn, Manifest, Method, Page, Plugin, PluginError, PluginFactory, PluginId, PluginPort, Reply,
    Request, Scope, State as PageState, UserId,
};
use jush_shared_types::SentBy;
use jush_web_api_protocol::conversations::TurnOutcome;
use jush_web_api_protocol::ids::ConversationId;
use jush_web_api_protocol::push::{ANSWER_START_CHARS, PushMessage};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::rust::unwrap_or_skip;

use cards::Cards;
use protocol::{DismissCard, NotificationsState};

/// The plugin's id, which the server's messages name.
pub const PLUGIN: &str = "notifications";

/// What the plugin asks of the server it runs in (`PortMessage::Starter`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ToServer {
    /// Send `message` to the user's browsers, after the notifications before
    /// it; answered with a [`Notified`]. An agent's message names the
    /// plugin's message its turn works for in `woken_by`, which the server
    /// tells that plugin.
    Notify {
        message: PushMessage,
        #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
        woken_by: Option<SentBy>,
    },
    /// How a notification would reach the user now; answered with a
    /// [`Reach`].
    Reach {},
}

/// What a notification did as it was sent: counted then, delivered after.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Notified {
    pub marked: bool,
    pub delivery: Delivery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Delivery {
    /// It goes to `to` of the user's browsers.
    Sending { to: usize },
    /// Every browser that would show it shows its conversation already.
    Shown {},
    /// No browser of the user takes it.
    Nowhere {},
}

/// How a notification reaches the user now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Reach {
    /// The user's browsers with notifications on.
    pub browsers: usize,
    /// Those of them that take the agent's notifications.
    pub agent_notifies: usize,
}

/// What the server tells the plugin (`Request::Starter`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum FromServer {
    /// A browser of the user takes the agent's notifications now, so no
    /// conversation asks for it. Answered with null.
    Taken {},
}

/// The plugin's factory.
pub struct Notifications {
    manifest: Manifest,
}

impl Notifications {
    pub fn new() -> Self {
        let mut manifest = Manifest::new(
            PluginId::try_from(PLUGIN).expect("a valid plugin id"),
            "Notifications",
            "Tells the user's browsers and phone when a turn ends, and what an agent sends with jush notify.",
        );
        manifest.commands = commands::commands().manifest_commands();
        manifest.page = Some(
            Page::new("@jush-agent/plugin-notifications")
                .user_state(PageState::new::<NotificationsState>())
                .method(Method::new::<DismissCard, ()>("dismiss", Scope::Conversation)),
        );
        manifest.fixed = true;
        manifest.conversations = true;
        manifest.running = true;
        Self { manifest }
    }
}

impl Default for Notifications {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginFactory for Notifications {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn instance(&self, _: &UserId) -> Rc<dyn Plugin> {
        Rc::new(Instance {
            commands: commands::commands(),
            cards: Cards::default(),
        })
    }
}

/// One user's notifications plugin.
struct Instance {
    commands: CommandPlugin,
    cards: Cards,
}

fn encode(value: impl Serialize) -> Value {
    serde_json::to_value(value).expect("a message encodes as JSON")
}

/// Asks `message` of the server.
async fn ask<A: DeserializeOwned>(port: &PluginPort, message: ToServer) -> Result<A, PluginError> {
    let answer = port.starter(encode(message)).await?;
    serde_json::from_value(answer).map_err(|error| PluginError::failed(format!("the server's answer does not read: {error}")))
}

/// Sends `message` to the user's browsers.
pub(crate) async fn notify(port: &PluginPort, message: PushMessage, woken_by: Option<SentBy>) -> Result<Notified, PluginError> {
    ask(port, ToServer::Notify { message, woken_by }).await
}

/// How a notification would reach the user now.
pub(crate) async fn reach(port: &PluginPort) -> Result<Reach, PluginError> {
    ask(port, ToServer::Reach {}).await
}

/// Notifies of `ended`, a turn the user asked for that ended as
/// `conversation` stopped running; nothing for a turn the user stopped and
/// for a conversation gone meanwhile.
async fn turn_ended(port: &PluginPort, conversation: ConversationId, ended: EndedTurn) -> Result<(), PluginError> {
    if ended.outcome == TurnOutcome::Stopped {
        return Ok(());
    }
    let Some(ListedFacts { title, .. }) = listed(port, &conversation).await? else {
        return Ok(());
    };
    let turn = ended.id.as_str().to_owned();
    let message = if ended.outcome == TurnOutcome::Failed {
        PushMessage::TurnFailed { conversation_id: conversation, title, turn }
    } else {
        PushMessage::TurnFinished {
            conversation_id: conversation,
            title,
            turn,
            answer_start: ended.answer.map(|answer| answer.chars().take(ANSWER_START_CHARS).collect()),
        }
    };
    notify(port, message, None).await?;
    Ok(())
}

impl Plugin for Instance {
    fn call(&self, request: Request, port: PluginPort) -> LocalBoxFuture<'_, Result<Reply, PluginError>> {
        Box::pin(async move {
            match request {
                Request::Command { invocation, .. } => {
                    self.commands.check(&invocation)?;
                    let code = commands::run(&self.cards, *invocation, &port).await?;
                    Ok(Reply::Exit { code })
                }
                Request::ConversationRunning { conversation, asked_turn, .. } => {
                    if let Some(ended) = asked_turn {
                        turn_ended(&port, conversation, ended).await?;
                    }
                    Ok(Reply::Done)
                }
                Request::PageState { conversation: None, .. } => Ok(Reply::State {
                    state: encode(NotificationsState { cards: self.cards.shown(&port).await? }),
                }),
                Request::PageState { conversation: Some(_), .. } => Err(PluginError::undeclared("conversation state")),
                Request::PageCall { method, conversation, .. } => match (method.as_str(), conversation) {
                    ("dismiss", Some(conversation)) => {
                        self.cards.dismiss(&port, &conversation).await?;
                        Ok(Reply::Result { result: Value::Null })
                    }
                    (method, _) => Err(PluginError::failed(format!("the plugin has no method \"{method}\" here"))),
                },
                Request::Starter { message, .. } => {
                    let message: FromServer = serde_json::from_value(message)
                        .map_err(|error| PluginError::failed(format!("the server's message does not read: {error}")))?;
                    match message {
                        FromServer::Taken {} => self.cards.clear(&port).await?,
                    }
                    Ok(Reply::Result { result: Value::Null })
                }
                Request::ConversationDeleted { conversation, .. } => {
                    self.cards.forget(&port, &conversation).await?;
                    Ok(Reply::Done)
                }
                // A fork's agent finds out for itself, and an archived
                // conversation keeps its card.
                Request::ConversationCreated { .. }
                | Request::ConversationForked { .. }
                | Request::ConversationMoved { .. } => Ok(Reply::Done),
                Request::Opened { .. } => Err(PluginError::undeclared("opened")),
                Request::BeforeCommand { .. } => Err(PluginError::undeclared("before command")),
                Request::BeforeRun { .. } => Err(PluginError::undeclared("before run")),
                Request::Subagents { .. } => Err(PluginError::undeclared("subagents")),
                Request::ReadableHistory { .. } => Err(PluginError::undeclared("readable history")),
                Request::ShellDevice { .. } => Err(PluginError::undeclared("shell device")),
                Request::Context { .. } => Err(PluginError::undeclared("context source")),
                Request::ProjectSearch { .. } => Err(PluginError::undeclared("project search")),
                Request::WorkingDirectorySearch { .. } => Err(PluginError::undeclared("working directory search")),
                Request::HomeSearch { .. } => Err(PluginError::undeclared("home search")),
                Request::TabClosed { .. } => Err(PluginError::undeclared("tab kind")),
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
