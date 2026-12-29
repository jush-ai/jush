//! The settings and plugin offers a spawn, reopen or profile command reads.
//! Read them at the point of use, even when the conversation is already open.
//!
//! A profile never replaces the product's prompt (the child is always Jush) and
//! never changes the commands. With the user's profiles, a spawn without
//! `--profile` takes the inherit profile, which exists whether or not the user
//! has profiles. A plugin's have no inherit profile: a spawn names one of them
//! or, where the plugin offers those too, one of the user's, and work none of
//! them is for is the spawning agent's own. A name both have is the plugin's,
//! the one its instructions were written for.
//!
//! The checks run in the order of `resolve_setup`. The reasons behind them:
//!
//! - Nothing falls back. A profile whose model settings are missing (entry
//!   gone, model dropped, effort or tier no longer offered) is unavailable, and
//!   a spawn fails naming what is missing. It never runs on the parent's model
//!   or another effort or tier, so a spawn never runs on something the user did
//!   not choose. A disabled profile is the user's choice, so one that is also
//!   unavailable is reported disabled.
//! - The switch blocks spawns only. Running children go on, and `send`,
//!   `abort`, `list` and `show` keep working, because they act on agents that
//!   exist. A send that reopens a child continues one the parent already has,
//!   and one that names a profile reads the profile's settings, not the
//!   switch, so a child whose provider failed can be moved on while subagents
//!   are off.
//! - The limits are the user's across all their conversations, because they
//!   bound what the user runs at once (tokens, the devices' load), not what one
//!   conversation does. A limit lowered below what is live ends nothing.
//! - The switch stops the user's profiles only: a conversation spawns those a
//!   plugin gives it whatever the switch is.
//! - `profiles list` reads the settings at call time when `jush agent profiles`
//!   is available. The user's profiles are in neither the system prompt nor a
//!   context block: putting every edit into a context block would churn every
//!   conversation's transcript, spawning or not. A plugin that gives profiles
//!   tells the agent of them in a context block of its own.
//! - `create`, `edit` and `delete` change a setting every conversation reads.
//!   They go through the settings page's path, with its checks and words.

use std::{num::NonZeroU32, rc::Rc};

use crate::settings::{
    OfferedSubagents, ConversationProfiles, SubagentSource, NewProfileDraft, Profile,
    ProfileEdit, SubagentSettings, Unavailable, OfferedChild,
};
use jush_shared_types::{
    EFFORT_OFF, ModelSelection, THINKING_OFF, context_word, offers_context,
    output::{Cell, Fields, Table},
};
use futures_util::future::join_all;
use schemars::JsonSchema;
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeSetup {
    pub model: ModelSelection,
    pub instructions: Option<String>,
    pub context_limit: Option<u32>,
    pub can_spawn_subagents: bool,
    pub web_search: bool,
}

/// Why a spawn fails while the user has subagents off.
const SUBAGENTS_OFF: &str = "subagents are turned off in settings; do this work in this session, or ask the user to turn subagents on in Settings > Subagents.";

/// Why a spawn fails in a conversation a plugin gives no subagents.
const OFF_HERE: &str = "subagents are turned off for this conversation; do this work in this session.";

/// What a setup is for.
///
/// A spawn makes a child and answers to the switches that guard making one;
/// a reopen moves a child that exists to another profile, which the switches do
/// not guard (`resolve_setup`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupFor {
    Spawn,
    Reopen,
}

impl SetupFor {
    /// What an omitted `--profile` does, as the checks' messages offer it.
    fn omitting(self) -> &'static str {
        match self {
            Self::Spawn => "inherit the parent",
            Self::Reopen => "go on with the profile the child runs on",
        }
    }
}

/// What a spawn makes its child of: the profile's settings, or the
/// parent's for the inherit profile.
pub struct Setup {
    /// A plugin's offer is independent of the user's profile switch.
    pub offered: bool,
    /// What the child runs on. Its instructions are the ones its system
    /// prompt adds to the product's: the profile's, or the parent's own for
    /// the inherit profile. Its Context is the profile's, in place of the
    /// user's limit; with the parent's model, the parent's.
    pub child: NodeSetup,
    /// The limits the settings set at that moment, which the spawn checks
    /// next ([`Limits`]).
    pub limits: Limits,
}

