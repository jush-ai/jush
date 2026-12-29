//! Conversations as Jush's server lists them for the web app: what a core
//! says of each (`conversations.rs`), with what the list keeps beside it,
//! such as its title, its project, whether it is archived or read, and the
//! replies suggested for it.

use std::collections::BTreeMap;

use jush_conversation_lane_protocol::{AgentEntry, SendMessage, Version};
use jush_shared_types::{BlockId, MAX_SAFE_INTEGER, Nullable, Timestamp};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::rust::{double_option, unwrap_or_skip};

use crate::conversations::{
    ConversationMetadata, ConversationPatch, ConversationStatus, FieldResult, FirstMessageAnswer,
    ModelChoice, PatchField,
};
use crate::error::ErrorCode;
use crate::ids::{ConversationId, DeviceId, ProjectId, WorkspaceId};
use crate::query::StrictBool;
use crate::text::Trimmed;
use crate::work::Work;

/// Where a listed conversation's work runs: a directory of its own on the
/// user's Cloud, another directory of the user's devices, or a project's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ListedTarget {
    Cloud {
        /// An absolute directory on the Cloud; the conversation's session
        /// directory without it.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            with = "unwrap_or_skip"
        )]
        #[schemars(with = "String")]
        #[garde(length(min = 1), pattern(r"^/"))]
        path: Option<String>,
    },
    Device {
        #[garde(skip)]
        device_id: DeviceId,
        #[garde(length(min = 1))]
        path: String,
    },
    Project {
        #[garde(skip)]
        project_id: ProjectId,
    },
}

/// `POST /conversations`: the id the web app chose for a new conversation,
/// and what it starts with, so creating it is one request: the fields
/// [`ListedPatch`] takes except `archived`. They apply as part of the
/// creation, and one that is refused refuses it. Its first message, when it
/// has one, is admitted as the same message sent on the conversation's
/// socket would be, once the record exists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateListedConversation {
    #[garde(skip)]
    pub id: ConversationId,
    /// The workspace it is in, which its target's project, if it names one,
    /// is in too.
    #[garde(skip)]
    pub workspace_id: WorkspaceId,
    /// Its title, as a rename gives it.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "Trimmed")]
    #[garde(length(chars, min = 1))]
    pub title: Option<Trimmed>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "bool")]
    #[garde(skip)]
    pub pinned: Option<bool>,
    /// Its model, as a switch names it.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "ModelChoice")]
    #[garde(dive)]
    pub model: Option<ModelChoice>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "String")]
    #[garde(length(chars, min = 1))]
    pub thinking_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    #[schemars(with = "Option<String>")]
    #[garde(length(chars, min = 1))]
    pub service_tier_id: Option<Option<String>>,
    /// Where its work runs; the Cloud when absent.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "ListedTarget")]
    #[garde(dive)]
    pub target: Option<ListedTarget>,
    /// What it starts with of each plugin, by the plugin's id
    /// ([`crate::conversations::CreateConversation::plugin_options`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[schemars(with = "BTreeMap<String, Value>")]
    #[garde(skip)]
    pub plugin_options: BTreeMap<String, Value>,
    /// The message the conversation starts with, as the socket's `send`
    /// frame carries it.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "SendMessage")]
    #[garde(dive)]
    pub first_message: Option<SendMessage>,
}

/// What `POST /conversations` answers: the conversation as the list shows
/// it, and its metadata, and what became of the first message the request
/// carried.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreatedListedConversation {
    pub conversation: ListedConversation,
    pub metadata: ConversationMetadata,
    /// Absent when the request carried no first message.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "FirstMessageAnswer")]
    pub first_message: Option<FirstMessageAnswer>,
}

