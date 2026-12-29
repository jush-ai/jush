//! The product's side of the plugins' port
//! (`crates/plugin-interface/src/lib.rs`).
//!
//! It serves:
//!
//! - package calls and reads of a conversation through its device access;
//! - the attachments they copy from a device and write on one;
//! - the user's blobs;
//! - the Providers service's images.
//!
//! The plugin host answers the rest itself.

use std::rc::Weak;
use std::sync::Arc;

use bytes::Bytes;
use jush_core_device_access::{DeviceCore, attachments};
use jush_core_device_access::device_git::DeviceGitError;
use jush_plugin_interface::{CoreDevice, DeviceFacts, GitEntry, GitFile, GitRefusal, GitTree, Machine, MachineGpu, MachineUsage};
use jush_core_device_access::access::DeviceAccessError;
use jush_core_device_access::plugin_files::{ReadFilesError, look_files};
use jush_core_device_access::root_of;
use jush_core_device_access::stream::{ResidentBinding, ResidentCall, UserCallError, UserCallKind};
use jush_plugin_host::{CommandToRun, Lost, MediaCall, Place, PluginMessage, ProductPort, ReadOn, ScriptOn, VideoJob};
use jush_core_store::conversation_index::RecordChange;
use jush_core_store::devices::DeviceRecord;
use jush_device_interface::{RpcInvocation, RpcPort};
use jush_runner_client::Link;
use jush_web_api_protocol::conversations::ConversationTarget;
use jush_core_store::conversation_attachments::AttachmentRow;
use jush_core_store::seal::{Row, VaultKey};
use jush_runner_client::ResidentCallError;
use jush_command_declarations::NativeOperation;
use jush_device_interface::{DeviceErrorKind, JobCaller, PortError};
use jush_plugin_interface::{
    AgentFacts, AskedVideo, AudioAsk, AudioVoices, CallKind, CommandRun, ConversationFacts, Delivery, ImageAsk, MadeAudio,
    EndedTurn, MediaListing, MadeImage, PluginId, PortFailure, PortRefusal, Reach, ScratchFile, SmallAsk, TranscriptAt, TurnStanding,
    VideoAsk,
};
use jush_device_interface::{DeviceFile, DeviceRead};
use jush_shared_types::{B64Bytes, BlobRef, MediaKind, NodeId, Timestamp, TurnId};
use jush_web_api_protocol::attachments::ConversationAttachment;
use jush_web_api_protocol::conversations::{TranscriptPage, TranscriptQuery};
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::ids::{ConversationId, DeviceId, UserId};
use jush_web_api_protocol::query::StrictBool;
use futures_util::future::LocalBoxFuture;
use garde::Validate as _;
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use super::Core;
use crate::conversation::TranscriptRefusal;
use crate::conversation::project_files::Searched;
use crate::conversation::small_requests::SmallRequestFailure;
use crate::services::CoreServices;

/// The most bytes of a package call's JSON answer.
///
/// Bounded because the answer is read into memory from a package's process.
const CALL_ANSWER_MAX_BYTES: usize = 1024 * 1024;

/// The core as its plugins' port reaches it. Weak: the core owns the
/// plugins that hold it.
pub(crate) struct CorePort {
    pub(crate) core: Weak<Core>,
    pub(crate) services: Arc<CoreServices>,
    /// The core's key, which the plugins' secrets are sealed under.
    pub(crate) key: VaultKey,
    /// The shard thread's client of the plugins' outbound requests.
    pub(crate) web: reqwest::Client,
}

impl CorePort {
    fn core(&self) -> Result<std::rc::Rc<Core>, PortFailure> {
        self.core
            .upgrade()
            .ok_or_else(|| PortError::Ended("the backend is shutting down".into()).into())
    }
}

