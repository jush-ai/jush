//! Conversations as a core keeps and runs them: how a program or a page
//! creates one, reads and follows it. What Jush's server lists of them for
//! the web app beside this is `listed.rs`'s.

use std::collections::BTreeMap;

use jush_conversation_lane_protocol::{
    AgentCost, AgentEntry, BlockVersions, CacheChart, ConversationAttachment, Failures, Refusal, ReplyBlockFacts,
    RequestOutput, SendMessage, ShellStatus, TurnSpeed, Version,
};
use jush_shared_types::{
    Block, BlockId, CommandId, ContextFacts, MAX_SAFE_INTEGER, NodeId, Nullable, Timestamp, TurnId,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::rust::{double_option, unwrap_or_skip};

use crate::error::ErrorCode;
use crate::ids::{BrowserProfileName, ConversationId, DeviceId, ProjectId, ProviderId};
use crate::query::StrictBool;
use crate::drafts::ConversationDraft;
use crate::work::{HeldState, Work};
use crate::listed::SuggestedReplies;
use crate::saved::SavedListing;
use crate::shares::ConversationShare;

/// Where a conversation's work runs (`crates/core-store/src/selection.rs`):
/// a device, and the directory there its work starts in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConversationTarget {
    #[garde(skip)]
    pub device: DeviceId,
    /// The device's home directory when absent.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "String")]
    #[garde(length(min = 1))]
    pub path: Option<String>,
}

/// `POST /conversations`: the id whoever makes it chose for a new
/// conversation, and what it starts with, so creating it is one request: the
/// fields [`ConversationPatch`] takes. They apply as part of the creation,
/// and one that is refused refuses it. Its first message, when it has one,
/// is admitted as the same message sent on the conversation's socket would
/// be, once the record exists.
#[derive(
    Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate,
)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateConversation {
    #[garde(skip)]
    pub id: ConversationId,
    /// Its model, as a switch names it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "ModelChoice")]
    #[garde(dive)]
    pub model: Option<ModelChoice>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "String")]
    #[garde(length(chars, min = 1))]
    pub thinking_effort: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    #[schemars(with = "Option<String>")]
    #[garde(length(chars, min = 1))]
    pub service_tier_id: Option<Option<String>>,
    /// Where its work runs.
    #[garde(dive)]
    pub target: ConversationTarget,
    /// What it starts with of each plugin, by the plugin's id, such as
    /// `{ "workflows": { "choice": { "type": "none" } } }`: the plugin reads
    /// it before the first message, and refuses what it does not know, which
    /// refuses the conversation.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[schemars(with = "BTreeMap<String, Value>")]
    #[garde(skip)]
    pub plugin_options: BTreeMap<String, Value>,
    /// The conversation whose agent asked for it, which the plugins that keep
    /// something of a conversation read, such as to give it the same;
    /// absent when no agent did.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "ConversationId")]
    #[garde(skip)]
    pub started_by: Option<ConversationId>,
    /// The browser profile it names, whose sign-ins it shares with every
    /// conversation that names it on its device; a profile of its own when
    /// absent.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "BrowserProfileName")]
    #[garde(skip)]
    pub browser_profile: Option<BrowserProfileName>,
    /// The system prompt its agents read in place of Jush's, such as "You
    /// are the help desk's assistant. …"; Jush's when absent.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "String")]
    #[garde(inner(custom(crate::not_blank)))]
    pub system_prompt: Option<String>,
    /// The commands its agents have, by path without `jush`, such as
    /// `browser` or `history read`; every command when absent.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "Vec<String>")]
    #[garde(inner(inner(custom(crate::command_path))))]
    pub commands: Option<Vec<String>>,
    /// The versions it runs on of the program's plugins, each by its
    /// plugin's id; the current one of a plugin it names none of.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[garde(custom(crate::plugin_versions))]
    pub plugin_versions: BTreeMap<String, String>,
    /// The tokens of the context window its agents use on any model, while
    /// the model's window is larger, in place of the limit set on the model;
    /// a subagent whose profile has a Context keeps that. The model's limit
    /// holds when absent.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "u32", range(min = 1))]
    #[garde(inner(range(min = 1)))]
    pub context_limit: Option<u32>,
    /// The message the conversation starts with, as the socket's `send`
    /// frame carries it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "SendMessage")]
    #[garde(dive)]
    pub first_message: Option<SendMessage>,
}

