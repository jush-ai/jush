//! What a plugin does in the user's conversations outside a turn, as the
//! plugins' port asks it (`crates/plugin-interface/src/conversations.rs`):
//! it sends an agent a message, reads where that message's turn stands,
//! runs a command where an agent works, writes files into its scratch
//! directory, and reads whether its device runs commands now.
//!
//! Resolve the address before looking at a queue, a device or a path.
//! A plugin command runs in the addressed conversation, including its
//! command catalog, working directory and scratch files.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;

use jush_agent_server::{Tree, Wake, WakeReceipt};
use jush_agent_session::Notice;
use jush_shared_gates::Purpose;
use jush_command_protocol::CommandCaller;
use jush_core_device_access::access::ConversationDevice;
use jush_core_device_access::root_of;
use jush_core_device_access::scripts::{self, Ran, Script, ScriptEnd};
use jush_core_devices::device_key::device_of;
use jush_core_store::tree::{self, TurnState};
use jush_device_interface::{Device as _, FileContents, JobCaller, OutputRecord, WhenExists, WriteOptions};
use jush_plugin_host::{CommandAsk, CommandToRun, PluginMessage, RunAsk};
use jush_plugin_interface::{
    AgentFacts, CallingAgent, CommandRun, ConversationFacts, Delivery, EndedTurn, PortFailure, PortRefusal, Reach,
    RunAction, RunMessage, ScratchFile, TurnError, TurnStanding,
};
use jush_runner_client::JobOrigin;
use jush_shared_types::{
    AgentMessage, AgentMessageEvent, Attribution, B64Bytes, Block, BlockId, NodeId, QueuedMessage, SentBy, StreamKind, Timestamp, TurnId,
    UserContentBlock, opened_assignment,
};
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::{Core, CoreDevices};
use crate::conversation::{FailureLook, last_ended_turn, outcome};
use crate::plugins::access_refusal;

/// The addressed session accepted the input. Only a known future limit
/// warrants telling the sender that the recipient is waiting.
#[derive(Debug)]
pub struct DeliveryReceipt {
    pub node: NodeId,
    pub waits_until: Option<Timestamp>,
}

/// A missing answer after giving the recipient the write is not evidence
/// that the recipient refused it. Only `Rejected` permits a new send.
#[derive(Debug, thiserror::Error)]
pub enum DeliveryFailure {
    #[error(transparent)]
    Rejected(#[from] PortFailure),
    #[error(transparent)]
    Unconfirmed(PortFailure),
}

impl From<DeliveryFailure> for PortFailure {
    fn from(error: DeliveryFailure) -> Self {
        match error { DeliveryFailure::Rejected(error) | DeliveryFailure::Unconfirmed(error) => error }
    }
}

/// The commands plugins run now, each by its conversation, the device it
/// runs on, its agent and its call.
#[derive(Default)]
pub(crate) struct PluginCommands {
    running: RefCell<HashSet<(ConversationId, DeviceId, NodeId, String)>>,
}

/// A command a plugin runs, as [`PluginCommands`] holds it until it ends.
struct RunningCommand {
    core: Rc<Core>,
    key: (ConversationId, DeviceId, NodeId, String),
}

impl Drop for RunningCommand {
    fn drop(&mut self) {
        self.core.plugin_commands.running.borrow_mut().remove(&self.key);
    }
}

impl Core {
    /// Whether the command a plugin runs as the call `call` of the agent
    /// `node` of `conversation` runs on `device` now.
    pub(crate) fn plugin_command_on(&self, conversation: &ConversationId, device: &DeviceId, node: &NodeId, call: &str) -> bool {
        self.plugin_commands.running.borrow().contains(&(
            conversation.clone(),
            device.clone(),
            node.clone(),
            call.to_owned(),
        ))
    }

    /// A side question can continue the work of its conversation.
    pub(crate) fn woken_by(&self, conversation: &ConversationId, node: &NodeId) -> Option<SentBy> {
        let root = root_of(conversation);
        let input = |node: &NodeId| self.agent().node(&root, node)?.session().plugin_input();
        input(node).or_else(|| input(&root))
    }

