//! What a new conversation starts with: the model settings last chosen in its
//! place. A project keeps them on itself, the conversations outside a project
//! in the preferences. A model is chosen by changing it, and by sending a
//! conversation's first message with it (`plugin.rs`).
//!
//! The page reads them from the product state (`page_state.rs`), and an
//! editor's session takes them from here.

use jush_backend_product_store::projects::ProjectRecord;
use jush_core::Core;
use jush_core_store::StorageError;
use jush_core_store::conversation_index::ConversationRecord;
use jush_core_sync::Part;
use jush_shared_types::{ModelSelection, THINKING_OFF, ThinkingConfig};
use jush_web_api_protocol::conversations::ModelSettings;
use jush_web_api_protocol::ids::ProjectId;
use jush_web_api_protocol::starting::{StartingChoices, StartingChoicesByPlace};
use jush_web_api_protocol::web_preferences::WebPreferences;

use super::ConversationList;

/// What a new conversation in `project` starts with, or outside projects
/// without one: the project's choice, and where the project remembers none,
/// that of the conversations outside a project.
pub fn starting_choices(preferences: &WebPreferences, project: Option<&ProjectRecord>) -> StartingChoices {
    StartingChoices {
        model: project
            .and_then(|project| project.last_model.clone())
            .or_else(|| preferences.last_model.clone()),
    }
}

/// What a new conversation starts with in each place.
pub fn starting_choices_by_place(preferences: &WebPreferences, projects: &[ProjectRecord]) -> StartingChoicesByPlace {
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
pub fn effort_of(selection: &ModelSelection) -> Option<String> {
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

/// Remembers the model the conversation `record` infers with as the user's
/// last choice where the conversation is.
pub(crate) async fn remember_model_of(core: &Core, record: &ConversationRecord) -> Result<(), StorageError> {
    let Some(settings) = record.model.as_ref().and_then(settings_of) else {
        return Ok(());
    };
    let row = ConversationList::of(core).store().conversation(record.id.clone()).await?;
    let project = row.and_then(|row| row.project).map(|project| project.id);
    remember_model(core, project.as_ref(), settings).await
}

/// Remembers `model` as the user's last choice where it was made, in the
/// project `project` or outside projects, as the page remembers a choice
/// of its composer by the same two changes.
pub(crate) async fn remember_model(core: &Core, project: Option<&ProjectId>, model: ModelSettings) -> Result<(), StorageError> {
    let store = ConversationList::of(core).store();
    if let Some(project) = project {
        // A project deleted meanwhile remembers nothing.
        store.remember_project_model(project.clone(), model).await?;
        core.mark(Part::Projects);
        return Ok(());
    }
    let remember = |saved| WebPreferences {
        last_model: Some(model),
        ..saved
    };
    store.patch_preferences(remember).await?;
    core.mark(Part::Preferences);
    Ok(())
}