/// What became of the first message of a creation, when the request had one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FirstMessageAnswer {
    /// The session holds the message.
    Taken,
    /// The message was not taken, and why; the conversation exists.
    Refused { refusal: Refusal },
}

/// What `POST /conversations` answers: the conversation, its metadata, and
/// what became of the first message the request carried.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreatedConversation {
    pub conversation: ConversationSummary,
    pub metadata: ConversationMetadata,
    /// Absent when the request carried no first message.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "FirstMessageAnswer")]
    pub first_message: Option<FirstMessageAnswer>,
}

/// A conversation as a core lists it: where it runs, on which model, and how
/// it stands. Its settings and what else a page shows of an open one are its
/// [`ConversationMetadata`]. The core names it by its id alone: a title, or
/// what it belongs to, is its program's to keep.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationSummary {
    pub id: ConversationId,
    pub target: ConversationTarget,
    /// Its model settings; null while it has no model yet.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<ModelSettings>")]
    pub model: Option<ModelSettings>,
    pub created_at: Timestamp,
    /// When something last happened in it.
    pub updated_at: Timestamp,
    pub status: ConversationStatus,
    /// The output revision: it advances with each saved change of output,
    /// never with the user's input alone.
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub revision: u64,
    /// How many calls of the conversation's plugins wait for the user, such
    /// as a credential request's.
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub waits_for_user: u64,
    /// The conversation's work: its tabs under the revision that counts
    /// its changes. A page draws the work's frame and tabs from it as soon
    /// as it lists the conversation.
    #[garde(dive)]
    pub work: Work,
}

