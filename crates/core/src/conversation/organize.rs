//! The product's `jush conversation` group
//! (`crates/core-device-access/src/device_commands.rs`).
//!
//! An agent renames its conversation at once: the title is the
//! conversation's own, and the user renames it back as easily. Listing the
//! user's projects and conversations, reading one's transcript
//! (`history.rs`), sending a message to another's main agent and starting a
//! conversation reach only the user's own conversations, all of which the
//! user sees in the sidebar, stops and archives. An archived
//! conversation is read-only: `list`, `history` and `cost` read it, while
//! `send` refuses it so an archive keeps it from running again. Where the
//! conversation runs decides its project, so an agent moves it into or out of
//! one with `jush device move` (`device_commands.rs`).
//!
//! A conversation an agent starts (`new`) is the user's own, as one they
//! started: it takes the starting conversation's place and settings, and its
//! first message is the brief, an agent's message from the starting
//! conversation as `send` delivers one, so its agent can answer it.

use std::collections::HashMap;
use std::future::Future;
use std::rc::{Rc, Weak};

use jush_core_store::conversation_index::{ConversationRecord, ConversationStart, Creation, RecordChange};
use jush_conversation_lane_protocol::ClientContent;
use jush_shared_types::WorkflowChoice;
use jush_web_api_protocol::conversations::{ConversationPatch, ConversationStatus, ConversationTarget, FieldResult};
use jush_core_device_access::device_commands::conversation_of;
use jush_core_device_access::root_of;
use jush_agent_server::Wake;
use jush_device_interface::{Call, GroupBuilder, LeafBuilder, RpcError, RpcPort, TypedRpc};
use jush_shared_types::output::{self, Cell, Table};
use jush_shared_types::{AgentMessage, AgentMessageEvent, Attribution, BlockId, NodeId, Sender as AgentSender, SenderConversation, Timestamp};
use jush_web_api_protocol::devices::DeviceKind;
use jush_core_store::tree;
use jush_core_store::wakes::PendingWake;
use jush_core_store::workspaces::WorkspaceRecord;
use jush_web_api_protocol::ids::{ConversationId, DeviceId, ProjectId, WorkspaceId};
use jush_web_api_protocol::search::{RESULTS_MAX, SearchText};
use jush_core_store::Selection;
use jush_web_api_protocol::text::Trimmed;
use futures_util::future::LocalBoxFuture;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::cost_report::{ConversationCost, CostArgs, cost};
use super::history::{history_group, shell_word};
use super::search::{ListScope, search_records};
use jush_plugin_interface::conversation_name;
use crate::Core;

const SUMMARY: &str = "This conversation in the user's sidebar: rename it, and list the user's projects and conversations; send a message to another conversation, or start a new one; what a conversation's calls to the model cost; and transcripts, which history searches and reads: an agent's of this conversation, or of another conversation of the user.";

/// The group's entry in the model's capability index.
const ENTRY: &str = "Renames the conversation, lists projects and the user's conversations, sends messages to other conversations, starts new conversations, shows what a conversation cost, searches and reads transcripts of any agent, including those of other conversations.";

const COST_SUMMARY: &str = "Print what this conversation's calls to model vendors cost, or another conversation's with --conversation <id>: every agent's and the calls of none, such as a title's. Prices are in dollars at API prices, which a subscription's calls are priced at too, and are no bill. It prints the calls, the price and the share of the turn calls' prompt tokens the cache served, then tables: all, the last day and the last hour; by agent, 0 the main agent, with its profile; by model; by purpose (turn, compaction, title, suggested_replies, image, video, audio); the media made with the vendor's own cost in its currency; the subscription accounts that answered and how often an agent's calls moved to another; the cache misses by why; the calls not answered by how they ended. A table with nothing to show is left out. Each table counts the tokens sent uncached (input), written to the cache, read from it and the output. `jush conversation history cost` breaks one agent's down by turn and call.";

