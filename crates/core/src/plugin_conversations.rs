//! What a plugin does in the user's conversations outside a turn, as the
//! plugins' port asks it (`crates/plugin-interface/src/conversations.rs`):
//! it sends an agent a message, reads where that message's turn stands,
//! runs a command where an agent works, writes files into its scratch
//! directory, and reads whether its device runs commands now.
//!
//! Where an agent works is its own device and directory for a subagent that
//! moved, where it last worked once it ended, and the conversation's
//! otherwise.
//!
//! A command a plugin runs runs as the agent's shell would run it, with the
//! agent's commands, `jush` included. While it runs, its `jush` calls are
//! admitted on its device even when only an ended subagent worked there
//! ([`Core::plugin_command_on`]), as the conversation no longer reaches that
//! device.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;

use jush_agent_server::{Tree, Wake};
use jush_command_protocol::CommandCaller;
use jush_core_device_access::access::ConversationDevice;
use jush_core_device_access::root_of;
use jush_core_device_access::scripts::{self, Ran, Script, ScriptEnd};
use jush_core_devices::device_key::device_of;
use jush_core_store::tree::{self, TurnState};
use jush_device_interface::{Device as _, FileContents, JobCaller, OutputRecord, WhenExists, WriteOptions};
use jush_plugin_host::{CommandAsk, CommandToRun, PluginMessage, RunAsk};
use jush_plugin_interface::{
    AgentFacts, AncestorAgent, CallingAgent, CommandRun, ConversationFacts, Delivery, EndedTurn, PortFailure, PortRefusal, Reach,
    RunAction, RunMessage, ScratchFile, TurnError, TurnStanding,
};
use jush_runner_client::JobOrigin;
use jush_shared_types::{
    AgentMessage, AgentMessageEvent, Attribution, B64Bytes, Block, BlockId, NodeId, QueuedMessage, SentBy, StreamKind, TurnId,
    UserContentBlock,
};
use jush_web_api_protocol::devices::DeviceKind;
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::{Core, CoreDevices};
use crate::conversation::{last_ended_turn, outcome};
use crate::plugins::access_refusal;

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

/// Where an agent works: its device, none for the conversation's, and its
/// directory, none for the conversation's.
struct Workplace {
    node: NodeId,
    number: u64,
    can_spawn: bool,
    device: Option<DeviceId>,
    directory: Option<String>,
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

    /// The plugin's message the agent `node` of `conversation` works for: the
    /// latest a plugin sent it until the user writes to it again, else the
    /// main agent's, whose work covers the subagents it starts meanwhile;
    /// none for a conversation no tree holds.
    pub(crate) fn woken_by(&self, conversation: &ConversationId, node: &NodeId) -> Option<SentBy> {
        let root = root_of(conversation);
        let input = |node: &NodeId| self.agent().node(&root, node)?.session().plugin_input();
        input(node).or_else(|| input(&root))
    }

    /// Gives `message` to `agent` of `conversation`, the main agent for none,
    /// as `delivery` says, once the conversation's tree is open; answers the
    /// agent that took it (`AgentServer::wake`).
    pub(crate) async fn plugin_send(
        &self,
        conversation: &ConversationId,
        agent: Option<NodeId>,
        delivery: Delivery,
        message: PluginMessage,
    ) -> Result<NodeId, PortFailure> {
        let record = self.store().conversation(conversation.clone()).await.map_err(failed)?.ok_or(no_such_conversation())?;
        let root = root_of(conversation);
        let agent = agent.unwrap_or_else(|| root.clone());
        // Sent again after a lost answer, it is not taken again, neither by
        // an agent that ended since nor by the one above it.
        let (asked, id) = (agent.clone(), message.id.clone());
        let took = self.store().databases().read(conversation, move |connection| tree::took(connection, &asked, &id)).await;
        if took.map_err(failed)?.unwrap_or(false) {
            return Ok(agent);
        }
        let asked = RunAsk {
            conversation: record.id.clone(),
            action: RunAction::Message,
            agent: (agent != root).then(|| agent.clone()),
            message: Some(RunMessage { text: message.text.clone(), sent_by: Some(message.sent_by.plugin.clone()) }),
            attribution: Attribution { labels: message.labels.clone(), assignment_id: message.assignment.clone() },
        };
        self.plugins()
            .before_run(asked)
            .await
            .map_err(|message| PortFailure::Refused(PortRefusal::RunRefused { message }))?;
        self.hold_again(&record).await.map_err(failed)?;
        let _tree = self.open_for_plugin(conversation).await?;
        let steer = match delivery {
            Delivery::Queue => false,
            Delivery::Now => true,
            Delivery::Join { lead, continues } => {
                self.settle_failure_hold(conversation).await;
                let timestamp = self.services().clock.now();
                let joining = |recipient: &NodeId| AgentMessage {
                    id: BlockId::try_from(message.id.as_str()).expect("a turn id is not empty"),
                    sender: None,
                    recipient_id: recipient.clone(),
                    timestamp,
                    content: message.text.clone(),
                    event: AgentMessageEvent::Plugin {
                        sent_by: message.sent_by.clone(),
                        lead: lead.clone(),
                        continues,
                    },
                    origin: None,
                    labels: message.labels.clone(),
                    assignment_id: message.assignment.clone(),
                };
                return self.agent().wake(&root, &agent, Wake::Notice(&joining)).await.map_err(refused);
            }
        };
        let message = QueuedMessage {
            id: message.id,
            content: vec![UserContentBlock::Text { text: message.text }],
            comments: Vec::new(),
            sent_by: Some(message.sent_by),
            labels: message.labels,
            assignment_id: message.assignment,
        };
        self.agent().wake(&root, &agent, Wake::Queued { message, steer }).await.map_err(refused)
    }

