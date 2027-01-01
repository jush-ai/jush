//! Conversations as the web app creates, lists and follows them.

use std::collections::BTreeMap;

use jush_conversation_lane_protocol::{
    AgentCost, AgentEntry, BlockVersions, CacheChart, ConversationAttachment, Failures, Refusal, ReplyBlockFacts,
    RequestOutput, SendMessage, ShellStatus, TurnSpeed, Version,
};
use jush_shared_types::{Block, BlockId, CommandId, CompactionMethod, InstructionEntry, MAX_SAFE_INTEGER, NodeId, Nullable, Timestamp, WorkflowChoice};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::rust::{double_option, unwrap_or_skip};

use crate::error::ErrorCode;
use crate::ids::{ConversationId, DeviceId, ProjectId, ProviderId, WorkspaceId};
use crate::query::StrictBool;
use crate::drafts::ConversationDraft;
use crate::attached_devices::ConversationDevices;
use crate::work::{HeldState, Work};
use crate::credential_requests::ConversationCredentialRequests;
use crate::saved::SavedListing;
use crate::shares::ConversationShare;
use crate::workflows::ConversationWorkflowList;
use crate::text::Trimmed;

/// Where a conversation's work runs (`crates/backend-database/src/selection.rs`): the user's Cloud, a directory on a paired device, or a
/// project. A new conversation runs on the Cloud, in its session
/// directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ConversationTarget {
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
/// [`ConversationPatch`] takes except `archived`. They apply as part of the
/// creation, and one that is refused refuses it. Its first message, when it
/// has one, is admitted as the same message sent on the conversation's
/// socket would be, once the record exists.
#[derive(
    Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate,
)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateConversation {
    #[garde(skip)]
    pub id: ConversationId,
    /// The workspace it is in, which its target's project, if it names one,
    /// is in too.
    #[garde(skip)]
    pub workspace_id: WorkspaceId,
    /// Its title, as a rename gives it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "Trimmed")]
    #[garde(length(chars, min = 1))]
    pub title: Option<Trimmed>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "bool")]
    #[garde(skip)]
    pub pinned: Option<bool>,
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
    /// Where its work runs; the Cloud when absent.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "ConversationTarget")]
    #[garde(dive)]
    pub target: Option<ConversationTarget>,
    /// Its Workflow menu choice, which the new conversation was given before
    /// its first message; Default when absent.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "WorkflowChoice")]
    #[garde(dive)]
    pub workflow: Option<WorkflowChoice>,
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

/// What `POST /conversations` answers: the conversation as the list shows
/// it, and its metadata, and what became of the first message the request
/// carried.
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

/// A conversation as the list carries it: what the sidebar shows of it, and
/// its work's tabs, which the page draws before it opens the
/// conversation. What a page shows only of an open conversation is its
/// [`ConversationMetadata`], and what the backend keeps for itself, such as
/// the owner, stays out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationSummary {
    pub id: ConversationId,
    /// Changes on deletion and recreation, never on a move.
    pub lifetime: String,
    /// Orders the sidebar and detail lanes independently of output acknowledgments.
    #[garde(range(min = 1, max = MAX_SAFE_INTEGER))]
    pub role_revision: u64,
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
    pub target: ConversationTarget,
    /// The name git gave the linked worktree of its project it works in,
    /// which the sidebar's row and the header show; null outside one
    /// (`crates/backend-database/src/selection.rs` § Worktrees).
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    pub worktree: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub status: ConversationStatus,
    /// The revision a read acknowledges: it advances with each saved change of
    /// output and each notification an agent sends, never with the user's input
    /// alone.
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub revision: u64,
    /// What makes the conversation unread; null once the user read it. A turn
    /// another conversation or a quiet schedule started marks nothing.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<UnreadEnd>")]
    pub unread: Option<UnreadEnd>,
    /// How many credential requests of the conversation wait for the user,
    /// which the sidebar shows as the needs-you mark.
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub credential_requests: u64,
    /// How many of those the user has not read: the sidebar's needs-you mark
    /// shows while this is above zero, and settles once the user reads the
    /// conversation, as it does for an answer. The read acknowledgement reads
    /// them with the output.
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub unread_credential_requests: u64,
    /// Whether the conversation has a schedule, which the sidebar marks with
    /// an alarm clock; its schedules are in its metadata.
    #[garde(skip)]
    pub scheduled: bool,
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