/// What a page shows of an open conversation beside its summary, its
/// agents and its transcripts: its settings. `GET /conversations/:id` answers
/// it, and the socket sends it whole at each change; a list a menu shows,
/// the saved messages and the shares, is read when the menu opens. Only a
/// page that shows the conversation hears of its changes, on the
/// conversation's socket.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationMetadata {
    pub id: ConversationId,
    /// The conversation's model settings, the value every page shows; null
    /// while the conversation has no model yet.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<ModelSettings>")]
    pub model: Option<ModelSettings>,
    /// The browser profile it names; null for a profile of its own.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<BrowserProfileName>")]
    pub browser_profile: Option<BrowserProfileName>,
    /// The system prompt its agents read in place of Jush's; null for
    /// Jush's.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    pub system_prompt: Option<String>,
    /// The commands its agents have, by path without `jush`; null for every
    /// command.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<Vec<String>>")]
    pub commands: Option<Vec<String>>,
    /// The versions it runs on of the program's plugins, each by its
    /// plugin's id; the current one of a plugin it names none of.
    pub plugin_versions: BTreeMap<String, String>,
    /// The tokens of the context window its agents use on any model, while
    /// the model's window is larger; null for the limit set on the model.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<u32>")]
    pub context_limit: Option<u32>,
    /// The directory the conversation's work runs in, resolved by the backend
    /// for every kind of target, so the web app never derives it.
    pub cwd: String,
    /// The root's latest ended turn; null before the first.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<LastTurn>")]
    pub last_turn: Option<LastTurn>,
    /// The speed of the root's last turn that streamed for a second or more,
    /// which the chips row shows once the turn's own reading has gone; null
    /// before the first.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<TurnSpeed>")]
    pub turn_speed: Option<TurnSpeed>,
    /// What the conversation's rows of no agent cost, such as a title's;
    /// each agent's own is its entry's, and the conversation's is their sum.
    #[garde(dive)]
    pub other_cost: AgentCost,
    /// When the conversation's first call ended, whichever agent made it;
    /// null before it made one. The context card offers the last hour's cost
    /// once this is more than an hour ago, and the last day's once it is more
    /// than a day ago.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<Timestamp>")]
    pub first_call_at: Option<Timestamp>,
    /// The conversation states the plugins hold, each under its revision, as
    /// the ones its work's tabs show. The tabs themselves are the entry's
    /// (`ConversationSummary::work`), which the page has before it opens the
    /// conversation.
    #[garde(dive)]
    pub held_states: Vec<HeldState>,
    /// The number of the conversation's latest attachment, 3 for `a3`, 0
    /// before its first (`crates/core-device-access/src/attachments.rs`): a message
    /// that names a higher number names one still to come, whose description
    /// the socket sends once it is uploaded.
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub last_attachment: u64,
    /// The revision of each plugin's conversation state, in registration
    /// order: a page reads a state only when its revision is newer than the one
    /// it holds, counted in memory.
    #[garde(dive)]
    pub plugin_revisions: Vec<PluginRevision>,
    /// The commands the calls on the conversation's current path left
    /// running that ended, its root's and those of the subagents on that
    /// path, newest first. A command that runs is the live frames'.
    #[garde(skip)]
    pub ended_commands: Vec<EndedCommand>,
    /// Fields supplied by the host and its installed plugins. A bare core
    /// omits them from the wire.
    #[serde(flatten, default)]
    pub extensions: ConversationExtensions,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationExtensions {
    /// Subagent conversations originating from this conversation
    /// (`root_conversation_id = id`), ordered by number.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[garde(dive)]
    pub subagents: Vec<SubagentConversationSummary>,
    /// When this conversation is itself a subagent conversation, its subagent
    /// identity (number, profile, originating conversation, state); absent for
    /// top-level conversations.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "serde_with::rust::unwrap_or_skip")]
    #[schemars(with = "SubagentIdentity")]
    #[garde(dive)]
    pub subagent: Option<SubagentIdentity>,
    /// Whether this conversation's project currently runs in worker pool mode.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[garde(skip)]
    pub pool_mode: bool,
    /// Pool membership when this conversation is a member of its project's
    /// active worker pool; absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "serde_with::rust::unwrap_or_skip")]
    #[schemars(with = "crate::projects::PoolMemberSummary")]
    #[garde(skip)]
    pub pool_member: Option<crate::projects::PoolMemberSummary>,
    /// When `pool_mode` is true, the project's pool workers that run and those
    /// the board names, for the Task Board's `subagent` cells and
    /// `agent:<number>` links. An ended worker that only a message links is in
    /// the pool's history (`GET /projects/:id/pool/history`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[garde(skip)]
    pub pool_agents: Vec<crate::projects::PoolAgentEntry>,
    /// Costs of subagents rooted in this conversation when `pool_mode` omits
    /// `subagents` from the Agents window, so the context card totals and
    /// profile breakdown match `jush conversation cost`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[garde(skip)]
    pub subagent_costs: Vec<SubagentCostEntry>,
}

/// Lightweight cost entry for a subagent rooted in a conversation when
/// `pool_mode` hides the per-conversation `subagents` list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase")]
pub struct SubagentCostEntry {
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub number: u64,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "serde_with::rust::unwrap_or_skip")]
    #[schemars(with = "String")]
    #[garde(skip)]
    pub profile: Option<String>,
    #[garde(skip)]
    pub cost: AgentCost,
}

/// Identity of a conversation that is a subagent (`subagent_conversations`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase")]
pub struct SubagentIdentity {
    #[garde(range(min = 1, max = MAX_SAFE_INTEGER))]
    pub number: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub root_conversation_id: Option<ConversationId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub spawner_conversation_id: Option<ConversationId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub project_id: Option<ProjectId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub workflow_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub profile: Option<String>,
    #[garde(skip)]
    pub state: jush_conversation_lane_protocol::JobPhase,
    #[garde(skip)]
    pub started_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub ended_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub error: Option<String>,
}

