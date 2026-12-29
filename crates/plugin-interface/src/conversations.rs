//! What a plugin reads of the user's conversations and does in them outside
//! a turn: it sends an agent a message, follows that message's turn, runs a
//! command where an agent works and hands it files, as Jush's schedules do.

use jush_shared_types::{B64Bytes, BlobRef, BlockId, NodeId, Nullable, Timestamp};
use jush_web_api_protocol::conversations::TurnOutcome;
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// How a plugin's message reaches an agent ([`crate::PortMessage::Send`]).
/// Each way opens a turn at once when none runs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Delivery {
    /// It waits behind the running turn and what waits there, and opens a
    /// turn of its own, as a message from the composer does.
    #[default]
    Queue,
    /// It ends the running turn at its next boundary and opens the next one,
    /// as a waiting message the user sends now does.
    Now,
    /// It joins the next request without interrupting the running turn.
    Steer {
        /// Notify the user when this work ends.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        unread: bool,
        /// Preserve the order of inputs with the same value of this fact.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        order_by: Option<String>,
    },
    /// It joins the running turn at its next boundary, as another agent's
    /// message does, and cuts nothing short.
    Join {
        /// What the model reads before the text, such as who sent it, and
        /// the page does not show.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lead: Option<String>,
        /// It tells of the end of something the agent's work waited for. The
        /// turn it opens is then one the user asked for when that work was;
        /// the turn any other message of a plugin opens is not, and notifies
        /// nobody.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        continues: bool,
    },
}

impl Delivery {
    pub fn unread(&self) -> bool {
        matches!(self, Self::Steer { unread: true, .. })
    }
}

/// Where a turn stands, by the id of the message that started it, or that
/// joined it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "state",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum TurnStanding {
    /// Its message waits for the agent to take it, or for a failed turn that
    /// took it to go on.
    Queued,
    Running,
    /// It ended; a turn the user stopped tells what the agent wrote before the
    /// Stop.
    Ended { turn: EndedTurn },
}

/// The error that ended a turn, as its `error` block says it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TurnError {
    pub message: String,
    /// Its code, such as `overloaded`; none when it has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

/// An agent's turn that ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EndedTurn {
    /// The block that ended it, and when.
    pub id: BlockId,
    pub at: Timestamp,
    pub outcome: TurnOutcome,
    /// The agent's last text; none for a turn that wrote none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// The error a failed turn ended with; none for another, and for a
    /// failed one whose error was not recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<TurnError>,
}

/// An execution reached rest and its exact end is on the saved path.
/// `at` is when the work came to rest, not when a save finally succeeded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SavedRest {
    pub end: EndedTurn,
    pub at: Timestamp,
    #[schemars(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
    pub revision: u64,
}

/// The most of an answer a message to an agent carries, for the agent's
/// context window, which the vendor limits.
pub const ANSWER_BYTES: usize = 16 * 1024;

/// What the sender reads of a message that `shown` holds until its vendor
/// takes requests again.
pub fn delivered(shown: &str, until: Timestamp) -> String {
    format!(
        "Delivered to {shown}. Its provider refuses requests until {}; it goes on with the message then.",
        jush_shared_types::output::instant(until)
    )
}

/// `conversation`, titled `title`, as a message to an agent names it: its
/// title in quotes and its id, or its id alone while it has no title.
pub fn conversation_name(conversation: &ConversationId, title: Option<&str>) -> String {
    match title {
        Some(title) => format!("conversation \u{201c}{title}\u{201d} ({conversation})"),
        None => format!("conversation {conversation}"),
    }
}