/// The user's two limits on subagents: the live
/// subagents of all the user's conversations together and each tree's
/// depth, each none for Unlimited.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_live: Option<NonZeroU32>,
    pub max_depth: Option<NonZeroU32>,
}

/// Resolves a subagent's spawn or reopen setup against the user's settings and
/// `root`'s current profile offer, inheriting from `parent_model` / `parent_context_limit`
/// when the chosen profile specifies no model of its own.
pub async fn resolve_setup(
    source: &dyn SubagentSource,
    root: &jush_shared_types::NodeId,
    parent_model: ModelSelection,
    parent_context_limit: Option<u32>,
    parent_instructions: Option<String>,
    parent_web_search: bool,
    name: Option<&str>,
    purpose: SetupFor,
) -> Result<Setup, String> {
    let settings = read(source).await?;
    let limits = Limits::of(&settings);
    let parents = || (parent_model.clone(), parent_context_limit);
    let inherit = || Setup {
        offered: false,
        child: NodeSetup {
            model: parent_model.clone(),
            instructions: parent_instructions.clone(),
            context_limit: parent_context_limit,
            can_spawn_subagents: true,
            web_search: parent_web_search,
        },
        limits,
    };
    let omitting = purpose.omitting();
    let profiles = match source.conversation_profiles(root).await? {
        ConversationProfiles::Off if purpose == SetupFor::Spawn => return Err(OFF_HERE.to_owned()),
        ConversationProfiles::Off => ConversationProfiles::Settings,
        profiles => profiles,
    };
    match profiles {
        ConversationProfiles::Off => unreachable!("an Off offer is a spawn's refusal or the user's settings"),
        ConversationProfiles::Unavailable { name, reason } => Err(format!(
            "this conversation's subagents, those of {name}, are unavailable: {reason}; do this work in this session."
        )),
        ConversationProfiles::Offered(offer) => {
            let Some(name) = name else {
                return Err(unnamed_in(&offer, &settings));
            };
            let Some(child) = offer.profiles.iter().find(|child| child.name == name) else {
                // A plugin's spawn has no profile to fall back on; a reopen goes on with the child's.
                let omit = (purpose == SetupFor::Reopen).then_some(omitting);
                let profile = offer
                    .with_settings
                    .then(|| settings.profiles.iter().find(|profile| profile.name == name))
                    .flatten()
                    .ok_or_else(|| unknown_in(name, &offer, &settings, purpose, omit))?;
                if !takes_users(&settings, purpose) {
                    return Err(users_off(&offer));
                }
                let mut setup = user_setup(source, profile, omit, parents, limits).await?;
                setup.child.instructions = offer.child_instructions(setup.child.instructions.as_deref());
                return Ok(setup);
            };
            let (model, context_limit) = match &child.model {
                None => parents(),
                Some(Ok(selection)) => (selection.clone(), child.context_limit),
                Some(Err(missing)) => {
                    return Err(format!("profile \"{name}\" is unavailable: {missing}"));
                }
            };
            Ok(Setup {
                offered: true,
                child: NodeSetup {
                    model,
                    instructions: offer.child_instructions(child.instructions.as_deref()),
                    context_limit,
                    can_spawn_subagents: child.can_spawn,
                    web_search: child.web_search,
                },
                limits,
            })
        }
        ConversationProfiles::Settings => {
            if !settings.enabled && purpose == SetupFor::Spawn {
                return Err(SUBAGENTS_OFF.to_owned());
            }
            let Some(name) = name else {
                return Ok(inherit());
            };
            let profile = settings
                .profiles
                .iter()
                .find(|profile| profile.name == name)
                .ok_or_else(|| unknown(name, &settings, omitting))?;
            user_setup(source, profile, Some(omitting), parents, limits).await
        }
    }
}