    /// A node ID is not permission to address a different conversation.
    async fn plugin_target(
        &self, id: &ConversationId, agent: Option<NodeId>,
    ) -> Result<ConversationId, PortFailure> {
        let Some(agent) = agent.filter(|a| a != &root_of(id)) else { return Ok(id.clone()) };
        if !self.plugin_agents(id).await?.iter().any(|a| a.id == agent) {
            return Err(no_such_conversation());
        }
        ConversationId::try_from(agent.as_str()).map_err(|_| no_such_conversation())
    }

    pub(crate) async fn plugin_send(
        &self, conversation: &ConversationId, agent: Option<NodeId>, delivery: Delivery, message: PluginMessage,
    ) -> Result<NodeId, PortFailure> {
        let to = self.plugin_target(conversation, agent).await?;
        Ok(self.send_plugin_input(&to, delivery, message).await?.node)
    }

    /// A product that also registers a request needs to know whether the
    /// recipient held the delivery behind an earlier failure.
    pub async fn send_plugin_input(
        &self, to: &ConversationId, delivery: Delivery, message: PluginMessage,
    ) -> Result<DeliveryReceipt, DeliveryFailure> {
        let record = self.store().conversation(to.clone()).await.map_err(failed)?.ok_or(no_such_conversation())?;
        let to = &record.id;
        let root = root_of(to);
        let asked = RunAsk {
            conversation: record.id.clone(), action: RunAction::Message, agent: None,
            message: Some(RunMessage { text: message.text.clone(), sent_by: Some(message.sent_by.plugin.clone()) }),
            attribution: Attribution { labels: message.labels.clone(), assignment_id: message.assignment.clone() },
        };
        self.plugins().before_run(asked).await
            .map_err(|message| PortFailure::Refused(PortRefusal::RunRefused { message }))?;
        self.hold_again(&record).await.map_err(failed)?;
        if let Delivery::Join { lead, continues } = delivery {
            let joining = AgentMessage {
                id: BlockId::try_from(message.id.as_str()).expect("a turn id is not empty"),
                sender: None, recipient_id: root, timestamp: self.services().clock.now(),
                content: message.text,
                event: AgentMessageEvent::Plugin { sent_by: message.sent_by, lead, continues },
                origin: None, labels: message.labels, assignment_id: message.assignment,
            };
            return self.deliver_notice(to, Notice::Message, joining).await;
        }
        let input = QueuedMessage {
            id: message.id, content: vec![UserContentBlock::Text { text: message.text }], comments: Vec::new(),
            sent_by: Some(message.sent_by), labels: message.labels, assignment_id: message.assignment,
        };
        let receipt = self.post_input(to, delivery, input).await.map_err(DeliveryFailure::Unconfirmed)?;
        Ok(DeliveryReceipt { node: receipt.node, waits_until: None })
    }

    /// Hand the addressed session a user's message, preserving its ID and
    /// attribution when the host repeats a request it lost the answer to.
    pub async fn post_message(&self, to: &ConversationId, input: QueuedMessage) -> Result<WakeReceipt, PortFailure> {
        let record = self.store().conversation(to.clone()).await.map_err(failed)?.ok_or(no_such_conversation())?;
        self.hold_again(&record).await.map_err(failed)?;
        self.post_input(&record.id, Delivery::Steer { unread: true, order_by: None }, input).await
    }