impl ProductPort for CorePort {
    fn tell_agent<'a>(
        &'a self, conversation: &'a ConversationId, notice: jush_plugin_host::AgentNotice,
    ) -> LocalBoxFuture<'a, Result<(), PortFailure>> {
        Box::pin(async move {
            let message = jush_shared_types::AgentMessage {
                id: notice.id, recipient_id: root_of(conversation), sender: None, timestamp: notice.at,
                content: notice.content, event: notice.event, origin: None,
                labels: Default::default(), assignment_id: None,
            };
            self.core()?.deliver_notice(conversation, jush_agent_session::Notice::Message, message).await?;
            Ok(())
        })
    }

    fn start_realtime<'a>(
        &'a self,
        device: Option<&'a DeviceId>,
        ask: jush_plugin_interface::RealtimeAsk,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<jush_plugin_interface::RealtimeSession, PortFailure>> {
        Box::pin(async move { super::realtime::start(&*self.core()?, device, ask, cancel).await })
    }

    fn package_call<'a>(
        &'a self,
        conversation: &'a ConversationId,
        device: Option<&'a DeviceId>,
        operation: &'a NativeOperation,
        args: Map<String, Value>,
        input: String,
        kind: CallKind,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<Value, PortFailure>> {
        Box::pin(async move {
            let core = self.core()?;
            let call = resident_call(&core, operation, args, input)?;
            let kind = match kind {
                CallKind::Starts => UserCallKind::Starts,
                CallKind::Operates => UserCallKind::Operates,
                CallKind::Looks => UserCallKind::Looks,
            };
            let answer: Bytes = core
                .device_core()
                .user_call(conversation, device, kind, &call, cancel)
                .await
                .map_err(call_failure)?;
            json(&answer)
        })
    }

    fn device_call<'a>(
        &'a self,
        device: &'a DeviceId,
        operation: &'a NativeOperation,
        args: Map<String, Value>,
        input: String,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<Value, PortFailure>> {
        Box::pin(async move {
            let core = self.core()?;
            let call = resident_call(&core, operation, args, input)?;
            let answer = core.device_core().device_call(device, &call, cancel).await.map_err(call_failure)?;
            json(&answer)
        })
    }

    fn read_device_files<'a>(
        &'a self,
        conversation: &'a ConversationId,
        on: &'a ReadOn,
        reads: Vec<DeviceRead>,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<Vec<DeviceFile>, PortFailure>> {
        Box::pin(async move {
            let core = self.core()?;
            let devices = core.device_core();
            let read = match on {
                ReadOn::Primary => devices.read_files_on(conversation, None, &reads, cancel).await.map(|(files, _)| files),
                ReadOn::Searched(device) => devices
                    .read_files_on(conversation, Some(device), &reads, cancel)
                    .await
                    .map(|(files, _)| files),
                ReadOn::Named(device) => devices.read_reached_files(conversation, device, &reads, cancel).await,
                ReadOn::Job { device, directory } => {
                    devices.read_job_files(conversation, device, directory, &reads, cancel).await
                }
            };
            read.map_err(|error| match error {
                // A project search's device that is no longer the
                // conversation's is not running for it.
                ReadFilesError::NotRunning | ReadFilesError::Moved => PortFailure::Refused(PortRefusal::NotRunning),
                ReadFilesError::Access(error) => access_refusal(error),
            })
        })
    }

    fn read_paired_files<'a>(
        &'a self,
        device: &'a DeviceId,
        reads: Vec<DeviceRead>,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<Vec<DeviceFile>, PortFailure>> {
        Box::pin(async move {
            let core = self.core()?;
            // As a conversation's own reads for its agents.
            if core.devices().jobs(device).is_restricted() {
                return Ok(reads.iter().map(|_| DeviceFile::Missing).collect());
            }
            let not_running = || PortFailure::Refused(PortRefusal::NotRunning);
            let remote = core.devices().device_access(device).await.ok_or_else(not_running)?;
            tokio::select! {
                read = look_files(&remote, &reads) => match read {
                    Ok((files, _)) => Ok(files),
                    Err(error) => Err(access_refusal(DeviceAccessError::Device(error))),
                },
                () = cancel.cancelled() => Err(PortError::Ended("the request ended".into()).into()),
            }
        })
    }

    fn attach_file<'a>(
        &'a self,
        conversation: &'a ConversationId,
        place: &'a Place,
        caller: Option<&'a JobCaller>,
        path: &'a str,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<ConversationAttachment, PortFailure>> {
        Box::pin(async move {
            let core = self.core()?;
            let node = caller.map(|caller| caller.node.clone());
            let attached = attachments::attach_file(
                core.device_core(),
                conversation,
                &place.device,
                place.directory.as_deref(),
                node,
                path,
            );
            tokio::select! {
                attached = attached => attached.map(AttachmentRow::description).map_err(attachment_refusal),
                () = cancel.cancelled() => Err(PortError::Ended("the request ended".into()).into()),
            }
        })
    }

    fn save_attachment<'a>(
        &'a self,
        conversation: &'a ConversationId,
        place: &'a Place,
        directory: &'a str,
        id: &'a str,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<String, PortFailure>> {
        Box::pin(async move {
            let core = self.core()?;
            let saved = attachments::save_attachment(
                core.device_core(),
                conversation,
                &place.device,
                place.directory.as_deref(),
                directory,
                id,
            );
            tokio::select! {
                saved = saved => saved.map_err(attachment_refusal),
                () = cancel.cancelled() => Err(PortError::Ended("the request ended".into()).into()),
            }
        })
    }

    fn working_directory<'a>(
        &'a self,
        plugin: &'a PluginId,
        conversation: &'a ConversationId,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<Option<Value>, PortFailure>> {
        Box::pin(async move {
            let core = self.core()?;
            tokio::select! {
                found = core.kept_working_directory(plugin, conversation) => found.map_err(|error| {
                    let (code, status) = error.code();
                    PortFailure::Refused(PortRefusal::Device { code, status, message: error.to_string() })
                }),
                () = cancel.cancelled() => Err(PortError::Ended("the request ended".into()).into()),
            }
        })
    }

    fn subagents_changed<'a>(&'a self, conversation: &'a ConversationId) -> LocalBoxFuture<'a, ()> {
        Box::pin(async move {
            let Some(core) = self.core.upgrade() else { return };
            core.refresh_offers(std::slice::from_ref(conversation)).await;
        })
    }

    fn media_models(&self, kind: MediaKind) -> LocalBoxFuture<'_, Result<MediaListing, PortFailure>> {
        Box::pin(async move { super::media::media_models(&*self.core()?, kind).await })
    }

    fn directories_changed(&self) {
        if let Ok(core) = self.core() {
            core.device_core().install_everywhere();
        }
    }

    fn home_searches_changed(&self, plugin: &PluginId) {
        if let Ok(core) = self.core() {
            core
                .project_files()
                .plugins
                .forget(|(kept, searched)| kept == plugin && *searched == Searched::Home);
        }
    }

    fn reached_devices<'a>(&'a self, conversation: &'a ConversationId) -> LocalBoxFuture<'a, Result<Vec<DeviceId>, PortFailure>> {
        Box::pin(async move {
            let core = self.core()?;
            match core.device_core().conversation_devices(conversation).await {
                Ok(devices) => Ok(devices.into_iter().map(|reached| reached.device).collect()),
                // A conversation deleted meanwhile reaches nothing.
                Err(DeviceAccessError::Missing) => Ok(Vec::new()),
                Err(error) => Err(access_refusal(error)),
            }
        })
    }

    fn devices(&self) -> LocalBoxFuture<'_, Result<Vec<CoreDevice>, PortFailure>> {
        Box::pin(async move {
            let core = self.core()?;
            let records = core
                .store().devices()
                .await
                .map_err(|error| failed(format!("the devices cannot be read: {error}")))?;
            let now = core.clock().now();
            Ok(records
                .into_iter()
                .filter(DeviceRecord::is_device)
                .map(|record| {
                    let link = core.device_core().devices().link(&record.id);
                    CoreDevice {
                        online: core.device_core().devices().online(&record.id),
                        machine: machine_of(&record, link.as_ref(), now),
                        runner: record.report.as_ref().map(|report| report.version.clone()),
                        id: record.id,
                        name: record.name,
                        about: record.about,
                        home: record.home,
                        last_seen_at: record.last_seen_at,
                        restricted: record.restricted,
                    }
                })
                .collect())
        })
    }

    fn describe_device<'a>(&'a self, device: &'a DeviceId) -> LocalBoxFuture<'a, Result<DeviceFacts, PortFailure>> {
        Box::pin(async move {
            let core = self.core()?;
            let record = core
                .store()
                .device(device.clone())
                .await
                .map_err(|error| failed(format!("the device cannot be read: {error}")))?;
            Ok(DeviceFacts {
                name: core.device_name(device).await,
                paths: record.as_ref().map(|record| record.platform.paths()),
                restricted: record.is_some_and(|record| record.restricted),
            })
        })
    }

    fn device_git_head<'a>(&'a self, device: &'a DeviceId, url: &'a str) -> LocalBoxFuture<'a, Result<String, PortFailure>> {
        Box::pin(async move {
            let core = self.core()?;
            core.device_core().device_git_head(device, url).await.map_err(git_refusal)
        })
    }

    fn device_git_fetch<'a>(
        &'a self,
        device: &'a DeviceId,
        url: &'a str,
        marker: &'a str,
    ) -> LocalBoxFuture<'a, Result<GitTree, PortFailure>> {
        Box::pin(async move {
            let core = self.core()?;
            let tree = core.device_core().device_git_fetch(device, url, marker).await.map_err(git_refusal)?;
            Ok(GitTree {
                commit: tree.commit,
                entries: tree
                    .entries
                    .into_iter()
                    .map(|entry| GitEntry { path: entry.path, executable: entry.executable })
                    .collect(),
                files: tree
                    .files
                    .into_iter()
                    .map(|(path, blob)| GitFile { path, blob })
                    .collect(),
            })
        })
    }

    fn make_image<'a>(
        &'a self,
        conversation: &'a ConversationId,
        caller: Option<&'a JobCaller>,
        call: &'a MediaCall,
        ask: ImageAsk,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<MadeImage, PortFailure>> {
        Box::pin(async move {
            let core = self.core()?;
            super::media::make_image(&core, conversation, caller, call, ask, cancel).await
        })
    }

    fn make_video<'a>(
        &'a self,
        conversation: &'a ConversationId,
        caller: Option<&'a JobCaller>,
        call: &'a MediaCall,
        ask: VideoAsk,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<(AskedVideo, VideoJob), PortFailure>> {
        Box::pin(async move {
            let core = self.core()?;
            super::media::make_video(&core, conversation, caller, call, ask, cancel).await
        })
    }

    fn make_audio<'a>(
        &'a self,
        conversation: &'a ConversationId,
        caller: Option<&'a JobCaller>,
        call: &'a MediaCall,
        ask: AudioAsk,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<MadeAudio, PortFailure>> {
        Box::pin(async move {
            let core = self.core()?;
            super::media::make_audio(&core, conversation, caller, call, ask, cancel).await
        })
    }

    fn audio_voices<'a>(
        &'a self,
        conversation: &'a ConversationId,
        model: String,
        search: Option<String>,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<AudioVoices, PortFailure>> {
        Box::pin(async move {
            let core = self.core()?;
            super::media::audio_voices(&core, conversation, model, search, cancel).await
        })
    }

    fn put_blob(&self, bytes: B64Bytes) -> LocalBoxFuture<'_, Result<BlobRef, PortFailure>> {
        Box::pin(async move {
            let core = self.core()?;
            DeviceCore::blobs(&*core)
                .put(bytes.into_bytes())
                .await
                .map_err(failed)
        })
    }

    fn get_blob(&self, blob: BlobRef) -> LocalBoxFuture<'_, Result<Option<B64Bytes>, PortFailure>> {
        Box::pin(async move {
            let core = self.core()?;
            let bytes = DeviceCore::blobs(&*core).get(&blob).await.map_err(failed)?;
            Ok(bytes.map(B64Bytes::from))
        })
    }

    fn seal(&self, user: &UserId, plugin: &str, name: &str, plaintext: &[u8]) -> Vec<u8> {
        let row = Row::PluginSecret { plugin, user, name };
        self.key.seal(row, plaintext)
    }

    fn open(&self, user: &UserId, plugin: &str, name: &str, sealed: &[u8]) -> Option<Vec<u8>> {
        let row = Row::PluginSecret { plugin, user, name };
        self.key.open(row, sealed).ok()
    }

    fn web_client(&self) -> reqwest::Client {
        self.web.clone()
    }

    fn sign_in_return(&self, plugin: &str) -> Option<url::Url> {
        self.core.upgrade()?.starter().sign_in_return(plugin)
    }

    fn now(&self) -> Timestamp {
        self.services.clock.now()
    }

    fn spawn(&self, work: LocalBoxFuture<'static, ()>) {
        // A core already gone is shutting down: the work has not started,
        // and whoever waits for it hears that the backend is shutting down.
        if let Some(core) = self.core.upgrade() {
            core.tasks().spawn_local(work);
        }
    }

    fn wait_for_user<'a>(
        &'a self,
        plugin: &'a str,
        conversation: &'a ConversationId,
        call: &'a str,
        title: Option<String>,
    ) -> LocalBoxFuture<'a, Result<(), PortFailure>> {
        Box::pin(async move {
            self.core()?
                .wait_for_user(plugin, conversation, call, title)
                .await
                .map_err(failed)
        })
    }

    fn starter<'a>(&'a self, plugin: &'a str, message: Value) -> LocalBoxFuture<'a, Result<Value, PortFailure>> {
        Box::pin(async move {
            let core = self.core()?;
            core.starter()
                .plugin_message(plugin, message)
                .await
                .map_err(|message| PortFailure::Refused(PortRefusal::Starter { message }))
        })
    }

    fn send_message<'a>(
        &'a self,
        conversation: &'a ConversationId,
        agent: Option<NodeId>,
        delivery: Delivery,
        message: PluginMessage,
    ) -> LocalBoxFuture<'a, Result<NodeId, PortFailure>> {
        Box::pin(async move { self.core()?.plugin_send(conversation, agent, delivery, message).await })
    }

    fn turn<'a>(
        &'a self,
        conversation: &'a ConversationId,
        agent: Option<NodeId>,
        turn: TurnId,
    ) -> LocalBoxFuture<'a, Result<Option<TurnStanding>, PortFailure>> {
        Box::pin(async move { self.core()?.plugin_turn(conversation, agent, &turn).await })
    }

    fn running<'a>(
        &'a self,
        conversation: &'a ConversationId,
    ) -> LocalBoxFuture<'a, Result<(bool, Option<EndedTurn>), PortFailure>> {
        Box::pin(async move { self.core()?.plugin_running(conversation).await })
    }

    fn agents<'a>(&'a self, conversation: &'a ConversationId) -> LocalBoxFuture<'a, Result<Vec<AgentFacts>, PortFailure>> {
        Box::pin(async move { self.core()?.plugin_agents(conversation).await })
    }

    fn run_command<'a>(
        &'a self,
        conversation: &'a ConversationId,
        agent: Option<NodeId>,
        command: CommandToRun,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<CommandRun, PortFailure>> {
        Box::pin(async move { self.core()?.plugin_command(conversation, agent, command, cancel).await })
    }

    fn write_scratch<'a>(
        &'a self,
        conversation: &'a ConversationId,
        agent: Option<NodeId>,
        files: Vec<ScratchFile>,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<Vec<String>, PortFailure>> {
        Box::pin(async move { self.core()?.plugin_scratch(conversation, agent, files, cancel).await })
    }

    fn conversation_facts<'a>(
        &'a self,
        conversation: &'a ConversationId,
    ) -> LocalBoxFuture<'a, Result<Option<ConversationFacts>, PortFailure>> {
        Box::pin(async move { self.core()?.plugin_conversation(conversation).await })
    }

    fn transcript<'a>(
        &'a self,
        conversation: &'a ConversationId,
        agent: Option<NodeId>,
        at: TranscriptAt,
    ) -> LocalBoxFuture<'a, Result<TranscriptPage, PortFailure>> {
        Box::pin(async move {
            let core = self.core()?;
            let record = core.store().conversation(conversation.clone()).await.map_err(failed)?;
            let record = record.ok_or(PortFailure::Refused(PortRefusal::NoSuchConversation))?;
            let query = match at {
                TranscriptAt::Latest => TranscriptQuery { latest: StrictBool(true), ..TranscriptQuery::default() },
                TranscriptAt::Before { index, edge } => {
                    TranscriptQuery { before: Some(index), edge: Some(edge), ..TranscriptQuery::default() }
                }
                TranscriptAt::After { index, edge } => {
                    TranscriptQuery { after: Some(index), edge: Some(edge), ..TranscriptQuery::default() }
                }
                TranscriptAt::Around { block } => TranscriptQuery { around: Some(block), ..TranscriptQuery::default() },
            };
            let node = agent.unwrap_or_else(|| root_of(&record.id));
            core.transcript(&record.id, &node, query).await.map_err(|refusal| match refusal {
                TranscriptRefusal::Storage(_) | TranscriptRefusal::CacheChart(_) => failed(refusal),
                refusal => PortFailure::Refused(PortRefusal::Conversation { message: refusal.to_string() }),
            })
        })
    }

    fn ask_model<'a>(
        &'a self,
        conversation: &'a ConversationId,
        ask: SmallAsk,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<String, PortFailure>> {
        Box::pin(async move {
            ask.validate().map_err(|report| {
                PortFailure::Refused(PortRefusal::Conversation { message: report.to_string().trim_end().to_owned() })
            })?;
            self.core()?.ask_model(conversation, ask, cancel.child_token()).await.map_err(|failure| match failure {
                SmallRequestFailure::ConversationNotFound => PortFailure::Refused(PortRefusal::NoSuchConversation),
                failure => PortFailure::Refused(PortRefusal::Conversation { message: failure.to_string() }),
            })
        })
    }

    fn reach<'a>(
        &'a self,
        conversation: &'a ConversationId,
        agent: Option<NodeId>,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<Reach, PortFailure>> {
        Box::pin(async move { self.core()?.plugin_reach(conversation, agent, cancel).await })
    }

    fn run_on<'a>(
        &'a self,
        conversation: &'a ConversationId,
        invocation: &'a RpcInvocation,
        rpc: &'a RpcPort,
        script: ScriptOn,
    ) -> LocalBoxFuture<'a, Result<u8, PortFailure>> {
        Box::pin(async move {
            let core = self.core()?;
            let refused = |message: String| PortFailure::Refused(PortRefusal::Script { message });
            let ScriptOn { device, directory, script, stdin } = script;
            let record = core
                .device_named(&device)
                .await
                .map_err(|error| refused(error.to_string()))?
                .ok_or_else(|| refused(format!("{device}: no such device")))?;
            jush_core_device_access::run_on::run_on(core.device_core(), conversation, record, directory, script, stdin, invocation, rpc)
                .await
                .map_err(refused)
        })
    }

    fn move_to<'a>(
        &'a self,
        conversation: &'a ConversationId,
        target: ConversationTarget,
        agent: Option<NodeId>,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<Option<String>, PortFailure>> {
        Box::pin(async move {
            let core = self.core()?;
            let refused = |message: String| PortFailure::Refused(PortRefusal::Conversation { message });
            if agent.is_some_and(|node| node != root_of(conversation)) {
                return Err(refused("a side question works where the conversation does and cannot move".to_owned()));
            }
            core.device_named(&target.device).await.map_err(|error| refused(error.to_string()))?;
            let moved = core.device_core().move_conversation(conversation, target, cancel)
                .await.map_err(|refusal| refused(refusal.to_string()))?;
            Ok(moved.map(|switched| switched.switch.to.path))
        })
    }

    fn leave_device<'a>(&'a self, conversation: &'a ConversationId, device: DeviceId) -> LocalBoxFuture<'a, Result<(), PortFailure>> {
        Box::pin(async move {
            self.core()?
                .device_core()
                .transition(conversation, RecordChange::Leave(device).into())
                .await
                .map_err(|refusal| PortFailure::Refused(PortRefusal::Conversation { message: refusal.to_string() }))
        })
    }
}

