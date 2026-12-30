//! Projects: a directory on one of the user's devices, which conversations
//! can target and the page calls a project, named by the directory. A
//! project is a pointer: deleting it touches no file.

use jush_shared_types::{MAX_SAFE_INTEGER, Nullable, Timestamp, WorkflowChoice};
use garde::Validate;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::rust::unwrap_or_skip;

use crate::conversations::ModelSettings;
use crate::files::AbsolutePath;
use crate::ids::{ConversationId, DeviceId, ProjectId, WorkspaceId};
use crate::text::Trimmed;


/// A project as the page lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectDto {
    pub id: ProjectId,
    /// The workspace it is in.
    pub workspace_id: WorkspaceId,
    pub device_id: DeviceId,
    /// The directory on the device, absolute as the device names it.
    pub path: String,
    /// The directory's last component, or the directory when it is a root.
    pub name: String,
    pub created_at: Timestamp,
    /// The model settings the project's next conversation starts with, as
    /// last chosen in it; absent before the first choice.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "ModelSettings")]
    pub last_model: Option<ModelSettings>,
    /// The Workflow menu choice the project's next conversation starts
    /// with; absent before the first choice.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "WorkflowChoice")]
    pub last_workflow: Option<WorkflowChoice>,
    /// How its conversations keep their messages saved for later.
    pub saved_scope: SavedScope,
    /// How many messages the project's own list keeps; 0 while it keeps
    /// them per conversation.
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub saved_count: u64,
    /// Active project-wide worker pool state; absent when the project is not
    /// running a pool-enabled workflow.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "ProjectPoolSummary")]
    pub pool: Option<ProjectPoolSummary>,
    /// Live subagent counts grouped by workflow id across every conversation in
    /// this project (including conversations not opened on this page), so the
    /// Enable Worker Pool confirmation dialog warns accurately.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub running_subagents: Vec<RunningWorkflowCount>,
}

/// Number of currently running subagents in a project for one workflow id
/// (`None` for the default/global workflow).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunningWorkflowCount {
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "String")]
    pub workflow_id: Option<String>,
    pub count: u32,
}

/// Active worker pool summary carried on a `ProjectDto`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectPoolSummary {
    pub workflow_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "String")]
    pub workflow_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "String")]
    pub unavailable: Option<String>,
    pub running_count: u32,
    pub working: bool,
    pub history_count: u32,
}

/// How a pool worker conversation ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PoolOutcome {
    Completed,
    Error,
    Aborted,
}

/// Pool membership metadata carried on a pool worker's `ConversationSummary`
/// in the sidebar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase")]
pub struct PoolMemberSummary {
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "u64")]
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub round: Option<u64>,
    #[garde(skip)]
    pub project_id: ProjectId,
    #[garde(skip)]
    pub workflow_id: String,
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub number: u64,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "String")]
    #[garde(skip)]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "ConversationId")]
    #[garde(skip)]
    pub spawner_conversation_id: Option<ConversationId>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "Timestamp")]
    #[garde(skip)]
    pub ended_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "PoolOutcome")]
    #[garde(skip)]
    pub outcome: Option<PoolOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "String")]
    #[garde(skip)]
    pub error: Option<String>,
}

/// One pool worker entry carried on `ConversationMetadata.pool_agents` so
/// Task Board `subagent` cells and `agent:<number>` links resolve live status
/// and navigate directly to the pool conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase")]
pub struct PoolAgentEntry {
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "u64")]
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub round: Option<u64>,
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub number: u64,
    #[garde(skip)]
    pub conversation_id: ConversationId,
    #[garde(skip)]
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "String")]
    #[garde(skip)]
    pub profile: Option<String>,
    #[garde(skip)]
    pub running: bool,
    #[garde(skip)]
    pub working: bool,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "PoolOutcome")]
    #[garde(skip)]
    pub outcome: Option<PoolOutcome>,
    #[garde(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "Timestamp")]
    pub started_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "Timestamp")]
    #[garde(skip)]
    pub ended_at: Option<Timestamp>,
}