/// A conversation as the list carries it: what the sidebar shows of it, and
/// its work's tabs, which the page draws before it opens the conversation.
/// What a page shows only of an open conversation is its
/// [`ConversationMetadata`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ListedConversation {
    pub id: ConversationId,
    /// The workspace it is in.
    pub workspace_id: WorkspaceId,
    /// Its title; null while it is the placeholder, which holds no words
    /// and which the page shows as New conversation in the reader's
    /// language.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    pub title: Option<String>,
    pub archived: bool,
    /// When it was archived; null while it is not.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<Timestamp>")]
    pub archived_at: Option<Timestamp>,
    pub pinned: bool,
    /// The output revision the user last acknowledged.
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub read_revision: u64,
    pub target: ListedTarget,
    /// The name git gave the linked worktree of its project it works in,
    /// which the sidebar's row and the header show; null outside one
    /// (`crates/backend-product-store/src/places.rs`).
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    pub worktree: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub status: ConversationStatus,
    /// The revision a read acknowledges: saved output changes and explicit
    /// notifications, never the user's input alone.
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub revision: u64,
    /// What makes the conversation unread, until the user reads it.
    /// Another conversation or a quiet schedule marks nothing.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<UnreadEnd>")]
    pub unread: Option<UnreadEnd>,
    /// How many calls of the conversation's plugins wait for the user, such
    /// as a credential request's.
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub waits_for_user: u64,
    /// How many of those the user has not read: the sidebar's needs-you mark
    /// shows while this is above zero, and settles once the user reads the
    /// conversation, as it does for an answer. The read acknowledgement reads
    /// them with the output.
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub unread_waits_for_user: u64,
    /// The conversation's work: its tabs under the revision that counts
    /// its changes. The page draws the work's frame and tabs from it as soon
    /// as the conversation is listed.
    #[garde(dive)]
    pub work: Work,
    /// Pool membership when this conversation belongs to its project's active
    /// worker pool; absent for top-level conversations and non-pool subagents.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "serde_with::rust::unwrap_or_skip")]
    #[schemars(with = "crate::projects::PoolMemberSummary")]
    #[garde(skip)]
    pub pool: Option<crate::projects::PoolMemberSummary>,
}

/// The end of a turn the user is to hear of, or a notification the agent
/// sent. The sidebar's dot is green for an answer and red for an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnreadEnd {
    Answered,
    Failed,
}

/// `GET /conversations/:id`: one conversation as the sidebar lists it, its
/// metadata, the replies suggested for it, its agents at their version, and
/// its root's request output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ListedDetail {
    pub conversation: ListedConversation,
    pub metadata: ConversationMetadata,
    /// The entity tag of `metadata` as the socket's `conversation` frame
    /// carries it, which the page follows the metadata with: the hash of its
    /// JSON.
    pub metadata_tag: String,
    /// As the `suggested_replies` frame carries them from then on.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<SuggestedReplies>")]
    pub suggested_replies: Option<SuggestedReplies>,
    pub agents: Version,
    /// The root first, then the subagents by number, then the side
    /// questions as they were asked.
    pub entries: Vec<AgentEntry>,
}

/// The replies the user is likely to send after an answer
/// (`crates/backend-user-shard/src/list/suggested_replies.rs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SuggestedReplies {
    /// The text block of the answer they follow.
    pub block_id: BlockId,
    /// At most three, the most likely first; empty when none was likely.
    pub replies: Vec<String>,
}

/// `POST /conversations/:id/suggested-replies/used`: the user took one of the
/// replies an answer offers, which the backend keeps to measure them by.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SuggestedReplyUsed {
    /// The text block of the answer they follow.
    #[garde(skip)]
    pub block_id: BlockId,
    /// The reply's place among them.
    #[garde(skip)]
    pub reply: u32,
    #[serde(rename = "as")]
    #[garde(skip)]
    pub used_as: SuggestedReplyUse,
}

/// How the user took a suggested reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum SuggestedReplyUse {
    /// A tap, which sent its words.
    Sent,
    /// Edit, which put its words into the composer.
    Edited,
}

/// `GET /conversations`: the caller's conversations: those not archived in
/// sidebar order, pinned first, or the archived ones, the last archived first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListedConversations {
    pub conversations: Vec<ListedConversation>,
}

/// `?archived=true|false`: the archived conversations, or the others.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
pub struct ListedConversationsQuery {
    #[serde(default)]
    pub archived: StrictBool,
}

/// `POST /conversations/:id/read`: the output revision the page showed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
pub struct ReadRequest {
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub revision: u64,
}

