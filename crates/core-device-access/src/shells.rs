//! Each agent node's device and shell environments
//! (`crates/core-device-access/src/access.rs`,
//! `crates/device-interface/src/rpc.rs`).
//!
//! A node's device is the conversation's current primary device for the root, and
//! its own for a subagent (`crates/agent-server/src/node/mod.rs`), which the
//! device access admits and lets go at once; a `shell` call that names a device
//! runs in the node's environment on that one, which stays there. A node's
//! environment on a device is runner-client's:
//!
//! - Each of its jobs runs inside the conversation's device access and is refused
//!   once the conversation no longer reaches that device.
//! - Each job's command context names the conversation and the node.
//! - While the environment lives, the node's commands answer its jobs' rpc
//!   calls.

use std::collections::{BTreeSet, HashMap};
use std::rc::{Rc, Weak};
use std::sync::Arc;

use bytes::Bytes;
use jush_agent_tools::{EnvironmentScope, NotStarted, ShellEnvironmentFactory};
use jush_core_blobs::blobs::UserBlobs;
use jush_core_store::{command_outputs::{CommandOutput, OutputRow}};
use jush_core_store::store::CoreStore;
use jush_core_store::conversations::ConversationDb;
use jush_core_store::running::{self, RunningCommand};
use jush_runner_client::{
    CommandCatalog, CommandKeeper, ContextSource, EnvironmentOptions, DeviceAccess, DeviceJob, JobWaiting, KeptStart, RemoteDevice,
    RemoteShellEnvironment, Withdrawal, edited_file, encode_output,
};
use jush_core_devices::command_context::command_context;
use jush_core_devices::files::text_of;
use jush_core_devices::device_key::{device_of, directory_of};
use jush_core_devices::router::CommandRegistration;
use jush_command_protocol::{CommandCaller, EDIT_FILE_BYTES};
use jush_device_interface::{
    CommandSet,
    CommandMedium, CommandStatus, Ending, ExecRequest, Device, DeviceError, DeviceErrorKind, DeviceFs, DeviceKey,
    PageView, Seen, ShellEnvironment, ShellError, TakenUp, Unreachable, UnsentStart, WholeOutput,
};
use jush_runner_protocol::wire::JobFileChange;
use jush_shared_types::{Attribution, BlobRef, Clock, CommandEnd, CommandId, Timestamp, EditCopies, EditedFile, NodeId, PixelSize, model_media_type_for,
};
use jush_web_api_protocol::command_history::{CommandHistoryEnd, CommandHistoryEntry};
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use futures_util::future::LocalBoxFuture;
use tokio_util::sync::CancellationToken;

use crate::access::{ConversationDevice, DeviceWait, DeviceAccessError, JobAgent, Refusal, ShowWait, Waits};
use crate::attachments::{Numbering, Unnumbered, commit};
use crate::{DeviceCore, conversation_of};

