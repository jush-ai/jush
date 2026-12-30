//! What a product supplies for its agents besides the data the agent server is
//! given.
//!
//! The product supplies:
//!
//! - the commands a tree opens with;
//! - the user's subagent settings each spawn reads;
//! - the device a node's shell tools reach;
//! - the context sources asked before each request.

use std::num::NonZeroU32;
use std::rc::Rc;

use jush_conversation_lane_protocol::JobModel;
use jush_agent_store::Placement;
use jush_device_interface::{CommandSet, Device, DeviceError, DeviceErrorKind};
use jush_shared_types::{
    AgentMoved, AgentRoleKind, MoveRef, MoveTo, BoardSchema, CapabilityRecord, ContextChoice, InstructionEntry, ModelSelection, NodeId,
    ProviderModel, THINKING_OFF, TurnId, WorkflowChoice,
};
use futures_util::future::LocalBoxFuture;
use schemars::JsonSchema;
use serde::Serialize;

/// The commands every node of a tree starts from, which live trees refresh in
/// place when plugins or features change; `revision` tells two toolsets with
/// other commands apart.
#[derive(Clone)]
pub struct Toolset {
    pub commands: Rc<CommandSet>,
    pub revision: Rc<str>,
}

/// Where a tree that opens takes its toolset from: the product's current one,
/// which may change while the server runs.
///
/// The server composes a revision once and every node holds that one set, so it
/// asks for the revision first and for the commands only when it holds none of
/// that revision.
pub trait ToolsetSource {
    /// The revision of the toolset [`current`](Self::current) would give
    /// now, read without composing it.
    fn revision(&self) -> LocalBoxFuture<'_, Result<Rc<str>, String>>;
    /// The toolset the product gives now, composed afresh.
    fn current(&self) -> LocalBoxFuture<'_, Result<Toolset, String>>;
}

/// A toolset that never changes.
impl ToolsetSource for Toolset {
    fn revision(&self) -> LocalBoxFuture<'_, Result<Rc<str>, String>> {
        let revision = self.revision.clone();
        Box::pin(async move { Ok(revision) })
    }

    fn current(&self) -> LocalBoxFuture<'_, Result<Toolset, String>> {
        let toolset = self.clone();
        Box::pin(async move { Ok(toolset) })
    }
}

/// The user's subagent settings at one moment
/// (`crates/agent-server/src/server/tree/profiles.rs`): the Subagents switch,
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
/// profile unavailable (`crates/agent-server/src/server/tree/profiles.rs`). Each says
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

/// The profiles a conversation's spawns use now
/// (`crates/backend-user-shard/src/conversation/workflows.rs`): its Workflow
/// menu choice, with the chosen workflow as its file reads at this moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConversationProfiles {
    /// Global Workflow: the user's Subagents settings.
    Settings,
    /// No Subagents: subagents are off for this conversation.
    Off,
    /// The chosen workflow's profiles, with the user's beside them where it
    /// offers them.
    Workflow(ChosenWorkflow),
    /// The chosen workflow cannot be used now: its file is gone or does not
    /// read, as `reason` says.
    Unavailable { id: String, worktree: bool, reason: String },
}

/// A workflow a conversation chose, as its file reads now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChosenWorkflow {
    pub id: String,
    /// Whether it is the file of the worktree the conversation works in.
    pub worktree: bool,
    /// What the menu shows.
    pub name: String,
    /// Its profiles, in the file's order.
    pub profiles: Vec<WorkflowChild>,
    /// Whether the user's enabled profiles are offered too, after its own,
    /// each name its own profiles have being theirs.
    pub user_profiles: bool,
    /// What every child of the conversation is told before its profile's
    /// own instructions; none when the file says nothing.
    pub subagent_instructions: Option<String>,
    /// Whether this workflow enables a project-wide worker pool.
    pub pool: bool,
    /// The task board schema enabled by this workflow, if any.
    pub board: Option<BoardSchema>,
}