const RENAME_SUMMARY: &str = "Rename this conversation, as its title in the user's sidebar.";

const PROJECTS_SUMMARY: &str = "List the user's projects of every workspace: id, workspace, device, directory and name.";

const LIST_SUMMARY: &str = "List the user's conversations of every workspace, active and archived, newest change first, twenty to a page: id, title, workspace, project, status as the sidebar shows it (running, compacting, resuming, awaiting_commands, interrupted, error, stopped, completed or idle), when it was archived and the time of the last change. --archived lists only archived conversations, last archived first. With words, only those the app's Search finds with them in the title or the messages, fifty at most, which stderr says when more match. A conversation's id goes to `history --conversation` and `cost --conversation` to read it, and to `send` for an unarchived one; stderr names the next page.";

const SEND_SUMMARY: &str = "Send a message to the main agent of another conversation of the user that is not archived, by its id from list, or with --agent to another of its agents. A busy recipient takes it into its running turn; an idle one wakes. Returns once it is accepted, without waiting for an answer: the recipient answers, if it does, by sending to this conversation; with --wake-when-done, you wake when the work it starts there ends, with how its main agent's last turn ended and its answer.";

const NEW_SUMMARY: &str = "Start a new conversation of the user for a separate piece of work, which runs on its own in the user's sidebar: the brief on stdin is its first message, a message from this conversation, so its agent can answer with send. It starts in this conversation's device and directory, or in --project's, with this conversation's model and workflow, and is titled from the brief unless --title names it. Returns once the brief is taken, with the new conversation's id; with --wake-when-done, you wake when its first turn ends, with how it ended and its last answer.";

/// The input of `jush conversation rename`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RenameArgs {
    /// The new title
    #[schemars(length(min = 1))]
    title: String,
}

/// The input of `jush conversation send`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SendArgs {
    /// The conversation, by its id
    #[schemars(extend("patternDescription" = "a conversation's id, as jush conversation list shows it"))]
    conversation: ConversationId,
    /// The message
    message: String,
    /// Send to that agent of the conversation, by the number its message to you gives, instead of its main agent; one that has ended goes on with your message
    agent: Option<u64>,
    /// Wake this agent when the work the message starts ends, with how the main agent's last turn there ended and its answer; to wake each time the conversation finishes, `jush schedule create --when-done`
    #[serde(rename = "wake-when-done")]
    wake_when_done: Option<bool>,
}

/// The input of `jush conversation new`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NewArgs {
    /// The brief, the new conversation's first message
    message: String,
    /// Its title; generated from the brief when absent
    #[schemars(length(min = 1))]
    title: Option<String>,
    /// The project it starts in, by its id from `jush conversation projects`; this conversation's device and directory when absent
    project: Option<ProjectId>,
    /// Wake this agent when the conversation's first turn ends, with how it ended and its last answer; to wake each time it finishes, `jush schedule create --when-done`
    #[serde(rename = "wake-when-done")]
    wake_when_done: Option<bool>,
}

/// The input of a leaf that takes none.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