impl dyn DeviceCore + '_ {
    /// The root's device: the conversation's current primary device. The device
    /// access admits it and lets it go at once; its later operations take
    /// only a Cloud's per-operation admission.
    pub async fn conversation_device(
        &self,
        id: &ConversationId,
    ) -> Result<Rc<RemoteDevice>, DeviceError> {
        let device = self
            .with_device(id, None, &CancellationToken::new(), async |device| {
                device.device.clone()
            })
            .await?;
        Ok(Rc::new(device))
    }

    /// A subagent's own device on `device`, which the conversation reaches as
    /// its primary device, an attached one, or the device a live subagent works
    /// on (`crates/core-device-access/src/access.rs`), and whose shells start
    /// where the device's do, whichever it is. The device access admits it and
    /// lets it go at once, as [`Self::conversation_device`].
    pub async fn agent_device(&self, id: &ConversationId, device: &DeviceId) -> Result<Rc<RemoteDevice>, DeviceError> {
        let cancel = CancellationToken::new();
        let admitted = self
            .admit_device(id, Some(device), Waits::request(&cancel).for_agent())
            .await?;
        let remote = admitted.device.device.clone();
        drop(admitted);
        Ok(Rc::new(remote))
    }

    /// A node's device for taking up the commands its agents ran there, which
    /// admits nothing: the conversation's primary device as its record says, with
    /// no lease of its file gate, no wait for its device to return and no
    /// wake of its Cloud. The commands taken up wait for the runner's hello
    /// to say whether they went on, ended or were lost
    /// (`crates/runner-client/src/device_jobs.rs`).
    pub async fn adopting_device(&self, id: &ConversationId) -> Result<Rc<RemoteDevice>, DeviceError> {
        let record = self.owned_conversation(id).await?;
        let target = self.resolve_target(&record).await.map_err(|error| DeviceError::failed(None, error.to_string()))?;
        let Some(device) = target.device() else {
            return Err(DeviceError::new(
                DeviceErrorKind::Unavailable,
                "the conversation's Cloud was never made",
            ));
        };
        self.adopting_on(id, device.clone(), target.path().to_owned()).await
    }

    /// A subagent's own device on `device` for taking up the commands it ran
    /// there, which admits nothing, as [`Self::adopting_device`]: its shells
    /// start where the device's do, as [`Self::agent_device`]'s.
    pub async fn adopting_agent_device(&self, id: &ConversationId, device: &DeviceId) -> Result<Rc<RemoteDevice>, DeviceError> {
        self.owned_conversation(id).await?;
        let home = self.devices().home(device).unwrap_or_default();
        self.adopting_on(id, device.clone(), home).await
    }

    /// The device on `device` whose shells start in `path`, for taking up the
    /// commands of the conversation `id` there, which admits nothing.
    async fn adopting_on(&self, id: &ConversationId, device: DeviceId, path: String) -> Result<Rc<RemoteDevice>, DeviceError> {
        let device_record = self
            .store()
            .device(device.clone())
            .await
            .map_err(|error| DeviceError::failed(None, error.to_string()))?;
        let admission = match device_record {
            Some(record) if record.kind == jush_web_api_protocol::devices::DeviceKind::Managed => crate::cloud::cloud_of(self)
                .map_err(|error| DeviceError::failed(None, error.to_string()))?
                .operation_admission(&record)
                .await
                .map_err(|error| DeviceError::failed(None, error.to_string()))?,
            Some(_) => jush_runner_client::Admission::Free,
            // A revoked device: the commands taken up on it are lost.
            None => {
                self.devices().removed(&device);
                jush_runner_client::Admission::Free
            }
        };
        Ok(Rc::new(self.devices().adopting_device(&device, id, path, admission)))
    }

    /// Runs `job`, a shell job of the conversation's agent started on the
    /// device `key` names, inside the conversation's device access.
    ///
    /// The job holds what the device needs until it ended, and starts in the
    /// conversation's directory there. It is refused once that is another than
    /// `key` names, as after a target switch. While the conversation's primary device is a
    /// paired device without a live runner, the job waits for it as `wait` says
    /// (`crates/core-device-access/src/access.rs`).
    pub async fn run_job(
        &self,
        id: &ConversationId,
        key: &DeviceKey,
        cancel: &CancellationToken,
        wait: DeviceWait<'_>,
        agent: JobAgent,
        withdrawal: Rc<Withdrawal>,
        job: DeviceJob<'_>,
    ) -> Result<(), DeviceError> {
        let device = device_of(key)
            .and_then(|device| DeviceId::try_from(device).ok())
            .ok_or_else(|| {
                DeviceError::new(
                    DeviceErrorKind::Protocol,
                    "the job's device is no conversation's",
                )
            })?;
        let admitted = self
            .admit_device(id, Some(&device), Waits::job(cancel, wait))
            .await?;
        if admitted.device.device.key() != *key && !self.names_directory(key, &device, &admitted.device).await {
            return Err(DeviceError::new(
                DeviceErrorKind::Unavailable,
                "the conversation's device changed; the command did not run",
            ));
        }
        let directory = admitted.device.root.clone();
        // The admission is the job's until it ends, unless a move away from
        // its offline device leaves the job to that device's runner.
        let _held = self
            .conversations()
            .slot(id)
            .hold_job(device.clone(), agent, Some(admitted), withdrawal.clone());
        // A detach that committed since the admission ends it here, before
        // it starts.
        self.reaches(id, &device, &withdrawal).await?;
        self.check_installed(&device);
        job(directory).await;
        Ok(())
    }

    /// Whether `key`, of a handle on `device` made before the device was
    /// reached, names the directory of `admitted` as it was typed: from a home
    /// the device had not reported yet, or as the device's file system does not
    /// keep it. The first use names it as the device does.
    async fn names_directory(&self, key: &DeviceKey, device: &DeviceId, admitted: &ConversationDevice) -> bool {
        let (Some(typed), Ok(Some(record))) = (directory_of(key), self.store().device(device.clone()).await) else {
            return false;
        };
        let home = record.home.as_deref().unwrap_or(typed);
        let typed = record.platform.paths().from_home(home, typed);
        let (typed, here) = futures_util::join!(
            admitted.device.directory(&typed, false),
            admitted.device.directory(&admitted.root, false),
        );
        matches!((typed, here), (Ok(typed), Ok(here)) if typed == here)
    }

    /// Registers a job taken up again after a restart, which runs on the
    /// device `key` names, with its conversation until the answer is dropped,
    /// so a detach of the device stops it as it stops a job that ran from the
    /// start. A device the conversation no longer reaches stops it at once.
    pub async fn hold_adopted(
        &self,
        id: &ConversationId,
        key: &DeviceKey,
        agent: JobAgent,
        withdrawal: Rc<Withdrawal>,
    ) -> Option<Box<dyn std::any::Any>> {
        let device = device_of(key).and_then(|device| DeviceId::try_from(device).ok())?;
        let held = self
            .conversations()
            .slot(id)
            .hold_job(device.clone(), agent, None, withdrawal.clone());
        // A failure to say is no reason to stop it: the withdrawal holds
        // the reason when it was made.
        let _ = self.reaches(id, &device, &withdrawal).await;
        Some(Box::new(held))
    }

    /// Whether `device` is still the conversation's primary device or one
    /// attached to it. When it is not, the job's `withdrawal` is made, and
    /// the answer is the error that ends the job without starting it. A
    /// withdrawal made already ends it the same way.
    pub(crate) async fn reaches(
        &self,
        id: &ConversationId,
        device: &DeviceId,
        withdrawal: &Withdrawal,
    ) -> Result<(), DeviceError> {
        if let Some(reason) = withdrawal.reason() {
            return Err(DeviceError::new(DeviceErrorKind::Unavailable, reason));
        }
        // A conversation that cannot be read is no reason to end the job:
        // what refuses it says so.
        let Ok(devices) = self.conversation_devices(id).await else {
            return Ok(());
        };
        if devices.iter().any(|each| each.device == *device) {
            return Ok(());
        }
        let name = match self.store().device(device.clone()).await {
            Ok(Some(record)) => record.name,
            _ => device.to_string(),
        };
        let reason = crate::transition::detached_reason(&name);
        withdrawal.withdraw(&reason);
        Err(DeviceError::new(DeviceErrorKind::Unavailable, reason))
    }

}

