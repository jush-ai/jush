//! The `jush agent` command group: its declarations, and the handlers that run
//! each call against the live tree of the invoking job's conversation.
//!
//! - The product's coordinator resolves targets in a private tree or shared
//!   pool. A replayable abort identifies each of its targets separately.
//! - `cwd` reads or moves the caller's own working directory.
//!
//! The model keeps the one `shell` tool. The group is grafted into a node's
//! command set according to its active [`SubagentCapability`] (omitted and
//! recorded as disabled when off; the product never declares an `agent` group
//! and the plugin host refuses the name), and no command is stripped by depth.
//!
//! Design decisions:
//!
//! - `spawn`, and a `send` that reopens a child, answer once the child exists
//!   and its message is queued. The assignment can outlive the invoking job.
//!   Its outcome arrives as a message, so there is no `wait` verb.
//! - Briefs and messages come from stdin only, so a long text never meets
//!   quoting or argument limits.
//! - There is no `--model` option: a child's model comes from its profile or
//!   its parent.
//! - `--profile`'s help names no profile: help is cached per capability tier,
//!   and the profiles change with the user's settings.

use std::{
    cell::RefCell,
    rc::{Rc, Weak},
};

use jush_agent_tools::{CapabilityEntry, DeviceResolver, Toolset};
use jush_device_interface::{
    Call, CommandSet, JUSH_ROOT, GroupBuilder, LeafBuilder, RegisterError, RpcError, RpcPort,
    TypedRpc,
};
use jush_shared_types::{AgentMoved, AgentRoleKind, MoveTo, NodeId, is_blank, trim};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use jush_agent_tools::{AgentCall, AgentListRow, AgentShown, AgentToolSnapshot};
use jush_shared_types::Timestamp;
use jush_shared_types::output::{Cell, Fields, Table};

use super::{
    AgentServer,
    profile_commands::profiles_group,
    workflow_commands::workflows_group,
    shell_output::shell_group,
    tree::Tree,
};
use crate::node::NodeRole;

/// The one description of a spawn's brief.
const SPAWN_PROMPT: &str = "The first message the child receives; it sees nothing else of this conversation. An attachment it names as <attachment id=\"a3\" /> goes along.";

const SPAWN_SUMMARY: &str = "Start a child agent and return its id at once. When it ends, you receive what it wrote and how it ended.";

const SEND_SUMMARY: &str = "Send to a visible agent by number or conversation ID, or to the caller of this assignment with parent. A busy agent takes the message without changing who receives its answer. An available or finished agent starts a task for you if you can direct it. Attachments go along.";

const ABORT_SUMMARY: &str = "Stop a task you can direct by number or conversation ID. Stopping a private agent also stops its private descendants. --json takes one ID.";

const LIST_SUMMARY: &str = "List available and running agents with their role, conversation ID and status. --all adds finished tasks and inactive private agents. Use moveRef, not a number, to change roles.";

/// The `--profile` option's description, which names no profile: the help
/// is rendered once per tree, and the profiles change with the user's
/// settings.
const PROFILE_OPTION: &str = "The name of a profile `jush agent profiles list` lists, with when to use each. Required while the conversation runs a project's workflow; otherwise, without it the child inherits your model, prompt, device and commands.";

/// The `--profile` option's description of a send when `profiles` is enabled.
const SEND_PROFILE_OPTION: &str = "Use a profile from jush agent profiles list for the new task only. Omit to use the binding's default.";

const SEND_PROFILE_OPTION_RESTRICTED: &str = "Use this profile for the new task only. Omit to use the binding's default.";

const SHOW_SUMMARY: &str = "Bounded snapshot of any agent in the tree (root excluded): its profile and the model, effort and context window it runs on; for a live one, context usage, execution state and recent tool titles with durations; for an archived one, how and when it closed, with the reason if it failed. Idle (s), the seconds since its last event, and Execution for (s) tell motion from stall. Omits what it said, tool outputs, file contents, and older turns: its last line is the history read that prints its latest blocks. Several ids show each in order; --json takes one.";

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MoveArgs {
    /// Copy moveRef from conversation list or agent list --all.
    #[serde(rename = "ref")]
    subject: String,
    /// Return to the sidebar as an independent conversation.
    independent: Option<bool>,
    /// Use self or the new parent's moveRef.
    parent: Option<String>,
    /// Use poolRef from conversation projects. Requires --profile.
    pool: Option<String>,
    /// Destination profile. Omit only for independent or inheritance.
    profile: Option<String>,
}

/// The input of `jush agent spawn`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct SpawnArgs {
    prompt: String,
    profile: Option<String>,
    /// Short UI title distinguishing concurrent children.
    description: Option<String>,
    /// The child's working directory, read against yours; yours when omitted.
    cwd: Option<String>,
}

/// The input of `jush agent cwd`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CwdArgs {
    /// The directory to work in from your next shell call on, read against your current one.
    dir: Option<String>,
}

const CWD_SUMMARY: &str = "Print your working directory, where your shell calls start, or change it to another directory of your device.";

/// The input of `jush agent send`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SendArgs {
    /// An agent number or conversation ID, or parent for the caller of this task.
    id: String,
    /// Message body.
    message: String,
    profile: Option<String>,
}

/// The input of `jush agent abort`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AbortArgs {
    /// Agent numbers or conversation IDs, aborted in order
    #[schemars(length(min = 1))]
    id: Vec<String>,
}

