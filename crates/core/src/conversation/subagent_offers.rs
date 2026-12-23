//! The profiles a conversation's spawns use: those a plugin gives it
//! (`crates/plugin-interface/src/subagents.rs`), or the user's.
//!
//! A plugin names a model by its id alone, as it knows nothing of the user's
//! provider entries. The core looks for the entry at each read, so a profile
//! follows the user's entries as they change, and one whose model no entry
//! offers is unavailable with what is missing.

use std::str::FromStr;

use jush_agent_tools::{ConversationProfiles, OfferedChild, OfferedSubagents};
use jush_core_device_access::transition::ChangeRefusal;
use jush_plugin_interface::{OfferedModel, SubagentOffer};
use jush_shared_types::{ContextChoice, EFFORT_OFF, ModelSelection, PERSISTENT_EFFORT, THINKING_OFF, UnavailableSetting};
use jush_web_api_protocol::conversations::ModelSettings;
use jush_web_api_protocol::ids::ConversationId;

use crate::Core;
use crate::agent_profiles::{Scope, first_offering, named_entry};

impl Core {
    /// The profiles the spawns of the conversation `id` use now.
    pub(crate) async fn conversation_profiles(&self, id: &ConversationId) -> Result<ConversationProfiles, String> {
        let (name, profiles, with_settings, instructions) = match self.plugins().subagents(id).await? {
            None => return Ok(ConversationProfiles::Settings),
            Some(SubagentOffer::Off) => return Ok(ConversationProfiles::Off),
            Some(SubagentOffer::Unavailable { name, reason }) => {
                return Ok(ConversationProfiles::Unavailable { name, reason });
            }
            Some(SubagentOffer::Profiles { name, profiles, with_settings, instructions }) => {
                (name, profiles, with_settings, instructions)
            }
        };
        // Read once a profile names a model, as most name none.
        let scope = match profiles.iter().any(|profile| profile.model.is_some()) {
            true => Some(self.scope().await.map_err(|error| error.to_string())?),
            false => None,
        };
        let mut children = Vec::with_capacity(profiles.len());
        for profile in profiles {
            let model = match (&profile.model, &scope) {
                (Some(model), Some(scope)) => Some(self.offered_selection(scope, model).await),
                _ => None,
            };
            let (model, context_limit) = match model {
                None => (None, None),
                Some(Ok((selection, tokens))) => (Some(Ok(selection)), tokens),
                Some(Err(missing)) => (Some(Err(missing)), None),
            };
            let provider_name = match (&model, &scope) {
                (Some(Ok(selection)), Some(scope)) => scope
                    .entries
                    .iter()
                    .find(|entry| entry.id.as_str() == selection.provider_id)
                    .map(|entry| entry.label.clone()),
                _ => None,
            };
            children.push(OfferedChild {
                name: profile.name,
                description: profile.description,
                instructions: profile.instructions,
                can_spawn: profile.can_spawn,
                web_search: profile.web_search,
                model,
                provider_name,
                context_limit,
            });
        }
        Ok(ConversationProfiles::Offered(OfferedSubagents {
            name,
            profiles: children,
            with_settings,
            instructions,
        }))
    }

    /// The selection `model` makes now, in the entry it names, else the first
    /// of the user's entries that offers it, with its effort and tier, and the
    /// tokens of its Context, none for the user's limit; or what is missing.
    async fn offered_selection(
        &self,
        scope: &Scope,
        model: &OfferedModel,
    ) -> Result<(ModelSelection, Option<u32>), String> {
        let id = &model.id;
        let provider_id = match &model.provider {
            Some(named) => named_entry(scope, named, id).map_err(|reason| format!("its provider: {reason}"))?,
            None => first_offering(scope, id).ok_or_else(|| {
                format!("no provider entry of the user's offers model \"{id}\"; ask the user to add a provider that offers it, or change the profile's model")
            })?,
        };
        let chosen = ModelSettings {
            provider_id,
            model_id: id.clone(),
            thinking_effort: model.effort.as_ref().map(|effort| {
                if effort == EFFORT_OFF {
                    THINKING_OFF.to_owned()
                } else {
                    effort.clone()
                }
            }),
            service_tier_id: model.tier.clone(),
        };
        if chosen.thinking_effort.as_deref() == Some(PERSISTENT_EFFORT) {
            return Err("persistent mode is available only on root conversations; change the profile's effort".to_owned());
        }
        let selection = self.chosen_selection(&chosen).await.map_err(|refusal| match refusal {
            ChangeRefusal::SettingUnavailable(UnavailableSetting::Effort(effort)) => {
                format!("model \"{id}\" does not offer the effort \"{effort}\"; change the profile's effort")
            }
            ChangeRefusal::SettingUnavailable(UnavailableSetting::Tier(tier)) => {
                format!("model \"{id}\" does not offer the service tier \"{tier}\"; change the profile's tier")
            }
            other => format!("model \"{id}\" cannot be used: {other}"),
        })?;
        let window = selection.model.context_window;
        let context = model.context.as_deref().map(ContextChoice::from_str).transpose().map_err(|error| error.to_string())?;
        let tokens = context.and_then(|context| context.tokens(window));
        crate::subagents::check_context(Some((&selection.model.id, window)), tokens)
            .map_err(|refusal| format!("{refusal}; change the profile's context"))?;
        Ok((selection, tokens))
    }
}