impl ChosenWorkflow {
    /// The instructions a child of a profile whose own are `own` hears, the
    /// workflow's or the user's: the workflow's shared ones, the enabled task
    /// board's column schema, then its profile's, blank lines between; none
    /// when none say anything.
    pub fn child_instructions(&self, own: Option<&str>) -> Option<String> {
        let board = self.board.as_ref().map(BoardSchema::instructions_text);
        let parts: Vec<&str> = [
            self.subagent_instructions.as_deref(),
            board.as_deref(),
            own,
        ]
        .into_iter()
        .flatten()
        .map(str::trim_end)
        .filter(|text| !text.is_empty())
        .collect();
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }
}

/// One profile of a chosen workflow, its model resolved against the user's
/// provider entries now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowChild {
    /// The `--profile` value.
    pub name: String,
    pub description: String,
    /// Its own instructions, which a child hears after the workflow's
    /// shared ones (`ChosenWorkflow::child_instructions`).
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

/// `jush agent workflows list`: the conversation's choice, and the
/// workflows of its working directory as the menu lists them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct WorkflowListing {
    pub chosen: WorkflowChoice,
    /// The directory that holds them, `.jush/workflows` of the nearest
    /// directory that has one; null when none has.
    pub directory: Option<String>,
    /// Why that directory cannot be used, as the device could not read it; null
    /// while it can.
    pub unavailable: Option<String>,
    /// By id.
    pub workflows: Vec<ListedWorkflow>,
}

/// A workflow file of the project, or of the worktree the conversation
/// works in while the worktree's differ from the project's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ListedWorkflow {
    pub id: String,
    /// Whether it is the worktree's file.
    pub worktree: bool,
    /// What the menu shows; null for a file that cannot be used.
    pub name: Option<String>,
    /// The file on the device.
    pub path: String,
    /// Whether this workflow enables a project-wide worker pool.
    pub pool: bool,
    /// Why it cannot be used: the parser's whole error, or why the device could
    /// not read it; null while it can.
    pub unavailable: Option<String>,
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

/// The effort option that turns thinking off.
pub const EFFORT_OFF: &str = "off";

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

    /// The profiles the spawns of the conversation `root` use now, from its
    /// Workflow menu choice, the chosen workflow's file read as it is.
    fn conversation_profiles<'a>(
        &'a self,
        _root: &'a NodeId,
    ) -> LocalBoxFuture<'a, Result<ConversationProfiles, String>> {
        Box::pin(async { Ok(ConversationProfiles::Settings) })
    }

    /// The workflows of the conversation `root`'s working directory, as the
    /// product holds them, and its choice.
    fn workflows<'a>(&'a self, _root: &'a NodeId) -> LocalBoxFuture<'a, Result<WorkflowListing, String>> {
        Box::pin(async { Err(NO_WORKFLOWS.to_owned()) })
    }

    /// Makes `choice` the conversation `root`'s Workflow menu choice through
    /// the menu's own change, so the menu shows it at once; answers the
    /// choice made, the worktree's workflow when only the worktree has the
    /// id, and the chosen workflow's name, none for Global Workflow and No
    /// Subagents. A workflow the project does not have, or that cannot be
    /// used, is refused with why, and the choice stays.
    fn choose_workflow<'a>(
        &'a self,
        _root: &'a NodeId,
        _choice: WorkflowChoice,
    ) -> LocalBoxFuture<'a, Result<(WorkflowChoice, Option<String>), String>> {
        Box::pin(async { Err(NO_WORKFLOWS.to_owned()) })
    }

    /// The text of the file `path`, read against `directory`, on the
    /// conversation `root`'s device, which `jush agent workflows check` parses.
    fn read_workflow_file<'a>(
        &'a self,
        _root: &'a NodeId,
        _directory: &'a str,
        _path: &'a str,
    ) -> LocalBoxFuture<'a, Result<String, String>> {
        Box::pin(async { Err(NO_WORKFLOWS.to_owned()) })
    }

    /// Unified subagent coordinator owned by the product shard. None in tests
    /// or products without subagent orchestration.
    fn coordinator(&self) -> Option<Rc<dyn AgentCoordinator>> {
        None
    }
}