    /// The tree of `conversation`, opened unless it is open, once it has back
    /// what a restore gives it.
    async fn open_for_plugin(&self, conversation: &ConversationId) -> Result<Rc<Tree<CoreDevices>>, PortFailure> {
        let root = root_of(conversation);
        if let Some(tree) = self.agent().ready_tree(&root).await {
            return Ok(tree);
        }
        if self.is_closing() {
            return Err(refused("the backend is shutting down"));
        }
        // An open goes on to its end when the plugin's request is stopped, and
        // the close waits for it before the agent shuts down.
        let (core, opened) = (self.this(), conversation.clone());
        let opening = self.tree_openers().spawn_local(async move { core.restore_tree(&opened).await });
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
        let running = tree.is_running()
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
        // Its work is being stopped, and its deletion is told once it is done.
        if self.deleting.borrow().contains(conversation) {
            return Err(no_such_conversation());
        }
        let state = self.agent_turn(conversation, agent.as_ref(), turn).await.map_err(failed)?;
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

    /// The agents of `conversation`: the main agent, then its subagents in
    /// the order they started. A side question is no agent: its work is the
    /// main agent's.
    pub(crate) async fn plugin_agents(&self, conversation: &ConversationId) -> Result<Vec<AgentFacts>, PortFailure> {
        self.plugin_conversation(conversation).await?.ok_or(no_such_conversation())?;
        let subagents = self
            .store()
            .databases()
            .read(conversation, tree::subagents)
            .await
            .map_err(failed)?
            .unwrap_or_default();
        let main = AgentFacts { id: root_of(conversation), number: 0, description: String::new() };
        Ok(std::iter::once(main)
            .chain(subagents.into_iter().filter(|subagent| subagent.record.side.is_none()).map(|subagent| AgentFacts {
                id: subagent.record.id,
                number: subagent.record.number,
                description: subagent.record.description,
            }))
            .collect())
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

    /// The agent whose work the node `node` of `conversation` does, with the
    /// agents above it: a side question's work is its parent's, the main
    /// agent's.
    pub(crate) async fn calling_agent(&self, conversation: &ConversationId, node: &NodeId) -> Result<CallingAgent, String> {
        let root = root_of(conversation);
        let main = AncestorAgent { id: root.clone(), number: 0, profile: None, description: String::new() };
        let mut line = Vec::new();
        if *node != root {
            let node = node.clone();
            let above = self
                .store()
                .databases()
                .read(conversation, move |connection| {
                    let mut above = Vec::new();
                    let mut next = node;
                    while next != root {
                        let Some(record) = tree::node_record(connection, &next)? else {
                            return Ok(None);
                        };
                        let Some(parent) = record.parent else {
                            return Ok(None);
                        };
                        if record.side.is_none() {
                            above.push(AncestorAgent {
                                id: record.id,
                                number: record.number,
                                profile: record.profile,
                                description: record.description,
                            });
                        }
                        next = parent;
                    }
                    Ok(Some(above))
                })
                .await
                .map_err(|error| error.to_string())?
                .flatten();
            line = above.ok_or("the conversation no longer has the command's agent")?;
        }
        line.push(main);
        let AncestorAgent { id, number, profile, description } = line.remove(0);
        Ok(CallingAgent { id, number, profile, description, ancestors: line })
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
            device: target.device().cloned(),
            directory: target.path().to_owned(),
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
        let place = self.workplace(conversation, agent).await?;
        let device = match place.device {
            Some(device) => Some(device),
            None => {
                let record = self.store().conversation(conversation.clone()).await.map_err(failed)?;
                let record = record.ok_or(no_such_conversation())?;
                let target = self.device_core().resolve_target(&record).await.map_err(failed)?;
                target.device().cloned()
            }
        };
        let Some(device) = device else {
            return Ok(Reach::Online);
        };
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

    /// The name of `device` when it is a paired device without a live
    /// runner; none for one that is online and for the Cloud, which a
    /// message wakes.
    async fn offline_device(&self, device: &DeviceId) -> Option<String> {
        let record = self.store().device(device.clone()).await.ok().flatten()?;
        (record.kind == DeviceKind::User && !self.devices().connected(device)).then_some(record.name)
    }

    /// Where `agent` of `conversation` works, the main agent for none.
    async fn workplace(&self, conversation: &ConversationId, agent: Option<NodeId>) -> Result<Workplace, PortFailure> {
        let root = root_of(conversation);
        let Some(node) = agent.filter(|agent| *agent != root) else {
            return Ok(Workplace { node: root, number: 0, can_spawn: true, device: None, directory: None });
        };
        let read = node.clone();
        let record = self
            .store()
            .databases()
            .read(conversation, move |connection| tree::node_record(connection, &read))
            .await
            .map_err(failed)?
            .flatten();
        let Some(record) = record else {
            return Ok(Workplace { node, number: 0, can_spawn: false, device: None, directory: None });
        };
        let device = record.placement.as_ref().and_then(|placement| placement.device.clone());
        Ok(Workplace {
            node,
            number: record.number,
            can_spawn: record.can_spawn_subagents,
            device: device.and_then(|device| DeviceId::try_from(device).ok()),
            directory: record.placement.map(|placement| placement.directory),
        })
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
        if let Reach::Offline { device } = self.plugin_reach(conversation, agent.clone(), cancel).await? {
            return Ok(CommandRun::Offline { device });
        }
        let failed_run = |error: &dyn std::fmt::Display| CommandRun::Failed { message: error.to_string() };
        let place = self.workplace(conversation, agent).await?;
        let root = root_of(conversation);
        let context = match jush_core_devices::command_context::command_context(
            self.store(),
            conversation,
            CommandCaller::agent(place.number),
        )
        .await
        {
            Ok(context) => context,
            Err(error) => return Ok(failed_run(&error)),
        };
        let commands = match self.agent().commands_for(&root, &place.node, place.can_spawn).await {
            Ok(commands) => commands,
            Err(error) => return Ok(failed_run(&error)),
        };
        let (_registration, selection) = match self.commands().registered(place.node.as_str(), conversation) {
            Some((registration, selection)) if registration.same_commands(&commands) => (registration, selection),
            Some((registration, _)) => {
                let selection = match self.catalog().select(&commands) {
                    Ok(selection) => selection,
                    Err(error) => return Ok(failed_run(&error)),
                };
                // Only the registration of an agent no session holds can lag
                // behind a plugin switch; a live one's is refreshed by
                // `AgentServer::adopt_toolset`.
                if self.agent().node(&root, &place.node).is_none() {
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
                let registration = self.commands().register(place.node.as_str(), conversation, commands, selection);
                let selection = registration.selection();
                (registration, selection)
            }
        };
        let CommandToRun { command, timeout, tail, labels, assignment } = command;
        let node = place.node.clone();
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
                cwd: place.directory.clone(),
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
        let ran = match &place.device {
            Some(device) => self.device_core().with_agent_device(conversation, device, cancel, run).await,
            None => self.device_core().with_device(conversation, None, cancel, run).await,
        };
        Ok(ran.unwrap_or_else(|error| failed_run(&error)))
    }

    /// Writes `files` into the scratch directory of `conversation` on the
    /// device where `agent` works, or the agent a message to it would reach
    /// now (`AgentServer::wake_recipient`), never into its project
    /// (`crates/runner-jobs/src/scratch.rs`); answers each file's path, a
    /// name taken already changed.
    pub(crate) async fn plugin_scratch(
        &self,
        conversation: &ConversationId,
        agent: Option<NodeId>,
        files: Vec<ScratchFile>,
        cancel: &CancellationToken,
    ) -> Result<Vec<String>, PortFailure> {
        self.plugin_conversation(conversation).await?.ok_or(no_such_conversation())?;
        let root = root_of(conversation);
        let agent = match agent.filter(|agent| *agent != root) {
            Some(agent) => {
                self.restore_tree(conversation).await.map_err(|refusal| refused(refusal.to_string()))?;
                Some(self.agent().wake_recipient(&root, &agent).await.map_err(refused)?)
            }
            None => None,
        };
        let place = self.workplace(conversation, agent).await?;
        let folder = (place.node != root).then(|| CommandCaller::agent(place.number).scratch_folder()).flatten();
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
            let mut scratch = identity
                .paths
                .join(&identity.scratch_root, &jush_command_protocol::scratch_name(conversation.as_str()));
            if let Some(folder) = &folder {
                scratch = identity.paths.join(&scratch, folder);
            }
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
        let written = match &place.device {
            Some(device) => self.device_core().with_agent_device(conversation, device, cancel, write).await,
            None => self.device_core().with_device(conversation, None, cancel, write).await,
        };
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