/// `device`'s machine, with its usage while `link` serves it.
fn machine_of(device: &DeviceRecord, link: Option<&Link>, now: Timestamp) -> Machine {
    let hardware = device.report.as_ref().and_then(|report| report.hardware.as_ref());
    let usage = link.and_then(|link| {
        let usage = link.usage()?;
        let up = now.as_millisecond().saturating_sub(link.booted_at().0) / 1000;
        Some(MachineUsage {
            cpu_percent: usage.cpu_percent,
            memory_used_bytes: usage.memory_used,
            disk_available_bytes: usage.disk_available,
            up_seconds: u64::try_from(up).unwrap_or(0),
        })
    });
    Machine {
        system: device.os().map(|os| os.name.clone()),
        arch: device.os().map(|os| os.arch.clone()),
        cpu: hardware.and_then(|hardware| hardware.cpu.clone()),
        cores: hardware.map(|hardware| hardware.cores),
        memory_bytes: hardware.map(|hardware| hardware.memory),
        disk_bytes: hardware.and_then(|hardware| hardware.disk),
        gpus: hardware
            .map(|hardware| {
                hardware
                    .gpus
                    .iter()
                    .map(|gpu| MachineGpu { name: gpu.name.clone(), memory_bytes: gpu.memory })
                    .collect()
            })
            .unwrap_or_default(),
        usage,
    }
}