    async fn post_input(
        &self, to: &ConversationId, delivery: Delivery, input: QueuedMessage,
    ) -> Result<WakeReceipt, PortFailure> {
        let sending = self.use_trees().ok_or_else(|| refused("the backend is shutting down"))?;
        let root = root_of(to);
        let to = to.clone();
        let core = self.this();
        self.tasks().spawn_local(async move {
            let _sending = sending;
            let tree = core.open_for_plugin(&to).await?;
            let _hold = core.hold_for_delivery(&to).await?;
            if core.input_saved(&to, &input).await? {
                return Ok(WakeReceipt { node: root, held: false });
            }
            let wake = match delivery {
                Delivery::Queue => Wake::Queue(input.clone()),
                Delivery::Now => Wake::Now(input.clone()),
                Delivery::Steer { order_by, .. } => Wake::Steer { message: input.clone(), order_by },
                Delivery::Join { .. } => unreachable!("a joining message is a notice"),
            };
            let receipt = core.agent().wake(&root, wake).await.map_err(refused)?;
            // The run keeps its prepared input until this read succeeds.
            // Never retry the action itself to repair a failed checkpoint.
            drop(_hold);
            core.save_session("save input", &input.id, &tree.root().session()).await
                .ok_or_else(|| failed("the conversation is closing"))?;
            if !core.input_saved(&to, &input).await? {
                return Err(failed("the input has no saved receipt yet"));
            }
            Ok(receipt)
        }).await.map_err(failed)?
    }

    async fn input_saved(&self, to: &ConversationId, message: &QueuedMessage) -> Result<bool, PortFailure> {
        let root = root_of(to);
        let mut message = message.clone();
        // A pending steer shows what the program named. Its checkpoint
        // and the turn it may open keep the resolved assignment instead.
        if message.sent_by.is_none() {
            message.assignment_id = opened_assignment(message.assignment_id, &message.id);
        }
        self.store().databases().read(to, move |db| Ok(match tree::saved_input(db, &root, &message)? {
            tree::SavedInput::Missing => Ok(false),
            tree::SavedInput::Conflict => Err(refused("this input id belongs to a different message")),
            tree::SavedInput::Queued | tree::SavedInput::Written | tree::SavedInput::Withdrawn => Ok(true),
        })).await.map_err(failed)?.unwrap_or(Ok(false))
    }

    pub async fn hold_for_delivery(
        &self, to: &ConversationId,
    ) -> Result<(jush_shared_gates::GateLease, Option<jush_shared_gates::GateLease>), PortFailure> {
        let hold = self.conversations().slot(to).file_gate().try_enter(Purpose::Demand)
            .ok_or_else(|| refused(format!("conversation {to} is being closed")))?;
        if self.deleting.borrow().contains(to) || self.store().conversation(to.clone()).await.map_err(failed)?.is_none() {
            return Err(no_such_conversation());
        }
        let scope = self.starter().hold_for_delivery(to).await.map_err(refused)?;
        Ok((hold, scope))
    }

    /// Admission is at the actual recipient. If the sending connection
    /// closes, the recipient still holds its reservation until publication
    /// or rejection. A started write is not a running model request.
    pub async fn deliver_notice(
        &self, to: &ConversationId, notice: Notice<'_>, message: AgentMessage,
    ) -> Result<DeliveryReceipt, DeliveryFailure> {
        let sending = self.use_trees().ok_or_else(|| refused("the backend is shutting down"))?;
        let root = root_of(to);
        if message.recipient_id != root { return Err(no_such_conversation().into()) }
        let _tree = self.open_for_plugin(to).await?;
        let resuming = self.settle_failure_hold(to).await;
        let receipt = if notice.ordinary(&message) {
            let receiving = self.hold_for_delivery(to).await?;
            let core = self.this();
            self.tasks().spawn_local(async move {
                let _holds = (sending, receiving);
                core.agent().wake(&root, Wake::Notice(Notice::Message, message)).await
            }).await.map_err(|error| DeliveryFailure::Unconfirmed(failed(error)))?.map_err(refused)?
        } else {
            let _receiving = self.hold_for_delivery(to).await?;
            self.agent().wake(&root, Wake::Notice(notice, message)).await
                .map_err(|error| DeliveryFailure::Unconfirmed(refused(error)))?
        };
        // The last turn can fail while admission is in flight.
        let waits_until = if receipt.held && !resuming {
            match self.look_at_failure(to).await {
                FailureLook::Waits(until) => Some(until),
                FailureLook::GoesOn | FailureLook::Rests => None,
            }
        } else { None };
        Ok(DeliveryReceipt { node: receipt.node, waits_until })
    }

