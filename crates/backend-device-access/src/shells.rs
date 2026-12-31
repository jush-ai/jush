//! Each agent node's device and shell environments
//! (`crates/backend-device-access/src/access.rs`,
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
use jush_agent_tools::{EnvironmentScope, ShellEnvironmentFactory};
use jush_backend_blobs::blobs::UserBlobs;
use jush_backend_database::command_outputs::{CommandOutput, OutputRow};
use jush_backend_database::conversation_attachments::AttachmentSource;
use jush_backend_database::control::ControlService;
use jush_backend_database::conversations::ConversationDb;
use jush_agent_store::retry_handoff;
use jush_backend_database::StorageError;
use jush_backend_database::running::{self, RunningCommand};
use jush_runner_client::{
    CommandCatalog, CommandKeeper, ContextSource, EnvironmentOptions, DeviceAccess, RemoteDevice,
    RemoteShellEnvironment, Withdrawal, edited_file, encode_output,
};
use jush_backend_runners::command_context::command_context;
use jush_backend_runners::files::text_of;
use jush_backend_runners::device_key::device_of;
use jush_backend_runners::router::CommandRegistration;
use jush_command_protocol::{CommandCaller, EDIT_FILE_BYTES};
use jush_device_interface::{
    CommandSet, CommandWait,
    CommandMedium, CommandStatus, Ending, ExecRequest, Device, DeviceError, DeviceErrorKind, DeviceKey,
    JobDispatch, OutputRead, PageView, Seen, ShellEnvironment, ShellError, TakenUp, Unreachable, WholeOutput,
};
use jush_runner_protocol::wire::JobFileChange;
use jush_shared_types::{
    BlobRef, Clock, CommandEnd, CommandId, EditCopies, EditedFile, NodeId, PixelSize, model_media_type_for,
};
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use futures_util::future::LocalBoxFuture;
use tokio_util::sync::CancellationToken;

use crate::access::{DeviceWait, DeviceAccessError, HeldJob, JobAgent, Refusal, Waits};
use crate::attachment_commands::{Numbering, Unnumbered, commit};
use crate::{DeviceShard, conversation_of};

impl dyn DeviceShard + '_ {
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
    /// on (`crates/backend-device-access/src/access.rs`), and whose shells start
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
            .control()
            .device(device.clone())
            .await
            .map_err(|error| DeviceError::failed(None, error.to_string()))?;
        let admission = match device_record {
            Some(record) if record.kind == jush_web_api_protocol::devices::DeviceKind::Managed => self
                .cloud_shard()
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

    /// Hold device access through execution and the reads it needs at exit,
    /// not through retries of a database write after the device is done.
    ///
    /// The job holds what the device needs until it ended, and it is refused
    /// once `key` is not the key the conversation reaches that device by, as
    /// after a target switch. While the conversation's primary device is a
    /// paired device without a live runner, the job waits for it as `wait` says
    /// (`crates/backend-device-access/src/access.rs`).
    async fn admit_job(
        &self,
        id: &ConversationId,
        key: &DeviceKey,
        cancel: &CancellationToken,
        wait: DeviceWait<'_>,
        agent: JobAgent,
        withdrawal: Rc<Withdrawal>,
    ) -> Result<HeldJob, DeviceError> {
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
        if admitted.device.device.key() != *key {
            return Err(DeviceError::new(
                DeviceErrorKind::Unavailable,
                "the conversation's device changed; the command did not run",
            ));
        }
        // The admission is the job's until it ends, unless a move away from
        // its offline device leaves the job to that device's runner.
        let held = self
            .conversations()
            .slot(id)
            .hold_job(device.clone(), agent, Some(admitted), withdrawal.clone());
        // A detach that committed since the admission ends it here, before
        // it starts.
        self.reaches(id, &device, &withdrawal).await?;
        self.check_installed(&device);
        Ok(held)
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
        let name = match self.control().device(device.clone()).await {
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
                Refusal::Archived
                | Refusal::NotAttached
                | Refusal::Busy
                | Refusal::Stopped
                | Refusal::DeviceGone
                | Refusal::HomeUnknown,
            ) => DeviceError::new(DeviceErrorKind::Unavailable, error.to_string()),
        }
    }
}

/// Resolves the `JUSH_AGENT` number for a shell or schedule watch running in
/// `conversation` on node agent number `node_agent`: `0` for a top-level
/// conversation's main agent, or the subagent's own number for a subagent
/// conversation (whose tree only has a root node numbered `0`).
pub async fn agent_env_number(
    control: &ControlService,
    conversation: &ConversationId,
    node_agent: u64,
) -> Result<u64, StorageError> {
    if node_agent > 0 {
        return Ok(node_agent);
    }
    Ok(control
        .subagent_conversation(conversation.clone())
        .await?
        .map(|sub| sub.number)
        .unwrap_or(0))
}

/// Makes each node's shell environments.
pub struct ShardShellEnvironments {
    /// Weak: the shard owns the agent server that holds this factory.
    shard: Weak<dyn DeviceShard>,
    /// The command packages a node's commands bind to.
    catalog: CommandCatalog,
}

