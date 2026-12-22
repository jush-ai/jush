//! What the plugins of Jush's server ask of the user's list of
//! conversations, and what it tells them.
//!
//! The server keeps the list (`crates/backend-conversation-list`); a core
//! knows none. A plugin that names a conversation by its title, or follows
//! its archive, asks for it as a message to whoever runs its core
//! ([`PortMessage::Starter`](jush_plugin_interface::PortMessage::Starter)),
//! beside the messages of its own that it and the server agree on.
//!
//! ```text
//! plugin ──ListAsk, through its port──► server ──► the user's list
//! plugin ◄──────FromList, a starter's message────── server
//! ```

use jush_plugin_interface::{PluginPort, PortFailure, PortRefusal};
use jush_web_api_protocol::ids::{ConversationId, ProjectId, WorkspaceId};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What any plugin of the server asks of the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ListAsk {
    /// How the list shows `conversation`; answered with [`ListedFacts`], null
    /// for a conversation the user does not have.
    Listed { conversation: ConversationId },
    /// The user's workspaces; answered with [`UserWorkspaces`].
    Workspaces {
        /// The conversation whose workspace is `current`.
        conversation: Option<ConversationId>,
    },
}

/// A conversation as the list shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListedFacts {
    /// Its id as the conversation spells it.
    pub id: ConversationId,
    /// None before it has one.
    pub title: Option<String>,
    pub archived: bool,
    /// The project it is in; none outside projects.
    pub project: Option<ListedProject>,
}

/// The project a conversation is in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListedProject {
    pub id: ProjectId,
    /// Its own directory, which the conversation works in unless it works
    /// in a linked worktree of it.
    pub directory: String,
    /// Whether the conversation works in a linked worktree of it.
    pub worktree: bool,
}

/// The user's workspaces, in the user's order, and the one a conversation is
/// in.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UserWorkspaces {
    pub workspaces: Vec<WorkspaceName>,
    pub current: Option<WorkspaceId>,
}

/// A workspace and its name as Jush's commands say it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkspaceName {
    pub id: WorkspaceId,
    pub name: String,
}

/// What the server tells the plugins that follow the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum FromList {
    /// The user archived or restored `conversation`.
    Archived { conversation: ConversationId, archived: bool },
}

/// How the list shows `conversation`; none for a conversation the user does
/// not have.
pub async fn listed(port: &PluginPort, conversation: &ConversationId) -> Result<Option<ListedFacts>, PortFailure> {
    ask(port, ListAsk::Listed { conversation: conversation.clone() }).await
}

/// The user's workspaces, with the one `conversation` is in.
pub async fn workspaces(port: &PluginPort, conversation: Option<&ConversationId>) -> Result<UserWorkspaces, PortFailure> {
    ask(port, ListAsk::Workspaces { conversation: conversation.cloned() }).await
}

async fn ask<T: DeserializeOwned>(port: &PluginPort, ask: ListAsk) -> Result<T, PortFailure> {
    let answer = port.starter(encode(&ask)).await?;
    serde_json::from_value(answer).map_err(|error| {
        PortFailure::Refused(PortRefusal::Starter {
            message: format!("the server's answer does not read: {error}"),
        })
    })
}

/// `message` as it crosses.
pub fn encode(message: &impl Serialize) -> Value {
    serde_json::to_value(message).expect("a message encodes as JSON")
}