    /// The tree of `conversation`, opened unless it is open, once it has back
    /// what a restore gives it.
    pub async fn open_for_plugin(&self, conversation: &ConversationId) -> Result<Rc<Tree<CoreDevices>>, PortFailure> {
        let root = root_of(conversation);
        if let Some(tree) = self.agent().ready_tree(&root).await {
            return Ok(tree);
        }
        let opening = self.use_trees().ok_or_else(|| refused("the backend is shutting down"))?;
        // An open goes on to its end when the plugin's request is stopped, and
        // the close waits for it before the agent shuts down.
        let (core, opened) = (self.this(), conversation.clone());
        let opening = self.tasks().spawn_local(async move {
            let _opening = opening;
            core.restore_tree(&opened).await
        });
        opening.await.map_err(failed)?.map_err(|refusal| refused(refusal.to_string()))?;
        self.agent().tree(&root).ok_or_else(|| refused("the conversation is closing"))
    }

    /// Whether `conversation` runs now, and its main agent's latest ended
    /// turn. One whose turn a shutdown interrupted runs until the start took
    /// it up or left it to the user (`conversation/restart_resume.rs`).
    pub(crate) async fn plugin_running(
        &self,
        conversation: &ConversationId,
    ) -> Result<(bool, Option<EndedTurn>), PortFailure> {
        self.plugin_conversation(conversation).await?.ok_or(no_such_conversation())?;
        let interrupted = self.store().interrupted_turns().await.map_err(failed)?;
        let tree = self.open_for_plugin(conversation).await?;
        let running = tree.is_running() || self.control().working(conversation)
            || self.restart_resumes().contains(conversation)
            || interrupted.iter().any(|mark| mark.conversation == *conversation);
        Ok((running, last_ended_turn(&tree.root().session())))
    }

    /// Where the turn `turn` of `agent` of `conversation` stands
    /// (`Core::agent_turn`). A turn that waits or runs where no tree holds
    /// the conversation, as after a restart, goes on: the read opens the tree,
    /// so its end is told.
    pub(crate) async fn plugin_turn(
        &self,
        conversation: &ConversationId,
        agent: Option<NodeId>,
        turn: &TurnId,
    ) -> Result<Option<TurnStanding>, PortFailure> {
        let to = self.plugin_target(conversation, agent).await?;
        let conversation = &to;
        // Its work is being stopped, and its deletion is told once it is done.
        if self.deleting.borrow().contains(conversation) {
            return Err(no_such_conversation());
        }
        let state = self.agent_turn(conversation, None, turn).await.map_err(failed)?;
        if matches!(state, Some(TurnState::Queued | TurnState::Running))
            && self.agent().tree(&root_of(conversation)).is_none()
            && let Err(refusal) = self.open_for_plugin(conversation).await
        {
            tracing::warn!(event = "plugin_turn.open_failed", %conversation, %refusal, "a conversation whose turn a plugin follows did not open");
        }
        Ok(state.map(|state| match state {
            TurnState::Queued => TurnStanding::Queued,
            TurnState::Running => TurnStanding::Running,
            TurnState::Ended { end, answer } => TurnStanding::Ended {
                turn: EndedTurn {
                    id: end.id().clone(),
                    at: end.created_at(),
                    outcome: outcome(tree::Terminal::of(&end)),
                    answer,
                    error: match end {
                        Block::Error(error) => Some(TurnError { message: error.message, code: error.code }),
                        _ => None,
                    },
                },
            },
        }))
    }

    pub(crate) async fn plugin_agents(&self, conversation: &ConversationId) -> Result<Vec<AgentFacts>, PortFailure> {
        self.plugin_conversation(conversation).await?.ok_or(no_such_conversation())?;
        self.control().agents(conversation).await.map_err(failed)
    }

