//! The user's subagent settings as a tree reads them.
//!
//! This module holds the checks a spawn makes against the settings and the
//! conversation's Workflow menu choice as they are at that moment, and `jush
//! agent profiles`.
//!
//! Nothing is kept between two reads, so a change in settings, in the choice or
//! in a workflow's file reaches the next spawn of every tree, an open one
//! included. A child that exists follows its profile as `setups` says.
//!
//! A profile never replaces the product's prompt (the child is always Jush) and
//! never changes the commands. With the user's profiles, a spawn without
//! `--profile` takes the inherit profile, which exists whether or not the user
//! has profiles. A project's workflow has no inherit profile: a spawn names
//! one of its profiles or, unless its file turns them off, one of the user's,
//! and work none of them is for is the spawning agent's own. A name both have
//! is the workflow's, the one its instructions were written for.
//!
//! The checks run in the order of `Tree::spawn_setup`. The reasons behind them:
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
//!   conversation does. A tree with a live subagent is never evicted, so every
//!   live one is counted. A limit lowered below what is live ends nothing.
//! - The switch stops the user's profiles only: a workflow chosen for the
//!   conversation spawns its own whatever the switch is.
//! - `profiles list` reads the settings at call time when `jush agent profiles`
//!   is available. The user's profiles are in neither the system prompt nor a
//!   context block: putting every edit into a context block would churn every
//!   conversation's transcript, spawning or not. A chosen workflow's profiles
//!   are in its element of the instructions block, which follows its file
//!   already.
//! - `create`, `edit` and `delete` change a setting every conversation reads.
//!   They go through the settings page's path, with its checks and words.

use std::{num::NonZeroU32, rc::Rc};

use jush_agent_tools::{
    ChosenWorkflow, ConversationProfiles, EFFORT_OFF, DeviceResolver, NewProfileDraft, Profile,
    ProfileEdit, SubagentSettings, Unavailable, WorkflowChild, WorkflowListing,
};
use jush_agent_store::NodeSetup;
use jush_shared_types::{
    ModelSelection, THINKING_OFF, WorkflowChoice, context_word, offers_context,
    output::{Cell, Fields, Table},
};
use futures_util::future::join_all;
use schemars::JsonSchema;
use serde::Serialize;

use super::Tree;
use crate::{Node, server::AgentServer};

/// Why a spawn fails while the user has subagents off.
const SUBAGENTS_OFF: &str = "subagents are turned off in settings; do this work in this session, or ask the user to turn subagents on in Settings > Subagents.";

/// Why a spawn fails in a conversation whose Workflow menu says No
/// Subagents.
const OFF_HERE: &str = "subagents are turned off for this conversation; do this work in this session, or have Global Workflow or a workflow picked: the user picks one in the composer's Workflow menu, or you pick one with jush agent workflows use global or use <id>.";

/// What a setup is for.
///
/// A spawn makes a child and answers to the switches that guard making one;
/// a reopen moves a child that exists to another profile, which the switches do
/// not guard (`Tree::spawn_setup`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SetupFor {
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
pub(super) struct Setup {
    /// What the child runs on. Its instructions are the ones its system
    /// prompt adds to the product's: the profile's, or the parent's own for
    /// the inherit profile. Its Context is the profile's, in place of the
    /// user's limit; with the parent's model, the parent's.
    pub(super) child: NodeSetup,
    /// The limits the settings set at that moment, which the spawn checks
    /// next ([`Limits`]).
    pub(super) limits: Limits,
}

/// The user's two limits on subagents: the live
/// subagents of all the user's conversations together and each tree's
/// depth, each none for Unlimited.
#[derive(Debug, Clone, Copy)]
pub(super) struct Limits {
    pub(super) max_live: Option<NonZeroU32>,
    pub(super) max_depth: Option<NonZeroU32>,
}

impl Limits {
    fn of(settings: &SubagentSettings) -> Self {
        Self {
            max_live: settings.max_live,
            max_depth: settings.max_depth,
        }
    }
}