/// Summary of one subagent conversation belonging to a top-level conversation's
/// `Agents` window, `agent:<number>` links, and cost breakdown.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase")]
pub struct SubagentConversationSummary {
    /// The subagent's own conversation id.
    #[garde(skip)]
    pub id: ConversationId,
    /// Immutable 1-based number (`agent:<number>`).
    #[garde(range(min = 1, max = MAX_SAFE_INTEGER))]
    pub number: u64,
    /// The conversation that spawned this subagent (root or another subagent).
    #[garde(skip)]
    pub spawner_id: ConversationId,
    /// Display title / spawn description.
    #[garde(skip)]
    pub description: String,
    /// Profile name, or null for the inherit profile.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    #[garde(skip)]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[garde(skip)]
    pub profile_unavailable: bool,
    #[garde(dive)]
    pub model: jush_conversation_lane_protocol::JobModel,
    #[garde(range(min = 1, max = MAX_SAFE_INTEGER))]
    pub round: u64,
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<u64>")]
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub forked_from: Option<u64>,
    #[garde(skip)]
    pub state: jush_conversation_lane_protocol::JobPhase,
    #[garde(skip)]
    pub session_phase: jush_shared_types::SessionPhase,
    #[garde(skip)]
    pub started_at: Timestamp,
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<Timestamp>")]
    #[garde(skip)]
    pub ended_at: Option<Timestamp>,
    #[garde(skip)]
    pub cwd: String,
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    #[garde(skip)]
    pub device: Option<String>,
    /// Whether the spawn call block lies on the root conversation's current path.
    #[garde(skip)]
    pub on_path: bool,
    #[garde(dive)]
    pub cost: AgentCost,
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<jush_shared_types::ContextUsage>")]
    #[garde(dive)]
    pub context: Option<jush_shared_types::ContextUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub workflow_id: Option<String>,
}

/// A command a `shell` call left running, its call having returned while it
/// ran, that ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct EndedCommand {
    pub command_id: CommandId,
    /// The agent whose call started it.
    pub node: NodeId,
    /// That call's title; empty for a command that ended before its record
    /// kept it.
    pub title: String,
    /// Whether the call started it as a service, a command that runs until
    /// stopped.
    pub service: bool,
    /// When it started, or its call when its output row did not keep its
    /// start; null when neither was kept.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<Timestamp>")]
    pub started_at: Option<Timestamp>,
    pub ended_at: Timestamp,
    pub end: jush_shared_types::CommandEnd,
}

/// `GET /conversations/:id/commands/:commandId/output`: an ended command's
/// output as its terminal shows it, with the script its call ran.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase")]
pub struct EndedOutput {
    /// The script its call ran; empty when the conversation holds no call
    /// of it.
    #[garde(skip)]
    pub script: String,
    /// The end of its output, as much as its call's view holds; empty when
    /// it was not stored.
    #[garde(skip)]
    pub output: String,
    /// How many characters its whole output holds.
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub chars: u64,
    /// Why its output was not stored; null when it was.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    #[garde(skip)]
    pub not_stored: Option<String>,
}

/// How far back `GET /conversations/:id/cost/recent` counts, as its `window`
/// query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CostWindow {
    /// The last 60 minutes.
    Hour,
    /// The last 24 hours.
    Day,
}

/// `GET /conversations/:id/cost/recent?window=hour|day`: what the
/// conversation's calls of the window cost, counted by the backend from its
/// usage ledger.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase")]
pub struct RecentCost {
    /// Each agent that made a call in the window, and the rows of no agent, such
    /// as a title's, when there are some: the rows of no agent first, then the
    /// agents by number. An agent that made none has no entry.
    #[garde(dive)]
    pub agents: Vec<RecentAgent>,
}