/// The `conversation` group, whose handlers act in `core`.
pub(crate) fn conversation_group(core: Weak<Core>) -> GroupBuilder {
    GroupBuilder::new("conversation", SUMMARY)
        .index_entry(ENTRY)
        .leaf(
            LeafBuilder::rpc("rename", RENAME_SUMMARY)
                .input::<RenameArgs>()
                .positionals(["title"])
                .bind(TypedRpc::new(verb(core.clone(), rename))),
        )
        .leaf(
            LeafBuilder::rpc("projects", PROJECTS_SUMMARY)
                .input::<NoArgs>()
                .json_output::<Vec<ListedProject>>()
                .bind(TypedRpc::new(verb(core.clone(), projects))),
        )
        .leaf(
            LeafBuilder::rpc("list", LIST_SUMMARY)
                .input::<ListArgs>()
                .positionals(["words"])
                .output("a table of the page's conversations; on stderr, the page and the list of the next page")
                .json_output::<Vec<ListedConversation>>()
                .bind(TypedRpc::new(verb(core.clone(), list))),
        )
        .leaf(
            LeafBuilder::rpc("send", SEND_SUMMARY)
                .input::<SendArgs>()
                .positionals(["conversation"])
                .stdin_field("message")
                .output("the conversation the message reached")
                .bind(TypedRpc::new(verb(core.clone(), send))),
        )
        .leaf(
            LeafBuilder::rpc("new", NEW_SUMMARY)
                .input::<NewArgs>()
                .stdin_field("message")
                .output("the conversation started, its title and id")
                .bind(TypedRpc::new(verb(core.clone(), new))),
        )
        .leaf(
            LeafBuilder::rpc("cost", COST_SUMMARY)
                .input::<CostArgs>()
                .output("the conversation's totals as labelled lines, with a table for each way they are broken down")
                .json_output::<ConversationCost>()
                .bind(TypedRpc::new(verb(core.clone(), cost))),
        )
        .group(history_group(core))
}

/// A handler over the live core, for the product's groups that act in it;
/// a call after the core closed fails.
pub(crate) fn verb<A, F, Fut>(
    core: Weak<Core>,
    run: F,
) -> impl Fn(Call<A>, RpcPort) -> LocalBoxFuture<'static, Result<u8, RpcError>>
where
    A: 'static,
    F: Fn(Rc<Core>, Call<A>, RpcPort) -> Fut + Clone + 'static,
    Fut: Future<Output = Result<u8, RpcError>> + 'static,
{
    move |call, port| {
        let core = core.upgrade();
        let run = run.clone();
        Box::pin(async move {
            let core =
                core.ok_or_else(|| RpcError::Failed("the backend is shutting down".into()))?;
            run(core, call, port).await
        })
    }
}

pub(crate) fn failed(error: impl ToString) -> RpcError {
    RpcError::Failed(error.to_string())
}

/// Arguments a handler refuses, such as a blank title: a usage error, which
/// the dispatcher tells with the leaf's usage, exit 2 (`crates/command-declarations/src/parse.rs`).
pub(crate) fn refused(message: impl ToString) -> RpcError {
    RpcError::Usage(message.to_string())
}

async fn rename(core: Rc<Core>, call: Call<RenameArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let conversation = conversation_of(&call.invocation)?;
    let title = Trimmed::from(call.args.title).into_string();
    if title.is_empty() {
        return Err(refused("the title is blank"));
    }
    core
        .transition(&conversation, RecordChange::Title(title.clone()).into())
        .await
        .map_err(failed)?;
    port.stdout(format!("Renamed this conversation to \u{201c}{title}\u{201d}.\n"))
        .await?;
    Ok(0)
}

