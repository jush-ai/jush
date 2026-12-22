//! A message from another conversation: what the agent that takes it reads
//! before its words, and the facts the page draws above them.
//!
//! The sender's title and description, which agents write, are read as JSON,
//! escaped, so no agent's text reads as Jush's own.

use jush_plugin_interface::{EndedTurn, conversation_name, turn_end_words};
use jush_shared_types::{BlockId, NodeId, TurnId};
use jush_web_api_protocol::conversations::TurnOutcome;
use jush_web_api_protocol::ids::ConversationId;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// What every message's lead ends its instruction with.
const TAKE: &str = "Use this information to continue your work; no separate acknowledgement is required.";

/// An agent as it sends a message to another conversation.
#[derive(Debug, Clone)]
pub(crate) struct Sender {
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

/// What the page draws of the notice that another conversation's work ended.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct NoticeFacts<'a> {
    conversation: &'a ConversationId,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<&'a str>,
    ended: TurnOutcome,
}

fn facts(facts: impl Serialize) -> Map<String, Value> {
    match serde_json::to_value(facts).expect("a message's facts encode as JSON") {
        Value::Object(facts) => facts,
        _ => unreachable!("a message's facts are an object"),
    }
}

impl Sender {
    pub(crate) fn facts(&self) -> Map<String, Value> {
        facts(MessageFacts {
            conversation: &self.conversation,
            title: self.title.as_deref(),
            agent: self.number,
            node: (self.number != 0).then_some(&self.agent),
            origin: self.call.as_ref(),
        })
    }

    /// Who sends the message and how it is answered; with `wakes`, the end of
    /// the work it starts goes back by itself.
    pub(crate) fn lead(&self, wakes: bool) -> String {
        let (sender, back, answer) = match self.number {
            0 => ("an agent".to_owned(), "that conversation", format!("`jush conversation send {}`", self.conversation)),
            number => (
                format!("agent {number}"),
                "that agent",
                format!("`jush conversation send {} --agent {number}`", self.conversation),
            ),
        };
        let answered = if wakes {
            format!(
                "When the work it asks for ends, the last answer of this conversation\u{2019}s main agent goes back to {back}; send to it with {answer} only what it needs before then."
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

/// How the work a message started ended, or why it never will.
#[derive(Debug, Clone)]
pub(crate) enum Told {
    /// The conversation stopped after it, its last turn so.
    Ended(EndedTurn),
    /// The conversation no longer holds the message.
    Removed,
    /// The conversation was deleted.
    Deleted,
}

/// The notice that wakes a message's sender, as it is sent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Notice {
    pub id: TurnId,
    pub text: String,
    pub facts: Map<String, Value>,
}

/// What the agent that takes a notice reads before it.
pub(crate) fn notice_lead() -> String {
    format!(
        "Another conversation of the user, where this agent sent a message that asked to wake it: how the work the message started there ended, with its last answer, or why it never will.\n{TAKE}"
    )
}

impl Notice {
    /// The notice for the agent `sender` of `told`, whose message `message`
    /// went to `conversation`, titled `title`.
    ///
    /// Its id names the end it tells and the agent it wakes, so an agent whose
    /// messages the same turn took hears of its end once.
    pub(crate) fn new(conversation: &ConversationId, title: Option<&str>, message: &TurnId, sender: &NodeId, told: &Told) -> Self {
        let name = conversation_name(conversation, title);
        let (end, ended, text) = match told {
            Told::Ended(turn) => (
                turn.id.as_str(),
                turn.outcome,
                format!(
                    "The work a message from this agent started in {name} ended; its last turn {}",
                    turn_end_words(conversation, turn)
                ),
            ),
            Told::Removed => (
                message.as_str(),
                TurnOutcome::Stopped,
                format!("The {name} no longer holds a message from this agent: the user edited the conversation before it."),
            ),
            Told::Deleted => (
                message.as_str(),
                TurnOutcome::Stopped,
                format!("The {name} was deleted before the work a message from this agent started ended."),
            ),
        };
        Self {
            id: TurnId::try_from(format!("done:{conversation}:{end}:{sender}")).expect("a notice's id is not empty"),
            text,
            facts: facts(NoticeFacts { conversation, title, ended }),
        }
    }
}