/// What one agent's calls of the window cost.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase")]
pub struct RecentAgent {
    /// The agent's number; null for the rows of no agent.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<u64>")]
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub agent: Option<u64>,
    /// What its calls of the window cost, as `AgentCost` keeps the cost of all
    /// of them.
    #[garde(dive)]
    pub cost: AgentCost,
    /// The share of those turn calls' prompt tokens the vendor read from its
    /// cache; null without a call that sent a prompt.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<f64>")]
    #[garde(skip)]
    pub rate: Option<f64>,
}

/// `GET /conversations/:id`: one conversation as the core lists it, its
/// metadata, its agents at their version, and its root's request output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationDetail {
    pub conversation: ConversationSummary,
    pub metadata: ConversationMetadata,
    /// The entity tag of `metadata` as the socket's `conversation` frame
    /// carries it, which the page follows the metadata with: the hash of its
    /// JSON.
    pub metadata_tag: String,
    pub agents: Version,
    /// The root first, then the subagents by number, then the side
    /// questions as they were asked.
    pub entries: Vec<AgentEntry>,
}

/// What the conversation's socket carries of the conversation itself, beside
/// its agents' frames (`crates/core/src/conversation/lane.rs`). The draft,
/// the saved messages, the shares and the suggested replies come from Jush's
/// server alone, which keeps them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum ConversationFrame {
    /// The conversation's metadata, whole, with its entity tag, at each
    /// change of it a page follows, unless the page takes it as
    /// `metadata_changed`.
    Conversation { metadata: Box<ConversationMetadata>, etag: String },
    /// A change of the metadata the page holds at the tag `base`: the
    /// top-level fields that changed, which make it the metadata at `etag`.
    /// A page that holds another tag follows the metadata again, which
    /// sends it whole. Sent only on a lane whose `open` understands
    /// `metadata_changed`; the whole metadata otherwise.
    MetadataChanged {
        base: String,
        etag: String,
        fields: BTreeMap<String, FieldChange>,
    },
    /// The conversation's draft at a revision newer than the one the page
    /// named at its open, and at each change of it; the page that wrote a
    /// change knows its revision from its save's answer.
    Draft { draft: ConversationDraft },
    /// The attachments agents uploaded since the socket's last metadata,
    /// which a reply may already name.
    Attachments {
        attachments: Vec<ConversationAttachment>,
    },
    /// The saved messages, whole, with their entity tag, at each change of the
    /// list a page follows.
    Saved { saved: SavedListing, etag: String },
    /// The conversation's shares, whole, with their entity tag, at each change
    /// a page follows.
    Shares { shares: ConversationShares, etag: String },
    /// The replies the user is likely to send after the root's latest
    /// answer, as the small model wrote them, with the answer they follow, at
    /// each change of them; null while none are kept, as before they arrive,
    /// after a turn that did not answer, or with Suggested Replies off.
    SuggestedReplies {
        #[serde(deserialize_with = "Option::deserialize")]
        #[schemars(with = "Nullable<SuggestedReplies>")]
        replies: Option<SuggestedReplies>,
        etag: String,
    },
}

/// How one top-level field of a value changed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum FieldChange {
    /// The field's new value, whole.
    Set { value: serde_json::Value },
    /// The field, a list, with `remove` items from `at` on replaced by
    /// `insert`, as a command that ends is put first in the list of ended
    /// commands.
    Splice {
        at: u32,
        remove: u32,
        insert: Vec<serde_json::Value>,
    },
}

/// `GET /conversations/:id/shares`: the conversation's shares, its own and
/// its answers', so the header and an answer open the share dialog on the
/// existing link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationShares {
    pub shares: Vec<ConversationShare>,
}

/// The latest ended turn of a conversation's root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LastTurn {
    /// The block that ended the turn, so a turn that a Resume continues
    /// ends anew.
    pub id: BlockId,
    /// The turn it ended, which the turn's input blocks name: for a turn a
    /// message started, the message's id, which a Resume of the turn keeps;
    /// a turn Jush started for a command's report or an agent's message has
    /// an id of its own.
    pub turn_id: TurnId,
    pub outcome: TurnOutcome,
}