/// The call of `operation` with `args` and `input`.
fn resident_call(
    core: &Core,
    operation: &NativeOperation,
    args: Map<String, Value>,
    input: String,
) -> Result<ResidentCall, PortFailure> {
    let package = core
        .services()
        .packages
        .package(&operation.package)
        .ok_or_else(|| failed("the catalog serves no such package"))?
        .clone();
    Ok(ResidentCall {
        binding: ResidentBinding { package, operation: operation.operation.clone() },
        args,
        input: input.into(),
        max_bytes: CALL_ANSWER_MAX_BYTES,
    })
}

/// A package call's answer.
fn json(answer: &Bytes) -> Result<Value, PortFailure> {
    serde_json::from_slice(answer).map_err(|error| failed(format!("the operation answered what is not JSON: {error}")))
}

/// The client of a shard thread's plugins' outbound requests
/// (`crates/plugin-host/src/web.rs`). A test's backend trusts the
/// authorities its HTTPS servers present.
pub fn web_client(services: &CoreServices) -> reqwest::Client {
    let roots = {
        let _ = services;
        &[]
    };
    jush_plugin_host::web_client(roots)
}

fn failed(error: impl ToString) -> PortFailure {
    PortFailure::Port(PortError::Failed(error.to_string()))
}

fn attachment_refusal(message: String) -> PortFailure {
    PortFailure::Refused(PortRefusal::Attachment { message })
}

