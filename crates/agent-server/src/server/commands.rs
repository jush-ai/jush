//! The `jush agent` command group: its declarations, and the handlers that run
//! each call against the live tree of the invoking job's conversation.
//!
//! - Lifecycle verbs act on the caller's own children.
//! - Communication and reads reach any live agent of the tree.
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
//!   and its message is queued, because the supervisor owns the child
//!   independently of the invoking job. The outcome arrives as a message, so
//!   there is no `wait` verb.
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
use jush_shared_types::{Attribution, NodeId, is_blank, trim};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    AgentServer,
    profile_commands::profiles_group,
    workflow_commands::workflows_group,
    shell_output::shell_group,
    tree::{ShownAgent, StartInput, Stop, Tree, TreeEntry, list_text},
};
use crate::node::NodeRole;

/// The one description of a spawn's brief.
const SPAWN_PROMPT: &str = "The first message the child receives; it sees nothing else of this conversation.";

const SPAWN_SUMMARY: &str = "Start a child agent and return its id at once. When it ends, you receive what it wrote and how it ended.";

const SEND_SUMMARY: &str = "Send a message to an agent of the tree, or to your parent: a busy one receives it at its next step, an idle one wakes, and one of your children that has ended goes on with its history, its texts coming back when it ends. --profile moves an ended child to another profile. Returns once it is accepted.";

const ABORT_SUMMARY: &str = "Abort your own running children, each with its whole subtree. Siblings are untouched; only the spawning session may abort a child. --json takes one id.";

const LIST_SUMMARY: &str = "List the agents of this conversation's tree from the root down, each node's children after it: status, profile, the model and effort its next request runs on, execution, seconds since start and since the last event, and description; --all adds the archived children (finished; their parent's send has one go on).";

/// The `--profile` option's description, which names no profile: the help
/// is rendered once per tree, and the profiles change with the user's
/// settings.
const PROFILE_OPTION: &str = "The name of a profile `jush agent profiles list` lists, with when to use each. Required while the conversation runs a project's workflow; otherwise, without it the child inherits your model, prompt, device and commands.";

/// The `--profile` option's description of a send when `profiles` is enabled.
const SEND_PROFILE_OPTION: &str = "For one of your children that has ended: the name of a profile `jush agent profiles list` lists, with when to use each, to go on with. Without it the child goes on with the profile it runs on.";

/// The `--profile` option's description of a send when `profiles` is disabled.
const SEND_PROFILE_OPTION_RESTRICTED: &str = "For one of your children that has ended: a profile name to go on with. Without it the child goes on with the profile it runs on.";

const SHOW_SUMMARY: &str = "Bounded snapshot of any agent in the tree (root excluded): its profile and the model and effort it runs on; for a live one, execution state and recent tool titles with durations; for an archived one, how and when it closed, with the reason if it failed. Idle (s), the seconds since its last event, and Execution for (s) tell motion from stall. Omits what it said, tool outputs, file contents, and older turns: its last line is the history read that prints its latest blocks. Several ids show each in order; --json takes one.";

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
    /// Target agent number from the tree, or "parent" for the session that
    /// spawned this one
    id: String,
    /// Message body.
    message: String,
    profile: Option<String>,
}

/// The input of `jush agent abort`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AbortArgs {
    /// subagentIds from spawn stdout, aborted in order
    #[schemars(length(min = 1))]
    id: Vec<u64>,
}

/// The input of `jush agent list`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    /// Also list the archived children, which only history keeps.
    all: Option<bool>,
}

/// The input of `jush agent show`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ShowArgs {
    /// Agent numbers from the tree, shown in order
    #[schemars(length(min = 1))]
    id: Vec<u64>,
}

/// The group's entry in the model's capability index.
const SUBAGENTS_CAPABILITY_ID: &str = "subagents";
const SUBAGENTS_CAPABILITY_LABEL: &str = "jush agent (subagents)";

const AGENT_FULL_ENTRY: &str = "- jush agent: Subagents with a fresh context each, run in parallel: spawn, send (going on with an ended one, onto another profile too), abort, list, show; profiles; workflows.\n  To wait for a subagent, end your turn: its end or its message wakes you, and you continue then. Never wait with sleep or a loop. Link a subagent as `[File icons](agent:4)`.";

const AGENT_MANAGE_EXISTING_ENTRY: &str = "- jush agent: Spawning new subagents is disabled; manage existing subagents only: send (going on with an ended one), abort, list, show.\n  To wait for a subagent, end your turn: its end or its message wakes you, and you continue then. Never wait with sleep or a loop. Link a subagent as `[File icons](agent:4)`.";