/// On restore, a stop can have committed before the session canceled
/// its queue. A normal end leaves that queue intact.
#[derive(Debug, Clone)]
pub enum AgentRound {
    Available,
    Running { commands: jush_agent_store::CommandScope, first_input: Option<TurnId> },
    Ended,
    Stopped,
}

/// Root-node setup applied to a conversation that is a subagent.
#[derive(Debug, Clone)]
pub struct AgentRootSetup {
    /// Preamble prepended to the subagent's first request context (identity and spawning guidance).
    pub preamble: String,
    /// Profile instructions appended to the immutable system prompt.
    pub instructions: Option<String>,
    /// Whether this subagent can spawn child subagents.
    pub can_spawn: bool,
    /// Whether vendor web search is enabled for this subagent.
    pub web_search: bool,
    /// Context limit override from the profile, if any.
    pub context_limit: Option<u32>,
    /// Model selection resolved from the profile (if any).
    pub model: Option<ModelSelection>,
    pub round: AgentRound,
}

/// Result of `jush agent spawn`.
#[derive(Debug, Clone)]
pub struct AgentStarted {
    pub number: u64,
    pub conversation_id: String,
}

/// Result of `jush agent send`.
#[derive(Debug, Clone)]
pub struct AgentSent {
    pub number: u64,
    pub reopened: bool,
    pub stdout: String,
}

/// One row returned by `jush agent list`.
#[derive(Debug, Clone)]
pub struct AgentListRow {
    pub kind: AgentRoleKind,
    pub move_ref: Option<String>,
    pub default_profile: Option<String>,
    pub number: u64,
    pub conversation_id: String,
    pub spawner_number: Option<u64>,
    pub status: String,
    pub profile: Option<String>,
    pub profile_unavailable: bool,
    pub model: String,
    pub effort: Option<String>,
    pub context_window: Option<u32>,
    pub execution: Option<String>,
    pub elapsed_secs: Option<u64>,
    pub idle_secs: Option<u64>,
    pub description: String,
}

/// One recent tool call entry reported by `jush agent show`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentToolSnapshot {
    pub title: String,
    pub status: String,
    pub started_at: jush_shared_types::Timestamp,
    pub duration_secs: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<jush_shared_types::Timestamp>,
}

/// Snapshot returned by `jush agent show`.
#[derive(Debug, Clone)]
pub struct AgentShown {
    pub kind: AgentRoleKind,
    pub move_ref: Option<String>,
    pub default_profile: Option<String>,
    pub number: u64,
    pub conversation_id: String,
    pub parent: u64,
    pub description: String,
    pub profile: Option<String>,
    pub profile_unavailable: bool,
    pub model: String,
    pub effort: Option<String>,
    pub context_window: Option<u32>,
    pub context_used: Option<u64>,
    pub status: String,
    pub is_live: bool,
    pub round: Option<u64>,
    pub cwd: String,
    pub device: Option<String>,
    pub started_at: Option<jush_shared_types::Timestamp>,
    pub ended_at: Option<jush_shared_types::Timestamp>,
    pub elapsed_secs: Option<u64>,
    pub execution: Option<String>,
    pub execution_for_secs: Option<u64>,
    pub last_event_at: Option<jush_shared_types::Timestamp>,
    pub idle_secs: Option<u64>,
    pub activity: Option<String>,
    pub tools: Vec<AgentToolSnapshot>,
    pub failure: Option<String>,
}

/// A single invocation of a delegation command, not the shell that ran it.
#[derive(Debug, Clone)]
pub struct AgentCall {
    pub turn: Option<TurnId>,
    pub job: String,
    pub invocation: String,
    pub origin: Option<jush_shared_types::BlockId>,
    pub resumed: bool,
}

/// Unified subagent orchestration implemented once by the product shard for
/// independent subagent conversations.
pub trait AgentCoordinator {
    /// Whether the coordinator issued this turn for assignment input.
    fn issued(&self, turn: &jush_agent_session::AssignmentPermit) -> bool;