/// The conversation's device access refused, as its routes would answer.
pub(crate) fn access_refusal(error: DeviceAccessError) -> PortFailure {
    let (code, status) = error.code();
    PortFailure::Refused(PortRefusal::Device {
        code,
        status,
        message: error.to_string(),
    })
}

/// A package call that did not answer. The cases are:
///
/// - the device access's refusal when the device cannot be reached or takes no
///   operations, as its routes answer it;
/// - a resident that did not start, which the plugin names in its own words;
/// - a call whose connection to the device broke partway, 409
///   `device_operation_failed`;
/// - otherwise the call's own failure, such as an answer over its bound, which a
///   page call answers as the plugin's failure.
fn call_failure(error: UserCallError) -> PortFailure {
    match error {
        UserCallError::Access(error) => access_refusal(error),
        UserCallError::Call(ResidentCallError::Exited { stderr, .. }) => {
            PortFailure::Refused(PortRefusal::Operation { stderr })
        }
        UserCallError::Call(ResidentCallError::NotOpened(message)) => {
            PortFailure::Refused(PortRefusal::Resident { message })
        }
        UserCallError::Call(ResidentCallError::Device(error))
            if matches!(error.kind, DeviceErrorKind::Offline | DeviceErrorKind::Unavailable) =>
        {
            access_refusal(DeviceAccessError::Device(error))
        }
        UserCallError::Call(ResidentCallError::Device(error))
            if matches!(error.kind, DeviceErrorKind::Interrupted | DeviceErrorKind::Protocol) =>
        {
            PortFailure::Refused(PortRefusal::Device {
                code: ErrorCode::DeviceOperationFailed,
                status: 409,
                message: error.to_string(),
            })
        }
        UserCallError::Call(error) => failed(error),
    }
}

