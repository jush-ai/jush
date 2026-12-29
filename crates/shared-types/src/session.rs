//! What a session shows beside its transcript: its phase, the messages
//! waiting to run, and the human steers it accepted but has not yet
//! written.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::rust::unwrap_or_skip;

use crate::{
    BlockId, MAX_SAFE_INTEGER, ModelSelection, Nullable, TurnId, UserContentBlock,
};

/// What a session is doing, as clients see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SessionPhase {
    Idle,
    Running,
    Compacting,
    /// A compaction the session ran by itself while idle, before its prompt
    /// cache expired: the conversation shows it as `compacting`, but nothing
    /// counts it as the conversation's work, which nobody asked for.
    CompactingIdle,
}

serde_plain::derive_display_from_serialize!(SessionPhase);
serde_plain::derive_fromstr_from_deserialize!(SessionPhase);

/// How full the session's next request is, as compaction estimates it, with
/// the window its thresholds use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ContextUsage {
    /// The estimate of the next request, in tokens.
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub tokens: u64,
    /// The window the thresholds use, in tokens; null for a model that
    /// reports none.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<u64>")]
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub window: Option<u64>,
    /// The estimate from which a `compact` frame is taken; null when any is.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<u64>")]
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub compact_from: Option<u64>,
    /// Whether the vendor's harness keeps the context and compacts it
    /// itself, so no `compact` frame is taken at any estimate.
    #[garde(skip)]
    pub kept_by_vendor: bool,
    /// What fills the context, one figure each in the order of
    /// `ContextRowKind`, which the card sorts largest first, a row with no
    /// tokens left out. The rows before the compaction buffer add up to
    /// the estimate, or to more when the rows above Messages alone do.
    #[garde(dive)]
    pub rows: Vec<ContextRow>,
    /// The account the node's requests use under account rotation
    /// (`crates/provider-registry/src/rotation.rs`), whose windows the context card
    /// shows; null when the entry has none or the node has not chosen one
    /// yet.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    #[garde(skip)]
    pub account: Option<String>,
}

/// One row of what fills the context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ContextRow {
    #[garde(skip)]
    pub kind: ContextRowKind,
    /// The source whose blocks a `context` row counts, such as a plugin's
    /// id; absent on another row.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "String")]
    #[garde(skip)]
    pub source: Option<String>,
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub tokens: u64,
    /// Whether the row is counted from text, which the card says with `~`;
    /// the compaction buffer and the free space are exact.
    #[garde(skip)]
    pub estimated: bool,
}

/// What a row of the context covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum ContextRowKind {
    /// Everything else the request carries: the estimate less every row
    /// above, never below zero.
    Messages,
    /// The system prompt but its capability index, and the tools'
    /// definitions.
    SystemPrompt,
    /// The capability index.
    Commands,
    /// The context blocks replayed of one source, which the row names.
    Context,
    /// The replayed summary of the last compaction.
    Summary,
    /// The room the token threshold keeps: the window less the threshold.
    CompactionBuffer,
    /// What is left: the window less the rows above and the buffer.
    FreeSpace,
}

impl ContextUsage {
    /// Whether the user may compact now.
    pub fn admits_compaction(&self) -> bool {
        !self.kept_by_vendor && self.compact_from.is_none_or(|from| self.tokens >= from)
    }
}

/// The labels and the assignment of a piece of work, as the block that
/// handed it names them ([`crate::Block::labels`],
/// [`crate::Block::assignment_id`]): a command keeps the call's, and its
/// reports name them. Of a message a program sends, the assignment it names,
/// which it opens its turn in ([`opened_assignment`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Attribution {
    pub labels: crate::Labels,
    pub assignment_id: Option<TurnId>,
}

/// The assignment a message of the id `message` that opens a turn opens it
/// in: `named`, the one its program named, else one of its own id.
pub fn opened_assignment(named: Option<TurnId>, message: &TurnId) -> Option<TurnId> {
    Some(named.unwrap_or_else(|| message.clone()))
}

/// A message waiting in the queue; the checkpoint keeps the queue. The page
/// derives the text it shows from the content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QueuedMessage {
    /// The message's id, which becomes its turn's id.
    #[garde(skip)]
    pub id: TurnId,
    #[garde(dive)]
    pub content: Vec<UserContentBlock>,
    /// The comments sent with it, which its `user` block keeps; omitted when
    /// there are none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[garde(dive)]
    pub comments: Vec<crate::MessageComment>,
    /// The plugin that sent it, which its `user` block keeps; absent for a
    /// message the user or a program wrote.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "serde_with::rust::unwrap_or_skip"
    )]
    #[schemars(with = "crate::SentBy")]
    #[garde(dive)]
    pub sent_by: Option<crate::SentBy>,
    /// The labels its program gave it, which its `user` block keeps; omitted
    /// when there are none.
    #[serde(default, skip_serializing_if = "crate::Labels::is_empty")]
    #[garde(custom(crate::check_labels))]
    pub labels: crate::Labels,
    /// The assignment it is part of, which its `user` block keeps: its own id
    /// for one that opens one, the work's for one that continues it; absent
    /// when it names none.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "serde_with::rust::unwrap_or_skip"
    )]
    #[schemars(with = "TurnId")]
    #[garde(skip)]
    pub assignment_id: Option<TurnId>,
}

/// A call the model is writing: the provider opened it and has not handed
/// it over whole. It is never saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase")]
pub struct PendingCall {
    /// The call's tool-use ID, which its `tool_call` block will have.
    #[garde(length(min = 1))]
    pub tool_use_id: String,
    #[garde(length(min = 1))]
    pub tool_name: String,
    /// The call's `description` once the model has written that string
    /// whole; null until then.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "crate::Nullable<String>")]
    #[garde(skip)]
    pub description: Option<String>,
}

/// A steer from the user, a program or a plugin that the session accepted but
/// has not yet written into the transcript. The checkpoint keeps it as a
/// queued message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase")]
pub struct PendingSteer {
    /// The steer's id, which its `steer` block will have, or, when it opens a
    /// turn of its own, that turn's id.
    #[garde(skip)]
    pub id: BlockId,
    /// The turn that is to read the steer: the running turn, or the one it
    /// opens when no turn runs that will.
    #[garde(skip)]
    pub turn_id: TurnId,
    /// The model selection when the steer was accepted.
    #[garde(dive)]
    pub model: ModelSelection,
    #[garde(dive)]
    pub content: Vec<UserContentBlock>,
    /// The comments it carries, which its `steer` block keeps; omitted when
    /// there are none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[garde(dive)]
    pub comments: Vec<crate::MessageComment>,
    /// The plugin that sent it, which its `steer` block keeps; absent for a
    /// steer the user or a program wrote.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "serde_with::rust::unwrap_or_skip"
    )]
    #[schemars(with = "crate::SentBy")]
    #[garde(dive)]
    pub sent_by: Option<crate::SentBy>,
    /// The labels its program gave it, which its `steer` block keeps; omitted
    /// when there are none.
    #[serde(default, skip_serializing_if = "crate::Labels::is_empty")]
    #[garde(custom(crate::check_labels))]
    pub labels: crate::Labels,
    /// The assignment it continues when it opens a turn of its own, as its
    /// program named it; none for one that opens the assignment of its own
    /// id. One the running turn reads joins that turn's.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "serde_with::rust::unwrap_or_skip"
    )]
    #[schemars(with = "TurnId")]
    #[garde(skip)]
    pub assignment_id: Option<TurnId>,
}