impl Limits {
    pub(crate) fn of(settings: &SubagentSettings) -> Self {
        Self {
            max_live: settings.max_live,
            max_depth: settings.max_depth,
        }
    }
}

/// `jush agent profiles list --json`: whether this conversation's agents
/// may spawn, whose profiles they may spawn with, and the profiles: a
/// plugin's, and each enabled profile of the user's that it offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub(crate) struct ProfileListing {
    /// False while subagents are off, by the user's settings or for this
    /// conversation, and while those it would have are unavailable.
    enabled: bool,
    /// What gives the conversation its subagents, such as a workflow's name;
    /// absent for the user's settings, and with none.
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    /// Why they cannot be used now; absent while they can.
    #[serde(skip_serializing_if = "Option::is_none")]
    unavailable: Option<String>,
    /// Why there is less than the reader may expect, which `list` tells on
    /// stderr.
    #[serde(skip)]
    note: Option<String>,
    profiles: Vec<ListedProfile>,
}

impl ProfileListing {
    /// A listing of no profile an agent can spawn, `note` saying why.
    fn none(note: String) -> Self {
        Self {
            enabled: false,
            source: None,
            unavailable: None,
            note: Some(note),
            profiles: Vec::new(),
        }
    }
}

/// One profile of `jush agent profiles list --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ListedProfile {
    name: String,
    /// What gives it, such as a workflow's name; null for the user's settings.
    source: Option<String>,
    /// The model id its children run; null for the parent's, and for a
    /// plugin's profile whose model is unavailable.
    model: Option<String>,
    /// The effort its model runs at, or `off`; null for the parent's, and
    /// for a model that lists none.
    effort: Option<String>,
    /// The context window its children use, as `--context` names it:
    /// `default` for the user's limit, `full`, or a limit such as `500K`.
    context: String,
    /// The tokens of that window; null for the user's limit, and when the
    /// model reports no window.
    context_tokens: Option<u32>,
    /// Whether its children run the parent's model.
    inherited: bool,
    /// Whether its children may use vendor-hosted web search while their
    /// provider entry enables it.
    web_search: bool,
    description: String,
    /// The message a spawn with the profile fails with now, which says
    /// what is missing; null while it is available.
    unavailable: Option<String>,
}

/// An effort as `profiles` prints it: Jush's word for thinking off.
pub(super) fn effort_word(effort: &str) -> String {
    if effort == THINKING_OFF { EFFORT_OFF } else { effort }.to_owned()
}

pub(crate) struct Profiles {
    pub source: Rc<dyn SubagentSource>,
    pub root: jush_shared_types::NodeId,
}

impl Profiles {
    /// The profiles this conversation's spawns use now.
    async fn conversation_profiles(
        &self,
        source: &dyn SubagentSource,
    ) -> Result<ConversationProfiles, String> {
        source.conversation_profiles(&self.root)
            .await
            .map_err(|error| format!("the conversation's subagents cannot be read: {error}"))
    }