impl ShardShellEnvironments {
    pub fn new(shard: Weak<dyn DeviceShard>, catalog: CommandCatalog) -> Self {
        Self { shard, catalog }
    }
}

impl ShellEnvironmentFactory<RemoteDevice> for ShardShellEnvironments {
    fn create<'a>(
        &'a self,
        scope: EnvironmentScope<'a>,
        remote: Rc<RemoteDevice>,
    ) -> LocalBoxFuture<'a, Result<Rc<dyn ShellEnvironment>, DeviceError>> {
        Box::pin(async move {
            let shard = self
                .shard
                .upgrade()
                .ok_or_else(|| DeviceError::offline("the backend is shutting down"))?;
            let conversation = conversation_of(scope.root);
            let context: ContextSource = {
                let shard = self.shard.clone();
                let conversation = conversation.clone();
                let node_agent = scope.agent;
                Rc::new(move || {
                    let shard = shard.clone();
                    let conversation = conversation.clone();
                    Box::pin(async move {
                        let shard = shard
                            .upgrade()
                            .ok_or_else(|| DeviceError::offline("the backend is shutting down"))?;
                        let agent = agent_env_number(shard.control(), &conversation, node_agent).await
                            .map_err(|error| DeviceError::failed(None, error.to_string()))?;
                        let context = command_context(shard.control(), shard.user(), &conversation, CommandCaller::agent(node_agent))
                            .await.map_err(|error| DeviceError::failed(None, error.to_string()))?;
                        Ok((context, agent))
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
                shard: self.shard.clone(),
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
                shard: self.shard.clone(),
                conversation: conversation.clone(),
                node: scope.node.clone(),
                device,
                remote: remote.clone(),
                db: shard.conversation_db(&conversation),
                control: shard.control().clone(),
                blobs: shard.blobs(),
                clock: shard.clock().clone(),
            }));
            let selection = self
                .catalog
                .select(scope.commands)
                .map_err(|error| DeviceError::new(DeviceErrorKind::Protocol, error.to_string()))?;
            options.commands = Some(selection.clone());
            let environment = RemoteShellEnvironment::new(options);
            let registration = shard.commands().register(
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
}

/// The conversation's device access around each job of a node's environment.
struct JobAccess {
    shard: Weak<dyn DeviceShard>,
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
            let shard = self.shard.upgrade()?;
            shard.hold_adopted(&self.conversation, device, self.agent.clone(), withdrawal).await
        })
    }

    fn admit_job<'a>(
        &'a self,
        device: &'a DeviceKey,
        cancel: &'a CancellationToken,
        shown: &'a dyn Fn(Option<String>),
        withdrawal: Rc<Withdrawal>,
    ) -> LocalBoxFuture<'a, Result<Box<dyn std::any::Any>, DeviceError>> {
        Box::pin(async move {
            let shard = self.shard.upgrade()
                .ok_or_else(|| DeviceError::offline("the backend is shutting down"))?;
            let wait = DeviceWait { shown, follows: self.agent.follows() };
            let held = shard.admit_job(&self.conversation, device, cancel, wait, self.agent.clone(), withdrawal).await?;
            Ok(Box::new(held) as Box<dyn std::any::Any>)
        })
    }
}

/// Keeps what each job's commands leave when they end, before they read as
/// ended, as blobs of the conversation owner's:
///
/// - The copies of their edits (`crates/agent-store/src/media.rs`), read from
///   the job's device inside its device access.
/// - Their whole outputs, each with its record in the conversation's database
///   (`crates/backend-database/src/command_outputs.rs`).
struct Keeper {
    /// The shard, through which a stored attachment reaches the pages.
    shard: Weak<dyn DeviceShard>,
    conversation: ConversationId,
    /// The node whose commands these are.
    node: NodeId,
    /// The node's device.
    device: DeviceId,
    remote: Rc<RemoteDevice>,
    db: ConversationDb,
    control: ControlService,
    blobs: UserBlobs,
    clock: Arc<dyn Clock>,
}

impl Keeper {
    /// Both halves of registration precede admission. A failed second
    /// write leaves no runnable command, even if cleanup also fails.
    async fn record(&self, command: &CommandId, job: &str, request: &ExecRequest) -> Result<(), StorageError> {
        let shard = self.shard.upgrade().ok_or(StorageError::Closed)?;
        let slot = shard.conversations().slot(&self.conversation);
        let _registration = slot.registering.acquire().await;
        let waiting = JobDispatch::Waiting { cwd: request.cwd.clone(), viewable: request.viewable.clone() };
        self.control.record_running_job(
            job.to_owned(), command.clone(), self.device.clone(), self.conversation.clone(), waiting,
            request.caller.turn.clone().filter(|_| self.node.as_str() == self.conversation.as_str()),
        ).await?;
        let running = RunningCommand {
            command: command.clone(),
            node: self.node.clone(),
            device: self.device.clone(),
            job: job.to_owned(),
            tool_use_id: request.caller.tool_use_id.clone(),
            turn: request.caller.turn.clone(),
            title: request.title.clone(),
            script: request.script.clone(),
            service: request.service,
            started: self.clock.now(),
            places: Default::default(),
        };
        let block = request.block.clone().expect("only a new shell call registers with the conversation");
        if let Err(error) = self.db.call(move |db| running::record(db, &running, &block)).await {
            shard.retire_job(&self.conversation, &self.device, job.to_owned(), None);
            return Err(error);
        }
        Ok(())
    }

