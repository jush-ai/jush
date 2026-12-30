//! The product's `jush conversation` group
//! (`crates/backend-device-access/src/device_commands.rs`).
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

use jush_backend_database::conversation_index::{ConversationRecord, ConversationStart, Creation, RecordChange};
use jush_conversation_lane_protocol::ClientContent;
use jush_shared_types::WorkflowChoice;
use jush_web_api_protocol::conversations::{ConversationPatch, ConversationStatus, ConversationTarget, FieldResult};
use jush_backend_device_access::attachment_commands;
use jush_backend_device_access::device_commands::conversation_of;
use jush_backend_device_access::root_of;
use jush_agent_server::Wake;
use jush_agent_session::Notice;
use jush_shared_gates::{GateLease, Purpose};
use jush_device_interface::{Call, GroupBuilder, LeafBuilder, RpcError, RpcPort, TypedRpc};
use jush_shared_types::output::{self, Cell, Table};
use jush_shared_types::{AgentMessage, AgentMessageEvent, BlockId, NodeId, Sender as AgentSender, SenderConversation, Timestamp};
use jush_web_api_protocol::devices::DeviceKind;
use jush_backend_database::wakes::{PendingWake, WakeState};
use jush_backend_database::workspaces::WorkspaceRecord;
use jush_web_api_protocol::ids::{ConversationId, DeviceId, ProjectId, WorkspaceId};
use jush_web_api_protocol::search::{RESULTS_MAX, SearchText};
use jush_backend_database::Selection;
use jush_web_api_protocol::text::Trimmed;
use futures_util::future::LocalBoxFuture;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tracing::Instrument;

use super::cost_report::{ConversationCost, CostArgs, cost};
use super::failure_waits::FailureLook;
use super::history::{history_group, shell_word};
use super::search::{ListScope, search_records};
use crate::schedules::message::Finished;
use crate::shard::Shard;

const SUMMARY: &str = "This conversation in the user's sidebar: rename it, and list the user's projects and conversations; send a message to another conversation, or start a new one; what a conversation's calls to the model cost; and transcripts, which history searches and reads: an agent's of this conversation, or of another conversation of the user.";

/// The group's entry in the model's capability index.
const ENTRY: &str = "Renames the conversation, lists projects and the user's conversations, sends messages to other conversations, starts new conversations, shows what a conversation cost, searches and reads transcripts of any agent, including those of other conversations.";

const COST_SUMMARY: &str = "Print what this conversation's calls to model vendors cost, or another conversation's with --conversation <id>: every agent's and the calls of none, such as a title's. Prices are in dollars at API prices, which a subscription's calls are priced at too, and are no bill. It prints the calls, the price and the share of the turn calls' prompt tokens the cache served, then tables: all, the last day and the last hour; by agent, 0 the main agent, with its profile; by model; by purpose (turn, compaction, title, suggested_replies, image, video, audio); the media made with the vendor's own cost in its currency; the subscription accounts that answered and how often an agent's calls moved to another; the cache misses by why; the calls not answered by how they ended. A table with nothing to show is left out. Each table counts the tokens sent uncached (input), written to the cache, read from it and the output. `jush conversation history cost` breaks one agent's down by turn and call.";

const RENAME_SUMMARY: &str = "Rename this conversation, as its title in the user's sidebar.";

const PROJECTS_SUMMARY: &str = "List the user's projects of every workspace: id, workspace, device, directory and name.";

const LIST_SUMMARY: &str = "List the user's conversations of every workspace, active and archived, newest change first, twenty to a page: id, title, workspace, project, status as the sidebar shows it (running, compacting, resuming, awaiting_commands, interrupted, error, stopped, completed or idle), when it was archived and the time of the last change. --archived lists only archived conversations, last archived first. With words, only those the app's Search finds with them in the title or the messages, fifty at most, which stderr says when more match. A conversation's id goes to `history --conversation` and `cost --conversation` to read it, and to `send` for an unarchived one; stderr names the next page.";

const SEND_SUMMARY: &str = "Send a message to the main agent of another conversation of the user that is not archived, by its id from list, or with --agent to another of its agents. An attachment it names as <attachment id=\"a3\" /> goes along. A busy recipient takes it into its running turn; an idle one wakes, at the latest when its provider's limit resets. Returns once the message is saved, without waiting for an answer: the recipient answers, if it does, by sending to this conversation; with --wake-when-done, you get the outcome and last answer when that work ends. A stopped or reassigned subagent gets no reply. Retry only if the command says the message was not sent. No result leaves delivery unknown.";

