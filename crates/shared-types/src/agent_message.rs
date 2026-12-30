//! Input one agent of a tree sends another.
//!
//! The input is one of:
//!
//! - an explicit message, or the notice of a child's end, which carries what the
//!   child wrote; an explicit message may come from an agent of another
//!   conversation of the user (`jush conversation send`), and so may the notice
//!   that the turn such a message asked about ended, which carries the turn's
//!   last answer (`--wake-when-done`);
//! - the user's decision on a permission request, which reaches the agent that
//!   asked the same way;
//! - the user's move of the conversation, which the user tells the root of;
//! - Jush's notice that a move the agent asked for failed
//!   (`crates/backend-device-access/src/transition.rs`);
//! - a plugin's notice of what happened in it without the agent
//!   (`PluginPort::tell_agent` in `crates/plugin-interface/src/port.rs`).
//!
//! It is structured input, neither a human message nor the receiving agent's
//! output. The supervisor supplies the sender from the invoking node, so a
//! model cannot impersonate another sender by writing an identifier into the
//! body. The source is data that neither replay nor the web app parses out of a
//! text prefix.
//!
//! A completion's ID names the child and the round, so it identifies exactly
//! one round of one child. A completion tells how the round ended and carries
//! every text the child wrote in it, whole and in order, and for a failed one
//! the reason Jush gives for the failure after them. Editing and Fork are not
//! offered on a receipt, and compaction keeps what it tells as context, never
//! as a human instruction.

use std::{fmt, str::FromStr};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{BlockId, MAX_SAFE_INTEGER, NodeId, Timestamp, TurnId, is_blank};

/// A message between agents. The supervisor supplies the sender from the
/// invoking node, so a model cannot impersonate another sender.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentMessage {
    /// The id of the `agent_message` block the message becomes. A
    /// completion's id is its [`CompletionId`], or for the end of another
    /// conversation's turn, its [`done_id`]; a permission decision's is
    /// `permission:<request id>`; a move the user told of `moved:<revision>`,
    /// the execution-context revision the move made; a failed move's
    /// `move-failed:<move id>`; a plugin's `plugin:<plugin id>:<notice id>`.
    #[garde(custom(names_completed_round(&self.sender, &self.event)))]
    pub id: BlockId,
    /// The agent that sent it; none for the user's permission decision and
    /// move, Jush's notice of a failed move and a plugin's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(custom(sent_by_an_agent_unless_the_products(&self.event)), dive)]
    pub sender: Option<Sender>,
    #[garde(skip)]
    pub recipient_id: NodeId,
    /// When the message was sent; for a completion, when the child closed.
    #[garde(skip)]
    pub timestamp: Timestamp,
    /// The body: a completion's texts of the child's round, then a failed
    /// one's failure reason; it can be empty when the child wrote none. An
    /// explicit message is never empty.
    #[garde(custom(has_body_when_explicit(&self.event)))]
    pub content: String,
    #[garde(dive)]
    pub event: AgentMessageEvent,
    /// The block of the sender's transcript the message came from, which the
    /// receipt row's name brings into view: for an explicit message, the call
    /// that ran `jush agent send`; for a failed completion, the child's failure
    /// record, which an earlier release also named for a finished one, as its
    /// last answer. None for any other completion, for a failure with no record
    /// and for a message no agent sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(custom(comes_from_its_sender(&self.sender)))]
    pub origin: Option<BlockId>,
}

// A dispatch and an append must still be distinguishable from messages
// that can start a new assignment after a queue is restored.
const DISPATCH_PREFIX: &str = "dispatch:";
const APPEND_PREFIX: &str = "agent:";

impl TurnId {
    pub fn dispatch(nonce: &str) -> Self {
        Self::try_from(format!("{DISPATCH_PREFIX}{nonce}")).expect("a dispatch ID is not empty")
    }

    pub fn is_dispatch(&self) -> bool {
        self.as_str().starts_with(DISPATCH_PREFIX)
    }
}

impl AgentMessage {
    pub fn append_id(job: &str, invocation: &str) -> BlockId {
        BlockId::try_from(format!("{APPEND_PREFIX}{job}:{invocation}")).expect("an append ID is not empty")
    }

    /// The checkpoint format identifies a message to an existing
    /// assignment by the same prefix that `append_id` writes.
    pub fn is_append(&self) -> bool {
        matches!(self.event, AgentMessageEvent::Message {}) && self.id.as_str().starts_with(APPEND_PREFIX)
    }
}

/// Who sent an agent message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Sender {
    #[garde(skip)]
    pub id: NodeId,
    /// The number the model knows the sender by: 0 for the root.
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub number: u64,
    /// The sender's description; `root session` for the root.
    #[garde(skip)]
    pub description: String,
    /// The sender's round: 1 for its first run, one more at each reopen.
    #[garde(range(min = 1, max = MAX_SAFE_INTEGER))]
    pub round: u64,
    /// The conversation the sender is an agent of, when it is not the
    /// recipient's: `jush conversation send` reached the recipient from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(dive)]
    pub conversation: Option<SenderConversation>,
}