/// How `turn` of `conversation` ended, as a message to an agent says it
/// after its subject: "ended with an answer:" and the answer's first 16 KB,
/// with where the rest is read when it is longer; "failed: " and the error;
/// or "was stopped by the user.".
pub fn turn_end_words(conversation: &ConversationId, turn: &EndedTurn) -> String {
    match turn.outcome {
        TurnOutcome::Finished => match &turn.answer {
            Some(answer) => {
                let (shown, cut) = first_bytes(answer, ANSWER_BYTES);
                let mut text = format!("ended with an answer:\n\n{}", shown.trim_end());
                if cut {
                    text.push_str(&format!(
                        "\n\n(Its first 16 KB; `jush history search --conversation {conversation} --from agent <words of it>` finds its index, and `jush history read --conversation {conversation} <index>..<index>` prints it whole.)"
                    ));
                }
                text
            }
            None => "ended without a written answer.".to_owned(),
        },
        TurnOutcome::Failed => format!(
            "failed: {}",
            turn.error.as_ref().map_or("no reason was recorded", |error| error.message.as_str())
        ),
        TurnOutcome::Stopped => "was stopped by the user.".to_owned(),
    }
}

/// The first `limit` bytes of `text`, to a whole character, and whether
/// any were left out.
pub fn first_bytes(text: &str, limit: usize) -> (&str, bool) {
    if text.len() <= limit {
        return (text, false);
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}

/// An agent of a conversation: the main agent, numbered 0, or a subagent. A
/// side question's node is none, as its work is the main agent's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentFacts {
    pub id: NodeId,
    /// Its number in the conversation, as the Agents window names it.
    #[schemars(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
    pub number: u64,
    /// What it was started to do; empty for the main agent and for a
    /// subagent started without a description.
    pub description: String,
}

/// The agent a command runs for, as a plugin that decides on commands sees
/// it ([`crate::Request::BeforeCommand`]). A side question's command is the
/// main agent's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CallingAgent {
    pub id: NodeId,
    /// Its number in the conversation, 0 for the main agent.
    #[schemars(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
    pub number: u64,
    /// The name of the profile it was started with; null for the main agent
    /// and for a subagent started without one.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    pub profile: Option<String>,
    /// What it was started to do; empty for the main agent and for a
    /// subagent started without a description.
    pub description: String,
    /// The agents above it, nearest first, the main agent last; empty for
    /// the main agent.
    pub ancestors: Vec<AncestorAgent>,
}

/// An agent above the one a command runs for: the facts of
/// [`CallingAgent`] but its own ancestors, which follow it in the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AncestorAgent {
    pub id: NodeId,
    #[schemars(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
    pub number: u64,
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    pub profile: Option<String>,
    pub description: String,
}

/// How a command a plugin ran where an agent works ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum CommandRun {
    /// It exited: its status, the SHA-256 of its whole standard output in
    /// hexadecimal, and the output's last bytes, as many as asked.
    Exited { status: i32, digest: String, tail: B64Bytes },
    /// It ran past its time and was stopped.
    TimedOut,
    /// The device where the agent works is offline.
    Offline { device: String },
    /// It could not run, or the device lost it, for this reason.
    Failed { message: String },
}

/// A file for an agent's scratch directory, from a blob of the user's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScratchFile {
    /// Its name, which a taken one changes.
    pub name: String,
    pub blob: BlobRef,
}

/// What a plugin reads of a conversation, from its record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConversationFacts {
    /// Its id as the conversation spells it, which an id asked in another
    /// case finds.
    pub id: ConversationId,
    /// Its primary device; none for a Cloud that was never made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<DeviceId>,
    /// The directory it works in there.
    pub directory: String,
}

/// Which page of an agent's transcript a plugin reads
/// ([`crate::PortMessage::Transcript`]), of at most a thousand blocks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum TranscriptAt {
    /// The latest page.
    #[default]
    Latest,
    /// The page that ends right before the block at `index`, while that is
    /// still `edge`, the first block of the page the plugin holds.
    Before { index: u32, edge: BlockId },
    /// The page that starts right after the block at `index`, while that is
    /// still `edge`, the last block of the page the plugin holds.
    After { index: u32, edge: BlockId },
    /// The page around the block `block`.
    Around { block: BlockId },
}

/// Whether the device where an agent works runs its commands now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Reach {
    /// It is online, or it is the Cloud, which a message wakes.
    Online,
    /// It is a paired device whose runner did not come back, by its name.
    Offline { device: String },
}