    /// Stop one turn, not its children or the member's queued messages.
    fn abort_turn<'a>(
        &'a self, root: &'a NodeId, turn: jush_agent_session::ActiveTurn,
    ) -> LocalBoxFuture<'a, Result<jush_agent_session::Stopped, String>>;

    fn reply_scope<'a>(
        &'a self, root: &'a NodeId,
    ) -> LocalBoxFuture<'a, Result<jush_agent_store::ReplyScope, String>>;

    /// Release a former member's schedule hold on new local work.
    fn resume_local<'a>(&'a self, root: &'a NodeId) -> LocalBoxFuture<'a, Result<(), String>>;

    /// Return the address admitted for this turn, not a later snapshot.
    fn begin_turn<'a>(
        &'a self, root: &'a NodeId, turn: TurnId, source: jush_agent_session::TurnSource,
    ) -> LocalBoxFuture<'a, Result<jush_agent_store::ReplyAddress, String>>;

    /// Returns the root setup for `root` when `root` is a subagent conversation;
    /// `Ok(None)` for top-level conversations.
    fn root_setup<'a>(
        &'a self,
        root: &'a NodeId,
    ) -> LocalBoxFuture<'a, Result<Option<AgentRootSetup>, String>>;

    /// Changes the binding of an existing conversation without starting work.
    fn move_role<'a>(
        &'a self, caller: &'a NodeId, call: AgentCall, subject: MoveRef, destination: MoveTo,
    ) -> LocalBoxFuture<'a, Result<AgentMoved, String>>;

    /// The profile source for an eligible parent, including a cold one.
    fn profile_owner<'a>(
        &'a self, caller: &'a NodeId, parent: MoveRef,
    ) -> LocalBoxFuture<'a, Result<NodeId, String>>;

    /// Starts a new subagent conversation (`jush agent spawn`).
    fn spawn<'a>(
        &'a self,
        caller: &'a NodeId,
        call: AgentCall,
        prompt: String,
        profile: Option<String>,
        description: Option<String>,
        cwd: Option<String>,
    ) -> LocalBoxFuture<'a, Result<AgentStarted, String>>;

    /// Sends a message to a live or ended subagent conversation (`jush agent send`).
    fn send<'a>(
        &'a self,
        caller: &'a NodeId,
        call: AgentCall,
        target: String,
        message: String,
        profile: Option<String>,
    ) -> LocalBoxFuture<'a, Result<AgentSent, String>>;

    /// Lists subagent conversations in `caller`'s active scope (`jush agent list`).
    fn list<'a>(
        &'a self,
        caller: &'a NodeId,
        all: bool,
    ) -> LocalBoxFuture<'a, Result<Vec<AgentListRow>, String>>;

    /// Shows details and recent output for one subagent conversation (`jush agent show`).
    fn show<'a>(
        &'a self,
        caller: &'a NodeId,
        target: String,
    ) -> LocalBoxFuture<'a, Result<AgentShown, String>>;

    /// Aborts one target of `jush agent abort` and returns its number.
    fn abort<'a>(
        &'a self,
        caller: &'a NodeId,
        call: AgentCall,
        target: String,
    ) -> LocalBoxFuture<'a, Result<u64, String>>;

    /// Reads or changes `caller`'s working directory (`jush agent cwd`).
    fn cwd<'a>(
        &'a self,
        caller: &'a NodeId,
        dir: Option<String>,
    ) -> LocalBoxFuture<'a, Result<String, String>>;

    /// Stops all running subagents owned by `root` (triggered from UI Stop All).
    fn abort_all_for_user<'a>(&'a self, root: &'a NodeId) -> LocalBoxFuture<'a, Result<(), String>>;

    /// Stops one running subagent owned by `root` (triggered from UI Stop).
    fn abort_one_for_user<'a>(
        &'a self,
        root: &'a NodeId,
        subagent_id: &'a NodeId,
        round: Option<u64>,
    ) -> LocalBoxFuture<'a, Result<(), String>>;

    /// Whether `root` currently has any live conversation-scoped subagents
    /// (keeps `root` non-idle / non-editable while children work).
    fn has_live_children<'a>(&'a self, root: &'a NodeId) -> LocalBoxFuture<'a, bool>;

    /// Whether `root` has any subagents (live or finished), enabling
    /// `ManageExisting` commands when spawning is turned off.
    fn has_subagents<'a>(&'a self, root: &'a NodeId) -> LocalBoxFuture<'a, bool>;

    /// Whether `node` is a subagent descendant below `parent` (live or ended).
    fn is_below(&self, parent: &NodeId, node: &NodeId) -> bool;

    /// Returns `(number, description)` of every live child subagent spawned by
    /// `owner`, in spawn order, for compaction markers.
    fn running_children<'a>(&'a self, owner: &'a NodeId) -> LocalBoxFuture<'a, Vec<(u64, String)>>;

    /// Whether `root`'s project currently runs in project worker pool mode.
    fn is_pool_mode<'a>(&'a self, _root: &'a NodeId) -> LocalBoxFuture<'a, bool> {
        Box::pin(async { false })
    }
}