/// `PATCH /conversations/:id`: the fields to change, each applied on its
/// own; an absent field stays as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListedPatch {
    /// A rename: 1 to 256 characters after trimming.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "Trimmed")]
    #[garde(length(chars, min = 1))]
    pub title: Option<Trimmed>,
    /// Archive, or restore.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "bool")]
    #[garde(skip)]
    pub archived: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "bool")]
    #[garde(skip)]
    pub pinned: Option<bool>,
    /// A switch to this model, with the effort and the tier this patch
    /// names, and the model's first effort and the vendor's default tier for
    /// a part it leaves out.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "ModelChoice")]
    #[garde(dive)]
    pub model: Option<ModelChoice>,
    /// The conversation's thinking effort: one its model lists, or
    /// `disabled` for thinking off.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "String")]
    #[garde(length(chars, min = 1))]
    pub thinking_effort: Option<String>,
    /// The conversation's service tier: one its model lists, or null for the
    /// vendor's default.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    #[schemars(with = "Option<String>")]
    #[garde(length(chars, min = 1))]
    pub service_tier_id: Option<Option<String>>,
    /// A switch of where its work runs.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "ListedTarget")]
    #[garde(dive)]
    pub target: Option<ListedTarget>,
}

impl ListedPatch {
    /// The model settings it changes, as the core takes them.
    pub fn settings(&self) -> ConversationPatch {
        ConversationPatch {
            model: self.model.clone(),
            thinking_effort: self.thinking_effort.clone(),
            service_tier_id: self.service_tier_id.clone(),
            ..ConversationPatch::default()
        }
    }
}

/// A field of a [`ListedPatch`], as its result names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ListedField {
    Title,
    Archived,
    Pinned,
    Model,
    ThinkingEffort,
    ServiceTierId,
    Target,
}

/// How one field of a patch went: applied, or refused with the code and
/// the HTTP status it would answer alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum ListedFieldResult {
    Applied {
        field: ListedField,
    },
    Failed {
        field: ListedField,
        code: ErrorCode,
        message: String,
        http_status: u16,
    },
}

impl ListedFieldResult {
    /// The core's result of a field both patches have; none for a field a
    /// listed patch does not have.
    pub fn of(result: FieldResult) -> Option<Self> {
        let listed = |field| {
            Some(match field {
                PatchField::Model => ListedField::Model,
                PatchField::ThinkingEffort => ListedField::ThinkingEffort,
                PatchField::ServiceTierId => ListedField::ServiceTierId,
                PatchField::Target => ListedField::Target,
                PatchField::BrowserProfile
                | PatchField::SystemPrompt
                | PatchField::Commands
                | PatchField::PluginVersions
                | PatchField::ContextLimit => return None,
            })
        };
        Some(match result {
            FieldResult::Applied { field } => Self::Applied { field: listed(field)? },
            FieldResult::Failed {
                field,
                code,
                message,
                http_status,
            } => Self::Failed {
                field: listed(field)?,
                code,
                message,
                http_status,
            },
        })
    }
}

/// The answer of a patch: the conversation as it is now, and each field's
/// result in the order they were applied, the archive first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ListedUpdate {
    pub conversation: ListedConversation,
    /// Its metadata as the patch left it, such as the model it set.
    pub metadata: ConversationMetadata,
    pub results: Vec<ListedFieldResult>,
}

/// `POST /conversations/batch`: patches, each of one of the
/// caller's conversations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
pub struct ListedBatch {
    #[garde(length(min = 1), dive)]
    pub items: Vec<ListedBatchItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
pub struct ListedBatchItem {
    #[garde(skip)]
    pub id: ConversationId,
    #[garde(dive)]
    pub patch: ListedPatch,
}

/// The answer of a batch: an outcome per item, in the order given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListedBatchAnswer {
    pub results: Vec<ListedBatchResult>,
}

/// One item's outcome: its patch's answer, or why the item was refused,
/// such as a conversation the caller does not have.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum ListedBatchResult {
    Updated {
        id: ConversationId,
        conversation: Box<ListedConversation>,
        results: Vec<ListedFieldResult>,
    },
    Refused {
        id: ConversationId,
        code: ErrorCode,
        message: String,
    },
}

/// The answer of `POST /conversations/:id/fork`: the new conversation as the
/// list shows it, and its metadata, whose model settings are the ones it
/// inherited from its source.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ListedFork {
    pub conversation: ListedConversation,
    pub metadata: ConversationMetadata,
}