    /// `jush agent profiles list`, from the user's settings and what the
    /// plugins answer now.
    ///
    /// It lists:
    ///
    /// - the profiles a plugin gives, in its order, then the user's it offers;
    /// - or, without such a plugin and with subagents on, each enabled profile
    ///   of the user's in name order;
    /// - an unavailable one with what is missing.
    pub(crate) async fn profiles(&self) -> Result<ProfileListing, String> {
        let source = self.source.as_ref();
        match self.conversation_profiles(source).await? {
            ConversationProfiles::Off => Ok(ProfileListing::none(
                "subagents are turned off for this conversation; jush agent spawn fails".to_owned(),
            )),
            ConversationProfiles::Unavailable { name, reason } => Ok(ProfileListing {
                source: Some(name.clone()),
                unavailable: Some(reason.clone()),
                ..ProfileListing::none(format!(
                    "this conversation's subagents, those of {name}, are unavailable: {reason}; jush agent spawn fails"
                ))
            }),
            ConversationProfiles::Offered(offer) => {
                let settings = read(source).await?;
                let users = join_all(
                    users_in(&offer, &settings, SetupFor::Spawn).map(|profile| listed(source, profile)),
                )
                .await;
                let mut profiles: Vec<ListedProfile> = offer
                    .profiles
                    .iter()
                    .map(|child| {
                        let selection = child.model.as_ref().and_then(|model| model.as_ref().ok());
                        let (context, context_tokens) = profile_context(
                            child.context_limit,
                            selection.map(|selection| selection.model.context_window),
                        );
                        ListedProfile {
                            name: child.name.clone(),
                            source: Some(offer.name.clone()),
                            model: selection.map(|selection| selection.model.id.clone()),
                            effort: selection.and_then(|selection| selection.thinking_effort().map(effort_word)),
                            context,
                            context_tokens,
                            inherited: child.model.is_none(),
                            web_search: child.web_search,
                            description: child.description.clone(),
                            unavailable: match &child.model {
                                Some(Err(missing)) => {
                                    Some(format!("profile \"{}\" is unavailable: {missing}", child.name))
                                }
                                None | Some(Ok(_)) => None,
                            },
                        }
                    })
                    .collect();
                profiles.extend(users);
                let note = if offer.with_settings && !settings.enabled {
                    Some(format!(
                        "subagents are turned off in settings, so the user's profiles are not offered here; {}",
                        if profiles.is_empty() {
                            "jush agent spawn fails until the user turns them on".to_owned()
                        } else {
                            format!("those of {} are", offer.name)
                        }
                    ))
                } else {
                    profiles.is_empty().then(|| {
                        format!("{} offers no profiles; jush agent spawn fails, so do the work in this session", offer.name)
                    })
                };
                Ok(ProfileListing {
                    enabled: true,
                    source: Some(offer.name),
                    unavailable: None,
                    note,
                    profiles,
                })
            }
            ConversationProfiles::Settings => {
                let settings = read(source).await?;
                if !settings.enabled {
                    return Ok(ProfileListing::none(
                        "subagents are turned off in settings; jush agent spawn fails until the user turns them on".to_owned(),
                    ));
                }
                let enabled = settings.profiles.iter().filter(|profile| profile.enabled);
                let profiles = join_all(enabled.map(|profile| listed(source, profile))).await;
                Ok(ProfileListing {
                    enabled: true,
                    source: None,
                    unavailable: None,
                    note: profiles.is_empty().then(|| {
                        "the user has no enabled subagent profile; jush agent spawn without --profile inherits the parent".to_owned()
                    }),
                    profiles,
                })
            }
        }
    }
}

/// `jush agent profiles show --json` and the answer of a profile change:
/// every field of one profile, enabled or not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProfileAnswer {
    name: String,
    /// What gives it, such as a workflow's name; null for the user's settings.
    source: Option<String>,
    description: String,
    /// Null for the parent's model.
    model: Option<ShownModel>,
    /// The context window its children use, as `--context` names it:
    /// `default` for the user's limit, `full`, or a limit such as `500K`.
    context: String,
    /// The tokens of that window; null for the user's limit, and while the
    /// model's window is unknown.
    context_tokens: Option<u32>,
    /// Null for none.
    instructions: Option<String>,
    /// Whether its children may spawn children of their own.
    spawning: bool,
    /// Whether its children may use vendor-hosted web search while their
    /// provider entry enables it.
    web_search: bool,
    enabled: bool,
    /// The message a spawn with it fails with now, which says what is
    /// missing; null while its model settings make a selection.
    unavailable: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ShownModel {
    /// The provider entry's id.
    provider: String,
    /// The entry's name as Settings shows it; null once the entry is gone.
    provider_name: Option<String>,
    model: String,
    /// An effort the model lists, or `off`; null only for a model that
    /// lists none.
    effort: Option<String>,
    /// Null for the vendor's default tier.
    tier: Option<String>,
}

/// `jush agent profiles delete --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub(crate) struct Deleted {
    name: String,
    deleted: bool,
}