/// Sends the message to the agent of the conversation `call` names, its main
/// agent unless `--agent` names another, as an agent's message from the
/// calling agent (`jush agent send`), and answers once it is in the
/// recipient's checkpoint.
async fn send(core: Rc<Core>, call: Call<SendArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let here = conversation_of(&call.invocation)?;
    let content = call.args.message.trim();
    if content.is_empty() {
        return Err(refused("the message is empty"));
    }
    let target = call.args.conversation.clone();
    let store = core.store();
    let recipient = match store.conversation(target.clone()).await.map_err(failed)? {
        Some(record) => record,
        // Another user's conversation is none of the caller's.
        _ => return Err(failed(format!("no conversation {target} (see `jush conversation list`)"))),
    };
    if recipient.id == here {
        return Err(failed("this is the sending conversation; `jush agent send` reaches its agents"));
    }
    if recipient.archived() {
        return Err(failed(format!("conversation {target} is archived, and only the user restores it")));
    }
    let sending = store.conversation(here.clone())
        .await
        .map_err(failed)?
        .ok_or_else(|| failed("the sending conversation is gone"))?;
    let wakes = call.args.wake_when_done == Some(true);
    let sender = sender_of(&core, &call, &sending, wakes, &port).await?;
    let name = conversation_name(&recipient.id, recipient.title.as_deref());
    let root = root_of(&recipient.id);
    let conversations = &core.store().databases();
    // The main agent is agent 0.
    let asked = call.args.agent.filter(|number| *number != 0);
    let to = match asked {
        None => root.clone(),
        Some(number) => conversations
            .read(&recipient.id, move |connection| tree::node_numbered(connection, number))
            .await
            .map_err(failed)?
            .flatten()
            .ok_or_else(|| failed(format!("{name} has no agent {number}")))?,
    };
    let took = deliver(&core, &sender, &recipient.id, &to, content).await.map_err(failed)?;
    let shown = match asked {
        None => name,
        Some(number) if took == to => format!("agent {number} of {name}"),
        // The agent asked for could not go on, so the agent above it took
        // the message (`AgentServer::wake`).
        Some(number) => {
            let above = if took == root {
                "the main agent".to_owned()
            } else {
                let node = took.clone();
                match conversations.read(&recipient.id, move |connection| tree::agent_number(connection, &node)).await {
                    Ok(Some(Some(above))) => format!("agent {above}"),
                    _ => "another agent".to_owned(),
                }
            };
            format!("{above} of {name}: agent {number} cannot go on, so the agent above it took the message")
        }
    };
    port.stdout(format!("Sent to {shown}.{}\n", woken(wakes))).await?;
    Ok(0)
}

/// The calling agent of `sending` as the sender of a message to another
/// conversation, checked before anything is sent: a side question's agent,
/// for one, sends none.
async fn sender_of<A>(
    core: &Core,
    call: &Call<A>,
    sending: &ConversationRecord,
    wakes: bool,
    port: &RpcPort,
) -> Result<Sender, RpcError> {
    let caller = call
        .invocation
        .caller
        .as_ref()
        .ok_or_else(|| failed("only an agent's command sends a message"))?;
    let root = root_of(&sending.id);
    core.ensure_tree_for_call(&sending.id, port).await.map_err(failed)?;
    let tree = core
        .agent()
        .tree(&root)
        .ok_or_else(|| failed("the sending conversation's agents are not running"))?;
    let (mut sender, origin) = if tree.node(&caller.node).is_some() {
        tree.sender_of(&caller.node, &caller.tool_use_id).map_err(failed)?
    } else if caller.turn.is_none() {
        let node = caller.node.clone();
        let record = core
            .store()
            .databases()
            .read(&sending.id, move |connection| tree::node_record(connection, &node))
            .await
            .map_err(failed)?
            .flatten()
            .ok_or_else(|| failed("this session is not in the agent directory"))?;
        let description = if record.parent.is_none() {
            "root session".to_owned()
        } else {
            record.description
        };
        let sender = AgentSender {
            id: caller.node.clone(),
            number: record.number,
            description,
            round: record.round,
            conversation: None,
        };
        (sender, None)
    } else {
        return Err(failed("this session is not in the agent directory"));
    };
    sender.conversation = Some(SenderConversation {
        id: root_of(&sending.id),
        title: sending.title.clone(),
        wakes,
    });
    Ok(Sender {
        sending: sending.id.clone(),
        node: caller.node.clone(),
        agent: sender,
        origin,
        attribution: caller.attribution(),
    })
}

/// Who sends a message to another conversation, as [`sender_of`] checked it.
struct Sender {
    sending: ConversationId,
    node: NodeId,
    agent: AgentSender,
    origin: Option<BlockId>,
    /// The labels and the assignment of the work of the call that ran the
    /// command, which the recipient's work then carries.
    attribution: Attribution,
}