impl Core {
    /// Live work can inherit settings from an offer its own commands
    /// never asked for. Update the work as well as the callers' commands.
    pub async fn refresh_offers(&self, roots: &[ConversationId]) {
        self.control().offers_changed(Some(roots)).await;
        for conversation in roots {
            if let Err(error) = self.agent().adopt_tree_commands(&root_of(conversation)).await {
                tracing::warn!(event = "plugin_commands.refresh_failed", %conversation, %error);
            }
        }
    }

    /// Turns `plugin` on or off for the user (`crates/plugin-host/src/lib.rs`).
    ///
    /// Every live tree takes the commands of the plugins now on in place, and
    /// its next request appends a `<capability_update>` delta without touching
    /// the system prompt. A plugin turned off has the services of its packages
    /// stopped on every connected device now, and on the others when they
    /// connect, as their `hello` names the packages that are off.
    pub async fn switch_plugin(
        &self,
        plugin: &str,
        enabled: bool,
    ) -> Result<(), jush_plugin_host::SwitchError> {
        if let Some(switched) = self.plugins().switch(plugin, enabled).await? {
            self.apply_plugin_switch(plugin, switched).await;
        }
        Ok(())
    }

    /// A native owner can finish changing its admission policy between
    /// saving the switch and installing the new command set.
    pub async fn apply_plugin_switch(&self, plugin: &str, switched: jush_plugin_host::Switched) {
        self.project_files().plugins.forget(|(kept, _)| kept.as_str() == plugin);
        if self.plugins().contributes_offers(plugin) {
            self.control().offers_changed(None).await;
        }
        if let Err(error) = self.agent().adopt_toolset().await {
            // The trees keep the commands they had, which the next open
            // corrects; a call of one the plugin no longer serves fails.
            tracing::error!(event = "plugin_commands.switch_failed", plugin, %error, "the open conversations could not take the plugins' commands");
        }
        if !switched.released.is_empty() {
            self.device_core().release_packages(&switched.released).await;
        }
    }