impl Deleted {
    pub(crate) fn render(&self) -> String {
        format!("deleted profile {}\n", self.name)
    }
}

impl Profiles {
    /// `jush agent profiles show`: the user's profile `name`, enabled or
    /// not, checked now.
    pub(crate) async fn profile(&self, name: &str) -> Result<ProfileAnswer, String> {
        let source = self.source.as_ref();
        let settings = read(source).await?;
        // The plugin's profile of the name first, as a spawn takes it; then
        // the user's, which `show` reads whether or not a spawn here can take
        // it.
        if let ConversationProfiles::Offered(offer) = self.conversation_profiles(source).await? {
            if let Some(child) = offer.profiles.iter().find(|child| child.name == name) {
                return Ok(offered_answer(&offer, child));
            }
        }
        let profile = settings
            .profiles
            .iter()
            .find(|profile| profile.name == name)
            .ok_or_else(|| no_profile(name, &settings))?;
        Ok(answer(source, profile).await)
    }

    /// `jush agent profiles create`: the profile as stored.
    ///
    /// While a plugin gives this conversation its subagents and keeps the
    /// user's out, it also answers why a spawn here cannot use the profile.
    pub(crate) async fn create_profile(
        &self,
        draft: NewProfileDraft,
    ) -> Result<(ProfileAnswer, Option<String>), String> {
        let source = self.source.as_ref();
        // Read before the profile is saved, so that what the warning needs
        // cannot fail a creation that succeeded.
        let giver = match self.conversation_profiles(source).await? {
            ConversationProfiles::Offered(offer) if !offer.with_settings => Some(offer.name),
            ConversationProfiles::Offered(_)
            | ConversationProfiles::Off
            | ConversationProfiles::Unavailable { .. }
            | ConversationProfiles::Settings => None,
        };
        let created = source.create_profile(draft).await?;
        let warning = giver.map(|giver| format!(
            "this conversation has the subagents of {giver}, so jush agent spawn here takes only those; \"{}\" is for the user's other conversations",
            created.name
        ));
        Ok((answer(source, &created).await, warning))
    }

    /// `jush agent profiles edit`: the profile as stored.
    pub(crate) async fn edit_profile(
        &self,
        name: &str,
        edit: ProfileEdit,
    ) -> Result<ProfileAnswer, String> {
        let source = self.source.as_ref();
        let changed = source.edit_profile(name, edit).await?;
        Ok(answer(source, &changed).await)
    }

    /// `jush agent profiles delete`.
    pub(crate) async fn delete_profile(&self, name: &str) -> Result<Deleted, String> {
        let source = self.source.as_ref();
        source.delete_profile(name).await?;
        Ok(Deleted {
            name: name.to_owned(),
            deleted: true,
        })
    }
}

impl ProfileAnswer {
    /// The text `profiles show` and a change print: a field per line, and
    /// the instructions in full last.
    pub(crate) fn render(&self) -> String {
        let model = self.model.as_ref();
        let mut fields = Fields::new();
        fields
            .field("Name", self.name.as_str())
            .field("Source", self.source.as_deref().unwrap_or("user"))
            .field("Description", self.description.as_str())
            .field("Status", status(self.unavailable.is_some()))
            .field("Unavailable", self.unavailable.as_deref())
            .field("Model", model.map(|model| model.model.as_str()))
            .field(
                "Provider",
                model.map(|model| model.provider_name.as_deref().unwrap_or(&model.provider)),
            )
            .field("Effort", model.and_then(|model| model.effort.as_deref()))
            .field("Tier", model.and_then(|model| model.tier.as_deref()))
            .field("Context (tokens)", self.context_tokens)
            .field("Spawning", self.spawning)
            .field("Web search", self.web_search)
            .field("Enabled", self.enabled)
            .text("Instructions", self.instructions.as_deref().unwrap_or_default());
        fields.render()
    }
}

/// A profile's status as `list` and `show` print it.
fn status(unavailable: bool) -> &'static str {
    if unavailable { "unavailable" } else { "available" }
}