    /// Stores `output` as a blob, in the kept output's records.
    async fn put(&self, output: &WholeOutput) -> Result<jush_shared_types::BlobRef, String> {
        let output = output.clone();
        // Encoding 16 MiB would hold the shard's thread.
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
        let shard = self.shard.upgrade().ok_or("the backend is stopping")?;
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
            copies: medium.path.iter().map(|path| AttachmentSource {
                device: self.device.clone(), path: path.clone(),
            }).collect(),
        };
        let announce = {
            let shard = shard.this();
            let conversation = self.conversation.clone();
            move || shard.summary_changed(&conversation)
        };
        let row = commit(shard.tasks(), self.db.clone(), attachment, Numbering::SameBytes, announce).await?;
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
    fn register<'a>(
        &'a self, command: &'a CommandId, job: &'a str, request: &'a ExecRequest,
    ) -> LocalBoxFuture<'a, Result<(), DeviceError>> {
        Box::pin(async move {
            self.record(command, job, request).await.map_err(|error| {
                tracing::warn!(event = "job.record_failed", conversation = %self.conversation, %command, %job, %error);
                DeviceError::failed(None, "Could not save the command. It did not run.")
            })
        })
    }

    fn dispatch<'a>(&'a self, job: &'a str) -> LocalBoxFuture<'a, Result<bool, DeviceError>> {
        Box::pin(async move {
            self.control.dispatch_job(job.to_owned()).await.map_err(|error| {
                tracing::warn!(event = "job.dispatch_failed", conversation = %self.conversation, %job, %error);
                DeviceError::failed(None, "Could not save the command's start. It did not run.")
            })
        })
    }

    fn recover<'a>(&'a self, command: &'a CommandId, job: &'a str) -> LocalBoxFuture<'a, Option<JobDispatch>> {
        Box::pin(async move {
            let shard = self.shard.upgrade()?;
            let saved = retry_handoff(shard.closed(), || {
                self.control.job_dispatch(job.to_owned(), command.clone(), self.device.clone(), self.conversation.clone())
            }, |error| tracing::warn!(event = "job.dispatch_read_failed", %command, %job, %error)).await?;
            // A removed device can lose its index before the command is
            // taken up. Absence never grants permission to send a start.
            Some(saved.unwrap_or(JobDispatch::Sent))
        })
    }

    fn stop<'a>(&'a self, job: &'a str) -> LocalBoxFuture<'a, bool> {
        Box::pin(async move {
            let Some(shard) = self.shard.upgrade() else { return false };
            retry_handoff(shard.closed(), || self.control.stop_job(job.to_owned()), |error| {
                tracing::warn!(event = "job.stop_record_failed", %job, %error);
            }).await.is_some()
        })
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
        title: &'a str,
        end: CommandEnd,
        output: &'a WholeOutput,
        media: &'a [CommandMedium],
        detached: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, bool> {
        Box::pin(async move {
            let Some(shard) = self.shard.upgrade() else { return false };
            let ended = self.clock.now();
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
                title: title.to_owned(),
                started: None,
                ended,
                end,
                output: stored,
                media: media.to_vec(),
            };
            let closed = async {
                tokio::select! {
                    () = shard.closed() => {}
                    () = detached.cancelled() => {}
                }
            };
            let saved = retry_handoff(closed, || async {
                let output = row.clone();
                let saved = self.db.call(move |db| running::end(db, output)).await;
                // A long outage can outlast the blob collector's grace.
                // There is no row to keep these bytes alive yet.
                if saved.is_err() && let OutputRow::Stored { blob, .. } = &row.output {
                    self.blobs.keep(blob).await;
                }
                saved
            }, |error| {
                tracing::warn!(event = "command_output.record_failed", conversation = %self.conversation, %command, %error);
            }).await;
            let Some(job) = saved else { return false };
            if let Some(job) = job {
                shard.retire_job(&self.conversation, &self.device, job, Some(command.clone()));
            }
            true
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
    /// device waits for it in its admission (`crates/backend-device-access/src/access.rs`).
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

    fn set_service(&self, command: &CommandId, service: bool) -> Result<bool, ShellError> {
        self.environment.set_service(command, service)
    }

    fn read_status(&self, command: &CommandId, read: OutputRead) -> Result<CommandStatus, ShellError> {
        self.environment.read_status(command, read)
    }

    fn title(&self, command: &CommandId) -> Option<String> {
        self.environment.title(command)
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

    fn stop_jobs(&self, until: CommandWait) -> LocalBoxFuture<'_, ()> {
        self.environment.stop_jobs(until)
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