/// Where a turn of a conversation's root stands, by the id of the message
/// that started it (`GET /conversations/{id}/turns/{turnId}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum TurnState {
    /// The message waits in the root's queue.
    Queued,
    /// Its turn runs: from taking the message to its end, and again while a
    /// Resume continues it.
    Running,
    /// It ended, at the block `end`, which ends it by the rule that
    /// [`LastTurn`] follows.
    Ended { end: BlockId, outcome: TurnOutcome },
}

/// How a turn ended: with an answer, with an error, or stopped by the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TurnOutcome {
    Finished,
    Failed,
    Stopped,
}

/// The revision of one plugin's state for a conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginRevision {
    #[garde(skip)]
    pub plugin: String,
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub revision: u64,
}

/// A conversation's model settings (`crates/shared-types/src/catalog.rs`): the
/// provider entry and model, the thinking effort and the
/// service tier. A new conversation starts with the user's last choice, which
/// is model settings too.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelSettings {
    #[garde(skip)]
    pub provider_id: ProviderId,
    #[garde(length(chars, min = 1))]
    pub model_id: String,
    /// An effort the model lists, or `disabled` for thinking off; null only
    /// for a model that lists no efforts.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    #[garde(skip)]
    pub thinking_effort: Option<String>,
    /// A tier the model lists, or null for the vendor's default.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    #[garde(skip)]
    pub service_tier_id: Option<String>,
}

/// Where a conversation stands: running or compacting while a model of its
/// live tree works, awaiting commands while it runs only for a command it
/// awaits, resuming while Jush takes up by itself a turn a restart of the
/// backend interrupted, interrupted when its last checkpoint was saved in a
/// turn and no session is live, otherwise what its latest terminal block
/// says, or idle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConversationStatus {
    Running,
    /// The tree runs only because a command it awaits still runs: no
    /// agent's session works and no input waits for one.
    AwaitingCommands,
    Compacting,
    /// From the start that took the turn's mark until the turn runs again or
    /// its resume settles otherwise; a page shows it as running.
    Resuming,
    Interrupted,
    Error,
    Stopped,
    Completed,
    Idle,
}

/// `GET /conversations`: the core's conversations, the one last active
/// first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Conversations {
    pub conversations: Vec<ConversationSummary>,
}

/// `?latest=true[&blocks=]|before=|after=|around=&edge=` of
/// `GET /conversations/:id/agents/:node/transcript`: `latest` reads the
/// latest page from the window of the node's live session, and the rest read
/// the store. Queries are the backend's alone and are not emitted.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranscriptQuery {
    #[serde(default)]
    pub latest: StrictBool,
    /// Of the latest page, how many of its last blocks are read, 1 to
    /// `PAGE_BLOCKS` (`crates/conversation-lane-protocol`); the whole page
    /// without it.
    #[serde(default)]
    pub blocks: Option<u32>,
    #[serde(default)]
    pub before: Option<u32>,
    #[serde(default)]
    pub after: Option<u32>,
    #[serde(default)]
    pub around: Option<BlockId>,
    /// The block the page holds at `before` or `after`.
    #[serde(default)]
    pub edge: Option<BlockId>,
}

