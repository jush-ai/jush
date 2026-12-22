//! What the web app reads and sends of the workflows plugin: the Workflow
//! menu's choice and lists, what a new conversation starts with, and the task
//! board (`board.rs`).

use std::collections::BTreeMap;

use garde::Validate;
use jush_shared_types::{Nullable, Timestamp};
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::files::AbsolutePath;
use jush_web_api_protocol::ids::ProjectId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::board::{BoardSchema, ConversationBoard};

/// A conversation's choice in its Workflow menu: what its subagents spawn
/// with.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkflowChoice {
    /// The user's Subagents settings.
    #[default]
    Default,
    /// Subagents are off for this conversation.
    None,
    /// The workflow whose file is `.jush/workflows/<id>.yaml`: the
    /// project's, or with `worktree` the one of the linked worktree the
    /// conversation works in. A conversation in no worktree reads its own
    /// directory's either way.
    Workflow {
        #[garde(length(chars, min = 1, max = 255), custom(file_stem))]
        id: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        #[garde(skip)]
        worktree: bool,
    },
}

/// A workflow's id is a file's name without `.yaml`: no separator, and no
/// leading dot.
fn file_stem(id: &str, _: &()) -> garde::Result {
    if id.starts_with('.') || id.contains(['/', '\\', '\0']) {
        return Err(garde::Error::new("is not the name of a workflow file"));
    }
    Ok(())
}

/// What a new conversation says to the plugin: `pluginOptions.workflows`.
/// Without it, the conversation takes the choice of the conversation whose
/// agent created it, or what [`StartingWorkflows`] says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkflowOptions {
    pub choice: WorkflowChoice,
}

/// The plugin's state of a conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowsState {
    pub choice: WorkflowChoice,
    /// The project's workflows, which a conversation in no linked worktree
    /// reads in its own directory.
    pub list: KeptWorkflowList,
    /// Those of the linked worktree the conversation works in, while they
    /// differ from the project's; null otherwise.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<KeptWorkflowList>")]
    pub worktree: Option<KeptWorkflowList>,
    /// The task board, while the chosen workflow has one or rows of an
    /// earlier one remain; null otherwise.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<ConversationBoard>")]
    pub board: Option<ConversationBoard>,
}

/// The plugin's state of the user: the choice a new conversation starts with
/// in each place, as the user last made it there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StartingWorkflows {
    /// Outside projects, and in each project `projects` does not name.
    pub outside: WorkflowChoice,
    pub projects: BTreeMap<ProjectId, WorkflowChoice>,
}

/// The workflows of a directory as the plugin holds them, which it answers
/// at once, never waiting on the device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum KeptWorkflowList {
    /// The plugin has not read them yet: their first read is announced.
    Unknown,
    /// As the plugin last read them, at `read_at`; a device offline since
    /// leaves them as they were.
    Read { list: DirectoryWorkflows, read_at: Timestamp },
    /// Their first read failed, as the code and the HTTP status of the
    /// refusal say; the next read is announced.
    Refused { code: ErrorCode, status: u16, message: String },
}

/// A directory's workflows as the menu lists them, by id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryWorkflows {
    /// The `.jush/workflows` directory they are in; null when no directory
    /// from the one searched up to the repository's root has one.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    pub directory: Option<String>,
    /// Why that directory cannot be used: the device could not read it; null
    /// while it can.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    pub unavailable: Option<String>,
    pub workflows: Vec<MenuWorkflow>,
}

/// One workflow file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MenuWorkflow {
    /// The file's name without `.yaml`.
    pub id: String,
    /// What the menu shows; null for a file that cannot be used.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    pub name: Option<String>,
    /// The file on the device.
    pub path: String,
    /// Why it cannot be used: it does not read, with its path and the line
    /// and field that are wrong; null while it can.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    pub unavailable: Option<String>,
    /// The ids of the profiles it declares, their `--profile` values, which
    /// the context card's cost part follows; none for a file that does not
    /// read.
    pub profiles: Vec<String>,
    /// Whether the conversation spawns the user's enabled profiles beside
    /// these, which the cost part follows too; false for a file that does
    /// not read.
    pub user_profiles: bool,
    /// The workflow's enabled task board schema, if any.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "serde_with::rust::unwrap_or_skip"
    )]
    #[schemars(with = "BoardSchema")]
    pub board: Option<BoardSchema>,
}

/// `choose`: the user picks the conversation's workflow in the menu, which
/// the next new conversation in its place starts with too.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChooseWorkflow {
    pub choice: WorkflowChoice,
}

/// `remember`: the user picks the workflow of a new conversation before its
/// first message, in the project `project` or outside projects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RememberWorkflow {
    #[serde(default, skip_serializing_if = "Option::is_none", with = "serde_with::rust::unwrap_or_skip")]
    #[schemars(with = "ProjectId")]
    pub project: Option<ProjectId>,
    pub choice: WorkflowChoice,
}

/// `list`, called for a paired device: the workflows of a directory a new
/// conversation works in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListWorkflows {
    pub directory: AbsolutePath,
    /// The id of the workflow the new conversation chose, if it chose one.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "serde_with::rust::unwrap_or_skip")]
    #[schemars(with = "String")]
    pub chosen: Option<String>,
}

/// What [`ListWorkflows`] answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ListedWorkflows {
    pub list: KeptWorkflowList,
    /// What a conversation that chose the request's `chosen` workflow starts
    /// with there; none when it named none.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "serde_with::rust::unwrap_or_skip")]
    #[schemars(with = "WorkflowChoice")]
    pub starting: Option<WorkflowChoice>,
}