impl From<DeviceAccessError> for DeviceError {
    fn from(error: DeviceAccessError) -> Self {
        match error {
            DeviceAccessError::Device(error) => error,
            DeviceAccessError::Cancelled => {
                DeviceError::new(DeviceErrorKind::Interrupted, error.to_string())
            }
            DeviceAccessError::Storage(_)
            | DeviceAccessError::Objects(_)
            | DeviceAccessError::Store(_) => DeviceError::failed(None, error.to_string()),
            DeviceAccessError::Missing
            | DeviceAccessError::Cloud(_)
            | DeviceAccessError::Refused(
                Refusal::NotAttached
                | Refusal::Busy
                | Refusal::Stopped
                | Refusal::DeviceGone
                | Refusal::HomeUnknown,
            ) => DeviceError::new(DeviceErrorKind::Unavailable, error.to_string()),
        }
    }
}

/// Makes each node's shell environments.
pub struct CoreShellEnvironments {
    /// Weak: the core owns the agent server that holds this factory.
    core: Weak<dyn DeviceCore>,
    /// The command packages a node's commands bind to.
    catalog: CommandCatalog,
}

impl CoreShellEnvironments {
    pub fn new(core: Weak<dyn DeviceCore>, catalog: CommandCatalog) -> Self {
        Self { core, catalog }
    }
}

