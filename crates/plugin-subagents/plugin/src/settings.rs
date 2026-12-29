//! The profiles a conversation offers and the settings used when it offers none.

use std::num::NonZeroU32;

use futures_util::future::LocalBoxFuture;
use jush_conversation_lane_protocol::JobModel;
use jush_shared_types::{
    ContextChoice, EFFORT_OFF, ModelSelection, NodeId, ProviderModel, THINKING_OFF,
};

/// The user's subagent settings at one moment
/// (`profiles.rs`): the Subagents switch,
/// the limits and the user's profiles, in name order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentSettings {
    /// Whether the user has subagents on.
    pub enabled: bool,
    /// How many subagents may be live at once across all the user's
    /// conversations, at every depth together; none for Unlimited.
    pub max_live: Option<NonZeroU32>,
    /// How many levels of subagents a tree may have below its root: at 1,
    /// only the root spawns. None for Unlimited.
    pub max_depth: Option<NonZeroU32>,
    pub profiles: Vec<Profile>,
}

/// One of the user's subagent profiles, as data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    /// The `--profile` value.
    pub name: String,
    /// When the agent should use it, which `jush agent profiles` shows.
    pub description: String,
    /// The model settings a child infers with; none for its parent's model.
    pub model: Option<ProfileModel>,
    /// The tokens of its own Context, which its children use in place of
    /// the user's limit; none for the user's limit, and without a model.
    pub context_limit: Option<u32>,
    /// The text added to a child's system prompt after the product's, which
    /// it never replaces; none for no added text.
    pub instructions: Option<String>,
    /// Whether its children may spawn children of their own.
    pub can_spawn: bool,
    /// Whether its children may use vendor-hosted web search while their
    /// provider entry enables it.
    pub web_search: bool,
    /// Whether agents may use it now.
    pub enabled: bool,
}

/// A profile's model settings (`crates/shared-types/src/catalog.rs`): the
/// provider entry, the model, the thinking effort and the service tier the user
/// chose.
///
/// The product builds a child's model selection from them at each spawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileModel {
    pub provider_id: String,
    /// The entry's name as Settings shows it, read with the settings; none
    /// once the entry is gone from the user's scope.
    pub provider_name: Option<String>,
    pub model_id: String,
    /// An effort the model listed, or thinking off; none only for a model
    /// that lists no efforts.
    pub thinking_effort: Option<String>,
    /// A tier the model listed; none for the vendor's default.
    pub service_tier_id: Option<String>,
}

/// What of a profile's model settings is missing now, which makes the
/// profile unavailable (`profiles.rs`). Each says
/// what the user changes in settings.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Unavailable {
    #[error(
        "its provider entry is gone or no longer available to the user; choose another model for the profile in settings"
    )]
    Entry,
    #[error(
        "model \"{0}\" is no longer in its provider entry's catalog; choose another model for the profile in settings"
    )]
    Model(String),
    #[error(
        "model \"{model}\" no longer offers the effort \"{effort}\"; choose another effort for the profile in settings"
    )]
    Effort { model: String, effort: String },
    #[error(
        "model \"{model}\" no longer offers the service tier \"{tier}\"; choose another service tier for the profile in settings"
    )]
    Tier { model: String, tier: String },
    /// The settings could not be checked, such as a storage read that
    /// failed; the spawn fails with it as with a missing part.
    #[error("its model settings could not be checked: {0}")]
    Failed(String),
}

/// The profiles a conversation's spawns use now: the user's, or those a
/// plugin gives it (`crates/plugin-interface/src/subagents.rs`), as they are
/// at this moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConversationProfiles {
    /// The user's Subagents settings, as no plugin gives it any.
    Settings,
    /// Subagents are off for this conversation.
    Off,
    /// A plugin's, with the user's beside them where it offers them.
    Offered(OfferedSubagents),
    /// A plugin's, called `name`, which cannot be used now, as `reason` says.
    Unavailable { name: String, reason: String },
}

/// The subagents a plugin gives a conversation, as it answers now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfferedSubagents {
    /// What the lists and the errors call them.
    pub name: String,
    /// In the plugin's order.
    pub profiles: Vec<OfferedChild>,
    /// Whether the user's enabled profiles are offered too, after these, each
    /// name these have being theirs.
    pub with_settings: bool,
    /// What every child of the conversation is told before its profile's own
    /// instructions; none for nothing.
    pub instructions: Option<String>,
}

impl OfferedSubagents {
    /// The instructions a child of a profile whose own are `own` hears, the
    /// plugin's or the user's: the shared ones, then its profile's, a blank
    /// line between; none when neither says anything.
    pub fn child_instructions(&self, own: Option<&str>) -> Option<String> {
        let parts: Vec<&str> = [self.instructions.as_deref(), own]
            .into_iter()
            .flatten()
            .map(str::trim_end)
            .filter(|text| !text.is_empty())
            .collect();
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }
}

/// One profile a plugin gives, its model resolved against the user's
/// provider entries now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfferedChild {
    /// The `--profile` value.
    pub name: String,
    pub description: String,
    /// Its own instructions, which a child hears after the shared ones
    /// (`OfferedSubagents::child_instructions`).
    pub instructions: Option<String>,
    pub can_spawn: bool,
    pub web_search: bool,
    /// None for the parent's model; otherwise the selection its model id
    /// makes in the entry it names or the first that offers it, or what is
    /// missing or not offered, its Context included, which makes the profile
    /// unavailable.
    pub model: Option<Result<ModelSelection, String>>,
    /// The name of the entry that serves its model, as the user named it.
    pub provider_name: Option<String>,
    /// The tokens of its own Context, which the model offers; none for the
    /// user's limit.
    pub context_limit: Option<u32>,
}