/// A profile's Context and its tokens for `list` and `show`, checked against
/// its model's `window` when known: a stored choice the window no longer
/// offers is the full window, as for a session.
fn profile_context(context_limit: Option<u32>, window: Option<u32>) -> (String, Option<u32>) {
    match (context_limit, window) {
        (None, _) => ("default".to_owned(), None),
        (Some(tokens), Some(window)) if !offers_context(window, tokens) || tokens == window => {
            ("full".to_owned(), Some(window).filter(|window| *window > 0))
        }
        (Some(tokens), _) => (context_word(tokens), Some(tokens)),
    }
}

/// The profile `child` of a plugin's `offer` as `show` gives it.
fn offered_answer(offer: &OfferedSubagents, child: &OfferedChild) -> ProfileAnswer {
    let selection = child.model.as_ref().and_then(|model| model.as_ref().ok());
    let (context, context_tokens) = profile_context(
        child.context_limit,
        selection.map(|selection| selection.model.context_window),
    );
    ProfileAnswer {
        name: child.name.clone(),
        source: Some(offer.name.clone()),
        description: child.description.clone(),
        model: selection.map(|selection| ShownModel {
            provider: selection.provider_id.clone(),
            provider_name: child.provider_name.clone(),
            model: selection.model.id.clone(),
            effort: selection.thinking_effort().map(effort_word),
            tier: selection.service_tier_id.clone(),
        }),
        context,
        context_tokens,
        instructions: offer.child_instructions(child.instructions.as_deref()),
        spawning: child.can_spawn,
        web_search: child.web_search,
        enabled: true,
        unavailable: match &child.model {
            Some(Err(missing)) => Some(format!("profile \"{}\" is unavailable: {missing}", child.name)),
            None | Some(Ok(_)) => None,
        },
    }
}

/// `profile` as `show` gives it, checked now.
async fn answer(source: &dyn SubagentSource, profile: &Profile) -> ProfileAnswer {
    let selection = match &profile.model {
        Some(model) => Some(source.profile_selection(model).await),
        None => None,
    };
    let window = match &selection {
        Some(Ok(selection)) => Some(selection.model.context_window),
        _ => None,
    };
    let (context, context_tokens) = profile_context(profile.context_limit, window);
    let missing = selection.and_then(Result::err);
    ProfileAnswer {
            name: profile.name.clone(),
            source: None,
            description: profile.description.clone(),
            model: profile.model.as_ref().map(|model| ShownModel {
                provider: model.provider_id.clone(),
                provider_name: model.provider_name.clone(),
                model: model.model_id.clone(),
                effort: model.thinking_effort.as_deref().map(effort_word),
                tier: model.service_tier_id.clone(),
            }),
            context,
            context_tokens,
            instructions: profile.instructions.clone(),
            spawning: profile.can_spawn,
            web_search: profile.web_search,
            enabled: profile.enabled,
            unavailable: missing.map(|missing| unavailable(&profile.name, &missing)),
    }
}

/// Why `show` finds no profile `name`: with every profile's name, enabled
/// or not, since `show` reads either.
fn no_profile(name: &str, settings: &SubagentSettings) -> String {
    let names: Vec<&str> = settings
        .profiles
        .iter()
        .map(|profile| profile.name.as_str())
        .collect();
    if names.is_empty() {
        return format!("no profile \"{name}\"; the user has no subagent profile");
    }
    format!(
        "no profile \"{name}\"; the user's profiles are {}",
        names.join(", ")
    )
}

impl ProfileListing {
    /// What makes each unavailable profile so, for stderr.
    pub(crate) fn unavailable(&self) -> impl Iterator<Item = &str> {
        self.profiles.iter().filter_map(|profile| profile.unavailable.as_deref())
    }

    /// Why no agent of the conversation may spawn now, or with no profile what a
    /// spawn does, which `list` tells on stderr; none while profiles are listed.
    pub(crate) fn note(&self) -> Option<String> {
        self.note.clone()
    }