/// Another conversation of the user a message came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SenderConversation {
    /// The conversation's id, which also names its tree's root.
    #[garde(skip)]
    pub id: NodeId,
    /// Its title when the message was sent, as the recipient read it; none
    /// for a conversation that had none yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub title: Option<String>,
    /// The sender asked for the last answer (`--wake-when-done`). The
    /// request is registered separately, after delivery.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[garde(skip)]
    pub wakes: bool,
}

/// What an agent message is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum AgentMessageEvent {
    /// An explicit communication between live agents.
    Message {},
    /// A supervisor's notice of a child's end.
    Completion {
        #[garde(skip)]
        outcome: CompletionOutcome,
    },
    /// The decision on a permission request the recipient, or a subagent of
    /// it that closed since, raised. Only releases that asked the user for
    /// permissions sent it; transcripts still hold it.
    Permission {
        #[garde(skip)]
        outcome: PermissionOutcome,
        /// The actions of the request's categories joined with "and", such
        /// as `manage skills`, in English: what the receipt row says of a
        /// category the page has no words for.
        #[garde(length(min = 1))]
        action: String,
        /// The ids of the request's categories, such as `skills.manage`,
        /// which the page words the receipt row from; empty for a credential's
        /// use.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        #[garde(skip)]
        categories: Vec<String>,
        /// The saved credential whose use the request asked for; none for
        /// a request of categories.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[garde(skip)]
        credential: Option<String>,
        /// The device the request asked to reach, by the name it went by;
        /// none for a request of categories alone or a pairing.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[garde(skip)]
        device: Option<String>,
        /// The request asked to pair a computer and reach it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        #[garde(skip)]
        pairing: bool,
    },
    /// The user's move of the conversation, which the user told the root
    /// of; the receipt row names where it now runs.
    Moved {
        /// The device it runs on now, by the name the user knows it by.
        #[garde(length(min = 1))]
        device: String,
        /// The directory its work starts in there.
        #[garde(length(min = 1))]
        path: String,
        /// The device's home directory as its runner reported it, under which
        /// the receipt shortens the path to `~`; none before it reported one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[garde(skip)]
        home: Option<String>,
    },
    /// Jush's notice that a move the recipient asked for failed, which left
    /// the conversation where it was; the receipt row says `reason` after
    /// *Move failed* (`crates/backend-device-access/src/transition.rs`).
    MoveFailed {
        /// Why, as the message's text says it: `the project no longer exists`.
        #[garde(length(min = 1))]
        reason: String,
        /// Why, as the code of the refusal the page words it from, such as
        /// `project_not_found`; none for a failure no refusal names.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[garde(skip)]
        code: Option<String>,
    },
    /// A plugin's notice of what happened in it without the agent, such as
    /// a task the user went on with in its window; the receipt row says that
    /// it is from `plugin`, and names `subject`.
    Plugin {
        /// The plugin's name as Settings shows it: `Skydive`.
        #[garde(length(min = 1))]
        plugin: String,
        /// What the notice is about, by the name the user knows it by:
        /// `Browser t1`.
        #[garde(length(min = 1))]
        subject: String,
    },
}

impl AgentMessageEvent {
    /// Whether the user or Jush sends it rather than an agent: a permission
    /// decision, a move the user told of, a failed move or a plugin's notice,
    /// which wake the recipient while it is idle even after the user stopped
    /// its last turn.
    pub fn is_from_product(&self) -> bool {
        matches!(
            self,
            Self::Permission { .. } | Self::Moved { .. } | Self::MoveFailed { .. } | Self::Plugin { .. }
        )
    }
}

/// How a permission request was decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PermissionOutcome {
    /// The user allowed it.
    Allowed,
    /// The user denied it.
    Denied,
    /// Another conversation's agent reached the conversation, which granted
    /// the category it asked for without the user. Only releases up to
    /// 0.1.5960 decided so; their receipts in transcripts still say it.
    Reached,
}

serde_plain::derive_display_from_serialize!(PermissionOutcome);

/// How a child ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CompletionOutcome {
    Completed,
    Failed,
    Aborted,
}

serde_plain::derive_display_from_serialize!(CompletionOutcome);
serde_plain::derive_fromstr_from_deserialize!(CompletionOutcome);

/// A child's completion receipt names a round in a particular lifetime.
/// Older transcripts predate lifetimes and retain their original IDs.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CompletionId {
    pub lifetime: Option<String>,
    pub child: NodeId,
    pub round: u64,
}

const COMPLETION_PREFIX: &str = "subagent:";
const LIFETIME_PREFIX: &str = "assignment:";

const DONE_PREFIX: &str = "done:";