/// What a page shows of an open conversation beside its sidebar entry, its
/// agents and its transcripts: its settings. `GET /conversations/:id` answers
/// it, and the socket sends it whole at each change; a list a menu shows,
/// the saved messages, the workflows and the shares, is read when the menu
/// opens. Only a page that shows the conversation hears of its changes, on the
/// conversation's socket.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationMetadata {
    pub id: ConversationId,
    pub lifetime: String,
    /// The conversation's model settings, the value every page shows; null
    /// while the conversation has no model yet.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<ModelSettings>")]
    pub model: Option<ModelSettings>,
    /// Null while the conversation follows the user's default.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<CompactionMethod>")]
    #[garde(skip)]
    pub compaction_method: Option<CompactionMethod>,
    /// The conversation's Workflow menu choice
    /// (`crates/backend-user-shard/src/conversation/workflows.rs`), kept as its
    /// model is.
    pub workflow: WorkflowChoice,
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
    /// The replies the user is likely to send after the root's latest
    /// answer, as the small model wrote them, with the answer they follow;
    /// null while none are kept, as before they arrive, after a turn that
    /// did not answer, or with Suggested replies off.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<SuggestedReplies>")]
    pub suggested_replies: Option<SuggestedReplies>,
    /// The questions of the root's ended turns that no sent message answers,
    /// in reading order.
    pub unanswered_choices: Vec<UnansweredChoices>,
    /// Whether the conversation shows the card that asks the user to turn
    /// notifications on, as its agent found that no browser of the user
    /// takes them.
    pub notifications_card: bool,
    /// What the conversation's rows of no agent cost, such as its titles';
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
    /// The conversation states the plugins hold for its work's tabs,
    /// each under its revision. The work's tabs are the entry's
    /// (`ConversationSummary::work`), which the page has before it opens the
    /// conversation.
    #[garde(dive)]
    pub tab_states: Vec<HeldState>,
    /// The conversation's attached devices, under a revision an attach, a
    /// detach or a rename raises.
    pub devices: ConversationDevices,
    /// The documents its main agent pinned, first pinned first.
    pub pins: Vec<crate::pins::PinnedDocument>,
    /// The number of the conversation's latest attachment, 3 for `a3`, 0
    /// before its first (`crates/backend-device-access/src/attachment_commands.rs`): a message
    /// that names a higher number names one still to come, whose description
    /// the socket sends once it is uploaded.
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub last_attachment: u64,
    /// The revision of each plugin's conversation state, in registration
    /// order: a page reads a state only when its revision is newer than the one
    /// it holds, counted in memory.
    #[garde(dive)]
    pub plugin_revisions: Vec<PluginRevision>,
    /// The conversation's credential requests, under a revision that rises
    /// with each change of them in this run of the backend.
    #[garde(dive)]
    pub credential_requests: ConversationCredentialRequests,
    /// The conversation's schedules, which wake it, newest first.
    #[garde(skip)]
    pub schedules: Vec<crate::schedules::ConversationSchedule>,
    /// The conversation's workflow-defined task board when enabled or holding
    /// historical rows; null otherwise.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<jush_shared_types::ConversationBoard>")]
    #[garde(dive)]
    pub board: Option<jush_shared_types::ConversationBoard>,
    /// The commands the calls on the conversation's current path left
    /// running that ended, its root's and those of the subagents on that
    /// path, newest first. A command that runs is the live frames'.
    #[garde(skip)]
    pub ended_commands: Vec<EndedCommand>,
    /// Subagent conversations originating from this conversation
    /// (`root_conversation_id = id`), ordered by number.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[garde(dive)]
    pub subagents: Vec<SubagentConversationSummary>,
    #[garde(dive)]
    pub role: ConversationRole,
    /// No assignment on an independent conversation or an available member.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "serde_with::rust::unwrap_or_skip")]
    #[schemars(with = "AgentAssignment")]
    #[garde(dive)]
    pub assignment: Option<AgentAssignment>,
    /// The project can provide a shared pool and a private team at once.
    #[serde(default)]
    #[garde(skip)]
    pub pool_mode: bool,
    /// When `pool_mode` is true, the project's pool workers that run and those
    /// the board names, for the Task Board's `subagent` cells and
    /// `agent:<number>` links. An ended worker that only a message links is in
    /// the pool's history (`GET /projects/:id/pool/history`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[garde(skip)]
    pub pool_agents: Vec<crate::projects::PoolAgentEntry>,
    /// Charges by number and profile at the time of the call, independent of today's roster.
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