    /// Takes the program's plugins as they are now, after it added one of
    /// the release's, or declared or removed one of its own
    /// (`UserPlugins::adopt`): every live tree takes the commands of the
    /// plugins now on, and its next request appends a `<capability_update>`
    /// delta, as [`Self::switch_plugin`] does; a removed plugin's packages
    /// stop as a plugin turned off does.
    pub async fn adopt_plugins(&self) {
        let adopted = match self.plugins().adopt().await {
            Ok(Some(adopted)) => adopted,
            Ok(None) => return,
            Err(error) => {
                tracing::error!(event = "plugins.adopt_failed", error = &error as &dyn std::error::Error, "the core could not take the program's plugins");
                return;
            }
        };
        // An offer can depend on a search. Never ask a new declaration
        // to interpret what the previous one found.
        self.project_files().plugins.forget(|(kept, _)| adopted.changed.contains(kept));
        if adopted.offers_changed {
            self.control().offers_changed(None).await;
        }
        // Before the commands change, so the next one is asked about; a
        // device that connects later hears it as its connection opens.
        for (_, link) in self.devices().links() {
            link.tell_check_commands();
        }
        if let Err(error) = self.agent().adopt_toolset().await {
            tracing::error!(event = "plugin_commands.adopt_failed", %error, "the open conversations could not take the plugins' commands");
        }
        if !adopted.released.is_empty() {
            self.device_core().release_packages(&adopted.released).await;
        }
    }