/// The input of `jush agent list`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    /// Also list finished agents, which only history keeps.
    all: Option<bool>,
}

/// The input of `jush agent show`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ShowArgs {
    /// Agent numbers or conversation IDs, shown in order
    #[schemars(length(min = 1))]
    id: Vec<String>,
}

/// The group's entry in the model's capability index.
const SUBAGENTS_CAPABILITY_ID: &str = "subagents";
const SUBAGENTS_CAPABILITY_LABEL: &str = "jush agent (subagents)";

const AGENT_FULL_ENTRY: &str = "- jush agent: Subagents with a fresh context each, run in parallel: spawn, send (going on with an ended one, onto another profile too), abort, list, show; profiles; workflows.\n  To wait for a subagent, end your turn: its end or its message wakes you, and you continue then. Never wait with sleep or a loop. Link a subagent as `[File icons](agent:<conversationId>)`.";

const AGENT_MANAGE_EXISTING_ENTRY: &str = "- jush agent: Spawning new subagents is disabled; manage existing subagents only: send (going on with an ended one), abort, list, show.\n  To wait for a subagent, end your turn: its end or its message wakes you, and you continue then. Never wait with sleep or a loop. Link a subagent as `[File icons](agent:<conversationId>)`.";

const AGENT_TREE_ONLY_ENTRY: &str = "- jush agent: Agent tree communication (this session may not spawn subagents): send, list, show, cwd.\n  Link a subagent as `[File icons](agent:<conversationId>)`.";

const AGENT_INSPECT_ONLY_ENTRY: &str = "- jush agent: Read-only inspection of existing subagents for this side question (cannot spawn, send, abort, or change cwd): list, show.\n  Link a subagent as `[File icons](agent:<conversationId>)`.";

const AGENT_POOL_FULL_ENTRY: &str = "- jush agent: Project-wide worker pool shared by every conversation in this project: spawn, send (message a live worker or reopen an ended one, by number or conversation id), abort, list, show; profiles; workflows.\n  To wait for a worker, end your turn: its end or its message wakes you, and you continue then. Never wait with sleep or a loop. Link a pool worker as `[File icons](agent:<conversationId>)`.";

const AGENT_POOL_COMMUNICATE_ENTRY: &str = "- jush agent: Project-wide worker pool communication (this session may not spawn new workers): send, abort, list, show, cwd; profiles; workflows.\n  Link a pool worker as `[File icons](agent:<conversationId>)`.";

const AGENT_POOL_INSPECT_ONLY_ENTRY: &str = "- jush agent: Read-only inspection of the project's worker pool for this side question (cannot spawn, send, abort, or change cwd): list, show.\n  Link a pool worker as `[File icons](agent:<conversationId>)`.";

/// What a node may do with the `jush agent` command group: one source of truth
/// driving both `agent_group` and the `node_capabilities` context block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SubagentCapability {
    /// Root with spawning off and no existing subagents in the conversation:
    /// omit `jush agent` from commands and context.
    Off,
    /// Side question in a conversation with no existing subagents: omit
    /// `jush agent` from commands and retire any root capability inherited in
    /// the forked transcript.
    SideOff,
    /// Side question in a conversation that holds live or archived subagents:
    /// read-only `list` and `show` only.
    InspectOnly,
    /// Root with spawning off while the conversation already holds live or
    /// archived subagents: send, abort, list, show only.
    ManageExisting,
    /// A subagent that may not spawn children (profile `can_spawn == false`,
    /// or spawning turned off for the conversation): cwd, send, list, show.
    TreeOnly,
    /// Full agent tree access: spawn, cwd, send, abort, list, show, profiles,
    /// workflows.
    Full { independent: bool },
    /// Full project worker pool access: spawn, cwd, send, abort, list, show,
    /// profiles, workflows.
    PoolFull { independent: bool },
    /// Project worker pool communication (without spawning): cwd, send, abort,
    /// list, show, profiles, workflows.
    PoolCommunicate { independent: bool },
    /// Read-only inspection of the project worker pool for a side question:
    /// list, show.
    PoolInspectOnly,
}

impl SubagentCapability {
    /// Resolves a node's subagent capability from its role, own `can_spawn`
    /// right, whether the conversation allows spawning now, whether the
    /// conversation already has any live or archived subagent, and whether the
    /// conversation's project currently runs in worker pool mode.
    pub(crate) fn for_node(
        role: NodeRole,
        is_subagent: bool,
        node_can_spawn: bool,
        spawning_allowed: bool,
        has_subagents: bool,
        in_pool: bool,
    ) -> Self {
        if in_pool {
            return match role {
                NodeRole::Side => Self::PoolInspectOnly,
                NodeRole::Root => {
                    if spawning_allowed && node_can_spawn {
                        Self::PoolFull { independent: !is_subagent }
                    } else {
                        Self::PoolCommunicate { independent: !is_subagent }
                    }
                }
            };
        }
        match role {
            NodeRole::Root if is_subagent => {
                if spawning_allowed && node_can_spawn {
                    Self::Full { independent: !is_subagent }
                } else {
                    Self::TreeOnly
                }
            }
            NodeRole::Root => {
                if spawning_allowed && node_can_spawn {
                    Self::Full { independent: !is_subagent }
                } else if has_subagents {
                    Self::ManageExisting
                } else {
                    Self::Off
                }
            }
            NodeRole::Side => {
                if has_subagents {
                    Self::InspectOnly
                } else {
                    Self::SideOff
                }
            }
        }
    }