    /// The profiles `list --json` gives.
    pub(crate) fn profiles(&self) -> &[ListedProfile] {
        &self.profiles
    }

    /// The table `jush agent profiles list` prints: where each profile
    /// comes from, its plugin's name for them or `user`, and the model, effort
    /// and context its children run, so a caller choosing one sees what each runs.
    pub(crate) fn render(&self) -> String {
        let mut table = Table::new([
            "name",
            "source",
            "model",
            "effort",
            "context (tokens)",
            "description",
        ]);
        for profile in &self.profiles {
            // An unavailable profile runs no model now: its reason is a
            // warning, never a row that names the model it cannot reach.
            let model = match &profile.model {
                _ if profile.unavailable.is_some() => None,
                _ if profile.inherited => Some("inherited"),
                model => model.as_deref(),
            };
            let effort = profile.effort.as_deref().filter(|_| profile.unavailable.is_none());
            let context = profile.context_tokens.filter(|_| profile.unavailable.is_none());
            table.row::<Cell>([
                profile.name.as_str().into(),
                profile.source.as_deref().unwrap_or("user").into(),
                model.into(),
                effort.into(),
                context.into(),
                profile.description.as_str().into(),
            ]);
        }
        table.render()
    }
}

/// What a spawn with the user's `profile` makes its child of, its model
/// checked now, the parent's from `parents` for a profile without one; or why
/// it cannot, with what an omitted `--profile` does where it does anything.
async fn user_setup(
    source: &dyn SubagentSource,
    profile: &Profile,
    omitting: Option<&str>,
    parents: impl FnOnce() -> (ModelSelection, Option<u32>),
    limits: Limits,
) -> Result<Setup, String> {
    let name = &profile.name;
    if !profile.enabled {
        let omit = omitting.map(|omitting| format!("omit --profile to {omitting}, or ")).unwrap_or_default();
        return Err(format!(
            "profile \"{name}\" is disabled in settings; {omit}ask the user to enable it in Settings > Subagents."
        ));
    }
    let (model, context_limit) = match &profile.model {
        Some(model) => (
            source.profile_selection(model)
                .await
                .map_err(|missing| unavailable(name, &missing))?,
            profile.context_limit,
        ),
        None => parents(),
    };
    Ok(Setup {
        offered: false,
        child: NodeSetup {
            model,
            instructions: profile.instructions.clone(),
            context_limit,
            can_spawn_subagents: profile.can_spawn,
            web_search: profile.web_search,
        },
        limits,
    })
}

/// Whether the user's switch lets a setup for `purpose` take the user's
/// profiles: it guards making a child, not moving one, as without a plugin's.
fn takes_users(settings: &SubagentSettings, purpose: SetupFor) -> bool {
    settings.enabled || purpose == SetupFor::Reopen
}

/// The user's enabled profiles a setup for `purpose` under `offer` takes now,
/// in name order: none when the offer keeps them out or the switch does, and
/// none whose name its own profiles have.
fn users_in<'a>(
    offer: &'a OfferedSubagents,
    settings: &'a SubagentSettings,
    purpose: SetupFor,
) -> impl Iterator<Item = &'a Profile> {
    let offered = offer.with_settings && takes_users(settings, purpose);
    settings.profiles.iter().filter(move |profile| {
        offered && profile.enabled && !offer.profiles.iter().any(|child| child.name == profile.name)
    })
}

/// The names a setup for `purpose` under `offer` takes now: its own in their
/// order, then the user's it takes.
fn offered<'a>(offer: &'a OfferedSubagents, settings: &'a SubagentSettings, purpose: SetupFor) -> Vec<&'a str> {
    let own = offer.profiles.iter().map(|child| child.name.as_str());
    own.chain(users_in(offer, settings, purpose).map(|profile| profile.name.as_str()))
        .collect()
}