    /// Turns `plugin`'s `feature` on or off for the user: every live tree
    /// takes the narrowed commands in place, and its next request appends a
    /// `<capability_update>` delta.
    pub async fn switch_plugin_feature(
        &self,
        plugin: &str,
        feature: &str,
        enabled: bool,
    ) -> Result<(), jush_plugin_host::SwitchError> {
        if !self.plugins().switch_feature(plugin, feature, enabled).await? {
            return Ok(());
        }
        if let Err(error) = self.agent().adopt_toolset().await {
            tracing::error!(event = "plugin_commands.switch_failed", plugin, feature, %error, "the open conversations could not take the plugins' commands");
        }
        Ok(())
    }
}

impl Core {
    /// What `lost` names, kept on `device`, ended without its package
    /// saying so: each plugin of such a package with work tabs in a
    /// conversation that reaches the device hears it, for that conversation
    /// (`crates/command-protocol/src/messages.rs`).
    pub async fn package_lost(&self, device: &DeviceId, lost: Lost<'_>) {
        self.cli_package_lost(device, &lost);
        let with_tabs = match self.store().conversations_with_tabs().await {
            Ok(with_tabs) => with_tabs,
            Err(error) => {
                // The plugins then show what was lost until their packages
                // next say something about the conversations.
                tracing::warn!(event = "package_lost.read_failed", what = "conversations", device_id = %device, error = &error as &dyn std::error::Error, "the conversations a lost package showed in could not be read");
                return;
            }
        };
        let mut reaching = Vec::new();
        for conversation in with_tabs {
            match self.device_core().conversation_devices(&conversation).await {
                Ok(devices) if devices.iter().any(|each| &each.device == device) => {
                    reaching.push(conversation);
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(event = "package_lost.read_failed", what = "devices", %conversation, %error, "the devices of a conversation a lost package showed in could not be read");
                }
            }
        }
        self.plugins().package_lost(device, lost, &reaching).await;
    }
}

/// A device's `git` that answered nothing, as the plugins' port says it.
fn git_refusal(error: DeviceGitError) -> PortFailure {
    let refusal = match error {
        DeviceGitError::NotFound => GitRefusal::NotFound,
        DeviceGitError::Offline => GitRefusal::Offline,
        DeviceGitError::Failed(message) => GitRefusal::Failed { message },
    };
    PortFailure::Refused(PortRefusal::Git { refusal })
}

impl Core {
    /// A device's name, as Jush's commands name it.
    pub async fn device_name(&self, device: &DeviceId) -> String {
        match self.store().device(device.clone()).await {
            Ok(Some(record)) => record.name,
            _ => device.to_string(),
        }
    }
}