    /// An independent main agent can hand off commands even with spawning off.
    fn independent(self) -> bool {
        match self {
            Self::Off | Self::ManageExisting => true,
            Self::Full { independent } | Self::PoolFull { independent } | Self::PoolCommunicate { independent } => independent,
            Self::SideOff | Self::InspectOnly | Self::TreeOnly | Self::PoolInspectOnly => false,
        }
    }

    /// Why `jush agent` as a whole is disabled on `jush`, when it is omitted.
    pub(crate) fn disabled_reason(self) -> Option<&'static str> {
        match self {
            Self::Off => Some("subagents are turned off"),
            Self::SideOff => Some("side questions cannot manage subagents"),
            Self::InspectOnly
            | Self::ManageExisting
            | Self::TreeOnly
            | Self::Full { .. }
            | Self::PoolFull { .. }
            | Self::PoolCommunicate { .. }
            | Self::PoolInspectOnly => None,
        }
    }

    /// The capability entry advertised in `node_capabilities`; none when
    /// `Off` or `SideOff`.
    pub(crate) fn entry(self) -> Option<CapabilityEntry> {
        let text = match self {
            Self::Off | Self::SideOff => return None,
            Self::InspectOnly => AGENT_INSPECT_ONLY_ENTRY,
            Self::ManageExisting => AGENT_MANAGE_EXISTING_ENTRY,
            Self::TreeOnly => AGENT_TREE_ONLY_ENTRY,
            Self::Full { .. } => AGENT_FULL_ENTRY,
            Self::PoolFull { .. } => AGENT_POOL_FULL_ENTRY,
            Self::PoolCommunicate { .. } => AGENT_POOL_COMMUNICATE_ENTRY,
            Self::PoolInspectOnly => AGENT_POOL_INSPECT_ONLY_ENTRY,
        };
        Some(CapabilityEntry {
            id: SUBAGENTS_CAPABILITY_ID.to_owned(),
            label: SUBAGENTS_CAPABILITY_LABEL.to_owned(),
            text: if matches!(self, Self::Full { independent: true } | Self::PoolFull { independent: true }) {
                format!("{text}\n  Move an idle conversation without starting work: jush agent move <moveRef> --parent self|<parent-ref>, --pool <poolRef> --profile <name>, or --independent. Find references in conversation list, agent list --all and conversation projects.")
            } else { text.to_owned() },
        })
    }
}

/// `jush agent spawn --json`.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct Started {
    subagent_id: u64,
    conversation_id: String,
}

/// `jush agent send --json`.
#[derive(Serialize, JsonSchema)]
struct Sent {
    id: u64,
    accepted: bool,
    /// Whether the recipient had ended, and goes on with the message.
    reopened: bool,
}

/// `jush agent abort --json`.
#[derive(Serialize, JsonSchema)]
struct Aborted {
    id: u64,
    aborted: bool,
}


/// The command sets every tree's nodes share.
///
/// They are the product's toolset of each revision, and each set with the
/// runtime's groups grafted, by the product's set it was grafted on and the
/// spawning right. Each is kept only while a node holds it, so the last tree to
/// close frees it. The grafted groups hold nothing of a tree: their handlers
/// find the caller's tree from the invocation.
#[derive(Default)]
pub(crate) struct NodeCommandSets {
    toolsets: RefCell<Vec<HeldToolset>>,
    grafted: RefCell<Vec<Grafted>>,
}

/// A toolset some node holds, which the last node to drop it frees.
struct HeldToolset {
    revision: Rc<str>,
    commands: Weak<CommandSet>,
}

/// A set some node holds, which the last node to drop it frees.
struct Grafted {
    /// Weak: a node holds its inherited set itself. The allocation stays
    /// while this does, so no other set takes its address.
    inherited: Weak<CommandSet>,
    subagents: SubagentCapability,
    commands: Weak<CommandSet>,
}

impl NodeCommandSets {
    /// The toolset a node holds, when it is of `revision`.
    pub(crate) fn toolset(&self, revision: &str) -> Option<Toolset> {
        let mut toolsets = self.toolsets.borrow_mut();
        toolsets.retain(|held| held.commands.strong_count() > 0);
        let held = toolsets.iter().find(|held| &*held.revision == revision)?;
        Some(Toolset {
            commands: held.commands.upgrade()?,
            revision: held.revision.clone(),
        })
    }

    /// Keeps `composed` beside the toolsets of other revisions, unless
    /// another open composed the same revision first, whose toolset it
    /// answers then.
    pub(crate) fn hold_toolset(&self, composed: Toolset) -> Toolset {
        if let Some(held) = self.toolset(&composed.revision) {
            return held;
        }
        self.toolsets.borrow_mut().push(HeldToolset {
            revision: composed.revision.clone(),
            commands: Rc::downgrade(&composed.commands),
        });
        composed
    }