impl ShellEnvironmentFactory<RemoteDevice> for CoreShellEnvironments {
    fn create<'a>(
        &'a self,
        scope: EnvironmentScope<'a>,
        remote: Rc<RemoteDevice>,
    ) -> LocalBoxFuture<'a, Result<Rc<dyn ShellEnvironment>, DeviceError>> {
        Box::pin(async move {
            let core = self
                .core
                .upgrade()
                .ok_or_else(|| DeviceError::offline("the backend is shutting down"))?;
            let conversation = conversation_of(scope.root);
            let context: ContextSource = {
                let core = self.core.clone();
                let conversation = conversation.clone();
                let caller = CommandCaller::agent(scope.number);
                Rc::new(move || {
                    let core = core.clone();
                    let conversation = conversation.clone();
                    let caller = caller.clone();
                    Box::pin(async move {
                        let core = core
                            .upgrade()
                            .ok_or_else(|| DeviceError::offline("the backend is shutting down"))?;
                        command_context(core.store(), &conversation, caller)
                            .await
                            .map_err(|error| DeviceError::failed(None, error.to_string()))
                    })
                })
            };
            let mut options = EnvironmentOptions::new(
                (*remote).clone(),
                context,
                scope.feed.clone(),
                scope.numbers.clone(),
            );
            options.named = scope.named.map(Arc::from);
            options.access = Some(Rc::new(JobAccess {
                core: self.core.clone(),
                conversation: conversation.clone(),
                agent: if scope.follows {
                    JobAgent::Following
                } else {
                    JobAgent::Subagent(scope.node.clone())
                },
            }));
            let device = device_of(&remote.key())
                .and_then(|device| DeviceId::try_from(device).ok())
                .ok_or_else(|| {
                    DeviceError::new(DeviceErrorKind::Protocol, "the node's device is no device's")
                })?;
            options.keeper = Some(Rc::new(Keeper {
                core: self.core.clone(),
                conversation: conversation.clone(),
                node: scope.node.clone(),
                agent: scope.agent,
                device,
                remote: remote.clone(),
                db: core.conversation_db(&conversation),
                store: core.store().clone(),
                blobs: core.blobs(),
                clock: core.clock().clone(),
            }));
            let selection = self
                .catalog
                .select(scope.commands)
                .map_err(|error| DeviceError::new(DeviceErrorKind::Protocol, error.to_string()))?;
            options.commands = Some(selection.clone());
            let environment = RemoteShellEnvironment::new(options);
            let registration = core.commands().register(
                scope.node.as_str(),
                &conversation,
                scope.commands.clone(),
                selection.clone(),
            );
            // A temporary registration held by a watch on an idle node may
            // predate a plugin toggle; a real shell always installs its own.
            registration.replace(scope.commands.clone(), selection);
            Ok(Rc::new(Registered {
                environment,
                registration,
            }) as Rc<dyn ShellEnvironment>)
        })
    }

    /// Writes the call's row in the core's command history, as not started.
    fn not_started<'a>(&'a self, call: NotStarted<'a>) -> LocalBoxFuture<'a, ()> {
        Box::pin(async move {
            let Some(core) = self.core.upgrade() else {
                return;
            };
            let conversation = conversation_of(call.root);
            let entry = CommandHistoryEntry {
                conversation: conversation.clone(),
                agent: call.agent,
                command: None,
                device: None,
                turn: Some(call.turn.clone()),
                labels: call.attribution.labels.clone(),
                assignment: call.attribution.assignment_id.clone(),
                title: call.title.to_owned(),
                script: call.script.to_owned(),
                started_at: None,
                ended_at: core.clock().now(),
                end: CommandHistoryEnd::NotStarted { reason: call.reason.to_owned() },
            };
            if let Err(error) = core.store().record_command(entry).await {
                tracing::warn!(event = "command_history.write_failed", %conversation, error = &error as &dyn std::error::Error, "a call that started no command was not written in the command history");
            }
        })
    }
}

/// The conversation's device access around each job of a node's environment.
struct JobAccess {
    core: Weak<dyn DeviceCore>,
    conversation: ConversationId,
    /// Whose the environment's jobs are.
    agent: JobAgent,
}

impl DeviceAccess for JobAccess {
    fn hold_adopted<'a>(
        &'a self,
        device: &'a DeviceKey,
        withdrawal: Rc<Withdrawal>,
    ) -> LocalBoxFuture<'a, Option<Box<dyn std::any::Any>>> {
        Box::pin(async move {
            let core = self.core.upgrade()?;
            core.hold_adopted(&self.conversation, device, self.agent.clone(), withdrawal).await
        })
    }

    fn run_job<'a>(
        &'a self,
        device: &'a DeviceKey,
        cancel: CancellationToken,
        waiting: JobWaiting<'a>,
        withdrawal: Rc<Withdrawal>,
        job: DeviceJob<'a>,
    ) -> LocalBoxFuture<'a, Result<(), DeviceError>> {
        Box::pin(async move {
            let core = self
                .core
                .upgrade()
                .ok_or_else(|| DeviceError::offline("the backend is shutting down"))?;
            let shown = Shown(waiting);
            let wait = DeviceWait {
                shown: &shown,
                follows: self.agent.follows(),
            };
            core.run_job(&self.conversation, device, &cancel, wait, self.agent.clone(), withdrawal, job).await
        })
    }
}

/// How a job's environment shows it waiting for its device.
struct Shown<'a>(JobWaiting<'a>);