impl Core {
    /// Wakes the agent `node` of the conversation with the message `message`
    /// builds for the agent that takes it (`AgentServer::wake`): an agent's
    /// message to another conversation, and the notice of its end
    /// (`wakes.rs`).
    ///
    /// Opens the conversation's tree, as an open does, when the tree is
    /// closed. Answers the agent that took it once the message is in its
    /// checkpoint.
    pub(crate) async fn wake_agent(
        &self,
        conversation: &ConversationId,
        node: &NodeId,
        message: &dyn Fn(&NodeId) -> AgentMessage,
    ) -> Result<NodeId, String> {
        let root = root_of(conversation);
        if self.agent().tree(&root).is_none() {
            // Counted before the open, so the close waits for it before the
            // agent shuts down.
            let _opening = self.tree_openers().token();
            if self.is_closing() {
                return Err("the backend is shutting down".into());
            }
            self.restore_tree(conversation).await?;
        }
        self.settle_failure_hold(conversation).await;
        self.agent().wake(&root, node, Wake::Notice(message)).await
    }
}

/// Wakes the agent `node` of the user's conversation `to` with `content`, an
/// agent's message from `sender`, as `send` and `new` deliver one, keeps the
/// wake it asks for with the agent that took it (`wakes.rs`), and answers
/// that agent.
///
/// The wake is kept once the message is admitted, so a message the
/// recipient holds on neither its path nor its queue was removed; the check
/// after keeping it settles a rest that came first.
async fn deliver(core: &Core, sender: &Sender, to: &ConversationId, node: &NodeId, content: &str) -> Result<NodeId, String> {
    let id = BlockId::try_from(uuid::Uuid::new_v4().to_string()).expect("a UUID is not empty");
    let timestamp = core.services().clock.now();
    let message = |recipient: &NodeId| AgentMessage {
        id: id.clone(),
        sender: Some(sender.agent.clone()),
        recipient_id: recipient.clone(),
        timestamp,
        content: content.to_owned(),
        event: AgentMessageEvent::Message {},
        origin: sender.origin.clone(),
        labels: sender.attribution.labels.clone(),
        assignment_id: sender.attribution.assignment_id.clone(),
    };
    let took = core.wake_agent(to, node, &message).await?;
    if sender.agent.conversation.as_ref().is_some_and(|conversation| conversation.wakes) {
        let wake = PendingWake {
            recipient: to.clone(),
            message: id.clone(),
            recipient_node: (took != root_of(to)).then(|| took.clone()),
            sender: sender.sending.clone(),
            sender_node: sender.node.clone(),
            notice: None,
            message_labels: sender.attribution.labels.clone(),
            message_assignment_id: sender.attribution.assignment_id.clone(),
        };
        core
            .store()
            .keep_wake(wake.clone())
            .await
            .map_err(|error| format!("the message was delivered, but its wake was not kept: {error}"))?;
        core.check_kept_wake(&wake).await;
    }
    tracing::info!(
        event = "agent_message.sent",
        conversation = %sender.sending,
        from_node = %sender.node,
        to_conversation = %to,
        kind = "conversation",
        message = %id,
        "an agent's message to another conversation was accepted"
    );
    Ok(took)
}