/// `jush agent profiles list --json`: whether this conversation's agents
/// may spawn, its Workflow menu choice, and the profiles they may spawn
/// with: the chosen workflow's, and each enabled profile of the user's that
/// it offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub(crate) struct ProfileListing {
    /// False while the user has subagents off with Global Workflow chosen, with No
    /// Subagents chosen, and while the chosen workflow is unavailable.
    enabled: bool,
    choice: WorkflowChoice,
    /// The chosen workflow's name; absent without one, and while it is
    /// unavailable.
    #[serde(skip_serializing_if = "Option::is_none")]
    workflow: Option<String>,
    /// Why the chosen workflow cannot be used now; absent while it can.
    #[serde(skip_serializing_if = "Option::is_none")]
    unavailable: Option<String>,
    /// Whether the chosen workflow offers the user's profiles while the
    /// user's switch keeps them off, which `list` tells on stderr.
    #[serde(skip)]
    users_off: bool,
    profiles: Vec<ListedProfile>,
}

/// One profile of `jush agent profiles list --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ListedProfile {
    name: String,
    /// The workflow the profile is of; null for the user's settings.
    workflow: Option<String>,
    /// The model id its children run; null for the parent's, and for a
    /// workflow's profile whose model is unavailable.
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

impl<H: DeviceResolver> Tree<H> {
    /// What a spawn by `owner` with the profile `name` makes its child of; for
    /// a reopen, what the child the reopen moves to the profile is made of.
    ///
    /// `name` is none for the inherit profile, which only a spawn with the
    /// user's profiles takes; a workflow's spawn without it fails. The
    /// checks run against the user's current settings and the conversation's
    /// choice. The first that fails ends the call before anything is created
    /// or changed. In order, they require that:
    ///
    /// 1. subagents are on, for a spawn only;
    /// 2. the name is known;
    /// 3. the profile is enabled;
    /// 4. its model settings make a selection.
    ///
    /// A workflow's own profiles answer to no switch of the user's; the
    /// user's profiles it offers come after them and answer to the switch.
    /// A reopen in a conversation that says No Subagents names the user's
    /// profiles, which are the ones left. The limits the call checks next come
    /// with the answer.
    pub(super) async fn spawn_setup(
        &self,
        server: &AgentServer<H>,
        owner: &Node<H>,
        name: Option<&str>,
        purpose: SetupFor,
    ) -> Result<Setup, String> {
        let settings = read(server).await?;
        let limits = Limits::of(&settings);
        // The parent's model comes with the parent's Context, for the
        // inherit profile and for a profile without a model of its own
        // alike.
        let parents = || parents_model(owner);
        let inherit = || Setup {
            child: inherited(owner),
            limits,
        };
        let omitting = purpose.omitting();
        let profiles = match self.conversation_profiles(server).await? {
            ConversationProfiles::Off if purpose == SetupFor::Spawn => return Err(OFF_HERE.to_owned()),
            ConversationProfiles::Off => ConversationProfiles::Settings,
            profiles => profiles,
        };
        match profiles {
            ConversationProfiles::Off => unreachable!("an Off choice is a spawn's refusal or the user's settings"),
            ConversationProfiles::Unavailable { id, reason, .. } => Err(format!(
                "this conversation's workflow \"{id}\" is unavailable: {reason}; do this work in this session, or have another picked: the user picks one in the composer's Workflow menu, or you pick one with jush agent workflows use <id>."
            )),
            ConversationProfiles::Workflow(workflow) => {
                let Some(name) = name else {
                    return Err(unnamed_in(&workflow, &settings));
                };
                let Some(child) = workflow.profiles.iter().find(|child| child.name == name) else {
                    // A workflow's spawn has no profile to fall back on; a reopen goes on with the child's.
                    let omit = (purpose == SetupFor::Reopen).then_some(omitting);
                    let profile = workflow
                        .user_profiles
                        .then(|| settings.profiles.iter().find(|profile| profile.name == name))
                        .flatten()
                        .ok_or_else(|| unknown_in(name, &workflow, &settings, purpose, omit))?;
                    if !takes_users(&settings, purpose) {
                        return Err(users_off(&workflow));
                    }
                    let mut setup = user_setup(server, profile, omit, parents, limits).await?;
                    setup.child.instructions = workflow.child_instructions(setup.child.instructions.as_deref());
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
                    child: NodeSetup {
                        model,
                        instructions: workflow.child_instructions(child.instructions.as_deref()),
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
                user_setup(server, profile, Some(omitting), parents, limits).await
            }
        }
    }

    /// `jush agent workflows list`: the workflows of the conversation's
    /// working directory, as the product holds them, and its choice.
    pub(crate) async fn workflows(&self) -> Result<WorkflowListing, String> {
        let server = self.server.upgrade().ok_or("the agent server is gone")?;
        server.deps.subagents.workflows(self.root.id()).await
    }

    /// `jush agent workflows use`: makes `choice` the conversation's
    /// Workflow menu choice; answers the choice made and the chosen
    /// workflow's name.
    pub(crate) async fn choose_workflow(&self, choice: WorkflowChoice) -> Result<(WorkflowChoice, Option<String>), String> {
        let server = self.server.upgrade().ok_or("the agent server is gone")?;
        server.deps.subagents.choose_workflow(self.root.id(), choice).await
    }

    /// The text of the file `path`, read against `directory`, the invoking
    /// shell's, which `jush agent workflows check` parses.
    pub(crate) async fn workflow_file(&self, directory: &str, path: &str) -> Result<String, String> {
        let server = self.server.upgrade().ok_or("the agent server is gone")?;
        server
            .deps
            .subagents
            .read_workflow_file(self.root.id(), directory, path)
            .await
    }

    /// The limits the user's settings set now, which a reopen checks.
    pub(super) async fn limits(&self, server: &AgentServer<H>) -> Result<Limits, String> {
        Ok(Limits::of(&read(server).await?))
    }

    /// The profiles this conversation's spawns use now.
    async fn conversation_profiles(
        &self,
        server: &AgentServer<H>,
    ) -> Result<ConversationProfiles, String> {
        server
            .deps
            .subagents
            .conversation_profiles(self.root.id())
            .await
            .map_err(|error| format!("the conversation's workflow cannot be read: {error}"))
    }

    /// `jush agent profiles list`, from the user's settings and the
    /// conversation's choice now.
    ///
    /// It lists:
    ///
    /// - the chosen workflow's profiles in its order;
    /// - or, with Global Workflow and subagents on, each enabled profile of the
    ///   user's in name order;
    /// - an unavailable one with what is missing.
    pub(crate) async fn profiles(&self) -> Result<ProfileListing, String> {
        let server = self.server.upgrade().ok_or("the agent server is gone")?;
        let off = |choice| ProfileListing {
            enabled: false,
            choice,
            workflow: None,
            unavailable: None,
            users_off: false,
            profiles: Vec::new(),
        };
        match self.conversation_profiles(&server).await? {
            ConversationProfiles::Off => Ok(off(WorkflowChoice::None)),
            ConversationProfiles::Unavailable { id, worktree, reason } => Ok(ProfileListing {
                unavailable: Some(reason),
                ..off(WorkflowChoice::Workflow { id, worktree })
            }),
            ConversationProfiles::Workflow(workflow) => {
                let settings = read(&server).await?;
                let users = join_all(
                    users_in(&workflow, &settings, SetupFor::Spawn).map(|profile| listed(&server, profile)),
                )
                .await;
                let mut profiles: Vec<ListedProfile> = workflow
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
                            workflow: Some(workflow.name.clone()),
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
                Ok(ProfileListing {
                    enabled: true,
                    choice: WorkflowChoice::Workflow { id: workflow.id, worktree: workflow.worktree },
                    workflow: Some(workflow.name),
                    unavailable: None,
                    users_off: workflow.user_profiles && !settings.enabled,
                    profiles,
                })
            }
            ConversationProfiles::Settings => {
                let settings = read(&server).await?;
                if !settings.enabled {
                    return Ok(off(WorkflowChoice::Default));
                }
                let enabled = settings.profiles.iter().filter(|profile| profile.enabled);
                let profiles = join_all(enabled.map(|profile| listed(&server, profile))).await;
                Ok(ProfileListing {
                    enabled: true,
                    choice: WorkflowChoice::Default,
                    workflow: None,
                    unavailable: None,
                    users_off: false,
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
    /// The workflow the profile is of; null for the user's settings.
    workflow: Option<String>,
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
    /// The entry's name as Settings shows it; null once the entry is gone,
    /// and for a workflow's profile.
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

impl<H: DeviceResolver> Tree<H> {
    /// `jush agent profiles show`: the user's profile `name`, enabled or
    /// not, checked now.
    pub(crate) async fn profile(&self, name: &str) -> Result<ProfileAnswer, String> {
        let server = self.server.upgrade().ok_or("the agent server is gone")?;
        let settings = read(&server).await?;
        // The chosen workflow's profile of the name first, as a spawn takes
        // it; then the user's, which `show` reads whether or not a spawn here
        // can take it
        // (`crates/backend-user-shard/src/conversation/workflows.rs`).
        if let ConversationProfiles::Workflow(workflow) = self.conversation_profiles(&server).await? {
            if let Some(child) = workflow.profiles.iter().find(|child| child.name == name) {
                return Ok(workflow_answer(&workflow, child));
            }
        }
        let profile = settings
            .profiles
            .iter()
            .find(|profile| profile.name == name)
            .ok_or_else(|| no_profile(name, &settings))?;
        Ok(answer(&server, profile).await)
    }

    /// `jush agent profiles create`: the profile as stored.
    ///
    /// While this conversation runs a workflow that keeps the user's profiles
    /// out, it also answers why a spawn here cannot use the profile
    /// (`crates/backend-user-shard/src/conversation/workflows.rs`).
    pub(crate) async fn create_profile(
        &self,
        draft: NewProfileDraft,
    ) -> Result<(ProfileAnswer, Option<String>), String> {
        let server = self.server.upgrade().ok_or("the agent server is gone")?;
        // Read before the profile is saved, so that what the warning needs
        // cannot fail a creation that succeeded.
        let workflow = match self.conversation_profiles(&server).await? {
            ConversationProfiles::Workflow(workflow) if !workflow.user_profiles => Some(workflow.name),
            ConversationProfiles::Workflow(_)
            | ConversationProfiles::Off
            | ConversationProfiles::Unavailable { .. }
            | ConversationProfiles::Settings => None,
        };
        let created = server.deps.subagents.create_profile(draft).await?;
        let warning = workflow.map(|workflow| format!(
            "this conversation runs workflow {workflow}, so jush agent spawn here takes only its profiles; \"{}\" is for the user's other conversations",
            created.name
        ));
        Ok((answer(&server, &created).await, warning))
    }

    /// `jush agent profiles edit`: the profile as stored.
    pub(crate) async fn edit_profile(
        &self,
        name: &str,
        edit: ProfileEdit,
    ) -> Result<ProfileAnswer, String> {
        let server = self.server.upgrade().ok_or("the agent server is gone")?;
        let changed = server.deps.subagents.edit_profile(name, edit).await?;
        Ok(answer(&server, &changed).await)
    }

    /// `jush agent profiles delete`.
    pub(crate) async fn delete_profile(&self, name: &str) -> Result<Deleted, String> {
        let server = self.server.upgrade().ok_or("the agent server is gone")?;
        server.deps.subagents.delete_profile(name).await?;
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
            .field("Source", self.workflow.as_deref().unwrap_or("user"))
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

/// The profile `child` of the chosen `workflow` as `show` gives it.
fn workflow_answer(workflow: &ChosenWorkflow, child: &WorkflowChild) -> ProfileAnswer {
    let selection = child.model.as_ref().and_then(|model| model.as_ref().ok());
    let (context, context_tokens) = profile_context(
        child.context_limit,
        selection.map(|selection| selection.model.context_window),
    );
    ProfileAnswer {
        name: child.name.clone(),
        workflow: Some(workflow.name.clone()),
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
        instructions: workflow.child_instructions(child.instructions.as_deref()),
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
async fn answer<H: DeviceResolver>(server: &AgentServer<H>, profile: &Profile) -> ProfileAnswer {
    let selection = match &profile.model {
        Some(model) => Some(server.deps.providers.profile_selection(model).await),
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
            workflow: None,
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
        match &self.choice {
            WorkflowChoice::Default if !self.enabled => Some(
                "subagents are turned off in settings; jush agent spawn fails until the user turns them on".to_owned(),
            ),
            WorkflowChoice::None => Some(
                "subagents are turned off for this conversation; jush agent spawn fails until Global Workflow or a workflow is picked in the composer's Workflow menu, or with jush agent workflows use global or use <id>".to_owned(),
            ),
            WorkflowChoice::Workflow { id, .. } if !self.enabled => Some(format!(
                "this conversation's workflow \"{id}\" is unavailable: {}; jush agent spawn fails until another is picked in the composer's Workflow menu, or with jush agent workflows use <id>",
                self.unavailable.as_deref().unwrap_or_default()
            )),
            WorkflowChoice::Workflow { .. } if self.users_off => Some(format!(
                "subagents are turned off in settings, so the user's profiles are not offered here; {}",
                if self.profiles.is_empty() {
                    "jush agent spawn fails until the user turns them on"
                } else {
                    "the workflow's are"
                }
            )),
            _ if self.profiles.is_empty() => Some(match &self.workflow {
                None => "the user has no enabled subagent profile; jush agent spawn without --profile inherits the parent".to_owned(),
                Some(name) => format!("workflow {name} offers no profiles; jush agent spawn fails, so do the work in this session"),
            }),
            WorkflowChoice::Default | WorkflowChoice::Workflow { .. } => None,
        }
    }

    /// The profiles `list --json` gives.
    pub(crate) fn profiles(&self) -> &[ListedProfile] {
        &self.profiles
    }

    /// The table `jush agent profiles list` prints: where each profile
    /// comes from, the workflow's name or `user`, and the model, effort and
    /// context its children run, so a caller choosing one sees what each runs.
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
                profile.workflow.as_deref().unwrap_or("user").into(),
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
async fn user_setup<H: DeviceResolver>(
    server: &AgentServer<H>,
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
            server
                .deps
                .providers
                .profile_selection(model)
                .await
                .map_err(|missing| unavailable(name, &missing))?,
            profile.context_limit,
        ),
        None => parents(),
    };
    Ok(Setup {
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

/// The model `owner` runs on now, with its Context, which a child that takes
/// its parent's model takes: a child's from its record, the root's the
/// selection its next request lands with.
fn parents_model<H: DeviceResolver>(owner: &Node<H>) -> (ModelSelection, Option<u32>) {
    let record = owner.record();
    let model = record
        .model
        .clone()
        .unwrap_or_else(|| owner.session().latest_model());
    (model, record.context_limit)
}

/// What a child of `owner` that inherits runs on: the parent's model,
/// Context and own instructions, now.
pub(super) fn inherited<H: DeviceResolver>(owner: &Node<H>) -> NodeSetup {
    let (model, context_limit) = parents_model(owner);
    let record = owner.record();
    NodeSetup {
        model,
        instructions: record.instructions.clone(),
        context_limit,
        can_spawn_subagents: true,
        web_search: record.web_search,
    }
}

/// Whether the user's switch lets a setup for `purpose` take the user's
/// profiles: it guards making a child, not moving one, as under Global
/// Workflow.
fn takes_users(settings: &SubagentSettings, purpose: SetupFor) -> bool {
    settings.enabled || purpose == SetupFor::Reopen
}

/// The user's enabled profiles a setup for `purpose` under `workflow` takes
/// now, in name order: none when the workflow keeps them out or the switch
/// does, and none whose name the workflow's own profiles have.
fn users_in<'a>(
    workflow: &'a ChosenWorkflow,
    settings: &'a SubagentSettings,
    purpose: SetupFor,
) -> impl Iterator<Item = &'a Profile> {
    let offered = workflow.user_profiles && takes_users(settings, purpose);
    settings.profiles.iter().filter(move |profile| {
        offered && profile.enabled && !workflow.profiles.iter().any(|child| child.name == profile.name)
    })
}

/// The names a setup for `purpose` under `workflow` takes now: the
/// workflow's in the file's order, then the user's it takes.
fn offered<'a>(workflow: &'a ChosenWorkflow, settings: &'a SubagentSettings, purpose: SetupFor) -> Vec<&'a str> {
    let own = workflow.profiles.iter().map(|child| child.name.as_str());
    own.chain(users_in(workflow, settings, purpose).map(|profile| profile.name.as_str()))
        .collect()
}

/// Why a spawn under `workflow` cannot take the user's profile it names: the
/// user's switch is off.
fn users_off(workflow: &ChosenWorkflow) -> String {
    let names: Vec<&str> = workflow.profiles.iter().map(|child| child.name.as_str()).collect();
    let instead = if names.is_empty() {
        "do this work in this session".to_owned()
    } else {
        format!("spawn one of the workflow's: {}", names.join(", "))
    };
    format!(
        "subagents are turned off in settings, so the user's profiles cannot be spawned; {instead}, or ask the user to turn subagents on in Settings > Subagents."
    )
}

/// The user's subagent settings now.
async fn read<H: DeviceResolver>(server: &AgentServer<H>) -> Result<SubagentSettings, String> {
    server
        .deps
        .subagents
        .current()
        .await
        .map_err(|error| format!("the subagent settings cannot be read: {error}"))
}

/// An enabled profile as `jush agent profiles list` lists it, checked now.
async fn listed<H: DeviceResolver>(server: &Rc<AgentServer<H>>, profile: &Profile) -> ListedProfile {
    let selection = match &profile.model {
        Some(model) => Some(server.deps.providers.profile_selection(model).await),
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
        workflow: None,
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

/// Why a spawn without `--profile` fails in a conversation that chose a
/// workflow: with the names it takes.
fn unnamed_in(workflow: &ChosenWorkflow, settings: &SubagentSettings) -> String {
    let names = offered(workflow, settings, SetupFor::Spawn);
    if names.is_empty() {
        return format!("workflow {} offers no profiles; do this work in this session.", workflow.name);
    }
    format!(
        "workflow {} spawns only named profiles: {}; do other work in this session.",
        workflow.name,
        names.join(", ")
    )
}

/// Why a spawn or a reopen names no profile the conversation's workflow
/// takes: with the names it takes, and what an omitted `--profile` does where
/// it does anything.
fn unknown_in(
    name: &str,
    workflow: &ChosenWorkflow,
    settings: &SubagentSettings,
    purpose: SetupFor,
    omitting: Option<&str>,
) -> String {
    let names = offered(workflow, settings, purpose);
    let omit = omitting.map(|omitting| format!(" Omit --profile to {omitting}.")).unwrap_or_default();
    if names.is_empty() {
        return format!(
            "unknown profile \"{name}\"; this conversation's workflow {} offers no profiles.{omit}",
            workflow.name
        );
    }
    format!(
        "unknown profile \"{name}\"; this conversation's workflow {} takes {}. Run `jush agent profiles list` for when to use each.{omit}",
        workflow.name,
        names.join(", ")
    )
}

/// Why a spawn with the unavailable profile `name` fails.
fn unavailable(name: &str, missing: &Unavailable) -> String {
    format!("profile \"{name}\" is unavailable: {missing}")
}