impl ShowWait for Shown<'_> {
    fn shown(&self, device: Option<String>) -> LocalBoxFuture<'_, ()> {
        (self.0.shown)(device)
    }
}

/// Keeps what each job's commands leave when they end, before they read as
/// ended, as blobs of the conversation owner's:
///
/// - The copies of their edits (`crates/agent-store/src/media.rs`), read from
///   the job's device inside its device access.
/// - Their whole outputs, each with its record in the conversation's database
///   (`crates/core-store/src/command_outputs.rs`).
///
/// And it writes each command's row in the core's command history
/// (`crates/core-store/src/command_history.rs`) as the command ends.
struct Keeper {
    /// The core, through which a stored attachment reaches the pages.
    core: Weak<dyn DeviceCore>,
    conversation: ConversationId,
    /// The node whose commands these are.
    node: NodeId,
    /// The node's agent as the command history counts it.
    agent: Option<u64>,
    /// The node's device.
    device: DeviceId,
    remote: Rc<RemoteDevice>,
    db: ConversationDb,
    store: CoreStore,
    blobs: UserBlobs,
    clock: Arc<dyn Clock>,
}

impl Keeper {
    /// Writes `command`'s row in the core's command history
    /// (`crates/core-store/src/command_history.rs`): its end `end` at
    /// `ended`, the call that started it, `start`, and its start as its
    /// record as running keeps it, none for a command that ended before it
    /// was recorded running. A row not written is logged: the command ends
    /// all the same.
    async fn enter(&self, command: &CommandId, start: &KeptStart, end: &CommandEnd, ended: Timestamp) {
        let Some(end) = CommandHistoryEnd::of(end) else {
            return;
        };
        let wanted = command.clone();
        let started_at = match self.db.call(move |connection| running::read(connection, &wanted)).await {
            Ok(running) => running.map(|running| running.started),
            Err(error) => {
                tracing::warn!(event = "command_record.read_failed", conversation = %self.conversation, %command, error = &error as &dyn std::error::Error, "a command's record as running was not read");
                None
            }
        };
        let attribution = start.caller.attribution();
        let entry = CommandHistoryEntry {
            conversation: self.conversation.clone(),
            agent: self.agent,
            command: Some(command.clone()),
            device: Some(self.device.clone()),
            turn: start.caller.turn.clone(),
            labels: attribution.labels,
            assignment: attribution.assignment_id,
            title: start.title.clone(),
            script: start.script.clone(),
            started_at,
            ended_at: ended,
            end,
        };
        if let Err(error) = self.store.record_command(entry).await {
            tracing::warn!(event = "command_history.write_failed", conversation = %self.conversation, %command, error = &error as &dyn std::error::Error, "a command's row was not written in the command history");
        }
    }

    /// Records `command`, which runs as the job `job`, and while `unsent` waits
    /// to start.
    ///
    /// It records the job first, by its device, so a runner's hello finds its
    /// conversation, then the command in the conversation's database
    /// (`crates/core-store/src/command_outputs.rs`). A command recorded
    /// as waiting is recorded again as sent once its job starts.
    async fn record(&self, command: &CommandId, job: &str, start: &KeptStart, unsent: Option<&UnsentStart>) {
        let indexed = self
            .store
            .record_running_job(job.to_owned(), self.device.clone(), self.conversation.clone(), unsent.is_none())
            .await;
        if let Err(error) = indexed {
            // The command runs all the same; a backend that starts again
            // does not take it up.
            tracing::warn!(event = "job.record_failed", conversation = %self.conversation, %command, kind = "job", error = &error as &dyn std::error::Error, "a running job was not recorded");
            return;
        }
        let running = RunningCommand {
            command: command.clone(),
            node: self.node.clone(),
            device: self.device.clone(),
            job: job.to_owned(),
            tool_use_id: start.caller.tool_use_id.clone(),
            turn: start.caller.turn.clone(),
            labels: start.caller.labels.clone(),
            assignment_id: start.caller.assignment_id.clone(),
            title: start.title.clone(),
            script: start.script.clone(),
            service: start.service,
            started: self.clock.now(),
            places: Default::default(),
            unsent: unsent.cloned(),
        };
        let recorded = self
            .db
            .call(move |connection| running::record(connection, &running))
            .await;
        if let Err(error) = recorded {
            tracing::warn!(event = "job.record_failed", conversation = %self.conversation, %command, kind = "command", error = &error as &dyn std::error::Error, "a running command was not recorded");
        }
    }