/// Why a spawn under `offer` cannot take the user's profile it names: the
/// user's switch is off.
fn users_off(offer: &OfferedSubagents) -> String {
    let names: Vec<&str> = offer.profiles.iter().map(|child| child.name.as_str()).collect();
    let instead = if names.is_empty() {
        "do this work in this session".to_owned()
    } else {
        format!("spawn one of those of {}: {}", offer.name, names.join(", "))
    };
    format!(
        "subagents are turned off in settings, so the user's profiles cannot be spawned; {instead}, or ask the user to turn subagents on in Settings > Subagents."
    )
}

/// The user's subagent settings now.
async fn read(source: &dyn SubagentSource) -> Result<SubagentSettings, String> {
    source.current()
        .await
        .map_err(|error| format!("the subagent settings cannot be read: {error}"))
}

/// An enabled profile as `jush agent profiles list` lists it, checked now.
async fn listed(source: &dyn SubagentSource, profile: &Profile) -> ListedProfile {
    let selection = match &profile.model {
        Some(model) => Some(source.profile_selection(model).await),
        None => None,
    };
    let window = match &selection {
        Some(Ok(selection)) => Some(selection.model.context_window),
        _ => None,
    };
    let (context, context_tokens) = profile_context(profile.context_limit, window);
    let missing = selection.and_then(Result::err);
    let model = profile.model.as_ref();
    ListedProfile {
        name: profile.name.clone(),
        source: None,
        model: model.map(|model| model.model_id.clone()),
        effort: model.and_then(|model| model.thinking_effort.as_deref()).map(effort_word),
        context,
        context_tokens,
        inherited: model.is_none(),
        web_search: profile.web_search,
        description: profile.description.clone(),
        unavailable: missing.map(|missing| unavailable(&profile.name, &missing)),
    }
}

/// Why a spawn names no profile of the user's: with the enabled profiles'
/// names, so a model that guessed or remembered an old name learns the
/// current ones.
fn unknown(name: &str, settings: &SubagentSettings, omitting: &str) -> String {
    let names: Vec<&str> = settings
        .profiles
        .iter()
        .filter(|profile| profile.enabled)
        .map(|profile| profile.name.as_str())
        .collect();
    if names.is_empty() {
        return format!(
            "unknown profile \"{name}\"; the user has no enabled profile. Omit --profile to {omitting}."
        );
    }
    format!(
        "unknown profile \"{name}\"; the user's profiles are {}. Run `jush agent profiles list` for when to use each, or omit --profile to {omitting}.",
        names.join(", ")
    )
}

/// Why a spawn without `--profile` fails in a conversation a plugin gives its
/// subagents: with the names it takes.
fn unnamed_in(offer: &OfferedSubagents, settings: &SubagentSettings) -> String {
    let names = offered(offer, settings, SetupFor::Spawn);
    if names.is_empty() {
        return format!("{} offers no profiles; do this work in this session.", offer.name);
    }
    format!(
        "{} offers only named profiles: {}; name one with --profile, and do other work in this session.",
        offer.name,
        names.join(", ")
    )
}

/// Why a spawn or a reopen names no profile `offer` has: with the names it
/// takes, and what an omitted `--profile` does where it does anything.
fn unknown_in(
    name: &str,
    offer: &OfferedSubagents,
    settings: &SubagentSettings,
    purpose: SetupFor,
    omitting: Option<&str>,
) -> String {
    let names = offered(offer, settings, purpose);
    let omit = omitting.map(|omitting| format!(" Omit --profile to {omitting}.")).unwrap_or_default();
    if names.is_empty() {
        return format!(
            "unknown profile \"{name}\"; {}, which gives this conversation its subagents, offers no profiles.{omit}",
            offer.name
        );
    }
    format!(
        "unknown profile \"{name}\"; {}, which gives this conversation its subagents, offers {}. Run `jush agent profiles list` for when to use each.{omit}",
        offer.name,
        names.join(", ")
    )
}

/// Why a spawn with the unavailable profile `name` fails.
fn unavailable(name: &str, missing: &Unavailable) -> String {
    format!("profile \"{name}\" is unavailable: {missing}")
}
