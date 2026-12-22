//! What a new conversation starts with: the model settings last chosen in its
//! place. A project keeps them on itself, the conversations outside a project
//! in the preferences. A model is chosen by changing it, and by sending a
//! conversation's first message with it (`lane.rs`).
//!
//! The page reads them from the product state (`sync/state.rs`), and an ACP
//! session takes them from here (`acp`).

use crate::settings;
use jush_core_store::StorageError;
use jush_core_store::conversation_index::{ConversationRecord, ExecutionTarget};
use jush_core_store::projects::{ProjectChange, ProjectRecord};
use jush_core_sync::Part;
use jush_shared_types::{ModelSelection, THINKING_OFF, ThinkingConfig};
use jush_web_api_protocol::conversations::ModelSettings;
use jush_web_api_protocol::ids::ProjectId;
use jush_web_api_protocol::settings::{Preferences, PreferencesPatch};
use jush_web_api_protocol::starting::{StartingChoices, StartingChoicesByPlace};

use crate::Core;

/// What a new conversation in `project` starts with, or outside projects
/// without one: the project's choice, and where the project remembers none,
/// that of the conversations outside a project.
pub(crate) fn starting_choices(preferences: &Preferences, project: Option<&ProjectRecord>) -> StartingChoices {
    StartingChoices {
        model: project
            .and_then(|project| project.last_model.clone())
            .or_else(|| preferences.last_model.clone()),
    }
}

/// What a new conversation starts with in each place.
pub fn starting_choices_by_place(preferences: &Preferences, projects: &[ProjectRecord]) -> StartingChoicesByPlace {
    StartingChoicesByPlace {
        outside: starting_choices(preferences, None),
        projects: projects
            .iter()
            .map(|project| (project.id.clone(), starting_choices(preferences, Some(project))))
            .collect(),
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

impl Core {
    /// Remembers the model the conversation `record` infers with as the
    /// user's last choice where the conversation is.
    pub(crate) async fn remember_model_of(&self, record: &ConversationRecord) -> Result<(), StorageError> {
        let Some(settings) = record.model.as_ref().and_then(settings_of) else {
            return Ok(());
        };
        let project = match self.device_core().resolve_target(record).await? {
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
        let store = self.store();
        let Some(project) = project else {
            let patch = PreferencesPatch {
                last_model: Some(model),
                ..PreferencesPatch::default()
            };
            // A model settings patch names nothing a check refuses.
            let checked = settings::check(patch).expect("a remembered model is a valid patch");
            store
                .patch_preferences(move |saved| settings::merge(saved, checked))
                .await?;
            self.mark(Part::Preferences);
            return Ok(());
        };
        let change = ProjectChange {
            last_model: Some(model),
            ..ProjectChange::default()
        };
        // A project deleted meanwhile remembers nothing.
        store.change_project(project.clone(), change).await?;
        self.mark(Part::Projects);
        Ok(())
    }
}