    /// Whether the plugins that decide on commands let the agent `job` runs
    /// for run `command`, by its path, with `args`: why not, which the agent
    /// reads, when one refuses. Nobody is asked about a job no agent started,
    /// and nothing is read without such a plugin.
    pub(crate) async fn before_command(&self, job: &JobOrigin, command: String, args: &Map<String, Value>) -> Result<(), String> {
        let Some(caller) = &job.caller else {
            return Ok(());
        };
        if !self.plugins().decides_commands() {
            return Ok(());
        }
        let conversation = ConversationId::try_from(job.context.conversation.clone()).map_err(|error| error.to_string())?;
        let agent = self.calling_agent(&conversation, &caller.node).await?;
        let asked = CommandAsk { conversation, agent, command, args: args.clone(), attribution: caller.attribution() };
        self.plugins().before_command(asked).await
    }

    /// A side question runs in the name of its conversation.
    pub(crate) async fn calling_agent(&self, conversation: &ConversationId, node: &NodeId) -> Result<CallingAgent, String> {
        let root = root_of(conversation);
        if *node != root && self.agent().node(&root, node).is_none() {
            let node = node.clone();
            let side = self.store().databases().read(conversation, move |db| {
                Ok(tree::node_record(db, &node)?.is_some_and(|n| n.side.is_some() && n.parent.as_ref() == Some(&root)))
            }).await.map_err(|error| error.to_string())?;
            if side != Some(true) { return Err("the conversation no longer has the command's agent".to_owned()) }
        }
        self.control().caller(conversation).await
    }

    /// What a plugin reads of `conversation`, without reaching its device;
    /// none when the user has no such conversation.
    pub(crate) async fn plugin_conversation(
        &self,
        conversation: &ConversationId,
    ) -> Result<Option<ConversationFacts>, PortFailure> {
        let Some(record) = self.store().conversation(conversation.clone()).await.map_err(failed)? else {
            return Ok(None);
        };
        let target = self.device_core().resolve_target(&record).await.map_err(failed)?;
        Ok(Some(ConversationFacts {
            device: Some(target.device),
            directory: target.path,
            id: record.id,
        }))
    }

    /// Whether the device where `agent` of `conversation` works runs
    /// commands now, once a device coming back returned or its wait ended,
    /// or `cancel`.
    pub(crate) async fn plugin_reach(
        &self,
        conversation: &ConversationId,
        agent: Option<NodeId>,
        cancel: &CancellationToken,
    ) -> Result<Reach, PortFailure> {
        let to = self.plugin_target(conversation, agent).await?;
        let record = self.store().conversation(to).await.map_err(failed)?.ok_or(no_such_conversation())?;
        let device = record.target.device;
        if self.offline_device(&device).await.is_some()
            && let Some(rest) = self.devices().returning(&device)
        {
            tokio::select! {
                () = self.devices().returned(&device, rest) => {}
                () = cancel.cancelled() => {}
            }
        }
        Ok(match self.offline_device(&device).await {
            Some(name) => Reach::Offline { device: name },
            None => Reach::Online,
        })
    }

    /// The name of `device` when no runner serves it and nobody starts it;
    /// none for one that is online or that a message starts.
    async fn offline_device(&self, device: &DeviceId) -> Option<String> {
        let record = self.store().device(device.clone()).await.ok().flatten()?;
        (!self.starts(device) && !self.devices().connected(device)).then_some(record.name)
    }

    /// Runs `command` where `agent` of `conversation` works, as its shell
    /// would run it with its commands, until its time is up, `cancel`, or
    /// the plugin drops the call.
    ///
    /// It runs in a task of its own, which a dropped call stops: its job is
    /// stopped on its device as one past its time is, where a dropped wait
    /// would leave it running there.
    pub(crate) async fn plugin_command(
        &self,
        conversation: &ConversationId,
        agent: Option<NodeId>,
        command: CommandToRun,
        cancel: &CancellationToken,
    ) -> Result<CommandRun, PortFailure> {
        let stop = cancel.child_token();
        let _stop_when_dropped = stop.clone().drop_guard();
        let core = self.this();
        let conversation = conversation.clone();
        let task = self
            .tasks()
            .spawn_local(async move { core.run_plugin_command(&conversation, agent, command, &stop).await });
        task.await.map_err(failed)?
    }