/// Starts a conversation of the user with the brief, where the calling
/// conversation works or in the project `--project` names, and answers once
/// the brief is taken. Once the conversation exists, a step that fails after
/// it names it, so the agent sends the brief again with `send` rather than
/// starting another.
async fn new(core: Rc<Core>, call: Call<NewArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let here = conversation_of(&call.invocation)?;
    let content = call.args.message.trim().to_owned();
    if content.is_empty() {
        return Err(refused("the brief is empty"));
    }
    let title = call.args.title.as_deref().map(str::trim).filter(|title| !title.is_empty());
    let store = core.store();
    let starting = store.conversation(here.clone())
        .await
        .map_err(failed)?
        .ok_or_else(|| failed("the starting conversation is gone"))?;
    let wakes = call.args.wake_when_done == Some(true);
    let sender = sender_of(&core, &call, &starting, wakes, &port).await?;
    let (workspace, target, workflow) = match &call.args.project {
        Some(id) => {
            let projects = store.projects().await.map_err(failed)?;
            let project = projects
                .iter()
                .find(|project| project.id == *id)
                .ok_or_else(|| failed(format!("no project {id} (see `jush conversation projects`)")))?;
            let same = matches!(&starting.target, Selection::Project { project_id, .. } if project_id == id);
            // A workflow is a file of its project: another project's
            // conversation takes the user's settings instead, unless
            // subagents were off.
            let workflow = match &starting.workflow {
                WorkflowChoice::Workflow { .. } if !same => WorkflowChoice::Default,
                workflow => workflow.clone(),
            };
            (project.workspace.clone(), ConversationTarget::Project { project_id: id.clone() }, workflow)
        }
        None => (starting.workspace.clone(), place_of(&core, &starting).await?, starting.workflow.clone()),
    };
    let start = ConversationStart {
        workspace,
        title: title.map(str::to_owned),
        pinned: false,
        target,
        model: starting.model.clone(),
        workflow: workflow.clone(),
        browser_profile: starting.browser_profile.clone(),
        system_prompt: starting.system_prompt.clone(),
        commands: starting.commands.clone(),
        plugin_versions: starting.plugin_versions.clone(),
        project_instructions: starting.project_instructions,
        context_limit: starting.context_limit,
    };
    let id = ConversationId::try_from(uuid::Uuid::new_v4().to_string()).expect("a UUID is a conversation's id");
    let record = match core.create_started(id.clone(), start).await.map_err(failed)? {
        Creation::Created(record) => record,
        created => return Err(failed(format!("the conversation was not created: {created:?}"))),
    };
    let unsent = |step: &str, reason: String| {
        failed(format!(
            "started conversation {id}, but {step}: {reason}; send it the brief with `jush conversation send {id}`"
        ))
    };
    // A new conversation in a linked worktree reads a workflow from the
    // worktree, as its menu lists them before it exists; this one keeps the
    // choice its starting conversation made.
    if record.workflow != workflow {
        let patch = ConversationPatch { workflow: Some(workflow), ..ConversationPatch::default() };
        let update = core
            .apply_patch(&record.id, patch)
            .await
            .map_err(|error| unsent("its workflow was not kept", error.to_string()))?;
        let refused = update.iter().flat_map(|update| &update.results).find_map(|result| match result {
            FieldResult::Failed { message, .. } => Some(message.clone()),
            _ => None,
        });
        if let Some(message) = refused {
            return Err(unsent("its workflow was not kept", message));
        }
    }
    // The title is the brief's start until one is generated; a failed write
    // of it leaves the placeholder, as for any first message.
    if title.is_none()
        && let Err(error) = core
            .title_first_message(&record, &[ClientContent::Text { text: content.clone() }])
            .await
    {
        tracing::warn!(event = "conversation.title_failed", conversation = %id, %error, "a started conversation was not titled");
    }
    deliver(&core, &sender, &record.id, &root_of(&record.id), &content)
        .await
        .map_err(|reason| unsent("the brief was not delivered", reason))?;
    let shown = match title {
        Some(title) => Some(title.to_owned()),
        None => store.conversation(record.id.clone()).await.ok().flatten().and_then(|record| record.title),
    };
    let name = conversation_name(&record.id, shown.as_deref());
    port.stdout(format!("Started {name}.{}\n", woken(wakes))).await?;
    Ok(0)
}

/// What `send` and `new` add when the message wakes its sender.
fn woken(wakes: bool) -> &'static str {
    if wakes { " This agent wakes when the work the message starts there ends." } else { "" }
}