    /// Stores `output` as a blob, in the kept output's records.
    async fn put(&self, output: &WholeOutput) -> Result<jush_shared_types::BlobRef, String> {
        let output = output.clone();
        // Encoding 16 MiB would hold the core's thread.
        let encoded = tokio::task::spawn_blocking(move || encode_output(&output))
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())?;
        self.blobs
            .put(Bytes::from(encoded))
            .await
            .map_err(|error| error.to_string())
    }

    /// Stores `medium`, the original bytes its job viewed, as the agent's
    /// attachment, the one that has its bytes already or the next, and
    /// answers its id or why it is none; none for a medium whose bytes the
    /// backend does not have.
    async fn attach_medium(&self, command: &CommandId, medium: &CommandMedium) -> Option<Result<String, String>> {
        let bytes = medium.bytes.as_ref().ok()?;
        let stored = self.store_medium(medium, bytes).await;
        match &stored {
            Ok(number) => {
                tracing::info!(event = "medium_attachment.stored", conversation = %self.conversation, %command, medium = medium.number, attachment = %number, "a medium a command viewed is an attachment");
            }
            Err(error) => {
                tracing::warn!(event = "medium_attachment.store_failed", conversation = %self.conversation, %command, medium = medium.number, %error, "a medium a command viewed was not stored as an attachment");
            }
        }
        Some(stored)
    }

    /// Stores `bytes`, `medium`'s, as an attachment and answers its id.
    async fn store_medium(&self, medium: &CommandMedium, bytes: &Bytes) -> Result<String, String> {
        let core = self.core.upgrade().ok_or("the backend is stopping")?;
        let blob = self.blobs.put(bytes.clone()).await.map_err(|error| error.to_string())?;
        let attachment = Unnumbered {
            name: medium_name(medium),
            media_type: medium.media_type.clone(),
            size: u64::try_from(bytes.len()).expect("a medium's size fits u64"),
            pixels: medium
                .width
                .zip(medium.height)
                .map(|(width, height)| PixelSize { width, height }),
            blob,
            node: Some(self.node.clone()),
            source: None,
        };
        let announce = {
            let core = core.this();
            let conversation = self.conversation.clone();
            move || core.summary_changed(&conversation)
        };
        let row = commit(core.tasks(), self.db.clone(), attachment, Numbering::SameBytes, announce).await?;
        Ok(row.number.to_string())
    }

    /// Stores `text` as a blob.
    async fn put_text(&self, text: String) -> Result<BlobRef, String> {
        self.blobs
            .put(Bytes::from(text))
            .await
            .map_err(|error| error.to_string())
    }
}

/// The device's copies the edit segments of `files` name, each read once with
/// one request (`crates/agent-store/src/media.rs`): each copy's text, when it
/// is text within the edit limits, or why it is not stored. The runner
/// keeps no copy that is not.
async fn read_copies(
    device: &RemoteDevice,
    files: &[JobFileChange],
) -> HashMap<String, Result<String, String>> {
    let paths: Vec<String> = files
        .iter()
        .flat_map(|file| &file.edits)
        .filter(|segment| segment.modified.is_some())
        .flat_map(|segment| [segment.original.clone(), segment.modified.clone()])
        .flatten()
        .collect::<BTreeSet<String>>()
        .into_iter()
        .collect();
    if paths.is_empty() {
        return HashMap::new();
    }
    let limit = u64::try_from(EDIT_FILE_BYTES).expect("the edit limit fits u64");
    match device.read_files(&paths, limit).await {
        Ok(read) => paths
            .into_iter()
            .zip(read)
            .map(|(path, bytes)| {
                let text = bytes
                    .map_err(|error| error.to_string())
                    .and_then(|bytes| text_of(Vec::from(bytes)).map_err(|refusal| refusal.to_string()));
                (path, text)
            })
            .collect(),
        Err(error) => paths
            .into_iter()
            .map(|path| (path, Err(error.to_string())))
            .collect(),
    }
}

impl CommandKeeper for Keeper {
    /// Records the job in the core database first, by its device, so a
    /// runner's hello finds its conversation, then the command in the
    /// conversation's (`crates/core-store/src/command_outputs.rs`).
    fn started<'a>(&'a self, command: &'a CommandId, job: &'a str, start: &'a KeptStart) -> LocalBoxFuture<'a, ()> {
        Box::pin(self.record(command, job, start, None))
    }