const AGENT_TREE_ONLY_ENTRY: &str = "- jush agent: Agent tree communication (this session may not spawn subagents): send, list, show, cwd.\n  Link a subagent as `[File icons](agent:4)`.";

const AGENT_INSPECT_ONLY_ENTRY: &str = "- jush agent: Read-only inspection of existing subagents for this side question (cannot spawn, send, abort, or change cwd): list, show.\n  Link a subagent as `[File icons](agent:4)`.";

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
    Full,
}

impl SubagentCapability {
    /// Resolves a node's subagent capability from its role, own `can_spawn`
    /// right, whether the conversation allows spawning now, and whether the
    /// conversation already has any live or archived subagent.
    pub(crate) fn for_node(
        role: NodeRole,
        node_can_spawn: bool,
        spawning_allowed: bool,
        has_subagents: bool,
    ) -> Self {
        match role {
            NodeRole::Root => {
                if spawning_allowed && node_can_spawn {
                    Self::Full
                } else if has_subagents {
                    Self::ManageExisting
                } else {
                    Self::Off
                }
            }
            NodeRole::Child => {
                if spawning_allowed && node_can_spawn {
                    Self::Full
                } else {
                    Self::TreeOnly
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

    /// Why `jush agent` as a whole is disabled on `jush`, when it is omitted.
    pub(crate) fn disabled_reason(self) -> Option<&'static str> {
        match self {
            Self::Off => Some("subagents are turned off"),
            Self::SideOff => Some("side questions cannot manage subagents"),
            Self::InspectOnly | Self::ManageExisting | Self::TreeOnly | Self::Full => None,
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
            Self::Full => AGENT_FULL_ENTRY,
        };
        Some(CapabilityEntry {
            id: SUBAGENTS_CAPABILITY_ID.to_owned(),
            label: SUBAGENTS_CAPABILITY_LABEL.to_owned(),
            text: text.to_owned(),
        })
    }
}

/// `jush agent spawn --json`.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct Started {
    subagent_id: u64,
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
/// `Off`, `agent` is omitted from `jush` and recorded in `disabled`. They are
/// narrowed to the list the product's set was narrowed to, the
/// conversation's: `jush shell` stays whatever the list says, as the shell
/// tool's own reader of what it cut short, and so does `jush agent cwd` where
/// the list names a command of `agent`, since a child's working directory
/// block points at it.
pub(crate) fn with_runtime_groups<H: DeviceResolver>(
    product_commands: &CommandSet,
    server: &Rc<AgentServer<H>>,
    subagents: SubagentCapability,
) -> Result<CommandSet, RegisterError> {
    let mut commands = product_commands.clone();
    let shell = shell_group(Rc::downgrade(server));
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
    Ok(match product_commands.list() {
        Some(list) => {
            let agent = commands.named(list.clone()).has(&[JUSH_ROOT, "agent"]);
            let runtime: &[&str] = if agent { &["shell", "agent cwd"] } else { &["shell"] };
            commands.named(Rc::new(list.and(runtime)))
        }
        None => commands,
    })
}

fn spawn_leaf<H: DeviceResolver>(server: Weak<AgentServer<H>>) -> LeafBuilder {
    LeafBuilder::rpc("spawn", SPAWN_SUMMARY)
        .input::<SpawnArgs>()
        .describe("prompt", SPAWN_PROMPT)
        .describe("profile", PROFILE_OPTION)
        .stdin_field("prompt")
        .output("stdout is \"subagentId: <id>\"; creation succeeded, not necessarily execution")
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

fn list_leaf<H: DeviceResolver>(server: Weak<AgentServer<H>>) -> LeafBuilder {
    LeafBuilder::rpc("list", LIST_SUMMARY)
        .input::<ListArgs>()
        .json_output::<Vec<TreeEntry>>()
        .bind(TypedRpc::new(verb(server, list)))
}

fn show_leaf<H: DeviceResolver>(server: Weak<AgentServer<H>>) -> LeafBuilder {
    LeafBuilder::rpc("show", SHOW_SUMMARY)
        .input::<ShowArgs>()
        .positionals(["id"])
        .json_output::<ShownAgent>()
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
        SubagentCapability::Full => {
            "Agent tree: spawn and manage your own children; send, list and show any live agent, and send to one of your children that has ended to have it go on."
        }
    };
    let mut group = GroupBuilder::new("agent", summary).omitted_from_index();
    match mode {
        SubagentCapability::Full => {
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
        SubagentCapability::InspectOnly => {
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
    pub(super) tree: Rc<Tree<H>>,
    /// The node whose job runs the command.
    pub(super) caller: NodeId,
    /// The node's `shell` call that started the job.
    pub(super) call: String,
    /// The labels and the assignment of that call's work (`JobCaller`),
    /// which a child it starts or resumes, or a message it sends, carries.
    pub(super) attribution: Attribution,
    /// The invoking shell's directory, which a relative path an argument
    /// names is read against.
    pub(super) cwd: String,
    /// The command's path, which a failure of one of several values
    /// begins with (`crates/device-interface/src/rpc.rs`).
    pub(super) command: String,
    pub(super) json: bool,
    pub(super) args: A,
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
            let attribution = job.attribution();
            let invoked = Invoked {
                tree,
                caller: job.node,
                attribution,
                call: job.tool_use_id,
                cwd: call.invocation.cwd.clone(),
                command: call.invocation.path.join(" "),
                json: call.invocation.json,
                args: call.args,
            };
            run(invoked, port).await
        })
    }
}

async fn spawn<H: DeviceResolver>(
    call: Invoked<H, SpawnArgs>,
    port: RpcPort,
) -> Result<u8, RpcError> {
    let prompt = trim(&call.args.prompt);
    if prompt.is_empty() {
        return refuse("prompt must not be empty");
    }
    let input = StartInput::Spawn {
        prompt: prompt.to_owned(),
        profile_name: call.args.profile,
        description: call.args.description.unwrap_or_default(),
        cwd: call.args.cwd,
        attribution: call.attribution,
    };
    match call.tree.start(&call.caller, input).await {
        Ok(child) => started(&port, call.json, child).await,
        Err(error) => fail(&error.reason()),
    }
}

/// Prints the caller's directory, or moves the caller to `dir`
/// (`crates/agent-server/src/node/mod.rs`).
async fn cwd<H: DeviceResolver>(call: Invoked<H, CwdArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let changed = match &call.args.dir {
        Some(dir) => call.tree.change_cwd(&call.caller, dir).await,
        None => call.tree.directory_of(&call.caller).await,
    };
    match changed {
        Ok(cwd) => out(&port, format!("{cwd}\n")).await,
        Err(error) => fail(&error),
    }
}

async fn send<H: DeviceResolver>(call: Invoked<H, SendArgs>, port: RpcPort) -> Result<u8, RpcError> {
    if is_blank(&call.args.message) {
        return refuse("message must not be empty");
    }
    let message = trim(&call.args.message).to_owned();
    match call
        .tree
        .send(&call.caller, &call.call, &call.args.id, message, call.args.profile, call.attribution)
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
        Ok(sent) if sent.reopened => {
            out(&port, format!("sent to {}, which had ended and goes on now\n", sent.number)).await
        }
        Ok(sent) => out(&port, format!("sent to {}\n", sent.number)).await,
        Err(error) => fail(&error),
    }
}

async fn abort<H: DeviceResolver>(
    call: Invoked<H, AbortArgs>,
    port: RpcPort,
) -> Result<u8, RpcError> {
    one_for_json(&call, call.args.id.len())?;
    let mut failed = false;
    for &number in &call.args.id {
        let Some(child) = call.tree.live_child_of(&call.caller, number) else {
            failed = true;
            fail_one(&port, &call.command, number, "not one of your running children").await?;
            continue;
        };
        call.tree.abort_child(&child, Stop::Parent).await;
        if call.json {
            return json(
                &port,
                &Aborted {
                    id: number,
                    aborted: true,
                },
            )
            .await;
        }
        out(&port, format!("aborted {number}\n")).await?;
    }
    Ok(u8::from(failed))
}

async fn list<H: DeviceResolver>(call: Invoked<H, ListArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let listing = match call.tree.listing().await {
        Ok(listing) => listing,
        Err(error) => return fail(&error),
    };
    let entries = listing.entries(&call.caller, call.args.all == Some(true));
    if call.json {
        return json(&port, &entries).await;
    }
    out(&port, list_text(&entries)).await
}

async fn show<H: DeviceResolver>(call: Invoked<H, ShowArgs>, port: RpcPort) -> Result<u8, RpcError> {
    one_for_json(&call, call.args.id.len())?;
    let mut failed = false;
    for &number in &call.args.id {
        let (snapshot, text) = match call.tree.show(number).await {
            Ok(Some(shown)) => shown,
            Ok(None) => {
                failed = true;
                fail_one(&port, &call.command, number, "no such subagent").await?;
                continue;
            }
            Err(error) => {
                failed = true;
                fail_one(&port, &call.command, number, &error).await?;
                continue;
            }
        };
        if call.json {
            return json(&port, &snapshot).await;
        }
        out(&port, text).await?;
    }
    Ok(u8::from(failed))
}

async fn started(port: &RpcPort, json_output: bool, child: u64) -> Result<u8, RpcError> {
    if json_output {
        return json(port, &Started { subagent_id: child }).await;
    }
    out(port, format!("subagentId: {child}\n")).await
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