/// One page of an agent's transcript: a thousand blocks, wherever requests
/// begin and end (`PAGE_BLOCKS` in `crates/conversation-lane-protocol`), in their light form, with the failure facts of its error blocks
/// (`crates/core/src/conversation/failure_facts.rs`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptPage {
    /// The index of the page's first block.
    pub start: u32,
    /// How many blocks the transcript holds.
    pub length: u32,
    #[serde(with = "jush_shared_types::client_blocks")]
    #[schemars(with = "Vec<Block>")]
    pub blocks: Vec<Block>,
    /// The facts of the page's error blocks, by block id; absent when none
    /// yields one.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "Failures")]
    pub failures: Option<Failures>,
    /// What each context source told the page of its newest block in the
    /// agent's transcript, by source, such as the files an instructions block
    /// holds; a source whose newest block tells nothing is left out.
    #[schemars(with = "BTreeMap<String, Value>")]
    pub context_facts: ContextFacts,
    /// The summary size of each compaction marker's boundary, which its
    /// divider tells; the boundary may be on another page.
    pub summaries: Vec<CompactionSummary>,
    /// The versions of its blocks that have others; none in a share.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub versions: Vec<BlockVersions>,
    /// The attachments its blocks name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<ConversationAttachment>,
    /// The reply blocks its blocks name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reply_blocks: Vec<ReplyBlockFacts>,
    /// The transcript's version at the read: the `transcript_patch` frames
    /// of its node that follow have the revision one past it, in the same
    /// epoch; none in a share.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "Version")]
    pub version: Option<Version>,
    /// The view of each live command of the node, when the page read the
    /// latest page of a node that runs; their changes come as `shell_output`
    /// frames.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<ShellStatus>,
    /// The output of the request the node's agent runs, when the page read
    /// the latest page of a node that runs one; its changes come as
    /// `request_output` frames.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "RequestOutput")]
    pub request_output: Option<RequestOutput>,
    /// The node's cache chart, which its context card draws, when the page
    /// read the latest page of a node that has one; its changes come as
    /// `cache_chart` frames.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "CacheChart")]
    pub cache_chart: Option<CacheChart>,
}

/// A compaction marker of a page and its boundary's summary size.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase")]
pub struct CompactionSummary {
    #[garde(skip)]
    pub marker: BlockId,
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub summary_tokens: u64,
}

/// `GET /conversations/:id/agents/:node/blocks/:blockId`: a block whole.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WholeBlock {
    #[serde(with = "jush_shared_types::client_block")]
    #[schemars(with = "Block")]
    pub block: Block,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "Failures")]
    pub failures: Option<Failures>,
}

/// `GET /conversations/:id/commands/:commandId`: where the `shell` call that
/// started a command lies, which a report's title brings into view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CommandOrigin {
    pub command_id: CommandId,
    /// The agent that ran it.
    pub node: NodeId,
    /// The call's block in that agent's transcript.
    pub block_id: BlockId,
}

/// `PATCH /conversations/:id`: the fields to change, each applied on its
/// own; an absent field stays as it is.
#[derive(
    Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate,
)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConversationPatch {
    /// A switch to this model, with the effort and the tier this patch
    /// names, and the model's first effort and the vendor's default tier for
    /// a part it leaves out.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "ModelChoice")]
    #[garde(dive)]
    pub model: Option<ModelChoice>,
    /// The conversation's thinking effort: one its model lists, or
    /// `disabled` for thinking off.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "String")]
    #[garde(length(chars, min = 1))]
    pub thinking_effort: Option<String>,
    /// The conversation's service tier: one its model lists, or null for the
    /// vendor's default.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    #[schemars(with = "Option<String>")]
    #[garde(length(chars, min = 1))]
    pub service_tier_id: Option<Option<String>>,
    /// The browser profile it names from its next browser command on; null
    /// for a profile of its own.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    #[schemars(with = "Option<BrowserProfileName>")]
    #[garde(skip)]
    pub browser_profile: Option<Option<BrowserProfileName>>,
    /// The system prompt its agents read in place of Jush's, from each
    /// agent's next request; null for Jush's.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    #[schemars(with = "Option<String>")]
    #[garde(inner(inner(custom(crate::not_blank))))]
    pub system_prompt: Option<Option<String>>,
    /// The commands its agents have, by path without `jush`, from each
    /// agent's next command; null for every command.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    #[schemars(with = "Option<Vec<String>>")]
    #[garde(inner(inner(inner(custom(crate::command_path)))))]
    pub commands: Option<Option<Vec<String>>>,
    /// The versions it runs on of the program's plugins, each by its
    /// plugin's id, in place of those it named: its agents' commands, and
    /// every request of the conversation, go to them from now on; a call
    /// sent already goes on where it is. `{}` returns it to the current
    /// versions.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "BTreeMap<String, String>")]
    #[garde(inner(custom(crate::plugin_versions)))]
    pub plugin_versions: Option<BTreeMap<String, String>>,
    /// The tokens of the context window its agents use on any model, while
    /// the model's window is larger, from each agent's next request; null
    /// for the limit set on the model.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    #[schemars(with = "Option<u32>", range(min = 1))]
    #[garde(inner(inner(range(min = 1))))]
    pub context_limit: Option<Option<u32>>,
    /// A switch of the conversation's execution target.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "ConversationTarget")]
    #[garde(dive)]
    pub target: Option<ConversationTarget>,
}

