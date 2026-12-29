//! How the work a message started ends and what goes back to the sender.

pub(crate) use jush_plugin_interface::{ConversationSender as Sender, conversation_notice_lead as notice_lead};
use jush_plugin_interface::{EndedTurn, conversation_name, turn_end_words};
use jush_shared_types::{NodeId, Timestamp, TurnId};
use jush_web_api_protocol::conversations::TurnOutcome;
use jush_web_api_protocol::ids::ConversationId;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Notice {
    pub id: TurnId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<Timestamp>,
    pub text: String,
    pub facts: Map<String, Value>,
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
            at: match told { Told::Ended(turn) => Some(turn.at), _ => None },
            id: TurnId::try_from(format!("done:{conversation}:{end}:{sender}")).expect("a notice's id is not empty"),
            text,
            facts: facts(NoticeFacts { conversation, title, ended }),
        }
    }
}