/// The home survives a loan. A caller belongs to the assignment, not here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum AgentHome {
    Independent,
    Private {
        #[garde(skip)]
        parent_id: ConversationId,
        #[garde(skip)]
        default_profile: Option<String>,
    },
    Unproven,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum ConversationRole {
    Conversation {
        #[garde(range(min = 1, max = MAX_SAFE_INTEGER))]
        revision: u64,
    },
    Subagent {
        #[garde(range(min = 1, max = MAX_SAFE_INTEGER))]
        revision: u64,
        #[garde(range(min = 1, max = MAX_SAFE_INTEGER))]
        number: u64,
        #[garde(skip)]
        parent_id: Option<ConversationId>,
        #[garde(skip)]
        project_id: Option<ProjectId>,
        #[garde(skip)]
        default_profile: Option<String>,
    },
    PoolWorker {
        #[garde(range(min = 1, max = MAX_SAFE_INTEGER))]
        revision: u64,
        #[garde(range(min = 1, max = MAX_SAFE_INTEGER))]
        number: u64,
        #[garde(skip)]
        project_id: ProjectId,
        #[garde(skip)]
        workflow_id: String,
        #[garde(skip)]
        default_profile: Option<String>,
        #[garde(dive)]
        home: AgentHome,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase")]
pub struct AgentAssignment {
    #[garde(range(min = 1, max = MAX_SAFE_INTEGER))]
    pub round: u64,
    #[garde(skip)]
    pub caller_id: Option<ConversationId>,
    #[garde(skip)]
    pub profile: Option<String>,
    #[garde(skip)]
    pub started_at: Timestamp,
    #[garde(skip)]
    pub ended_at: Option<Timestamp>,
    #[garde(skip)]
    pub outcome: Option<crate::projects::PoolOutcome>,
    #[garde(skip)]
    pub error: Option<String>,
}

/// `PUT /conversations/:id/board/sort`: how the user sorts the task board the
/// conversation shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BoardSortChange {
    /// Null for the order the rows were added.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<jush_shared_types::BoardSort>")]
    #[garde(dive)]
    pub sort: Option<jush_shared_types::BoardSort>,
}

/// Summary of one subagent conversation belonging to a top-level conversation's
/// `Agents` window, `agent:<number>` links, and cost breakdown.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase")]
pub struct SubagentConversationSummary {
    /// The subagent's own conversation id.
    #[garde(skip)]
    pub id: ConversationId,
    #[garde(skip)]
    pub lifetime: String,
    /// The 1-based number in this scope.
    #[garde(range(min = 1, max = MAX_SAFE_INTEGER))]
    pub number: u64,
    /// The current private parent.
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
    #[serde(default, skip_serializing_if = "Option::is_none", with = "serde_with::rust::unwrap_or_skip")]
    #[schemars(with = "u64")]
    pub round: Option<u64>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<u64>")]
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub forked_from: Option<u64>,
    #[garde(skip)]
    pub state: jush_conversation_lane_protocol::JobPhase,
    #[garde(skip)]
    pub session_phase: jush_shared_types::SessionPhase,
    #[garde(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none", with = "serde_with::rust::unwrap_or_skip")]
    #[schemars(with = "Timestamp")]
    pub started_at: Option<Timestamp>,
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
    /// A device the page can reach through this assignment. `device` is a label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub device_id: Option<DeviceId>,
    /// Whether the spawn call block lies on the root conversation's current path.
    #[garde(skip)]
    pub on_path: bool,
    #[garde(dive)]
    pub cost: AgentCost,
    /// The start of this member's own cost history, independent of the home.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "serde_with::rust::unwrap_or_skip")]
    #[schemars(with = "Timestamp")]
    #[garde(skip)]
    pub first_call_at: Option<Timestamp>,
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

/// The replies the user is likely to send after an answer
/// (`crates/agent-server/src/suggested_replies.rs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SuggestedReplies {
    /// The text block of the answer they follow.
    pub block_id: BlockId,
    /// At most three, the most likely first; empty when none was likely.
    pub replies: Vec<String>,
}

/// A question of a reply no sent message answers: the choices `number`, from
/// 1, of the text block `block_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UnansweredChoices {
    pub block_id: BlockId,
    pub number: u32,
    /// Whether the user ignored it: it can still be answered, and the
    /// composer does not count it.
    pub ignored: bool,
}

/// `POST /conversations/:id/choices/ignored`: the user ignores a question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IgnoredChoices {
    #[garde(skip)]
    pub block_id: BlockId,
    #[garde(range(min = 1))]
    pub number: u32,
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
    #[serde(default, skip_serializing_if = "Option::is_none", with = "serde_with::rust::unwrap_or_skip")]
    #[schemars(with = "String")]
    #[garde(skip)]
    pub profile: Option<String>,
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