    async fn run_plugin_command(
        &self,
        conversation: &ConversationId,
        agent: Option<NodeId>,
        command: CommandToRun,
        cancel: &CancellationToken,
    ) -> Result<CommandRun, PortFailure> {
        let to = self.plugin_target(conversation, agent).await?;
        let conversation = &to;
        if let Reach::Offline { device } = self.plugin_reach(conversation, None, cancel).await? {
            return Ok(CommandRun::Offline { device });
        }
        let failed_run = |error: &dyn std::fmt::Display| CommandRun::Failed { message: error.to_string() };
        let root = root_of(conversation);
        let context = match jush_core_devices::command_context::command_context(
            self.store(),
            conversation,
            CommandCaller::agent(0),
        )
        .await
        {
            Ok(context) => context,
            Err(error) => return Ok(failed_run(&error)),
        };
        let commands = match self.agent().commands_for(&root, &root).await {
            Ok(commands) => commands,
            Err(error) => return Ok(failed_run(&error)),
        };
        let (_registration, selection) = match self.commands().registered(root.as_str(), conversation) {
            Some((registration, selection)) if registration.same_commands(&commands) => (registration, selection),
            Some((registration, _)) => {
                let selection = match self.catalog().select(&commands) {
                    Ok(selection) => selection,
                    Err(error) => return Ok(failed_run(&error)),
                };
                // Only the registration of an agent no session holds can lag
                // behind a plugin switch; a live one's is refreshed by
                // `AgentServer::adopt_toolset`.
                if self.agent().node(&root, &root).is_none() {
                    registration.replace(commands, selection);
                }
                let selection = registration.selection();
                (registration, selection)
            }
            None => {
                let selection = match self.catalog().select(&commands) {
                    Ok(selection) => selection,
                    Err(error) => return Ok(failed_run(&error)),
                };
                let registration = self.commands().register(root.as_str(), conversation, commands, selection);
                let selection = registration.selection();
                (registration, selection)
            }
        };
        let CommandToRun { command, timeout, tail, labels, assignment } = command;
        let node = root.clone();
        let run = async |admitted: &ConversationDevice| {
            let call = format!("plugin-{}", uuid::Uuid::new_v4().simple());
            let device = device_of(&admitted.device.key()).and_then(|id| DeviceId::try_from(id.to_owned()).ok());
            let _running = device.map(|device| {
                let key = (conversation.clone(), device, node.clone(), call.clone());
                self.plugin_commands.running.borrow_mut().insert(key.clone());
                RunningCommand { core: self.this(), key }
            });
            let script = Script {
                script: command,
                cwd: None,
                env: BTreeMap::new(),
                stdin: None,
                context,
                caller: JobCaller {
                    node: node.clone(),
                    tool_use_id: call,
                    turn: None,
                    labels,
                    assignment_id: assignment,
                },
                commands: Some(selection),
            };
            ran(scripts::run(&admitted.device, script, Some(timeout), cancel).await, tail)
        };
        let ran = self.device_core().with_device(conversation, None, cancel, run).await;
        Ok(ran.unwrap_or_else(|error| failed_run(&error)))
    }