/// The id of the notice that the turn of `conversation`'s root ending at
/// `end` ended, for the agent `waking` of another conversation, whose
/// message asked about it: `done:<conversation>:<end>:<waking>`. One agent
/// hears of one end once, however many of its messages the turn took.
pub fn done_id(conversation: &NodeId, end: &BlockId, waking: &NodeId) -> BlockId {
    BlockId::try_from(format!("{DONE_PREFIX}{conversation}:{end}:{waking}")).expect("a done id is never empty")
}

impl CompletionId {
    /// The id of the block the receipt becomes.
    pub fn block_id(&self) -> BlockId {
        BlockId::try_from(self.to_string()).expect("a completion id is never empty")
    }
}

impl fmt::Display for CompletionId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.lifetime {
            Some(lifetime) => write!(formatter, "{LIFETIME_PREFIX}{lifetime}:{}:{}", self.child, self.round),
            None => write!(formatter, "{COMPLETION_PREFIX}{}:{}", self.child, self.round),
        }
    }
}

/// Why a text is not a [`CompletionId`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} is not a completion id")]
pub struct NotCompletionId(pub String);

impl FromStr for CompletionId {
    type Err = NotCompletionId;

    fn from_str(text: &str) -> Result<Self, NotCompletionId> {
        let refuse = || NotCompletionId(text.to_owned());
        let (lifetime, rest) = if let Some(key) = text.strip_prefix(LIFETIME_PREFIX) {
            let (nonce, rest) = key.split_once(':').ok_or_else(refuse)?;
            if nonce.len() != 32 || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) { return Err(refuse()) }
            (Some(nonce.to_owned()), rest)
        } else {
            (None, text.strip_prefix(COMPLETION_PREFIX).ok_or_else(refuse)?)
        };
        let (child, round) = rest.rsplit_once(':').ok_or_else(refuse)?;
        if round.is_empty() || !round.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(refuse());
        }
        let round: u64 = round.parse().map_err(|_| refuse())?;
        if round > MAX_SAFE_INTEGER {
            return Err(refuse());
        }
        let child = NodeId::try_from(child).map_err(|_| refuse())?;
        Ok(Self { lifetime, child, round })
    }
}

/// The user sends a permission decision and a move, Jush a failed move's
/// notice and a plugin's, and an agent every other message.
fn sent_by_an_agent_unless_the_products(
    event: &AgentMessageEvent,
) -> impl FnOnce(&Option<Sender>, &()) -> garde::Result + '_ {
    move |sender, _| {
        match (sender, event.is_from_product()) {
            (Some(_), true) => Err(garde::Error::new(
                "a permission decision, a move, a failed move's notice or a plugin's names no agent sender",
            )),
            (None, false) => Err(garde::Error::new("an agent message names its sender")),
            _ => Ok(()),
        }
    }
}

/// Only an agent's message comes from a block of its transcript.
fn comes_from_its_sender(
    sender: &Option<Sender>,
) -> impl FnOnce(&Option<BlockId>, &()) -> garde::Result + '_ {
    move |origin, _| match (origin, sender) {
        (Some(_), None) => Err(garde::Error::new(
            "a message no agent sent comes from no block",
        )),
        _ => Ok(()),
    }
}

/// A completion's id names the round of its sender that it completes, or
/// for another conversation's turn, the end it tells of ([`done_id`]).
fn names_completed_round<'a>(
    sender: &'a Option<Sender>,
    event: &'a AgentMessageEvent,
) -> impl FnOnce(&BlockId, &()) -> garde::Result + 'a {
    move |id, _| {
        let AgentMessageEvent::Completion { .. } = event else {
            return Ok(());
        };
        let Some(sender) = sender else {
            return Ok(());
        };
        if let Some(conversation) = &sender.conversation {
            let prefix = format!("{DONE_PREFIX}{}:", conversation.id);
            if !id.as_str().starts_with(&prefix) {
                return Err(garde::Error::new(format!(
                    "the end of another conversation's turn has an id that starts {prefix}"
                )));
            }
            return Ok(());
        }
        let expected = CompletionId {
            lifetime: id.as_str().parse::<CompletionId>().ok().and_then(|key| key.lifetime),
            child: sender.id.clone(),
            round: sender.round,
        };
        if id.as_str() != expected.to_string() {
            return Err(garde::Error::new(format!(
                "a completion's id must be {expected}, the round it completes"
            )));
        }
        Ok(())
    }
}

/// An explicit message, a permission decision and a move have a body.
fn has_body_when_explicit(
    event: &AgentMessageEvent,
) -> impl FnOnce(&str, &()) -> garde::Result + '_ {
    move |content, _| {
        if let AgentMessageEvent::Completion { .. } = event {
            return Ok(());
        }
        if is_blank(content) {
            return Err(garde::Error::new(
                "an explicit agent message must not be empty",
            ));
        }
        Ok(())
    }
}