    fn waiting<'a>(
        &'a self,
        command: &'a CommandId,
        job: &'a str,
        start: &'a KeptStart,
        unsent: &'a UnsentStart,
    ) -> LocalBoxFuture<'a, ()> {
        Box::pin(self.record(command, job, start, Some(unsent)))
    }

    fn retain<'a>(
        &'a self,
        command: &'a CommandId,
        files: &'a [JobFileChange],
    ) -> LocalBoxFuture<'a, Vec<EditedFile>> {
        Box::pin(async move {
            // Each copy is stored once, however many segments name it; an
            // empty one stands before a segment that created its file.
            let mut stored: HashMap<Option<String>, Result<BlobRef, String>> = HashMap::new();
            for (path, text) in read_copies(&self.remote, files).await {
                let blob = match text {
                    Ok(text) => self.put_text(text).await,
                    Err(error) => Err(error),
                };
                stored.insert(Some(path), blob);
            }
            let created = files
                .iter()
                .flat_map(|file| &file.edits)
                .any(|segment| segment.original.is_none() && segment.modified.is_some());
            if created {
                stored.insert(None, self.put_text(String::new()).await);
            }
            let mut retained = Vec::with_capacity(files.len());
            for file in files {
                let copies: Vec<Option<EditCopies>> = file
                    .edits
                    .iter()
                    .map(|segment| {
                        let modified = segment.modified.clone()?;
                        let blob = |path: Option<String>| {
                            stored
                                .get(&path)
                                .cloned()
                                .expect("every copy a segment names was read")
                        };
                        let copies = blob(segment.original.clone()).and_then(|original| {
                            Ok(EditCopies {
                                original,
                                modified: blob(Some(modified))?,
                            })
                        });
                        if let Err(error) = &copies {
                            // The file's record stays in the list without this
                            // segment's copies.
                            tracing::warn!(event = "edit_copies.store_failed", conversation = %self.conversation, %command, path = %file.path, %error, "an edit's copies were not stored");
                        }
                        copies.ok()
                    })
                    .collect();
                retained.push(edited_file(file, |segment| copies[segment].clone()));
            }
            retained
        })
    }

    fn attach<'a>(
        &'a self,
        command: &'a CommandId,
        media: &'a [CommandMedium],
    ) -> LocalBoxFuture<'a, Vec<Option<Result<String, String>>>> {
        Box::pin(async move {
            let mut attachments = Vec::with_capacity(media.len());
            for medium in media {
                attachments.push(self.attach_medium(command, medium).await);
            }
            attachments
        })
    }

    fn stored_blob<'a>(&'a self, blob: &'a BlobRef) -> LocalBoxFuture<'a, Option<Bytes>> {
        Box::pin(async move {
            match self.blobs.get(blob).await {
                Ok(bytes) => bytes,
                // The medium is read from the device instead.
                Err(error) => {
                    tracing::warn!(event = "blob.read_failed", conversation = %self.conversation, %blob, %error, "a blob was not read");
                    None
                }
            }
        })
    }

    fn looked<'a>(&'a self, command: &'a CommandId, seen: Seen) -> LocalBoxFuture<'a, ()> {
        Box::pin(async move {
            let (wanted, node) = (command.clone(), self.node.clone());
            let recorded = self
                .db
                .call(move |connection| running::set_place(connection, &wanted, &node, seen))
                .await;
            if let Err(error) = recorded {
                // The model keeps its place; a backend that starts again
                // shows it the output from its last recorded place.
                tracing::warn!(event = "command_place.record_failed", conversation = %self.conversation, %command, error = &error as &dyn std::error::Error, "a place in a command's output was not recorded");
            }
        })
    }

    fn keep_output<'a>(
        &'a self,
        command: &'a CommandId,
        start: &'a KeptStart,
        end: CommandEnd,
        output: &'a WholeOutput,
        media: &'a [CommandMedium],
    ) -> LocalBoxFuture<'a, ()> {
        Box::pin(async move {
            let ended = self.clock.now();
            // The ledger's row first: a backend that stops before the end
            // below is recorded finds the command running and ends it again,
            // and the ledger keeps the row it holds.
            self.enter(command, start, &end, ended).await;
            let attribution = start.caller.attribution();
            let stored = match self.put(output).await {
                Ok(blob) => OutputRow::Stored {
                    blob,
                    missing: output.missing().cloned(),
                },
                Err(reason) => {
                    tracing::warn!(event = "command_output.store_failed", conversation = %self.conversation, %command, %reason, "a command's output was not stored");
                    OutputRow::NotStored(reason)
                }
            };
            let row = CommandOutput {
                command: command.clone(),
                title: start.title.clone(),
                labels: attribution.labels.clone(),
                assignment_id: attribution.assignment_id.clone(),
                // Its record as running gives its start.
                started: None,
                ended,
                end,
                output: stored,
                media: media.to_vec(),
            };
            let recorded = self
                .db
                .call(move |connection| running::end(connection, row))
                .await;
            match recorded {
                Ok(Some(job)) => {
                    if let Err(error) = self.store.end_running_job(job).await {
                        // A runner's next hello lists no such job, and the
                        // backend finds nothing to take up.
                        tracing::warn!(event = "job_record.remove_failed", conversation = %self.conversation, %command, error = &error as &dyn std::error::Error, "a running job's record was not removed");
                    }
                }
                Ok(None) => {}
                // The command ends all the same; `jush shell output` then
                // finds no record of it.
                Err(error) => {
                    tracing::warn!(event = "command_output.record_failed", conversation = %self.conversation, %command, error = &error as &dyn std::error::Error, "a command's output was not recorded");
                }
            }
        })
    }
}