/// The model options of a profile change: `--model`, `--provider`,
/// `--effort` and `--tier`. On an edit, a choice without a model changes
/// the effort or the tier of the profile's own model.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelChoice {
    /// A model id the menu offers.
    pub model: Option<String>,
    /// The entry's name or id, needed when several entries offer the model.
    pub provider: Option<String>,
    /// An effort the model lists, or `off`.
    pub effort: Option<String>,
    /// A tier the model offers, or `default` for the vendor's default.
    pub tier: Option<String>,
}

/// What a job says a round on `selection` runs on.
///
/// With the user's scope still holding the entry and model, it is the entry's
/// name `entry` and the model's name and Fast tier from its catalog model
/// `catalog`, the names the model menu shows. For what the user's scope no
/// longer has, it is the entry's id, the selection's model name and no Fast
/// tier.
pub fn runs_on(
    selection: &ModelSelection,
    entry: Option<&str>,
    catalog: Option<&ProviderModel>,
) -> JobModel {
    let tier = selection.service_tier_id.as_deref();
    JobModel {
        provider_id: selection.provider_id.clone(),
        provider: entry.unwrap_or(&selection.provider_id).to_owned(),
        model: catalog.map_or(&selection.model.name, |model| &model.display_name).clone(),
        effort: selection.thinking_effort().map(|effort| {
            if effort == THINKING_OFF { EFFORT_OFF } else { effort }.to_owned()
        }),
        fast: catalog.is_some_and(|model| {
            model
                .service_tiers
                .iter()
                .any(|listed| Some(listed.id.as_str()) == tier && listed.fast)
        }),
    }
}

/// The tier option that names the vendor's default tier.
pub const TIER_DEFAULT: &str = "default";

/// A new profile as `jush agent profiles create` gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewProfileDraft {
    pub name: String,
    pub description: String,
    /// None for the parent's model.
    pub model: Option<ModelChoice>,
    /// `--context`; none for the user's limit.
    pub context: Option<ContextChoice>,
    pub instructions: Option<String>,
    pub can_spawn: bool,
    pub web_search: bool,
    pub enabled: bool,
}

/// How `jush agent profiles edit` changes a profile's model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelEdit {
    /// `--model parent`: the parent's model again.
    Parent,
    Choose(ModelChoice),
}

/// The fields `jush agent profiles edit` changes; each it leaves none
/// stays.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProfileEdit {
    pub name: Option<String>,
    pub description: Option<String>,
    pub model: Option<ModelEdit>,
    /// `--context`.
    pub context: Option<ContextChoice>,
    /// `Some(None)` removes the instructions.
    pub instructions: Option<Option<String>>,
    pub can_spawn: Option<bool>,
    pub web_search: Option<bool>,
    pub enabled: Option<bool>,
}

/// Where the agent reads the user's subagent settings, at each spawn and each
/// `jush agent profiles` call, never once per tree.
///
/// It also changes the user's profiles through the same path as the settings
/// page, with its checks and its words. A change reaches the next read.
pub trait SubagentSource {
    fn current(&self) -> LocalBoxFuture<'_, Result<SubagentSettings, String>>;

    fn profile_selection<'a>(&'a self, model: &'a ProfileModel) -> LocalBoxFuture<'a, Result<ModelSelection, Unavailable>>;

    /// What rounds on `selections` run on, in their order, in the names the
    /// model menu shows now ([`runs_on`]).
    ///
    /// One call answers a whole tree, so a tree that opens reads the names
    /// once, not once per agent.
    fn runs_on<'a>(&'a self, selections: &'a [ModelSelection]) -> LocalBoxFuture<'a, Vec<JobModel>> {
        Box::pin(async move {
            selections
                .iter()
                .map(|selection| runs_on(selection, None, None))
                .collect()
        })
    }

    /// Creates a profile; answers it as stored, or why it was refused.
    fn create_profile(
        &self,
        _profile: NewProfileDraft,
    ) -> LocalBoxFuture<'_, Result<Profile, String>> {
        Box::pin(async { Err(FIXED.to_owned()) })
    }

    /// Changes the profile `name`; answers it as stored, or why it was
    /// refused.
    fn edit_profile<'a>(
        &'a self,
        _name: &'a str,
        _edit: ProfileEdit,
    ) -> LocalBoxFuture<'a, Result<Profile, String>> {
        Box::pin(async { Err(FIXED.to_owned()) })
    }

    /// Deletes the profile `name`, or answers why it was not.
    fn delete_profile<'a>(&'a self, _name: &'a str) -> LocalBoxFuture<'a, Result<(), String>> {
        Box::pin(async { Err(FIXED.to_owned()) })
    }

    /// The profiles the spawns of the conversation `root` use now.
    fn conversation_profiles<'a>(
        &'a self,
        _root: &'a NodeId,
    ) -> LocalBoxFuture<'a, Result<ConversationProfiles, String>> {
        Box::pin(async { Ok(ConversationProfiles::Settings) })
    }
}

/// Why a source whose settings never change refuses a change.
const FIXED: &str = "the subagent settings of this product cannot be changed";