const NEW_SUMMARY: &str = "Start a new conversation of the user for a separate piece of work, which runs on its own in the user's sidebar: the brief on stdin is its first message, a message from this conversation, so its agent can answer with send. An attachment it names as <attachment id=\"a3\" /> goes along. It starts in this conversation's device and directory, or in --project's, with this conversation's model and workflow, and is titled from the brief unless --title names it. Returns once the brief is saved, with the new conversation's id; with --wake-when-done, you get the outcome and last answer when its first turn ends. A stopped or reassigned subagent gets no reply.";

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
    /// Send to that subagent of the conversation, by its number there, instead of its main agent; one that has ended goes on with your message
    agent: Option<u64>,
    /// Wake for the outcome and last answer, except for a stopped or reassigned subagent. For every finish, use `jush schedule create --when-done`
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
    /// Wake for the first turn's outcome and answer, except for a stopped or reassigned subagent. For every finish, use `jush schedule create --when-done`
    #[serde(rename = "wake-when-done")]
    wake_when_done: Option<bool>,
}

/// The input of a leaf that takes none.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

/// The `conversation` group, whose handlers act in `shard`.
pub(crate) fn conversation_group(shard: Weak<Shard>) -> GroupBuilder {
    GroupBuilder::new("conversation", SUMMARY)
        .index_entry(ENTRY)
        .leaf(
            LeafBuilder::rpc("rename", RENAME_SUMMARY)
                .input::<RenameArgs>()
                .positionals(["title"])
                .bind(TypedRpc::new(verb(shard.clone(), rename))),
        )
        .leaf(
            LeafBuilder::rpc("projects", PROJECTS_SUMMARY)
                .input::<NoArgs>()
                .json_output::<Vec<ListedProject>>()
                .bind(TypedRpc::new(verb(shard.clone(), projects))),
        )
        .leaf(
            LeafBuilder::rpc("list", LIST_SUMMARY)
                .input::<ListArgs>()
                .positionals(["words"])
                .success_output("a table of the page's conversations; on stderr, the page and the list of the next page")
                .json_output::<Vec<ListedConversation>>()
                .bind(TypedRpc::new(verb(shard.clone(), list))),
        )
        .leaf(
            LeafBuilder::rpc("send", SEND_SUMMARY)
                .input::<SendArgs>()
                .positionals(["conversation"])
                .stdin_field("message")
                .success_output("the conversation the message reached")
                .bind(TypedRpc::new(verb(shard.clone(), send))),
        )
        .leaf(
            LeafBuilder::rpc("new", NEW_SUMMARY)
                .input::<NewArgs>()
                .stdin_field("message")
                .success_output("the conversation started, its title and id")
                .bind(TypedRpc::new(verb(shard.clone(), new))),
        )
        .leaf(
            LeafBuilder::rpc("cost", COST_SUMMARY)
                .input::<CostArgs>()
                .success_output("the conversation's totals as labelled lines, with a table for each way they are broken down")
                .json_output::<ConversationCost>()
                .bind(TypedRpc::new(verb(shard.clone(), cost))),
        )
        .group(history_group(shard))
}