    /// Write into the actual recipient's scratch directory. The recipient
    /// of a delivery never changes because an earlier turn ended.
    pub(crate) async fn plugin_scratch(
        &self,
        conversation: &ConversationId,
        agent: Option<NodeId>,
        files: Vec<ScratchFile>,
        cancel: &CancellationToken,
    ) -> Result<Vec<String>, PortFailure> {
        let to = self.plugin_target(conversation, agent).await?;
        let conversation = &to;
        self.plugin_conversation(conversation).await?.ok_or(no_such_conversation())?;
        let mut contents = Vec::with_capacity(files.len());
        for file in &files {
            let bytes = self.device_core().blobs().get(&file.blob).await.map_err(failed)?;
            contents.push(bytes.ok_or_else(|| failed(format!("no blob {}", file.blob)))?);
        }
        let write = async |admitted: &ConversationDevice| {
            let identity = admitted.device.identity();
            if identity.scratch_root.is_empty() {
                return Err("the device has not named its scratch directory".to_owned());
            }
            let scratch = identity
                .paths
                .join(&identity.scratch_root, &jush_command_protocol::scratch_name(conversation.as_str()));
            let mut written = Vec::with_capacity(files.len());
            for (file, bytes) in files.iter().zip(contents) {
                let path = identity.paths.join(&scratch, &file.name);
                let name = admitted
                    .device
                    .fs()
                    .write_file(&path, FileContents::Bytes(bytes), WriteOptions { exists: WhenExists::Rename })
                    .await
                    .map_err(|error| error.message)?;
                written.push(identity.paths.join(&scratch, &name));
            }
            Ok(written)
        };
        let written = self.device_core().with_device(conversation, None, cancel, write).await;
        written.map_err(access_refusal)?.map_err(failed)
    }
}

/// How a plugin's command ended: its status, the SHA-256 of its whole
/// standard output and the output's last `tail` bytes.
fn ran(ran: Result<Ran, jush_device_interface::DeviceError>, tail: u64) -> CommandRun {
    let ran = match ran {
        Ok(ran) => ran,
        Err(error) => return CommandRun::Failed { message: error.message },
    };
    let tail = usize::try_from(tail).unwrap_or(usize::MAX);
    match ran.end {
        ScriptEnd::Exited(status) => {
            let mut stdout = Vec::new();
            let mut digest = Sha256::new();
            for record in ran.output.records() {
                match record {
                    OutputRecord::Output(StreamKind::Stdout, bytes) => {
                        digest.update(bytes);
                        stdout.extend_from_slice(bytes);
                        if stdout.len() > tail.saturating_mul(2) {
                            stdout = last_bytes(&stdout, tail);
                        }
                    }
                    // Past the 16 MB the device keeps, the middle is left
                    // out: its length stands for it.
                    OutputRecord::LeftOut(bytes) => digest.update(format!("\0left out {bytes}\0")),
                    OutputRecord::Output(..) => {}
                }
            }
            let digest: String = digest.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
            CommandRun::Exited { status, digest, tail: B64Bytes::from(last_bytes(&stdout, tail)) }
        }
        ScriptEnd::TimedOut { .. } => CommandRun::TimedOut,
        // What a dropped command gave is not read.
        ScriptEnd::Stopped => CommandRun::Failed { message: "the command was dropped".into() },
        ScriptEnd::Lost(reason) => CommandRun::Failed { message: reason },
    }
}

/// The last `limit` bytes of `bytes`, from a whole character on.
fn last_bytes(bytes: &[u8], limit: usize) -> Vec<u8> {
    if bytes.len() <= limit {
        return bytes.to_vec();
    }
    let mut start = bytes.len() - limit;
    // A UTF-8 continuation byte is not a character's start.
    while start < bytes.len() && bytes[start] & 0b1100_0000 == 0b1000_0000 {
        start += 1;
    }
    bytes[start..].to_vec()
}

fn failed(error: impl ToString) -> PortFailure {
    PortFailure::Port(jush_device_interface::PortError::Failed(error.to_string()))
}

/// The conversation did not do what was asked, in the core's words.
fn refused(message: impl Into<String>) -> PortFailure {
    PortFailure::Refused(PortRefusal::Conversation { message: message.into() })
}

fn no_such_conversation() -> PortFailure {
    PortFailure::Refused(PortRefusal::NoSuchConversation)
}
