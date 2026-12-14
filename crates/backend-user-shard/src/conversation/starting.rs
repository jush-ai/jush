//! What a new conversation starts with: the model settings and the workflow
//! last chosen in its place. A project keeps them on itself, the
//! conversations outside a project in the preferences. A model is chosen by
//! changing it, and by sending a conversation's first message with it
//! (`lane.rs`).
//!
//! The page reads them from the product state (`sync/state.rs`), and an ACP
//! session takes them from here (`acp`). A workflow the directory no longer
//! has is No Subagents, which the page hears as it lists the directory's
//! workflows.

use jush_backend_accounts::settings;
use jush_backend_database::StorageError;
use jush_backend_database::conversation_index::{ConversationRecord, ExecutionTarget};
use jush_backend_database::projects::{ProjectChange, ProjectRecord};
use jush_backend_page_sync::Part;
use jush_shared_types::{ModelSelection, THINKING_OFF, ThinkingConfig, WorkflowChoice};
use jush_web_api_protocol::conversations::ModelSettings;
use jush_web_api_protocol::ids::{DeviceId, ProjectId};
use jush_web_api_protocol::settings::{Preferences, PreferencesPatch};
use jush_web_api_protocol::starting::{StartingChoices, StartingChoicesByPlace};
use jush_web_api_protocol::workflows::{KeptWorkflowList, NewConversationWorkflows};

use super::workflows::DeviceWorkflowsRefusal;
use crate::shard::Shard;

/// What a new conversation in `project` starts with, or outside projects
/// without one: each choice on its own is the project's, and where the project
/// remembers none, that of the conversations outside a project. A workflow
/// remembered nowhere is No Subagents.
pub(crate) fn starting_choices(preferences: &Preferences, project: Option<&ProjectRecord>) -> StartingChoices {
    StartingChoices {
        model: project
            .and_then(|project| project.last_model.clone())
            .or_else(|| preferences.last_model.clone()),
        workflow: project
            .and_then(|project| project.last_workflow.clone())
            .or_else(|| preferences.last_workflow.clone())
            .unwrap_or(WorkflowChoice::None),
    }
}

/// What a new conversation starts with in each place.
pub(crate) fn starting_choices_by_place(preferences: &Preferences, projects: &[ProjectRecord]) -> StartingChoicesByPlace {
    StartingChoicesByPlace {
        outside: starting_choices(preferences, None),
        projects: projects
            .iter()
            .map(|project| (project.id.clone(), starting_choices(preferences, Some(project))))
            .collect(),
    }
}

/// The workflow a new conversation that chose `choice` starts with in a
/// directory whose workflows are `kept`: No Subagents in place of one the
/// directory does not have, and `choice` otherwise, also while nothing says
/// so, as of a list that is not read or cannot be.
fn starting_workflow(choice: WorkflowChoice, kept: &KeptWorkflowList) -> WorkflowChoice {
    let WorkflowChoice::Workflow { id, .. } = &choice else {
        return choice;
    };
    match kept {
        KeptWorkflowList::Read { list, .. }
            if list.unavailable.is_none() && !list.workflows.iter().any(|listed| listed.id == *id) =>
        {
            WorkflowChoice::None
        }
        _ => choice,
    }
}

/// The effort `selection` infers with, or thinking off; none for a model
/// without efforts.
pub(crate) fn effort_of(selection: &ModelSelection) -> Option<String> {
    match &selection.thinking {
        Some(ThinkingConfig::Adaptive { effort } | ThinkingConfig::Effort { effort, .. }) => Some(effort.clone()),
        Some(ThinkingConfig::Disabled {}) => Some(THINKING_OFF.to_owned()),
        Some(ThinkingConfig::Budget { .. }) | None => None,
    }
}

/// The settings `selection` was chosen by.
fn settings_of(selection: &ModelSelection) -> Option<ModelSettings> {
    Some(ModelSettings {
        provider_id: selection.provider_id.as_str().try_into().ok()?,
        model_id: selection.model.id.clone(),
        thinking_effort: effort_of(selection),
        service_tier_id: selection.service_tier_id.clone(),
    })
}

impl Shard {
    /// The Workflow menu's list for a new conversation that works in
    /// `directory` of the device `device`, and what one that chose the workflow
    /// `chosen` starts with there.
    pub async fn new_conversation_workflows(
        &self,
        device: &DeviceId,
        directory: &str,
        chosen: Option<String>,
    ) -> Result<NewConversationWorkflows, DeviceWorkflowsRefusal> {
        let list = self.device_workflows(device, directory).await?;
        let starting = chosen.map(|id| starting_workflow(WorkflowChoice::Workflow { id, worktree: false }, &list));
        Ok(NewConversationWorkflows { list, starting })
    }

    /// The workflow a new conversation that works in `directory` of the device
    /// `device` and chose `choice` starts with; `choice` while the directory's
    /// workflows cannot be listed.
    pub(crate) async fn directory_starting_workflow(
        &self,
        device: &DeviceId,
        directory: &str,
        choice: WorkflowChoice,
    ) -> Result<WorkflowChoice, StorageError> {
        if !matches!(choice, WorkflowChoice::Workflow { .. }) {
            return Ok(choice);
        }
        match self.device_workflows(device, directory).await {
            Ok(list) => Ok(starting_workflow(choice, &list)),
            Err(DeviceWorkflowsRefusal::Storage(error)) => Err(error),
            Err(_) => Ok(choice),
        }
    }

    /// Remembers the model the conversation `record` infers with as the
    /// user's last choice where the conversation is.
    pub(crate) async fn remember_model_of(&self, record: &ConversationRecord) -> Result<(), StorageError> {
        let Some(settings) = record.model.as_ref().and_then(settings_of) else {
            return Ok(());
        };
        let project = match self.device_shard().resolve_target(record).await? {
            ExecutionTarget::Project { project_id, .. } => Some(project_id),
            _ => None,
        };
        self.remember_model(project.as_ref(), settings).await
    }

    /// Remembers `model` as the user's last choice where it was made, in the
    /// project `project` or outside projects, as the page remembers a choice
    /// of its composer by the same two changes.
    pub(crate) async fn remember_model(
        &self,
        project: Option<&ProjectId>,
        model: ModelSettings,
    ) -> Result<(), StorageError> {
        let control = &self.services().control;
        let Some(project) = project else {
            let patch = PreferencesPatch {
                last_model: Some(model),
                ..PreferencesPatch::default()
            };
            // A model settings patch names nothing a check refuses.
            let checked = settings::check(patch).expect("a remembered model is a valid patch");
            control
                .patch_preferences(self.user().clone(), move |saved| settings::merge(saved, checked))
                .await?;
            self.mark(Part::Preferences);
            return Ok(());
        };
        let change = ProjectChange {
            last_model: Some(model),
            ..ProjectChange::default()
        };
        // A project deleted meanwhile remembers nothing.
        control.change_project(self.user().clone(), project.clone(), change).await?;
        self.mark(Part::Projects);
        Ok(())
    }
}