/// A provider entry of the user's scope and one of its models.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelChoice {
    #[garde(skip)]
    pub provider_id: ProviderId,
    #[garde(length(chars, min = 1))]
    pub model_id: String,
}

/// A field of a conversation patch, as its result names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PatchField {
    Model,
    ThinkingEffort,
    ServiceTierId,
    BrowserProfile,
    SystemPrompt,
    Commands,
    PluginVersions,
    ContextLimit,
    Target,
}

/// How one field of a patch went: applied, or refused with the code and
/// the HTTP status it would answer alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "status",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum FieldResult {
    Applied {
        field: PatchField,
    },
    Failed {
        field: PatchField,
        code: ErrorCode,
        message: String,
        http_status: u16,
    },
}

/// The answer of a patch: the conversation as it is now, and each field's
/// result in the order they were applied.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ConversationUpdate {
    pub conversation: ConversationSummary,
    /// Its metadata as the patch left it, such as the model it set.
    pub metadata: ConversationMetadata,
    pub results: Vec<FieldResult>,
}

/// `POST /conversations/:id/agents/:node/messages`: a message of the user's
/// to the subagent `node`, which it takes once however often it is sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SubagentMessage {
    /// Its id, which a retry repeats so nothing is sent twice; one is made
    /// when none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub id: Option<BlockId>,
    #[garde(custom(crate::not_blank))]
    pub text: String,
    /// The labels its program gave it, as a message's
    /// (`crates/conversation-lane-protocol/src/client.rs`).
    #[serde(default, skip_serializing_if = "jush_shared_types::Labels::is_empty")]
    #[garde(custom(jush_shared_types::check_labels))]
    pub labels: jush_shared_types::Labels,
    /// The assignment it continues when it opens a turn of its own, as a
    /// message's; one the running subagent reads joins its turn's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub assignment_id: Option<TurnId>,
}

/// What a message to a subagent answers: its id, the one it named or the one
/// made for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SubagentMessageAnswer {
    pub id: BlockId,
}

/// `POST /conversations/:id/fork`: the new conversation's id, chosen by the
/// web app or the program, and where the history ends, one of the two.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ForkRequest {
    #[garde(skip)]
    pub id: ConversationId,
    /// The main agent's completed assistant text the history is kept
    /// through.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(custom(one_fork_end(&self.before_turn)))]
    pub block_id: Option<BlockId>,
    /// A turn of the main agent, by the id of the message that started it:
    /// the history is everything before that message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub before_turn: Option<TurnId>,
}

fn one_fork_end(before: &Option<TurnId>) -> impl FnOnce(&Option<BlockId>, &()) -> garde::Result + '_ {
    move |block, _| match (block, before) {
        (Some(_), None) | (None, Some(_)) => Ok(()),
        _ => Err(garde::Error::new("name blockId or beforeTurn, one of them")),
    }
}

/// The answer of a Fork: the new conversation and its metadata, whose model
/// settings are the ones it inherited from its source.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ForkAnswer {
    pub conversation: ConversationSummary,
    pub metadata: ConversationMetadata,
}