/// Where `starting` works, as a new conversation is to start there: its
/// device and directory, the worktree it works in included, and on the Cloud
/// its own directory, as a Fork keeps it (`fork.rs`).
async fn place_of(core: &Core, starting: &ConversationRecord) -> Result<ConversationTarget, RpcError> {
    let resolved = core.device_core().resolve_target(starting).await.map_err(failed)?;
    Ok(match &starting.target {
        Selection::Cloud { path: None } => ConversationTarget::Cloud {
            path: Some(resolved.path().to_owned()),
        },
        // A worktree is named by its directory, which selects it in its
        // project: the Cloud's as a Cloud directory.
        Selection::Project { device_id, worktree: Some(worktree), .. } => {
            let device = core.store().device(device_id.clone()).await.map_err(failed)?;
            match device {
                Some(device) if device.kind == DeviceKind::Managed => ConversationTarget::Cloud {
                    path: Some(worktree.path.clone()),
                },
                _ => ConversationTarget::Device {
                    device_id: device_id.clone(),
                    path: worktree.path.clone(),
                },
            }
        }
        selection => selection.shown(&resolved),
    })
}

/// A project as `jush conversation projects` lists it.
#[derive(Serialize, JsonSchema)]
struct ListedProject {
    id: String,
    name: String,
    /// The name of the workspace it is in.
    workspace: String,
    /// The name of the device it is on.
    device: String,
    /// Its directory on that device.
    directory: String,
}

async fn projects(core: Rc<Core>, call: Call<NoArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let kept = core
        .store().projects()
        .await
        .map_err(failed)?;
    let workspaces = core.store().workspaces().await.map_err(failed)?;
    let mut projects = Vec::new();
    for project in &kept {
        projects.push(ListedProject {
            id: project.id.to_string(),
            name: project.name.clone(),
            workspace: workspace_name(&workspaces, &project.workspace),
            device: core.device_name(&project.device).await,
            directory: project.path.clone(),
        });
    }
    if call.invocation.json {
        let text = serde_json::to_string(&projects).map_err(failed)?;
        port.stdout(text + "\n").await?;
        return Ok(0);
    }
    let mut table = Table::new(["id", "workspace", "device", "directory", "name"]);
    for project in &projects {
        table.row([
            project.id.as_str(),
            project.workspace.as_str(),
            project.device.as_str(),
            project.directory.as_str(),
            project.name.as_str(),
        ]);
    }
    port.stdout(table.render()).await?;
    Ok(0)
}

/// The input of `jush conversation list`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    /// Words the title or the messages hold, as the app's Search finds them
    words: Option<Vec<String>>,
    /// List only archived conversations, last archived first
    archived: Option<bool>,
    /// The page, from 1; twenty conversations to a page
    #[schemars(range(min = 1))]
    page: Option<u64>,
}

/// A conversation as `jush conversation list` lists it.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ListedConversation {
    id: ConversationId,
    /// Null while it has none.
    title: Option<String>,
    /// The name of the workspace it is in.
    workspace: String,
    /// The name of its project; null when it runs in none.
    project: Option<String>,
    /// Where it stands, as its sidebar row shows it.
    status: ConversationStatus,
    /// When it was archived; null while it is not.
    archived_at: Option<Timestamp>,
    /// When it last changed.
    changed_at: Timestamp,
}

/// How many conversations a page of `list` shows.
const LISTED_PER_PAGE: usize = 20;