/// Why a product without a device to read workflows from lists none.
const NO_WORKFLOWS: &str = "this product reads no workflows";

/// Why a source whose settings never change refuses a change.
const FIXED: &str = "the subagent settings of this product cannot be changed";

/// Settings that never change.
impl SubagentSource for SubagentSettings {
    fn current(&self) -> LocalBoxFuture<'_, Result<SubagentSettings, String>> {
        let settings = self.clone();
        Box::pin(async move { Ok(settings) })
    }
}

/// Where a `shell` call that names a device runs.
pub enum Named<D> {
    /// The node's own device, as if the call named none.
    Own,
    /// Another device, whose shell starts in `directory`, the one
    /// `jush device list` shows for it, and which the user calls `name`.
    Other { device: Rc<D>, directory: String, name: String },
}

/// The node a question is about.
#[derive(Debug, Clone, Copy)]
pub struct NodeContext<'a> {
    /// The node whose request or tool call it is.
    pub node: &'a NodeId,
    /// The conversation's root node, which works on the conversation's
    /// execution target.
    pub root: &'a NodeId,
    /// The placement the question is about, a device and a directory there: a
    /// child's own now (`crates/agent-server/src/node/mod.rs`), or one its
    /// caller read; none for where the conversation works now, as for the
    /// root.
    pub placement: Option<&'a Placement>,
    /// The active request's thinking effort, when known (set during context
    /// collection, `None` for tool calls).
    pub thinking_effort: Option<&'a str>,
    /// Persistent-mode turn budget advertised by the active model's catalog,
    /// in seconds (`None` outside context collection or when not advertised).
    pub persistent_budget_seconds: Option<u32>,
    /// When the active turn began (`None` outside context collection).
    pub turn_started_at: Option<jush_shared_types::Timestamp>,
    /// Whether this node is a brief read-only side question forked from the root.
    pub is_side: bool,
}

