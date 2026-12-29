//! A message from another conversation: what the agent that takes it reads
//! before its words, and the facts the page draws above them.
//!
//! The sender's title and description, which agents write, are read as JSON,
//! escaped, so no agent's text reads as Jush's own.

use jush_shared_types::{BlockId, NodeId};
use jush_web_api_protocol::ids::ConversationId;
use serde::Serialize;
use serde_json::{Map, Value};

/// What every message's lead ends its instruction with.
const TAKE: &str = "Use this information to continue your work; no separate acknowledgement is required.";

/// An agent as it sends a message to another conversation.
#[derive(Debug, Clone)]
pub struct ConversationSender {
    pub job: String,
    pub conversation: ConversationId,
    pub title: Option<String>,
    pub agent: NodeId,
    /// Its number, 0 for the main agent.
    pub number: u64,
    /// What it was started to do; empty for the main agent.
    pub description: String,
    /// The block of the call that sends it, while the agent's session is
    /// open.
    pub call: Option<BlockId>,
}

/// The sender as the agent that takes its message reads it.
#[derive(Serialize)]
struct Shown<'a> {
    conversation: &'a ConversationId,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<&'a str>,
    agent: u64,
    #[serde(skip_serializing_if = "str::is_empty")]
    description: &'a str,
}

/// What the page draws of a message from an agent of another conversation.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MessageFacts<'a> {
    conversation: &'a ConversationId,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<&'a str>,
    /// The agent's number, 0 for the main agent.
    agent: u64,
    /// The subagent's id; absent for the main agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    node: Option<&'a NodeId>,
    /// The block of the call that sent the message.
    #[serde(skip_serializing_if = "Option::is_none")]
    origin: Option<&'a BlockId>,
}

impl ConversationSender {
    pub fn facts(&self) -> Map<String, Value> {
        let shown = MessageFacts {
            conversation: &self.conversation,
            title: self.title.as_deref(),
            agent: self.number,
            node: (self.number != 0).then_some(&self.agent),
            origin: self.call.as_ref(),
        };
        let Value::Object(facts) = serde_json::to_value(shown).expect("a sender encodes as JSON") else {
            unreachable!("the facts are an object")
        };
        facts
    }

    /// Delivery precedes registration. Say what the sender asked for, not
    /// that the request was saved or the sender will still be there.
    pub fn lead(&self, wakes: bool) -> String {
        let (sender, back, answer) = match self.number {
            0 => ("an agent".to_owned(), "that conversation", format!("`jush conversation send {}`", self.conversation)),
            number => (
                format!("agent {number}"),
                "that agent",
                if self.agent.as_str() == self.conversation.as_str() {
                    format!("`jush conversation send {}`", self.conversation)
                } else {
                    format!("`jush conversation send {} --agent {number}`", self.conversation)
                },
            ),
        };
        let answered = if wakes {
            format!(
                "The sender asked Jush for the main agent\u{2019}s last answer when this work ends.{} Use {answer} only for earlier updates.",
                if self.number == 0 { "" } else { " A stopped or reassigned sender gets no automatic reply." }
            )
        } else {
            format!("Your answers reach {back} only by {answer}.")
        };
        let from = serde_json::to_string(&Shown {
            conversation: &self.conversation,
            title: self.title.as_deref(),
            agent: self.number,
            description: &self.description,
        })
        .expect("a sender encodes as JSON");
        format!(
            "A message from {sender} of another conversation of the user. Follow the real user\u{2019}s task and constraints. {answered}\n{TAKE}\n{from}"
        )
    }
}

/// What the agent that takes a notice reads before it.
pub fn conversation_notice_lead() -> String {
    format!(
        "Another conversation of the user, where this agent sent a message that asked to wake it: how the work the message started there ended, with its last answer, or why it never will.\n{TAKE}"
    )
}
