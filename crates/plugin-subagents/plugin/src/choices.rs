//! Resolve a profile command into the same change as the settings page.

use jush_core::model_scope::{named_entry, offering_entry};
use jush_shared_types::{ContextChoice, EFFORT_OFF, THINKING_OFF};
use jush_web_api_protocol::conversations::ModelSettings;
use jush_web_api_protocol::subagents::{NewProfile, ProfilePatch, SubagentProfile};

use crate::{ModelChoice, ModelEdit, NewProfileDraft, ProfileEdit, Settings, TIER_DEFAULT};
use crate::preferences::ContextRefusal;

impl Settings<'_> {
    /// Creates the profile a `create` command gives.
    pub(crate) async fn create_drafted_profile(
        &self,
        draft: NewProfileDraft,
    ) -> Result<SubagentProfile, String> {
        let model = match draft.model {
            Some(choice) => Some(self.chosen_model(choice, None).await?),
            None => None,
        };
        let context_limit = match draft.context {
            Some(choice) => self.context_tokens(choice, model.as_ref()).await?,
            None => None,
        };
        let profile = NewProfile {
            name: draft.name,
            description: draft.description,
            model,
            context_limit,
            instructions: draft.instructions,
            can_spawn: draft.can_spawn,
            web_search: draft.web_search,
        };
        self.create_profile(profile, draft.enabled)
            .await
            .map_err(|refusal| refusal.to_string())
    }

    /// Applies the change an `edit` command gives to the profile `name`.
    pub(crate) async fn edit_named_profile(
        &self,
        name: &str,
        edit: ProfileEdit,
    ) -> Result<SubagentProfile, String> {
        let stored = self.named_profile(name).await?;
        let model = match edit.model {
            None => None,
            Some(ModelEdit::Parent) => Some(None),
            Some(ModelEdit::Choose(choice)) => {
                Some(Some(self.chosen_model(choice, stored.model.as_ref()).await?))
            }
        };
        let context_limit = match edit.context {
            Some(choice) => {
                // The model the profile has once the edit is made.
                let after = match &model {
                    Some(model) => model.as_ref(),
                    None => stored.model.as_ref(),
                };
                Some(self.context_tokens(choice, after).await?)
            }
            None => None,
        };
        let patch = ProfilePatch {
            name: edit.name,
            description: edit.description,
            model,
            context_limit,
            instructions: edit.instructions,
            can_spawn: edit.can_spawn,
            web_search: edit.web_search,
            enabled: edit.enabled,
        };
        self.patch_profile(stored.id, patch)
            .await
            .map_err(|refusal| refusal.to_string())
    }

    /// Deletes the profile `name`.
    pub(crate) async fn delete_named_profile(&self, name: &str) -> Result<(), String> {
        let stored = self.named_profile(name).await?;
        self.delete_profile(stored.id)
            .await
            .map_err(|refusal| refusal.to_string())
    }

    /// The tokens a profile on `model`, none for the parent's, stores for
    /// the `--context` choice `choice`: `full` is the model's window, read
    /// from its catalog now. The save path checks the result as it checks
    /// the settings page's.
    async fn context_tokens(
        &self,
        choice: ContextChoice,
        model: Option<&ModelSettings>,
    ) -> Result<Option<u32>, String> {
        match choice {
            ContextChoice::Default => Ok(None),
            ContextChoice::Limit(tokens) => Ok(Some(tokens)),
            ContextChoice::Full => {
                let model = model.ok_or_else(|| ContextRefusal::NoModel.to_string())?;
                let (_, window) = self
                    .profile_model(model)
                    .await
                    .map_err(|refusal| refusal.to_string())?;
                Ok(Some(window))
            }
        }
    }

    /// The user's profile `name`, enabled or not.
    async fn named_profile(&self, name: &str) -> Result<SubagentProfile, String> {
        let settings = self
            .index.subagent_settings()
            .await
            .map_err(|error| error.to_string())?;
        settings
            .profiles
            .into_iter()
            .find(|profile| profile.name == name)
            .ok_or_else(|| format!("No such subagent profile \"{name}\""))
    }

    /// The model settings `choice` names: of the model it names, which the
    /// menu offers, or of `current`, the profile's own, when it names only
    /// an effort or a tier. The save path then checks them against the
    /// entry's catalog as it checks the settings page's.
    pub(crate) async fn chosen_model(
        &self,
        choice: ModelChoice,
        current: Option<&ModelSettings>,
    ) -> Result<ModelSettings, String> {
        let effort = choice.effort.map(|effort| {
            if effort == EFFORT_OFF {
                THINKING_OFF.to_owned()
            } else {
                effort
            }
        });
        let tier = choice.tier.map(|tier| (tier != TIER_DEFAULT).then_some(tier));
        let Some(model) = choice.model else {
            let current = current.ok_or(
                "the profile inherits the parent's model; give --model with --effort or --tier",
            )?;
            return Ok(ModelSettings {
                thinking_effort: effort.or_else(|| current.thinking_effort.clone()),
                service_tier_id: tier.unwrap_or_else(|| current.service_tier_id.clone()),
                ..current.clone()
            });
        };
        let scope = self.core.scope().await.map_err(|error| error.to_string())?;
        let provider = match choice.provider {
            Some(named) => named_entry(&scope, &named, &model)?,
            None => offering_entry(&scope, &model)?,
        };
        Ok(ModelSettings {
            provider_id: provider,
            model_id: model,
            thinking_effort: effort,
            service_tier_id: tier.flatten(),
        })
    }
}