/// A handler over the live shard, for the product's groups that act in it;
/// a call after the shard closed fails.
pub(crate) fn verb<A, F, Fut>(
    shard: Weak<Shard>,
    run: F,
) -> impl Fn(Call<A>, RpcPort) -> LocalBoxFuture<'static, Result<u8, RpcError>>
where
    A: 'static,
    F: Fn(Rc<Shard>, Call<A>, RpcPort) -> Fut + Clone + 'static,
    Fut: Future<Output = Result<u8, RpcError>> + 'static,
{
    move |call, port| {
        let shard = shard.upgrade();
        let run = run.clone();
        Box::pin(async move {
            let shard =
                shard.ok_or_else(|| RpcError::Failed("the backend is shutting down".into()))?;
            run(shard, call, port).await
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

async fn rename(shard: Rc<Shard>, call: Call<RenameArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let conversation = conversation_of(&call.invocation)?;
    let title = Trimmed::from(call.args.title).into_string();
    if title.is_empty() {
        return Err(refused("the title is blank"));
    }
    shard
        .transition(&conversation, RecordChange::Title(title.clone()).into())
        .await
        .map_err(failed)?;
    port.stdout(format!("Renamed this conversation to \u{201c}{title}\u{201d}.\n"))
        .await?;
    Ok(0)
}

/// Only failures before delivery are safe to retry. In particular, a
/// failure to write the result to the caller isn't a rejected message.
async fn send(shard: Rc<Shard>, call: Call<SendArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let content = call.args.message.trim();
    if content.is_empty() {
        return Err(refused("the message is empty"));
    }
    let (sender, target, shown) = address(&shard, &call, &port).await.map_err(|error| match error {
        RpcError::Failed(reason) => failed(DeliveryError::Unsent(reason)),
        other => other,
    })?;
    let receipt = deliver(&shard, &sender, &target, content).await.map_err(failed)?;
    let sent = match receipt.waits_until {
        Some(until) => delivered(&shown, until),
        None => format!("Sent to {shown}."),
    };
    port.stdout(format!("{sent}{}\n", sender.wake_note())).await?;
    Ok(0)
}

async fn address(
    shard: &Shard, call: &Call<SendArgs>, port: &RpcPort,
) -> Result<(Sender, ConversationId, String), RpcError> {
    let here = conversation_of(&call.invocation)?;
    let control = &shard.services().control;
    let recipient = shard.active_recipient(&call.args.conversation).await.map_err(failed)?;
    if recipient.id == here {
        return Err(failed("this is the sending conversation; `jush agent send` reaches its agents"));
    }
    let sending = control
        .conversation(here.clone())
        .await
        .map_err(failed)?
        .ok_or_else(|| failed("the sending conversation is gone"))?;
    let wakes = call.args.wake_when_done == Some(true);
    let sender = sender_of(shard, call, &sending, wakes, port).await?;
    let name = Finished::name_of(&recipient.id, recipient.title.as_deref());
    // The main agent is agent 0.
    let asked = call.args.agent.filter(|number| *number != 0);
    let target_conv = match asked {
        None => recipient.id.clone(),
        Some(number) => {
            let (sub, _) = control
                .subagent_by_root_number(recipient.id.clone(), number)
                .await
                .map_err(failed)?
                .ok_or_else(|| failed(format!("{name} has no agent {number}")))?;
            sub.conversation_id
        }
    };
    let shown = match asked {
        None => name,
        Some(number) => format!("agent {number} of {name}"),
    };
    Ok((sender, target_conv, shown))
}

/// The calling agent of `sending` as the sender of a message to another
/// conversation, checked before anything is sent: a side question's agent,
/// for one, sends none.
async fn sender_of<A>(
    shard: &Shard,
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
    shard.ensure_tree_for_call(&sending.id, port).await.map_err(failed)?;
    let tree = shard
        .agent()
        .tree(&root)
        .ok_or_else(|| failed("the sending conversation's agents are not running"))?;
    if caller.node != root {
        return Err(failed("a side question cannot send messages to another conversation"));
    }
    let (number, description, round) = match &sending.subagent {
        Some(sub) => (sub.number, sending.title.clone().unwrap_or_default(), sub.round),
        None => (0, "root session".to_owned(), 1),
    };
    let agent = AgentSender {
        id: caller.node.clone(),
        number,
        description,
        round,
        conversation: Some(SenderConversation { id: root, title: sending.title.clone(), wakes }),
    };
    Ok(Sender {
        sending: sending.id.clone(), agent, job: call.invocation.job_id.clone(),
        reply_generation: sending.role.reply_generation,
        origin: tree.root().session().call_block(&caller.tool_use_id),
    })
}

/// Who sends a message to another conversation, as [`sender_of`] checked it.
struct Sender {
    sending: ConversationId,
    agent: AgentSender,
    job: String,
    reply_generation: u64,
    origin: Option<BlockId>,
}

impl Sender {
    fn asks_for_reply(&self) -> bool {
        self.agent.conversation.as_ref().is_some_and(|conversation| conversation.wakes)
    }

    fn address(&self) -> jush_agent_store::ReplyAddress {
        jush_agent_store::ReplyAddress { round: self.agent.round, generation: self.reply_generation }
    }

    fn wake_note(&self) -> &'static str {
        if !self.asks_for_reply() { return "" }
        " This agent wakes when that work ends, unless stopped or reassigned."
    }
}

/// What the shard tells of a message from outside a conversation's tree.
pub(crate) struct Delivery {
    /// The agent that took it.
    pub(crate) node: NodeId,
    /// The agent's failed turn holds it and goes on with it at this time, when
    /// its vendor takes requests again; none once it woke the agent.
    pub(crate) waits_until: Option<Timestamp>,
}

/// What the sender reads of a message that `shown` holds until its vendor
/// takes requests again.
pub(crate) fn delivered(shown: &str, until: Timestamp) -> String {
    format!(
        "Delivered to {shown}. Its provider refuses requests until {}; it goes on with the message then.",
        output::instant(until)
    )
}

impl Shard {
    pub(super) async fn open_for_input(&self, conversation: &ConversationId) -> Result<(), String> {
        let root = root_of(conversation);
        if self.agent().tree(&root).is_none() {
            if self.is_closing() {
                return Err("the backend is shutting down".into());
            }
            self.restore_tree(conversation).await?;
        }
        Ok(())
    }

    /// Delivers an ordinary message or an append. A requested reply and
    /// an automatic report go through their respective assignment gates.
    ///
    /// Opens the conversation's tree, as an open does, when the tree is
    /// closed. Answers the agent that took it once the message is in its
    /// checkpoint.
    pub(crate) async fn wake_agent(
        &self,
        conversation: &ConversationId,
        notice: Notice<'_>,
        message: &dyn Fn(&NodeId) -> AgentMessage,
    ) -> Result<Delivery, String> {
        // Even after opening, admission may have to look up a message
        // before the current window. Shutdown must see the resulting turn.
        let sending = self.use_trees().ok_or("the backend is shutting down")?;
        self.open_for_input(conversation).await?;
        let root = root_of(conversation);
        let resuming = self.settle_failure_hold(conversation).await;
        let message = message(&root);
        let receipt = if notice.ordinary(&message) {
            let receiving = self.hold_for_delivery(conversation).await?;
            // The session finishes a started write even if the RPC goes
            // away. Keep both holds until it has published or refused it.
            let shard = self.this();
            self.tasks().spawn_local(async move {
                let _held = (sending, receiving);
                shard.agent().wake(&root, Wake::Notice(Notice::Message, message)).await
            }.in_current_span()).await.expect("the shard finishes delivery")?
        } else {
            self.agent().wake(&root, Wake::Notice(notice, message)).await?
        };
        // A turn that failed as the message came may hold it before the shard
        // looked at its failure.
        let waits_until = if receipt.held && !resuming {
            match self.look_at_failure(conversation).await {
                FailureLook::Waits(until) => Some(until),
                FailureLook::GoesOn | FailureLook::Rests => None,
            }
        } else {
            None
        };
        Ok(Delivery { node: receipt.node, waits_until })
    }

    /// An archive may have won during the attachment copy or the open.
    /// Check under its gate, not just when resolving the address. A private
    /// member can be archived with its root even when addressed directly.
    async fn hold_for_delivery(&self, to: &ConversationId) -> Result<(GateLease, Option<GateLease>), String> {
        let hold = |id: &ConversationId| self.conversations().slot(id).file_gate()
            .try_enter(Purpose::Demand).ok_or_else(|| format!("conversation {id} is being closed"));
        let recipient = hold(to)?;
        let record = self.active_recipient(to).await?;
        let parent = if record.pool.is_none()
            && let Some(root) = record.subagent.as_ref().and_then(|member| member.root_conversation_id.as_ref())
        {
            let parent = hold(root)?;
            self.active_recipient(root).await?;
            Some(parent)
        } else {
            None
        };
        Ok((recipient, parent))
    }

    async fn active_recipient(&self, id: &ConversationId) -> Result<ConversationRecord, String> {
        let record = self.services().control.conversation(id.clone()).await.map_err(|error| error.to_string())?
            .filter(|record| record.owner == *self.user())
            .ok_or_else(|| format!("no conversation {id} (see `jush conversation list`)"))?;
        if record.archived() {
            return Err(format!("conversation {id} is archived, and only the user restores it"));
        }
        Ok(record)
    }

    /// Gives `to` the attachments of `from` that `text`, a message between
    /// their agents, names, and answers `text` with the numbers they have in
    /// `to` (`attachment_commands::carry`).
    ///
    /// Called where a message is written, before it is sent or kept, so one
    /// delivered again names the same numbers.
    pub(crate) async fn carry_attachments(
        &self,
        from: &ConversationId,
        to: &ConversationId,
        text: &str,
    ) -> Result<String, String> {
        attachment_commands::carry(self.device_shard(), from, to, text)
            .await
            .map_err(|error| format!("the attachments the message names were not carried: {error}"))
    }

    /// A requested reply or a subscription answer still goes through when
    /// copying fails. Unlike a report, it won't retry the copy.
    pub(crate) async fn carry_attachments_of_notice(
        &self,
        from: &ConversationId,
        to: &ConversationId,
        text: String,
    ) -> String {
        match self.carry_attachments(from, to, &text).await {
            Ok(carried) => carried,
            Err(error) => {
                tracing::warn!(event = "attachment.carry_failed", conversation = %from, to_conversation = %to, %error, "a notice goes without the attachments it names");
                jush_backend_database::conversation_attachments::without_files(&text)
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum DeliveryError {
    #[error("message not sent. You can retry after fixing the problem: {0}")]
    Unsent(String),
    #[error("the message was delivered. Don't send it again: {0}")]
    NoReply(String),
}

/// Wakes the root of the user's conversation `to` with `content`, an
/// agent's message from `sender`, as `send` and `new` deliver one, keeps the
/// wake it asks for with the agent that took it (`wakes.rs`), and answers
/// that agent.
///
/// The wake is kept once the message is admitted, so a message the
/// recipient holds on neither its path nor its queue was removed; the check
/// after keeping it settles a rest that came first.
async fn deliver(shard: &Shard, sender: &Sender, to: &ConversationId, content: &str) -> Result<Delivery, DeliveryError> {
    let content = shard.carry_attachments(&sender.sending, to, content).await.map_err(DeliveryError::Unsent)?;
    let id = BlockId::try_from(uuid::Uuid::new_v4().to_string()).expect("a UUID is not empty");
    let timestamp = shard.services().clock.now();
    let message = |recipient: &NodeId| AgentMessage {
        id: id.clone(),
        sender: Some(sender.agent.clone()),
        recipient_id: recipient.clone(),
        timestamp,
        content: content.clone(),
        event: AgentMessageEvent::Message {},
        origin: sender.origin.clone(),
    };
    let receipt = shard.wake_agent(to, Notice::Message, &message).await.map_err(DeliveryError::Unsent)?;
    tracing::info!(
        event = "agent_message.sent",
        conversation = %sender.sending,
        from_node = %sender.agent.id,
        to_conversation = %to,
        kind = "conversation",
        message = %id,
        waits_until_ms = receipt.waits_until.map(|until| until.as_millisecond()),
        "an agent's message to another conversation was accepted"
    );
    if sender.asks_for_reply() {
        let wake = PendingWake {
            recipient: to.clone(),
            message: id.clone(),
            recipient_node: (receipt.node != root_of(to)).then(|| receipt.node.clone()),
            sender: sender.sending.clone(),
            sender_node: sender.agent.id.clone(),
            reply_to: Some(sender.address()),
            state: WakeState::Waiting,
        };
        let kept = shard.services().control.keep_wake(wake.clone(), sender.job.clone())
            .await
            .map_err(|error| DeliveryError::NoReply(format!("the request for a reply could not be saved: {error}")))?;
        if !kept {
            tracing::info!(event = "wake.revoked", sender = %wake.sender, message = %id, reason = "sending_job_changed");
            return Err(DeliveryError::NoReply("the sending job can no longer request a reply".to_owned()));
        }
        shard.check_kept_wake(wake);
    }
    Ok(receipt)
}

/// Starts a conversation of the user with the brief, where the calling
/// conversation works or in the project `--project` names, and answers once
/// the brief is taken. Once the conversation exists, a step that fails after
/// it names it. Suggest sending the brief only if it never arrived.
async fn new(shard: Rc<Shard>, call: Call<NewArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let here = conversation_of(&call.invocation)?;
    let content = call.args.message.trim().to_owned();
    if content.is_empty() {
        return Err(refused("the brief is empty"));
    }
    let title = call.args.title.as_deref().map(str::trim).filter(|title| !title.is_empty());
    let control = &shard.services().control;
    let starting = control
        .conversation(here.clone())
        .await
        .map_err(failed)?
        .ok_or_else(|| failed("the starting conversation is gone"))?;
    let wakes = call.args.wake_when_done == Some(true);
    let sender = sender_of(&shard, &call, &starting, wakes, &port).await?;
    let starting_in_pool = starting.pool.is_some()
        || matches!(
            shard.effective_workflow_of(&starting).await,
            Ok(super::agents::EffectiveWorkflow::ProjectPool { .. })
        );
    let (workspace, target, workflow) = match &call.args.project {
        Some(id) => {
            let projects = control.projects(shard.user().clone()).await.map_err(failed)?;
            let project = projects
                .iter()
                .find(|project| project.id == *id)
                .ok_or_else(|| failed(format!("no project {id} (see `jush conversation projects`)")))?;
            let same = matches!(&starting.target, Selection::Project { project_id, .. } if project_id == id);
            // A workflow is a file of its project: another project's
            // conversation takes the user's settings instead, unless
            // subagents were off. A pool worker does not copy the pool workflow
            // onto a new top-level conversation.
            let workflow = if starting_in_pool {
                let prefs = control.preferences(shard.user().clone()).await.map_err(failed)?;
                super::starting::starting_choices(&prefs, Some(project)).workflow
            } else {
                match &starting.workflow {
                    WorkflowChoice::Workflow { .. } if !same => WorkflowChoice::Default,
                    workflow => workflow.clone(),
                }
            };
            (project.workspace.clone(), ConversationTarget::Project { project_id: id.clone() }, workflow)
        }
        None => {
            let target = place_of(&shard, &starting).await?;
            let workflow = if starting_in_pool {
                let prefs = control.preferences(shard.user().clone()).await.map_err(failed)?;
                let proj = match &starting.target {
                    Selection::Project { project_id, .. } => control
                        .project(project_id.clone())
                        .await
                        .map_err(failed)?
                        .filter(|p| p.user == *shard.user() && !p.deleted),
                    _ => None,
                };
                super::starting::starting_choices(&prefs, proj.as_ref()).workflow
            } else {
                starting.workflow.clone()
            };
            (starting.workspace.clone(), target, workflow)
        }
    };
    // Ensure a pool worker's new conversation never fails if the remembered
    // default later gained `pool: true` (including inside a linked worktree).
    let workflow = shard
        .checked_starting_workflow(&workspace, &target, workflow, starting_in_pool)
        .await
        .map_err(failed)?;
    let start = ConversationStart {
        workspace,
        title: title.map(str::to_owned),
        pinned: false,
        target,
        model: starting.model.clone(),
        workflow: workflow.clone(),
    };
    let id = ConversationId::try_from(uuid::Uuid::new_v4().to_string()).expect("a UUID is a conversation's id");
    let record = match shard.create_started(id.clone(), start).await.map_err(failed)? {
        Creation::Created(record) => record,
        created => return Err(failed(format!("the conversation was not created: {created:?}"))),
    };
    let unsent = |step: &str, reason: String| {
        let reply = if wakes { " --wake-when-done" } else { "" };
        failed(format!(
            "started conversation {id}, but {step}: {reason}; send it the brief with `jush conversation send {id}{reply}`"
        ))
    };
    // A new conversation in a linked worktree reads a workflow from the
    // worktree, as its menu lists them before it exists; this one keeps the
    // choice its starting conversation made (never overriding a pool workflow
    // normalization).
    if matches!(workflow, WorkflowChoice::Workflow { worktree: true, .. }) && record.workflow != workflow {
        let patch = ConversationPatch { workflow: Some(workflow), ..ConversationPatch::default() };
        let update = shard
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
        && let Err(error) = shard
            .title_first_message(&record, &[ClientContent::Text { text: content.clone() }])
            .await
    {
        tracing::warn!(event = "conversation.title_failed", conversation = %id, %error, "a started conversation was not titled");
    }
    deliver(&shard, &sender, &record.id, &content)
        .await
        .map_err(|error| match error {
            DeliveryError::Unsent(reason) => unsent("the brief was not delivered", reason),
            DeliveryError::NoReply(_) => failed(format!("started conversation {id}; {error}")),
        })?;
    let shown = match title {
        Some(title) => Some(title.to_owned()),
        None => control.conversation(record.id.clone()).await.ok().flatten().and_then(|record| record.title),
    };
    let name = Finished::name_of(&record.id, shown.as_deref());
    port.stdout(format!("Started {name}.{}\n", sender.wake_note())).await?;
    Ok(0)
}

/// Where `starting` works, as a new conversation is to start there: its
/// device and directory, the worktree it works in included, and on the Cloud
/// its own directory, as a Fork keeps it (`fork.rs`).
async fn place_of(shard: &Shard, starting: &ConversationRecord) -> Result<ConversationTarget, RpcError> {
    let resolved = shard.device_shard().resolve_target(starting).await.map_err(failed)?;
    Ok(match &starting.target {
        Selection::Cloud { path: None } => ConversationTarget::Cloud {
            path: Some(resolved.path().to_owned()),
        },
        // A worktree is named by its directory, which selects it in its
        // project: the Cloud's as a Cloud directory.
        Selection::Project { device_id, worktree: Some(worktree), .. } => {
            let device = shard.services().control.device(device_id.clone()).await.map_err(failed)?;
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

async fn moving_agent<A>(shard: &Shard, call: &Call<A>) -> Result<Option<ConversationRecord>, RpcError> {
    let Some(job) = &call.invocation.caller else { return Ok(None) };
    let id = conversation_of(&call.invocation)?;
    if job.turn.is_none() || job.node != root_of(&id) { return Ok(None) }
    shard.moving_agent(&id).await.map_err(failed)
}

/// A project as `jush conversation projects` lists it.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ListedProject {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    workflow: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pool_ref: Option<String>,
    name: String,
    /// The name of the workspace it is in.
    workspace: String,
    /// The name of the device it is on.
    device: String,
    /// Its directory on that device.
    directory: String,
}

async fn projects(shard: Rc<Shard>, call: Call<NoArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let kept = shard
        .services()
        .control
        .projects(shard.user().clone())
        .await
        .map_err(failed)?;
    let workspaces = shard.services().control.workspaces(shard.user().clone()).await.map_err(failed)?;
    let actor = moving_agent(&shard, &call).await?;
    let home = actor.as_ref().and_then(jush_backend_database::delegation::roles::home_project);
    let mut projects = Vec::new();
    for project in &kept {
        let pool_ref = project.pool_ref().filter(|_| home == Some(&project.id));
        projects.push(ListedProject {
            workflow: pool_ref.as_ref().and(project.pool_workflow_id.clone()),
            pool_ref,
            id: project.id.to_string(),
            name: project.name.clone(),
            workspace: workspace_name(&workspaces, &project.workspace),
            device: shard.device_name(&project.device).await,
            directory: project.path.clone(),
        });
    }
    if call.invocation.json {
        let text = serde_json::to_string(&projects).map_err(failed)?;
        port.stdout(text + "\n").await?;
        return Ok(0);
    }
    let mut table = Table::new(["id", "workspace", "device", "directory", "name", "workflow", "poolRef"]);
    for project in &projects {
        table.row([
            project.id.as_str(),
            project.workspace.as_str(),
            project.device.as_str(),
            project.directory.as_str(),
            project.name.as_str(),
            project.workflow.as_deref().unwrap_or_default(),
            project.pool_ref.as_deref().unwrap_or_default(),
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
    /// List all top-level conversations of the current project (non-archived unless --archived is also set)
    project: Option<bool>,
    /// List all top-level conversations of the named project id (see `jush conversation projects`)
    #[serde(rename = "project-id", alias = "projectId")]
    project_id: Option<ProjectId>,
    /// The page, from 1; twenty conversations to a page
    #[schemars(range(min = 1))]
    page: Option<u64>,
}

/// A conversation as `jush conversation list` lists it.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ListedConversation {
    #[serde(skip_serializing_if = "Option::is_none")]
    move_ref: Option<String>,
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

async fn list(shard: Rc<Shard>, call: Call<ListArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let services = shard.services();
    let only_archived = call.args.archived == Some(true);
    let actor = moving_agent(&shard, &call).await?;
    let filter_project = if let Some(project_id) = call.args.project_id.clone() {
        Some(project_id)
    } else if call.args.project == Some(true) {
        let here = conversation_of(&call.invocation)?;
        let record = services
            .control
            .conversation(here)
            .await
            .map_err(failed)?
            .ok_or_else(|| failed("this conversation is gone"))?;
        let Some(project_id) = Shard::effective_project_of(&record) else {
            return Err(failed("this conversation is not in a project"));
        };
        Some(project_id)
    } else {
        None
    };
    let project_scoped = filter_project.is_some();
    let scope = if only_archived { ListScope::Archived } else { ListScope::All };
    let given = call.args.words.clone().unwrap_or_default();
    let words = given.join(" ");
    // Whether the app's Search stopped at its most: more may match.
    let mut capped = false;
    let mut records = if words.trim().is_empty() {
        scope.load(services, shard.user()).await.map_err(failed)?
    } else {
        let query = SearchText::try_from(words).map_err(|error| refused(error))?;
        let records = search_records(services, shard.user(), &query, scope).await.map_err(failed)?;
        capped = records.len() >= RESULTS_MAX;
        records
    };
    // Subagent and pool worker conversations are listed by `jush agent list`,
    // never mixed into `jush conversation list`.
    records.retain(|record| record.subagent.is_none() && record.pool.is_none());
    if let Some(project_id) = &filter_project {
        records.retain(|record| {
            (only_archived || !record.archived())
                && matches!(&record.target, Selection::Project { project_id: pid, .. } if pid == project_id)
        });
    }
    scope.sort(&mut records);
    let per_page = if project_scoped { records.len().max(1) } else { LISTED_PER_PAGE };
    let pages = records.len().div_ceil(per_page).max(1);
    let page = usize::try_from(call.args.page.unwrap_or(1)).unwrap_or(usize::MAX);
    if page > pages {
        return Err(failed(format!("the list has {pages} pages")));
    }
    let projects = services.control.projects(shard.user().clone()).await.map_err(failed)?;
    let mut project_names: HashMap<ProjectId, Option<String>> = projects
        .into_iter()
        .map(|project| (project.id, Some(project.name)))
        .collect();
    let workspaces = services.control.workspaces(shard.user().clone()).await.map_err(failed)?;
    let mut listed: Vec<ListedConversation> = Vec::with_capacity(per_page);
    for record in records.iter().skip((page - 1) * per_page).take(per_page) {
        let project = match &record.target {
            Selection::Project { project_id, .. } => match project_names.get(project_id) {
                Some(name) => name.clone(),
                None => {
                    // An archived conversation keeps its project after the
                    // project is deleted from the sidebar; `project()` reads
                    // deleted rows too.
                    let name = services
                        .control
                        .project(project_id.clone())
                        .await
                        .map_err(failed)?
                        .filter(|project| project.user == *shard.user())
                        .map(|project| project.name);
                    project_names.insert(project_id.clone(), name.clone());
                    name
                }
            },
            _ => None,
        };
        let move_ref = actor.as_ref().filter(|caller| caller.id != record.id
            && jush_backend_database::delegation::roles::eligible(caller, &record))
            .map(|_| record.role.reference(&record.id));
        listed.push(ListedConversation {
            move_ref,
            id: record.id.clone(),
            title: record.title.clone(),
            workspace: workspace_name(&workspaces, &record.workspace),
            project,
            status: shard.conversation_status(&record.id).await,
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
    let mut table = Table::new(["id", "title", "workspace", "project", "status", "archived", "changed", "moveRef"]);
    for conversation in &listed {
        table.row::<Cell>([
            conversation.id.as_str().into(),
            conversation.title.as_deref().into(),
            conversation.workspace.as_str().into(),
            conversation.project.as_deref().into(),
            status_name(conversation.status).into(),
            conversation.archived_at.into(),
            conversation.changed_at.into(),
            conversation.move_ref.as_deref().into(),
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

impl Shard {
    /// A device's name, or Cloud for the user's Cloud, as Jush's commands
    /// name it.
    pub(crate) async fn device_name(&self, device: &DeviceId) -> String {
        match self.services().control.device(device.clone()).await {
            Ok(Some(record)) if record.kind == DeviceKind::Managed => "Cloud".to_owned(),
            Ok(Some(record)) => record.name,
            _ => device.to_string(),
        }
    }
}