/// Optional workflow choice applied to the initiating conversation when leaving
/// project pool mode via its Workflow menu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InitiatingWorkflowChoice {
    #[garde(skip)]
    pub conversation_id: ConversationId,
    #[garde(dive)]
    pub choice: WorkflowChoice,
}

/// `PUT /projects/:id/pool`: enable, switch, or leave a project-wide worker
/// pool after user confirmation.
#[derive(Debug, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetProjectPool {
    /// Target pool workflow id; explicit `null` leaves project pool mode.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    #[garde(skip)]
    pub workflow_id: Option<String>,
    /// When leaving pool mode from one conversation's Workflow menu, the
    /// non-pool workflow to apply to that conversation while every other
    /// conversation in the project restores its pre-pool choice.
    #[serde(default)]
    #[garde(dive)]
    pub initiating: Option<InitiatingWorkflowChoice>,
}

/// `GET /projects/:id/pool/history`: finished pool conversations for the
/// project's active pool workflow, newest ended first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase")]
pub struct PoolHistoryEntry {
    #[garde(skip)]
    pub conversation_id: ConversationId,
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub number: u64,
    #[garde(skip)]
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "String")]
    #[garde(skip)]
    pub profile: Option<String>,
    #[garde(skip)]
    pub started_at: Timestamp,
    #[garde(skip)]
    pub ended_at: Timestamp,
    #[garde(skip)]
    pub outcome: PoolOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "String")]
    #[garde(skip)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PoolHistory {
    pub workflow_id: String,
    pub entries: Vec<PoolHistoryEntry>,
}

/// `POST /projects/:id/pool/stop-all`: how many running pool workers were stopped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PoolStopAllAnswer {
    pub stopped: u32,
}

/// How a project's conversations keep their messages saved for later.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SavedScope {
    /// Each conversation keeps a list of its own.
    Conversation,
    /// The project keeps one list, which all its conversations show.
    Project,
}

/// `PUT /projects/:id/saved-scope`: the way the project's conversations
/// keep their saved messages from now on. To per conversation, `to` names
/// the conversation of the project, not archived, that takes the project's
/// list, which a list with messages needs.
#[derive(Debug, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SavedScopeSwitch {
    #[garde(skip)]
    pub scope: SavedScope,
    #[serde(default)]
    #[garde(skip)]
    pub to: Option<ConversationId>,
}

/// `GET /projects`: the user's projects, in their sidebar order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Projects {
    pub projects: Vec<ProjectDto>,
}

/// `{ project }`: the answer of a creation and a change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectAnswer {
    pub project: ProjectDto,
}

/// `POST /projects`: a directory on one of the user's devices, or a new
/// project directory on the user's Cloud, which can wake it.
#[derive(Debug, Deserialize, JsonSchema, Validate)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum CreateProject {
    Device {
        /// The workspace the project is in.
        #[garde(skip)]
        workspace_id: WorkspaceId,
        #[garde(skip)]
        device_id: DeviceId,
        /// An `AbsolutePath` is valid once it is decoded.
        #[garde(skip)]
        path: AbsolutePath,
    },
    /// The directory `~/projects/<name>` on the Cloud, which the creation
    /// makes.
    Cloud {
        /// The workspace the project is in.
        #[garde(skip)]
        workspace_id: WorkspaceId,
        #[garde(length(chars, min = 1))]
        name: Trimmed,
    },
}

impl CreateProject {
    /// The workspace the project is in.
    pub fn workspace(&self) -> &WorkspaceId {
        match self {
            Self::Device { workspace_id, .. } | Self::Cloud { workspace_id, .. } => workspace_id,
        }
    }
}

/// `PATCH /projects/:id`: the model settings or workflow last chosen in
/// the project; each field replaces its value.
#[derive(Debug, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChangeProject {
    #[serde(default, with = "unwrap_or_skip")]
    #[schemars(with = "ModelSettings")]
    #[garde(dive)]
    pub last_model: Option<ModelSettings>,
    #[serde(default, with = "unwrap_or_skip")]
    #[schemars(with = "WorkflowChoice")]
    #[garde(dive)]
    pub last_workflow: Option<WorkflowChoice>,
}
