//! What a new conversation starts with, which the backend decides and the page
//! reads (`crates/backend-user-shard/src/conversation/starting.rs`).

use std::collections::BTreeMap;

use jush_shared_types::WorkflowChoice;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::rust::unwrap_or_skip;

use crate::conversations::ModelSettings;
use crate::ids::ProjectId;

/// The model settings and the workflow a new conversation in one place starts
/// with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StartingChoices {
    /// None before the user's first choice, which the composer then asks
    /// for.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "ModelSettings")]
    pub model: Option<ModelSettings>,
    pub workflow: WorkflowChoice,
}

/// What a new conversation starts with in each place it can be made in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StartingChoicesByPlace {
    /// For a conversation outside projects.
    pub outside: StartingChoices,
    /// For a conversation in each of the user's projects.
    pub projects: BTreeMap<ProjectId, StartingChoices>,
}