/// A node's environment, and the registration that answers its jobs' rpc
/// calls with the node's commands while it lives.
struct Registered {
    environment: RemoteShellEnvironment,
    registration: CommandRegistration,
}

impl ShellEnvironment for Registered {
    /// Starts the command; a job whose device is the conversation's offline
    /// device waits for it in its admission (`crates/core-device-access/src/access.rs`).
    fn start(
        &self,
        request: ExecRequest,
        cancel: CancellationToken,
    ) -> LocalBoxFuture<'_, Result<CommandId, ShellError>> {
        self.environment.start(request, cancel)
    }

    fn ended<'a>(&'a self, command: &'a CommandId) -> LocalBoxFuture<'a, Result<Ending, ShellError>> {
        self.environment.ended(command)
    }

    fn status(&self, command: &CommandId) -> Result<CommandStatus, ShellError> {
        self.environment.status(command)
    }

    fn title(&self, command: &CommandId) -> Option<String> {
        self.environment.title(command)
    }

    fn attribution(&self, command: &CommandId) -> Attribution {
        self.environment.attribution(command)
    }

    fn quiet(&self, command: &CommandId) -> Result<std::time::Duration, ShellError> {
        self.environment.quiet(command)
    }

    fn outliving(&self, command: &CommandId) -> Vec<String> {
        self.environment.outliving(command)
    }

    fn unreachable(&self, command: &CommandId) -> Option<Unreachable> {
        self.environment.unreachable(command)
    }

    fn media(&self, command: &CommandId) -> Result<Vec<CommandMedium>, ShellError> {
        self.environment.media(command)
    }

    fn read_output<'a>(
        &'a self,
        command: &'a CommandId,
    ) -> LocalBoxFuture<'a, Result<WholeOutput, ShellError>> {
        self.environment.read_output(command)
    }

    fn abort<'a>(&'a self, command: &'a CommandId) -> LocalBoxFuture<'a, Result<(), ShellError>> {
        self.environment.abort(command)
    }

    fn page_views(&self) -> Vec<PageView> {
        self.environment.page_views()
    }

    fn release_command<'a>(&'a self, command: &'a CommandId) -> LocalBoxFuture<'a, bool> {
        self.environment.release_command(command)
    }

    fn stop_waiting(&self) -> LocalBoxFuture<'_, ()> {
        self.environment.stop_waiting()
    }

    fn adopt(&self, taken: TakenUp) {
        self.environment.adopt(taken);
    }

    fn detach_all(&self) -> LocalBoxFuture<'_, ()> {
        self.environment.detach_all()
    }

    fn dispose_all(&self) -> LocalBoxFuture<'_, ()> {
        self.environment.dispose_all()
    }

    fn owns_command(&self, command: &CommandId) -> bool {
        self.environment.owns_command(command)
    }

    /// The jobs' manifest, then the node's registration, which every
    /// environment of the node shares and each replaces alike.
    fn replace_commands(&self, commands: &Rc<CommandSet>) -> Result<(), DeviceError> {
        self.environment.replace_commands(commands)?;
        if let Some(selection) = self.environment.selection() {
            self.registration.replace(commands.clone(), selection);
        }
        Ok(())
    }
}

/// The name an attachment of `medium` goes by: its file's, or, for one viewed
/// from stdin, its kind and number with its type's extension, such as
/// `image-1.png`.
fn medium_name(medium: &CommandMedium) -> String {
    if let Some(name) = &medium.name {
        return name.clone();
    }
    match model_media_type_for(&medium.media_type) {
        Some(entry) => format!("{}-{}.{}", entry.kind.name(), medium.number, entry.extension),
        None => format!("medium-{}", medium.number),
    }
}