async fn list(core: Rc<Core>, call: Call<ListArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let only_archived = call.args.archived == Some(true);
    let scope = if only_archived { ListScope::Archived } else { ListScope::All };
    let given = call.args.words.clone().unwrap_or_default();
    let words = given.join(" ");
    // Whether the app's Search stopped at its most: more may match.
    let mut capped = false;
    let mut records = if words.trim().is_empty() {
        scope.load(core.store()).await.map_err(failed)?
    } else {
        let query = SearchText::try_from(words).map_err(|error| refused(error))?;
        let records = search_records(core.store(), &query, scope).await.map_err(failed)?;
        capped = records.len() >= RESULTS_MAX;
        records
    };
    scope.sort(&mut records);
    let pages = records.len().div_ceil(LISTED_PER_PAGE).max(1);
    let page = usize::try_from(call.args.page.unwrap_or(1)).unwrap_or(usize::MAX);
    if page > pages {
        return Err(failed(format!("the list has {pages} pages")));
    }
    let projects = core.store().projects().await.map_err(failed)?;
    let mut project_names: HashMap<ProjectId, Option<String>> = projects
        .into_iter()
        .map(|project| (project.id, Some(project.name)))
        .collect();
    let workspaces = core.store().workspaces().await.map_err(failed)?;
    let mut listed: Vec<ListedConversation> = Vec::with_capacity(LISTED_PER_PAGE);
    for record in records.iter().skip((page - 1) * LISTED_PER_PAGE).take(LISTED_PER_PAGE) {
        let project = match &record.target {
            Selection::Project { project_id, .. } => match project_names.get(project_id) {
                Some(name) => name.clone(),
                None => {
                    // An archived conversation keeps its project after the
                    // project is deleted from the sidebar; `project()` reads
                    // deleted rows too.
                    let name = core
                        .store()
                        .project(project_id.clone())
                        .await
                        .map_err(failed)?
                        .map(|project| project.name);
                    project_names.insert(project_id.clone(), name.clone());
                    name
                }
            },
            _ => None,
        };
        listed.push(ListedConversation {
            id: record.id.clone(),
            title: record.title.clone(),
            workspace: workspace_name(&workspaces, &record.workspace),
            project,
            status: core.conversation_status(&record.id).await,
            archived_at: record.archived_at,
            changed_at: record.updated_at,
        });
    }
    if page < pages {
        let archived = if only_archived { " --archived" } else { "" };
        let quoted: Vec<String> = given.iter().map(|word| shell_word(word)).collect();
        let words = if quoted.is_empty() { String::new() } else { format!(" -- {}", quoted.join(" ")) };
        let command = call.invocation.path.join(" ");
        port.stderr(output::note(
            &command,
            &format!("page {page} of {pages}; next: jush conversation list{archived} --page {}{words}", page + 1),
        ))
        .await?;
    }
    if capped {
        let command = call.invocation.path.join(" ");
        port.stderr(output::note(
            &command,
            &format!("the search found its most, {RESULTS_MAX} conversations; more may match, so add words to narrow it"),
        ))
        .await?;
    }
    if call.invocation.json {
        let text = serde_json::to_string(&listed).map_err(failed)?;
        port.stdout(text + "\n").await?;
        return Ok(0);
    }
    let mut table = Table::new(["id", "title", "workspace", "project", "status", "archived", "changed"]);
    for conversation in &listed {
        table.row::<Cell>([
            conversation.id.as_str().into(),
            conversation.title.as_deref().into(),
            conversation.workspace.as_str().into(),
            conversation.project.as_deref().into(),
            status_name(conversation.status).into(),
            conversation.archived_at.into(),
            conversation.changed_at.into(),
        ]);
    }
    port.stdout(table.render()).await?;
    Ok(0)
}

/// A status as `list` prints it, the name its JSON gives it.
fn status_name(status: ConversationStatus) -> String {
    match serde_json::to_value(status) {
        Ok(serde_json::Value::String(name)) => name,
        _ => format!("{status:?}"),
    }
}

/// The name of the workspace `id` of `workspaces`, as Jush's commands say it.
fn workspace_name(workspaces: &[WorkspaceRecord], id: &WorkspaceId) -> String {
    workspaces
        .iter()
        .find(|workspace| workspace.id == *id)
        .map_or_else(|| id.to_string(), |workspace| workspace.shown_name().to_owned())
}

impl Core {
    /// A device's name, or Cloud for the user's Cloud, as Jush's commands
    /// name it.
    pub(crate) async fn device_name(&self, device: &DeviceId) -> String {
        match self.store().device(device.clone()).await {
            Ok(Some(record)) if record.kind == DeviceKind::Managed => "Cloud".to_owned(),
            Ok(Some(record)) => record.name,
            _ => device.to_string(),
        }
    }
}