/// `GET /conversations/:id`: one conversation as the sidebar lists it, its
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
/// its agents' frames (`crates/backend-user-shard/src/conversation/lane.rs`).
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
        /// The page can follow later copies from this point on reconnect.
        #[schemars(range(max = MAX_SAFE_INTEGER))]
        copies_through: u64,
    },
    /// The saved messages, whole, with their entity tag, at each change of the
    /// list a page follows.
    Saved { saved: SavedListing, etag: String },
    /// The workflows of the working directory, whole, with their entity tag,
    /// at each change a page follows.
    Workflows { workflows: ConversationWorkflowList, etag: String },
    /// The conversation's shares, whole, with their entity tag, at each change
    /// a page follows.
    Shares { shares: ConversationShares, etag: String },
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
    pub outcome: TurnOutcome,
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

/// What makes a conversation unread: the end of a turn the user is to hear of,
/// or a notification its agent sent, which counts as an answer. The sidebar's
/// dot is green for an answer and red for an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnreadEnd {
    Answered,
    Failed,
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

/// `GET /conversations`: the caller's conversations: those not archived in
/// sidebar order, pinned first, or the archived ones, the last archived first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Conversations {
    pub conversations: Vec<ConversationSummary>,
}

/// `?archived=true|false`: the archived conversations, or the others.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
pub struct ConversationsQuery {
    #[serde(default)]
    pub archived: StrictBool,
}

/// `POST /conversations/:id/read`: the revision the page showed.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate,
)]
#[serde(deny_unknown_fields)]
pub struct ReadRequest {
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub revision: u64,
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
/// (`crates/backend-user-shard/src/conversation/failure_facts.rs`).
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
    /// The entries of the agent's newest instructions block, which the
    /// context card lists; empty before the first.
    pub instructions: Vec<InstructionEntry>,
    /// The summary size of each compaction marker's boundary, which its
    /// divider tells; the boundary may be on another page.
    pub summaries: Vec<CompactionSummary>,
    /// The versions of its blocks that have others; none in a share.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub versions: Vec<BlockVersions>,
    /// The attachments its blocks name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<ConversationAttachment>,
    /// The device copies known when the attachment descriptions were read.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "u64", range(max = MAX_SAFE_INTEGER))]
    pub copies_through: Option<u64>,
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
pub struct CommandCall {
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
    /// A rename: 1 to 256 characters after trimming.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "Trimmed")]
    #[garde(length(chars, min = 1))]
    pub title: Option<Trimmed>,
    /// Archive, or restore.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "bool")]
    #[garde(skip)]
    pub archived: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "bool")]
    #[garde(skip)]
    pub pinned: Option<bool>,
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
    /// Null restores the user's default for the next compaction.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    #[schemars(with = "Option<CompactionMethod>")]
    #[garde(skip)]
    pub compaction_method: Option<Option<CompactionMethod>>,
    /// The conversation's Workflow menu choice, from its next spawn on.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "WorkflowChoice")]
    #[garde(dive)]
    pub workflow: Option<WorkflowChoice>,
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
    Title,
    Archived,
    Pinned,
    Model,
    ThinkingEffort,
    ServiceTierId,
    CompactionMethod,
    Workflow,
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
/// result in the order they were applied, the archive first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ConversationUpdate {
    pub conversation: ConversationSummary,
    /// Its metadata as the patch left it, such as the model it set.
    pub metadata: ConversationMetadata,
    pub results: Vec<FieldResult>,
}

/// `POST /conversations/batch`: patches, each of one of the
/// caller's conversations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
pub struct ConversationBatch {
    #[garde(length(min = 1), dive)]
    pub items: Vec<BatchItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
pub struct BatchItem {
    #[garde(skip)]
    pub id: ConversationId,
    #[garde(dive)]
    pub patch: ConversationPatch,
}

/// The answer of a batch: an outcome per item, in the order given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BatchAnswer {
    pub results: Vec<BatchResult>,
}

/// One item's outcome: its patch's answer, or why the item was refused,
/// such as a conversation the caller does not have.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "status",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum BatchResult {
    Updated {
        id: ConversationId,
        conversation: Box<ConversationSummary>,
        results: Vec<FieldResult>,
    },
    Refused {
        id: ConversationId,
        code: ErrorCode,
        message: String,
    },
}

/// `POST /conversations/:id/fork`: the new conversation's id, chosen by the
/// web app, and the completed assistant text the history is kept through.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ForkRequest {
    #[garde(skip)]
    pub id: ConversationId,
    #[garde(skip)]
    pub block_id: BlockId,
}

/// The answer of a Fork: the new conversation as the list shows it, and its
/// metadata, whose model settings are the ones it inherited from its source.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ForkAnswer {
    pub conversation: ConversationSummary,
    pub metadata: ConversationMetadata,
}