/// Where a conversation's nodes run. Its futures run on the user's shard, so
/// they need not be `Send`, and the agent calls it through the concrete type.
#[expect(
    async_fn_in_trait,
    reason = "a resolver runs on the user's shard: its futures are never sent to another thread"
)]
pub trait DeviceResolver: 'static {
    /// The devices the conversations' shell tools run on. The agent only asks
    /// one for its key; the product's shell environment factory
    /// (`ServerDeps::shells`) makes a node's environment on it.
    type Device: Device;

    /// The device a node's shell tools reach now: a child's own placement's, and
    /// the conversation's current execution target for the root
    /// (`crates/backend-device-access/src/access.rs`).
    ///
    /// Two answers for the same target have equal keys, so a node keeps one
    /// shell environment per target it used. By default there is none, and a
    /// shell tool's call fails.
    async fn device(&self, _context: NodeContext<'_>) -> Result<Rc<Self::Device>, DeviceError> {
        Err(DeviceError::new(
            DeviceErrorKind::Unavailable,
            "this agent runs no shell tools",
        ))
    }

    /// The device a node's commands are taken up on, which admits nothing:
    /// what [`Self::device`] answers, without waiting for the device to be
    /// reachable or waking it. By default the device itself.
    async fn adopted_device(&self, context: NodeContext<'_>) -> Result<Rc<Self::Device>, DeviceError> {
        self.device(context).await
    }

    /// Where a `shell` call that names `device` runs: that device, by its
    /// name or id among the user's devices (`jush device list`), and the
    /// directory a shell starts in there; [`Named::Own`] for the node's own
    /// device, where the call runs as one that names none. A device the
    /// conversation does not reach yet is attached first; one that is offline
    /// fails the call. By default there is none.
    async fn named_device(&self, _context: NodeContext<'_>, _device: &str) -> Result<Named<Self::Device>, DeviceError> {
        Err(DeviceError::new(
            DeviceErrorKind::Unavailable,
            "this agent runs no shell tools",
        ))
    }

    /// The device a command the node ran on the device `device`, by its id,
    /// is taken up on, which admits nothing, as [`Self::adopted_device`];
    /// [`Named::Own`] for the node's own device, which `adopted_device`
    /// answers. By default the node's own.
    async fn adopted_named_device(
        &self,
        _context: NodeContext<'_>,
        _device: &str,
    ) -> Result<Named<Self::Device>, DeviceError> {
        Ok(Named::Own)
    }

    /// The name of the device whose device is `device`, as the user's pages
    /// name it; none when it is not known, and by default.
    async fn device_name(&self, _device: &str) -> Option<String> {
        None
    }

    /// Where the conversation works now: its primary device's device and its
    /// directory there, which a child's working directory is read against
    /// (`crates/agent-server/src/node/mod.rs`).
    ///
    /// By default its device's key and the directory the device starts its work in
    /// ([`Device::default_cwd`]).
    async fn placement(&self, context: NodeContext<'_>) -> Result<Placement, DeviceError> {
        let remote = self.device(context).await?;
        Ok(Placement {
            device: Some(remote.key().to_string()),
            directory: remote.default_cwd().to_owned(),
        })
    }
}

/// What a context source tells the node: its block's text, for the
/// instructions source what the text holds, and for capability sources the
/// active capability snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextAnswer {
    pub text: String,
    pub instructions: Vec<InstructionEntry>,
    pub capabilities: Option<Vec<CapabilityRecord>>,
}

impl From<String> for ContextAnswer {
    fn from(text: String) -> Self {
        Self {
            text,
            instructions: Vec::new(),
            capabilities: None,
        }
    }
}

/// One of a source's context blocks the model receives.
#[derive(Debug, Clone, Copy)]
pub struct SeenBlock<'a> {
    pub text: &'a str,
    /// What an instructions block's text holds, in order; empty for other
    /// sources.
    pub instructions: &'a [InstructionEntry],
    /// Written by the node's running action: since its turn started, or
    /// since the turn last resumed, was retried or ran again.
    pub current: bool,
    /// When the block was written.
    pub created_at: jush_shared_types::Timestamp,
    /// The capability snapshot recorded by a capability context block.
    pub capabilities: Option<&'a [CapabilityRecord]>,
}

/// One source of what the model must learn before a request, such as the
/// conversation's execution context, the instructions or a plugin.
///
/// What the model must learn between its requests, and what differs by user or
/// conversation, reaches it as `context` blocks, never through the system
/// prompt. For example, when the user moves the conversation from the Cloud to
/// a laptop, the execution context source answers the new device before the
/// node's next request.
///
/// The session asks each source before every request, in the product's order,
/// appends each answer as one block that names its source and saves it at once,
/// so a request never carries a context its transcript does not hold.
///
/// A source sees only the blocks the model still receives, those from the last
/// compaction boundary on, so after a compaction it tells the model again what
/// the summary may have left out.
pub trait ContextSource {
    /// The name its blocks record: `user_time`, `execution`, `instructions`,
    /// `side_questions`, `pinned_documents`, or a plugin's id.
    fn name(&self) -> &str;

    /// What the node must learn now, or nothing.
    ///
    /// `seen` is the source's own blocks the model receives, oldest first,
    /// and `turn` the input turn the request belongs to. A failure adds
    /// no block; the source is asked again before the next request.
    fn context<'a>(
        &'a self,
        node: NodeContext<'a>,
        turn: &'a TurnId,
        seen: &'a [SeenBlock<'a>],
    ) -> LocalBoxFuture<'a, Result<Option<ContextAnswer>, String>>;
}
