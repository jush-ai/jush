//! A program can repeat a send whose reply it lost. Resolve the private
//! address in the plugin; the session and its store check the message ID.

use jush_core::Core;
use jush_core_device_access::root_of;
use jush_plugin_host::RunAsk;
use jush_plugin_interface::{PortFailure, RunAction, RunMessage};
use jush_shared_types::{Attribution, BlockId, NodeId, QueuedMessage, TurnId, UserContentBlock};
use jush_web_api_protocol::conversations::{SubagentMessage, SubagentMessageAnswer};
use jush_web_api_protocol::ids::ConversationId;

use crate::Runtime;

/// Why a message to a subagent was not taken.
#[derive(Debug, thiserror::Error)]
pub enum SubagentMessageRefusal {
    #[error("the conversation has no such subagent")]
    NoSubagent,
    #[error("the main agent takes messages as the conversation's")]
    MainAgent,
    /// The subagent refused it, as one that is stopping does.
    #[error("{0}")]
    Refused(String),
    /// A plugin of the program refused it.
    #[error("{0}")]
    RunRefused(String),
    #[error("{0}")]
    Failed(String),
    #[error("the backend is shutting down")]
    Closing,
}

impl Runtime {
    pub async fn message_subagent(
        &self, core: &Core, id: &ConversationId, node: &NodeId, message: SubagentMessage,
    ) -> Result<SubagentMessageAnswer, SubagentMessageRefusal> {
        use SubagentMessageRefusal as Refusal;
        if node == &root_of(id) { return Err(Refusal::MainAgent) }
        let member = self.descendants(id).await
            .map_err(|error| Refusal::Failed(error.to_string()))?.into_iter()
            .find(|member| member.conversation_id.as_str() == node.as_str()).ok_or(Refusal::NoSubagent)?;
        let asked = RunAsk {
            conversation: id.clone(), action: RunAction::Message, agent: Some(node.clone()),
            message: Some(RunMessage { text: message.text.clone(), sent_by: None }),
            attribution: Attribution { labels: message.labels.clone(), assignment_id: message.assignment_id.clone() },
        };
        core.plugins().before_run(asked).await.map_err(Refusal::RunRefused)?;
        let id = message.id.unwrap_or_else(|| {
            BlockId::try_from(uuid::Uuid::new_v4().simple().to_string()).expect("a UUID is not empty")
        });
        let input = QueuedMessage {
            id: TurnId::try_from(id.as_str()).expect("a message has an id"),
            content: vec![UserContentBlock::Text { text: message.text }], comments: Vec::new(),
            sent_by: None, labels: message.labels, assignment_id: message.assignment_id,
        };
        core.post_message(&member.conversation_id, input).await.map_err(|error| match error {
            _ if core.is_closing() => Refusal::Closing,
            PortFailure::Refused(error) => Refusal::Refused(error.to_string()),
            PortFailure::Port(error) => Refusal::Failed(error.to_string()),
        })?;
        Ok(SubagentMessageAnswer { id })
    }
}