    /// The set a node grafted on `inherited` with `subagents` holds, if one
    /// still does.
    pub(crate) fn grafted(
        &self,
        inherited: &Rc<CommandSet>,
        subagents: SubagentCapability,
    ) -> Option<Rc<CommandSet>> {
        let inherited = Rc::downgrade(inherited);
        let mut grafted = self.grafted.borrow_mut();
        grafted.retain(|held| held.commands.strong_count() > 0);
        grafted
            .iter()
            .find(|held| held.subagents == subagents && held.inherited.ptr_eq(&inherited))
            .and_then(|held| held.commands.upgrade())
    }

    pub(crate) fn hold_grafted(
        &self,
        inherited: &Rc<CommandSet>,
        subagents: SubagentCapability,
        commands: &Rc<CommandSet>,
    ) {
        self.grafted.borrow_mut().push(Grafted {
            inherited: Rc::downgrade(inherited),
            subagents,
            commands: Rc::downgrade(commands),
        });
    }
}

/// A node's commands: the product's, with `jush shell` and (when active)
/// `jush agent` grafted under a `jush` group, replacing any `agent` or `shell`
/// child the product declared, or under a new `jush` root. When `subagents` is
/// `Off`, `agent` is omitted from `jush` and recorded in `disabled`.
pub(crate) fn with_runtime_groups<H: DeviceResolver>(
    product_commands: &CommandSet,
    server: &Rc<AgentServer<H>>,
    subagents: SubagentCapability,
) -> Result<CommandSet, RegisterError> {
    let mut commands = product_commands.clone();
    let shell = shell_group(Rc::downgrade(server), subagents.independent());
    let agent = agent_group(Rc::downgrade(server), subagents);
    let has_jush = commands.declarations().any(|root| root.name() == JUSH_ROOT);
    if has_jush {
        commands.graft(&[JUSH_ROOT], shell)?;
        match agent {
            Some(group) => commands.graft(&[JUSH_ROOT], group)?,
            None => commands.disable_subcommand(
                &[JUSH_ROOT],
                "agent",
                subagents.disabled_reason().unwrap_or("subagents are turned off"),
            )?,
        }
    } else {
        let mut jush = GroupBuilder::new(JUSH_ROOT, "Jush agent runtime commands.").group(shell);
        match agent {
            Some(group) => jush = jush.group(group),
            None => {
                jush = jush.disabled(
                    "agent",
                    subagents.disabled_reason().unwrap_or("subagents are turned off"),
                );
            }
        }
        commands.register(jush)?;
    }
    Ok(commands)
}

fn move_leaf<H: DeviceResolver>(server: Weak<AgentServer<H>>) -> LeafBuilder {
    LeafBuilder::rpc("move", "Change one idle conversation's role without starting work. Choose exactly one of --parent, --pool or --independent.")
        .input::<MoveArgs>()
        .positionals(["ref"])
        .json_output::<AgentMoved>()
        .bind(TypedRpc::new(verb(server, move_role)))
}

fn spawn_leaf<H: DeviceResolver>(server: Weak<AgentServer<H>>) -> LeafBuilder {
    LeafBuilder::rpc("spawn", SPAWN_SUMMARY)
        .input::<SpawnArgs>()
        .describe("prompt", SPAWN_PROMPT)
        .describe("profile", PROFILE_OPTION)
        .stdin_field("prompt")
        .success_output("stdout is \"subagentId: <id>\"; creation succeeded, not necessarily execution")
        .json_output::<Started>()
        .bind(TypedRpc::new(verb(server, spawn)))
}

fn cwd_leaf<H: DeviceResolver>(server: Weak<AgentServer<H>>) -> LeafBuilder {
    LeafBuilder::rpc("cwd", CWD_SUMMARY)
        .input::<CwdArgs>()
        .positionals(["dir"])
        .bind(TypedRpc::new(verb(server, cwd)))
}

fn send_leaf<H: DeviceResolver>(server: Weak<AgentServer<H>>, has_profiles: bool) -> LeafBuilder {
    LeafBuilder::rpc("send", SEND_SUMMARY)
        .input::<SendArgs>()
        .positionals(["id"])
        .describe(
            "profile",
            if has_profiles {
                SEND_PROFILE_OPTION
            } else {
                SEND_PROFILE_OPTION_RESTRICTED
            },
        )
        .stdin_field("message")
        .json_output::<Sent>()
        .bind(TypedRpc::new(verb(server, send)))
}

