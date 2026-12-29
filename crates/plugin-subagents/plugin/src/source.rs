//! The live settings and the provider names visible to the current user.

use futures_util::future::LocalBoxFuture;
use jush_conversation_lane_protocol::JobModel;
use jush_core::Core;
use jush_core_device_access::conversation_of;
use jush_core_device_access::transition::ChangeRefusal;
use jush_provider_registry::entry::ProviderEntry;
use jush_shared_types::{ModelSelection, NodeId, UnavailableSetting};
use jush_web_api_protocol::conversations::ModelSettings;
use jush_web_api_protocol::ids::ProviderId;
use jush_web_api_protocol::subagents::SubagentProfile;

use crate::runs_on::runs_on;
use crate::settings::{
    ConversationProfiles, NewProfileDraft, Profile, ProfileEdit, ProfileModel, SubagentSettings, SubagentSource,
    Unavailable, runs_on as job_model,
};
use crate::Runtime;

impl SubagentSource for Runtime {
    /// The selection a profile's model settings make from the entry's
    /// catalog now, as a model switch makes one; what is missing when a part
    /// is gone.
    fn profile_selection<'a>(
        &'a self,
        model: &'a ProfileModel,
    ) -> LocalBoxFuture<'a, Result<ModelSelection, Unavailable>> {
        Box::pin(async move {
            let core = self
                .core
                .upgrade()
                .ok_or_else(|| Unavailable::Failed("the backend is shutting down".into()))?;
            let provider_id =
                ProviderId::try_from(model.provider_id.as_str()).map_err(|_| Unavailable::Entry)?;
            let chosen = ModelSettings {
                provider_id,
                model_id: model.model_id.clone(),
                thinking_effort: model.thinking_effort.clone(),
                service_tier_id: model.service_tier_id.clone(),
            };
            core
                .chosen_selection(&chosen)
                .await
                .map_err(|refusal| missing(&model.model_id, refusal))
        })
    }

    fn current(&self) -> LocalBoxFuture<'_, Result<SubagentSettings, String>> {
        Box::pin(async move {
            let core = self.core()?;
            let settings = self.index.subagent_settings()
                .await
                .map_err(|error| error.to_string())?;
            let entries = core.provider_entries().await.map_err(|error| error.to_string())?;
            let profiles = settings
                .profiles
                .into_iter()
                .map(|profile| profile_of(profile, &entries))
                .collect();
            Ok(SubagentSettings {
                enabled: settings.enabled,
                max_live: settings.max_live.bound(),
                max_depth: settings.max_depth.bound(),
                profiles,
            })
        })
    }

    fn runs_on<'a>(&'a self, selections: &'a [ModelSelection]) -> LocalBoxFuture<'a, Vec<JobModel>> {
        Box::pin(async move {
            let Ok(core) = self.core() else {
                // The backend is shutting down: the frames name what the
                // selections hold.
                return selections
                    .iter()
                    .map(|selection| job_model(selection, None, None))
                    .collect();
            };
            runs_on(core.services(), core.user(), selections).await
        })
    }

    fn create_profile(
        &self,
        profile: NewProfileDraft,
    ) -> LocalBoxFuture<'_, Result<Profile, String>> {
        Box::pin(async move {
            let core = self.core()?;
            let created = self.settings(&core).create_drafted_profile(profile).await?;
            Ok(answered(&core, created).await)
        })
    }

    fn edit_profile<'a>(
        &'a self,
        name: &'a str,
        edit: ProfileEdit,
    ) -> LocalBoxFuture<'a, Result<Profile, String>> {
        Box::pin(async move {
            let core = self.core()?;
            let changed = self.settings(&core).edit_named_profile(name, edit).await?;
            Ok(answered(&core, changed).await)
        })
    }

    fn delete_profile<'a>(&'a self, name: &'a str) -> LocalBoxFuture<'a, Result<(), String>> {
        Box::pin(async move { self.settings(self.core()?.as_ref()).delete_named_profile(name).await })
    }

    fn conversation_profiles<'a>(
        &'a self,
        root: &'a NodeId,
    ) -> LocalBoxFuture<'a, Result<ConversationProfiles, String>> {
        Box::pin(async move {
            self.settings(self.core()?.as_ref())
                .conversation_profiles(&conversation_of(root))
                .await
        })
    }
}

/// The profile a change wrote, as the agent reads it.
async fn answered(core: &Core, profile: SubagentProfile) -> Profile {
    // The write is done: entries that cannot be read only leave the entry's
    // name out of the answer.
    let entries = core.provider_entries().await.unwrap_or_default();
    profile_of(profile, &entries)
}

/// A stored profile as the agent reads it, with its entry's name among
/// `entries`.
fn profile_of(profile: SubagentProfile, entries: &[ProviderEntry]) -> Profile {
    Profile {
        name: profile.name,
        description: profile.description,
        model: profile.model.map(|model| ProfileModel {
            provider_name: entries
                .iter()
                .find(|entry| entry.id == model.provider_id)
                .map(|entry| entry.label.clone()),
            provider_id: model.provider_id.as_str().to_owned(),
            model_id: model.model_id,
            thinking_effort: model.thinking_effort,
            service_tier_id: model.service_tier_id,
        }),
        context_limit: profile.context_limit,
        instructions: profile.instructions,
        can_spawn: profile.can_spawn,
        web_search: profile.web_search,
        enabled: profile.enabled,
    }
}

/// What a profile's model settings miss, from why their selection was
/// refused.
fn missing(model: &str, refusal: ChangeRefusal) -> Unavailable {
    match refusal {
        ChangeRefusal::ProviderNotFound => Unavailable::Entry,
        ChangeRefusal::ModelNotFound => Unavailable::Model(model.to_owned()),
        ChangeRefusal::SettingUnavailable(UnavailableSetting::Effort(effort)) => {
            Unavailable::Effort {
                model: model.to_owned(),
                effort,
            }
        }
        ChangeRefusal::SettingUnavailable(UnavailableSetting::Tier(tier)) => Unavailable::Tier {
            model: model.to_owned(),
            tier,
        },
        other => Unavailable::Failed(other.to_string()),
    }
}
