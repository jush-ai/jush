//! The address of the board an operation read. A conversation's own choice
//! is not overwritten by its project's. The server reads and checks this
//! address on the same writer that moves conversations and commits switches.

use jush_plugin_interface::{PluginError, PluginPort};
use jush_web_api_protocol::ids::{ConversationId, ProjectId};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::store::KeptConversation;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pool {
    pub project: ProjectId,
    pub workflow: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Owner {
    Conversation(ConversationId),
    Project(Pool),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct View {
    pub owner: Owner,
    pub member: Option<u64>,
    pub revision: Option<u64>,
    pub kept: KeptConversation,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum ToServer {
    Initial { conversation: ConversationId, choice: crate::protocol::WorkflowChoice, inherited: bool },
    Read { conversation: ConversationId },
    Write { conversation: ConversationId, view: View, job: Option<String> },
    Knows { conversation: ConversationId, number: u64 },
    /// The files at a worker's home, not at a directory it visits.
    Files { conversation: ConversationId },
}

impl ToServer {
    pub(crate) async fn ask<T: DeserializeOwned>(self, port: &PluginPort) -> Result<T, PluginError> {
        let answer = port.starter(serde_json::to_value(self).expect("a workflow request encodes")).await?;
        serde_json::from_value(answer).map_err(|error| PluginError::failed(format!("the answer does not read: {error}")))
    }
}

pub(crate) async fn view(port: &PluginPort, conversation: &ConversationId) -> Result<View, PluginError> {
    ToServer::Read { conversation: conversation.clone() }.ask(port).await
}