fn abort_leaf<H: DeviceResolver>(server: Weak<AgentServer<H>>) -> LeafBuilder {
    LeafBuilder::rpc("abort", ABORT_SUMMARY)
        .input::<AbortArgs>()
        .positionals(["id"])
        .json_output::<Aborted>()
        .bind(TypedRpc::new(verb(server, abort)))
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ListedAgent {
    kind: AgentRoleKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    move_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_profile: Option<String>,
    id: u64,
    conversation_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent: Option<u64>,
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    profile: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    profile_unavailable: bool,
    model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_window: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    execution: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    elapsed_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    idle_secs: Option<u64>,
    description: String,
}

impl From<AgentListRow> for ListedAgent {
    fn from(row: AgentListRow) -> Self {
        Self {
            kind: row.kind,
            move_ref: row.move_ref,
            default_profile: row.default_profile,
            id: row.number,
            conversation_id: row.conversation_id,
            parent: row.spawner_number,
            status: row.status,
            profile: row.profile,
            profile_unavailable: row.profile_unavailable,
            model: row.model,
            effort: row.effort,
            context_window: row.context_window,
            execution: row.execution,
            elapsed_secs: row.elapsed_secs,
            idle_secs: row.idle_secs,
            description: row.description,
        }
    }
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ShownAgentJson {
    kind: AgentRoleKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    move_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_profile: Option<String>,
    id: u64,
    conversation_id: String,
    parent: u64,
    description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    profile: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    profile_unavailable: bool,
    model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_window: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_used: Option<u64>,
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    round: Option<u64>,
    cwd: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    device: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    started_at: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ended_at: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    elapsed_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    execution: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    execution_for_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_event_at: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    idle_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    activity: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<AgentToolSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    failure: Option<String>,
}

impl From<&AgentShown> for ShownAgentJson {
    fn from(shown: &AgentShown) -> Self {
        Self {
            kind: shown.kind,
            move_ref: shown.move_ref.clone(),
            default_profile: shown.default_profile.clone(),
            id: shown.number,
            conversation_id: shown.conversation_id.clone(),
            parent: shown.parent,
            description: shown.description.clone(),
            profile: shown.profile.clone(),
            profile_unavailable: shown.profile_unavailable,
            model: shown.model.clone(),
            effort: shown.effort.clone(),
            context_window: shown.context_window,
            context_used: shown.context_used,
            status: shown.status.clone(),
            round: shown.round,
            cwd: shown.cwd.clone(),
            device: shown.device.clone(),
            started_at: shown.started_at,
            ended_at: shown.ended_at,
            elapsed_secs: shown.elapsed_secs,
            execution: shown.execution.clone(),
            execution_for_secs: shown.execution_for_secs,
            last_event_at: shown.last_event_at,
            idle_secs: shown.idle_secs,
            activity: shown.activity.clone(),
            tools: shown.tools.clone(),
            failure: shown.failure.clone(),
        }
    }
}

fn profile_label(profile: Option<&str>, unavailable: bool) -> Option<String> {
    match (profile, unavailable) {
        (Some(name), true) => Some(format!("{name} (unavailable)")),
        (Some(name), false) => Some(name.to_owned()),
        (None, _) => None,
    }
}

fn list_text(rows: &[ListedAgent]) -> String {
    if rows.is_empty() {
        return "No subagents.\n".to_owned();
    }
    let mut table = Table::new([
        "id",
        "parent",
        "status",
        "profile",
        "model",
        "effort",
        "context (tokens)",
        "execution",
        "elapsed (s)",
        "idle (s)",
        "description",
        "kind",
        "conversationId",
        "moveRef",
    ]);
    for row in rows {
        let profile = profile_label(row.profile.as_deref(), row.profile_unavailable);
        table.row::<Cell>([
            row.id.into(),
            row.parent.into(),
            row.status.as_str().into(),
            profile.as_deref().into(),
            row.model.as_str().into(),
            row.effort.as_deref().into(),
            row.context_window.into(),
            row.execution.as_deref().into(),
            row.elapsed_secs.into(),
            row.idle_secs.into(),
            row.description.as_str().into(),
            row.kind.as_str().into(),
            row.conversation_id.as_str().into(),
            row.move_ref.as_deref().into(),
        ]);
    }
    table.render()
}

fn show_text(shown: &AgentShown) -> String {
    let profile = profile_label(shown.profile.as_deref(), shown.profile_unavailable);
    let more = format!(
        "jush conversation history read --conversation {} 1..20",
        shown.conversation_id
    );
    let mut fields = Fields::new();
    fields
        .field("ID", shown.number)
        .field("Conversation ID", shown.conversation_id.as_str())
        .field("Kind", shown.kind.as_str())
        .field("moveRef", shown.move_ref.as_deref())
        .field("Default profile", shown.default_profile.as_deref())
        .field("Parent", shown.parent)
        .field("Status", shown.status.as_str())
        .field("Profile", profile.as_deref())
        .field("Model", shown.model.as_str())
        .field("Effort", shown.effort.as_deref())
        .field("Context (tokens)", shown.context_window);
    if shown.is_live {
        fields
            .field("Context used (tokens)", shown.context_used)
            .field("Description", shown.description.as_str())
            .field("Directory", shown.cwd.as_str())
            .field("Device", shown.device.as_deref())
            .field("Started", shown.started_at)
            .field("Elapsed (s)", shown.elapsed_secs)
            .field("Execution", shown.execution.as_deref())
            .field("Execution for (s)", shown.execution_for_secs)
            .field("Last event", shown.last_event_at)
            .field("Idle (s)", shown.idle_secs)
            .field("Activity", shown.activity.as_deref());
        let mut tools = Table::new(["status", "started", "duration (s)", "ended", "title"]);
        for tool in &shown.tools {
            tools.row::<Cell>([
                tool.status.as_str().into(),
                tool.started_at.into(),
                tool.duration_secs.into(),
                tool.ended_at.into(),
                tool.title.as_str().into(),
            ]);
        }
        fields.table("Recent tool calls", &tools).field("More", more.as_str());
    } else {
        fields
            .field("Description", shown.description.as_str())
            .field("Directory", shown.cwd.as_str())
            .field("Device", shown.device.as_deref());
        if let Some(started) = shown.started_at {
            fields.field("Started", started).field("Closed", shown.ended_at);
        }
        if let Some(failure) = &shown.failure {
            fields.text("Failure", failure);
        }
        fields.field("More", more.as_str());
    }
    fields.render()
}

fn list_leaf<H: DeviceResolver>(server: Weak<AgentServer<H>>) -> LeafBuilder {
    LeafBuilder::rpc("list", LIST_SUMMARY)
        .input::<ListArgs>()
        .json_output::<Vec<ListedAgent>>()
        .bind(TypedRpc::new(verb(server, list)))
}

fn show_leaf<H: DeviceResolver>(server: Weak<AgentServer<H>>) -> LeafBuilder {
    LeafBuilder::rpc("show", SHOW_SUMMARY)
        .input::<ShowArgs>()
        .positionals(["id"])
        .json_output::<ShownAgentJson>()
        .bind(TypedRpc::new(verb(server, show)))
}

/// The `agent` group of a node for `mode`, omitted from the static system
/// prompt index (`node_capabilities` advertises it dynamically); `None` when
/// `SubagentCapability::Off` or `SubagentCapability::SideOff`.
fn agent_group<H: DeviceResolver>(
    server: Weak<AgentServer<H>>,
    mode: SubagentCapability,
) -> Option<GroupBuilder> {
    let summary = match mode {
        SubagentCapability::Off | SubagentCapability::SideOff => return None,
        SubagentCapability::InspectOnly => {
            "Read-only agent inspection for this side question: list and show existing subagents."
        }
        SubagentCapability::ManageExisting => {
            "Existing subagents: spawning new subagents is disabled; send, abort, list and show existing subagents."
        }
        SubagentCapability::TreeOnly => {
            "Agent tree communication: this session may not spawn subagents; send, list, show and cwd."
        }
        SubagentCapability::Full { .. } => {
            "Agent tree: spawn and manage your own children; send, list and show any live agent, and send to one of your children that has ended to have it go on."
        }
        SubagentCapability::PoolFull { .. } => {
            "Project worker pool: spawn, message, reopen, abort, list and show workers shared across every conversation in this project."
        }
        SubagentCapability::PoolCommunicate { .. } => {
            "Project worker pool communication: message, reopen, abort, list and show workers shared across this project."
        }
        SubagentCapability::PoolInspectOnly => {
            "Read-only worker pool inspection for this side question: list and show workers in this project's pool."
        }
    };
    let mut group = GroupBuilder::new("agent", summary).omitted_from_index();
    match mode {
        SubagentCapability::Full { independent } | SubagentCapability::PoolFull { independent } => {
            if independent { group = group.leaf(move_leaf(server.clone())); }
            group = group
                .leaf(spawn_leaf(server.clone()))
                .leaf(cwd_leaf(server.clone()))
                .leaf(send_leaf(server.clone(), true))
                .leaf(abort_leaf(server.clone()))
                .leaf(list_leaf(server.clone()))
                .leaf(show_leaf(server.clone()))
                .group(profiles_group(server.clone()))
                .group(workflows_group(server));
        }
        SubagentCapability::PoolCommunicate { .. } => {
            group = group
                .disabled("spawn", "this session may not spawn new pool workers")
                .leaf(cwd_leaf(server.clone()))
                .leaf(send_leaf(server.clone(), true))
                .leaf(abort_leaf(server.clone()))
                .leaf(list_leaf(server.clone()))
                .leaf(show_leaf(server.clone()))
                .group(profiles_group(server.clone()))
                .group(workflows_group(server));
        }
        SubagentCapability::ManageExisting => {
            group = group
                .disabled("spawn", "subagents are turned off")
                .disabled("cwd", "subagents are turned off")
                .disabled("profiles", "subagents are turned off")
                .disabled("workflows", "subagents are turned off")
                .leaf(send_leaf(server.clone(), false))
                .leaf(abort_leaf(server.clone()))
                .leaf(list_leaf(server.clone()))
                .leaf(show_leaf(server));
        }
        SubagentCapability::TreeOnly => {
            group = group
                .disabled("spawn", "this session may not spawn subagents")
                .disabled("abort", "this session may not spawn subagents")
                .disabled("profiles", "this session may not spawn subagents")
                .disabled("workflows", "this session may not spawn subagents")
                .leaf(cwd_leaf(server.clone()))
                .leaf(send_leaf(server.clone(), false))
                .leaf(list_leaf(server.clone()))
                .leaf(show_leaf(server));
        }
        SubagentCapability::InspectOnly | SubagentCapability::PoolInspectOnly => {
            let reason = "side questions can only inspect existing subagents";
            group = group
                .disabled("spawn", reason)
                .disabled("cwd", reason)
                .disabled("send", reason)
                .disabled("abort", reason)
                .disabled("profiles", reason)
                .disabled("workflows", reason)
                .leaf(list_leaf(server.clone()))
                .leaf(show_leaf(server));
        }
        SubagentCapability::Off | SubagentCapability::SideOff => unreachable!(),
    }
    Some(group)
}

/// A verb's call against the live tree of the invoking job's conversation,
/// on behalf of the job's node.
pub(super) struct Invoked<H: DeviceResolver, A> {
    pub(super) server: Rc<AgentServer<H>>,
    pub(super) tree: Rc<Tree<H>>,
    /// The node whose job runs the command.
    pub(super) caller: NodeId,
    delegation: AgentCall,
    /// The invoking shell's directory, which a relative path an argument
    /// names is read against.
    pub(super) cwd: String,
    /// The command's path, which a failure of one of several values
    /// begins with (`crates/device-interface/src/rpc.rs`).
    pub(super) command: String,
    pub(super) json: bool,
    pub(super) args: A,
}

impl<H: DeviceResolver, A> Invoked<H, A> {
    pub(super) fn may_move(&self) -> bool {
        self.caller == *self.tree.root().id() && !self.tree.is_subagent() && self.delegation.turn.is_some()
    }
}

/// Binds `run` to the tree and node a call names. A call from a job whose
/// tree is not live fails.
pub(super) fn verb<H, A, F, Fut>(
    server: Weak<AgentServer<H>>,
    run: F,
) -> impl Fn(Call<A>, RpcPort) -> futures_util::future::LocalBoxFuture<'static, Result<u8, RpcError>>
where
    H: DeviceResolver,
    A: 'static,
    F: Fn(Invoked<H, A>, RpcPort) -> Fut + Copy + 'static,
    Fut: std::future::Future<Output = Result<u8, RpcError>> + 'static,
{
    move |call: Call<A>, port: RpcPort| {
        let server = server.clone();
        Box::pin(async move {
            let server = server
                .upgrade()
                .ok_or_else(|| RpcError::Failed("the agent server is gone".into()))?;
            let context = &call.invocation.context;
            let root = NodeId::try_from(context.conversation.as_str())
                .map_err(|error| RpcError::Failed(error.to_string()))?;
            // The backend's record of the job names its node and call.
            let job = call.invocation.caller.clone().ok_or_else(|| {
                RpcError::Failed("the command runs only in an agent's job".into())
            })?;
            let tree = server
                .tree(&root)
                .ok_or_else(|| RpcError::Failed(format!("the conversation {root} is not open")))?;
            let delegation = AgentCall {
                turn: job.turn,
                job: call.invocation.job_id.clone(),
                invocation: call.invocation.call_id.clone(),
                origin: tree.root().session().call_block(&job.tool_use_id),
                resumed: call.invocation.resumed,
            };
            let invoked = Invoked {
                delegation,
                server,
                tree,
                caller: job.node,
                cwd: call.invocation.cwd.clone(),
                command: call.invocation.path.join(" "),
                json: call.invocation.json,
                args: call.args,
            };
            run(invoked, port).await
        })
    }
}

async fn move_role<H: DeviceResolver>(call: Invoked<H, MoveArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let may_move = call.may_move();
    let MoveArgs { subject, independent, parent, pool, profile } = call.args;
    let usage = |reason: &str| RpcError::Usage(reason.to_owned());
    let subject = subject.parse().map_err(usage)?;
    if profile.as_deref().is_some_and(is_blank) { return refuse("--profile must not be empty") }
    let destination = match (independent, parent, pool, profile) {
        (Some(true), None, None, None) => MoveTo::Independent,
        (None, Some(parent), None, profile) => {
            let parent = if parent == "self" { None } else { Some(parent.parse().map_err(usage)?) };
            MoveTo::Parent { parent, profile }
        }
        (None, None, Some(pool), Some(profile)) => MoveTo::Pool { pool: pool.parse().map_err(usage)?, profile },
        _ => return refuse("choose --parent [--profile], --pool with --profile, or --independent alone"),
    };
    if !may_move { return fail("role_unavailable: only an independent main agent can move a conversation") }
    let Some(coordinator) = call.server.coordinator() else { return fail("role_unavailable: no coordinator") };
    let result = coordinator.move_role(&call.caller, call.delegation, subject, destination).await.map_err(RpcError::Failed)?;
    if call.json { return json(&port, &result).await }
    out(&port, format!("{} {} moveRef: {}{}\n", result.conversation_id, result.kind.as_str(), result.move_ref,
        if result.changed { "" } else { " (unchanged)" })).await
}

async fn spawn<H: DeviceResolver>(
    call: Invoked<H, SpawnArgs>,
    port: RpcPort,
) -> Result<u8, RpcError> {
    let prompt = trim(&call.args.prompt);
    if prompt.is_empty() {
        return refuse("prompt must not be empty");
    }
    let Some(coordinator) = call.server.coordinator() else {
        return fail("subagents are not supported by this product");
    };
    match coordinator
        .spawn(
            &call.caller,
            call.delegation,
            prompt.to_owned(),
            call.args.profile,
            call.args.description,
            call.args.cwd,
        )
        .await
    {
        Ok(child) => started(&port, call.json, child).await,
        Err(error) => fail(&error),
    }
}

/// Prints the caller's directory, or moves the caller to `dir`.
async fn cwd<H: DeviceResolver>(call: Invoked<H, CwdArgs>, port: RpcPort) -> Result<u8, RpcError> {
    if call.caller != *call.tree.root().id() {
        return fail("a side question works in the conversation's directory and cannot change it");
    }
    let Some(coordinator) = call.server.coordinator() else {
        return fail("subagents are not supported by this product");
    };
    match coordinator.cwd(&call.caller, call.args.dir).await {
        Ok(cwd) => out(&port, format!("{cwd}\n")).await,
        Err(error) => fail(&error),
    }
}

async fn send<H: DeviceResolver>(call: Invoked<H, SendArgs>, port: RpcPort) -> Result<u8, RpcError> {
    if is_blank(&call.args.message) {
        return refuse("message must not be empty");
    }
    let Some(coordinator) = call.server.coordinator() else {
        return fail("subagents are not supported by this product");
    };
    let message = trim(&call.args.message).to_owned();
    match coordinator
        .send(&call.caller, call.delegation, call.args.id, message, call.args.profile)
        .await
    {
        Ok(sent) if call.json => {
            json(
                &port,
                &Sent {
                    id: sent.number,
                    accepted: true,
                    reopened: sent.reopened,
                },
            )
            .await
        }
        Ok(sent) => out(&port, sent.stdout).await,
        Err(error) => fail(&error),
    }
}

async fn abort<H: DeviceResolver>(
    call: Invoked<H, AbortArgs>,
    port: RpcPort,
) -> Result<u8, RpcError> {
    one_for_json(&call, call.args.id.len())?;
    let Some(coordinator) = call.server.coordinator() else {
        return fail("subagents are not supported by this product");
    };
    let mut failed = false;
    for (index, target) in call.args.id.iter().enumerate() {
        let mut command = call.delegation.clone();
        if !command.invocation.is_empty() {
            command.invocation.push_str(&format!(":{index}"));
        }
        match coordinator.abort(&call.caller, command, target.clone()).await {
            Ok(id) if call.json => return json(&port, &Aborted { id, aborted: true }).await,
            Ok(id) => {
                out(&port, format!("aborted {id}\n")).await?;
            }
            Err(error) => {
                failed = true;
                fail_one(&port, &call.command, target, &error).await?;
            }
        }
    }
    Ok(u8::from(failed))
}

async fn list<H: DeviceResolver>(call: Invoked<H, ListArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let all = call.args.all == Some(true);
    let Some(coordinator) = call.server.coordinator() else {
        return fail("subagents are not supported by this product");
    };
    // Side questions belong to the conversation's root node; scope reads by root.
    let scope = call.tree.root().id();
    let rows = match coordinator.list(scope, all).await {
        Ok(rows) => rows.into_iter().map(|mut row| {
            if !call.may_move() { row.move_ref = None; }
            ListedAgent::from(row)
        }).collect::<Vec<_>>(),
        Err(error) => return fail(&error),
    };
    if call.json {
        return json(&port, &rows).await;
    }
    out(&port, list_text(&rows)).await
}

async fn show<H: DeviceResolver>(call: Invoked<H, ShowArgs>, port: RpcPort) -> Result<u8, RpcError> {
    one_for_json(&call, call.args.id.len())?;
    let Some(coordinator) = call.server.coordinator() else {
        return fail("subagents are not supported by this product");
    };
    let scope = call.tree.root().id();
    let mut failed = false;
    for target in &call.args.id {
        match coordinator.show(scope, target.clone()).await {
            Ok(mut shown) => {
                if !call.may_move() { shown.move_ref = None; }
                if call.json {
                    return json(&port, &ShownAgentJson::from(&shown)).await;
                }
                out(&port, show_text(&shown)).await?;
            }
            Err(error) => {
                failed = true;
                fail_one(&port, &call.command, target, &error).await?;
            }
        }
    }
    Ok(u8::from(failed))
}

async fn started(port: &RpcPort, json_output: bool, child: jush_agent_tools::AgentStarted) -> Result<u8, RpcError> {
    let started = Started { subagent_id: child.number, conversation_id: child.conversation_id };
    if json_output { return json(port, &started).await }
    out(port, format!("subagentId: {}\nconversationId: {}\n", started.subagent_id, started.conversation_id)).await
}

pub(super) async fn json(port: &RpcPort, value: &impl Serialize) -> Result<u8, RpcError> {
    let text = serde_json::to_string(value).expect("a command's output serializes");
    out(port, format!("{text}\n")).await
}

pub(super) async fn out(port: &RpcPort, text: String) -> Result<u8, RpcError> {
    port.stdout(text.into_bytes()).await?;
    Ok(0)
}

/// Arguments a verb refuses, such as options that do not go together or an
/// empty message: a usage error, which the dispatcher tells with the leaf's
/// usage, exit 2 (`crates/command-declarations/src/parse.rs`).
pub(super) fn refuse(reason: &str) -> Result<u8, RpcError> {
    Err(RpcError::Usage(reason.to_owned()))
}

/// A verb's failure, which the dispatcher tells after the command's path:
/// `jush agent <verb>: <reason>` on stderr, exit 1.
pub(super) fn fail(reason: &str) -> Result<u8, RpcError> {
    Err(RpcError::Failed(reason.to_owned()))
}

/// The failure of one of several ids, told at once as GNU tools tell
/// theirs, `jush agent show: 9: no such subagent`; the verb goes on with
/// the next.
pub(super) async fn fail_one(
    port: &RpcPort,
    command: &str,
    id: impl std::fmt::Display,
    reason: &str,
) -> Result<(), RpcError> {
    port.stderr(format!("{command}: {id}: {reason}\n").into_bytes())
        .await?;
    Ok(())
}

/// Refuses `--json` with several ids, whose output is one JSON value, as a
/// usage error.
pub(super) fn one_for_json<H: DeviceResolver, A>(call: &Invoked<H, A>, ids: usize) -> Result<(), RpcError> {
    if call.json && ids > 1 {
        return Err(RpcError::Usage("--json takes one id; give the others a call each".into()));
    }
    Ok(())
}
