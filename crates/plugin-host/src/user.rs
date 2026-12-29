//! One user's plugins on the user's core.
//!
//! The module holds:
//!
//! - Which plugins the user has on, which decides the toolset of the user's
//!   conversations and which page states, page calls and user streams exist,
//!   and which of their features, which narrows the toolset
//!   (`crate::features`).
//! - An instance of each plugin on, made at its first request after the core
//!   started or the plugin was turned on, and dropped, with every task it
//!   started, when it is turned off. A conversation's deletion or fork reaches
//!   a plugin that keeps something of a conversation on or off, through an
//!   instance made for it alone.
//! - An instance of each version of a program's plugin, which a
//!   conversation that names the version sends its agents' command calls,
//!   the questions whether their commands run, its context requests and its
//!   running state to, as its record says at each request; every other
//!   request goes to the current declaration's (`crate::registry`).
//! - The context sources among them.
//! - The device directories of the plugins on.
//! - The answers to their port operations.
//!
//! The plugin host answers values, directories, changes, secrets, outbound
//! requests and sign-ins itself. What reaches the user's blobs, a
//! conversation's devices or the user's provider entries goes to the product,
//! which owns the blob namespace, the conversation's device access and the
//! providers. The product also owns the sealing of a secret, the client an
//! outbound request is sent with, the public URL and the time.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use crate::store::StoreError;
use crate::store::{MirrorOutcome, WorkOutcome};
use crate::store::{PluginChanges, PluginStore, ValueWrite, Written};
use jush_command_declarations::NativeOperation;
use jush_device_interface::{CommandList, CommandSet, GroupBuilder, JobCaller, PortError, RpcInvocation, RpcPort};
use jush_plugin_interface::{
    AgentFacts, CallingAgent, CommandRun, ConversationFacts, Delivery, EndedTurn, Manifest, Reach, RunAction, RunMessage, ScratchFile,
    SmallAsk, SubagentOffer, TranscriptAt, TurnStanding,
    AskedVideo, AudioAsk, AudioVoices, Feature, Placement, ImageAsk, MadeAudio, MadeImage, MediaListing, MediaRefusal, VideoAsk,
    VideoStep, CallKind, DirectoryPath, DeviceDirectory, Plugin, PluginError, PluginId, PluginPort,
    PluginTransport, PortAnswer, PortFailure, PortMessage, PortRefusal, RealtimeAsk, RealtimeSession, Reply, ReplyBlock, Request, Scope, DeviceReport,
    StoredReport, StoredValue, CoreDevice, DeviceFacts, GitTree, ShellDevice, SourceBlock,
};
use jush_device_interface::{DeviceFile, DeviceRead};
use jush_shared_types::{AgentMessageEvent, Attribution, B64Bytes, BlobRef, BlockId, ContextBlockKind, SourceFacts, Labels, MediaKind, NodeId, SentBy, Timestamp, TurnId, opened_assignment};
use jush_web_api_protocol::attachments::ConversationAttachment;
use jush_web_api_protocol::conversations::{ConversationTarget, PluginRevision, TranscriptPage};
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::ids::{ConversationId, DeviceId, UserId};
use jush_web_api_protocol::work::{CreateWorkTab, HeldState, WorkChange, WorkEffect, Work};
use jush_web_api_protocol::plugins::{PluginEntry, PluginStateAnswer};
use jush_plugin_interface::WatchSubject;
use futures_util::StreamExt as _;
use futures_util::future::LocalBoxFuture;
use futures_util::stream::{FuturesOrdered, FuturesUnordered, LocalBoxStream};
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::commands::{PluginCapability, capabilities as plugin_capabilities, compose};
use crate::registry::{Plugins, Registered, Registry, RegistryError};
use crate::oauth::{Callback, CallbackError, SignIns};
use crate::web;

/// A video's job as the product follows it: each change of its state, then
/// its video or the failure that ended it. Dropped, only the waiting ends:
/// the job is the product's to follow to its end, and only a stop of the
/// call cancels it.
pub type VideoJob = LocalBoxStream<'static, Result<VideoStep, PortFailure>>;

/// The call a media request belongs to, by which the product keeps the job
/// a vendor took for it.
#[derive(Clone)]
pub struct MediaCall {
    /// The `rpc` call's id, which the runner keeps when it sends the call
    /// again after a restart; a request of no call has one of its own.
    pub id: String,
    /// The request's place among the call's media requests, the first 0.
    pub ordinal: u32,
    /// Whether the runner sent the call again after a restart: the request
    /// follows the job the first one asked for rather than asking again.
    pub resumed: bool,
    /// The call's port, for a command's call.
    pub rpc: Option<RpcPort>,
}

impl MediaCall {
    /// Says the call waits for a job the product keeps, which a call sent
    /// again after a restart finds ([`RpcPort::resumable`]).
    pub async fn resumable(&self) {
        if let Some(rpc) = &self.rpc
            && let Err(error) = rpc.resumable().await
        {
            tracing::warn!(event = "rpc_call.resumable_unsent", %error, "a call was not marked resumable");
        }
    }

    /// Whether the call, stopped, comes back ([`RpcPort::comes_back`]).
    pub fn comes_back(&self) -> bool {
        self.rpc.as_ref().is_some_and(RpcPort::comes_back)
    }
}

/// What a plugin tells an agent, as the message the agent gets
/// ([`PortMessage::TellAgent`]).
pub struct AgentNotice {
    pub id: BlockId,
    pub at: Timestamp,
    pub content: String,
    pub event: AgentMessageEvent,
}

/// What the product does for the plugins' port: the operations that reach
/// a conversation's devices through its device access, and the user's blobs.
/// The user's core implements it.
pub trait ProductPort {
    /// Runs `operation` once on `device`, one the conversation reaches, or on
    /// its primary device without one, for the user, waking it or not as
    /// `kind` says, and answers its JSON result.
    fn package_call<'a>(
        &'a self,
        conversation: &'a ConversationId,
        device: Option<&'a DeviceId>,
        operation: &'a NativeOperation,
        args: Map<String, Value>,
        input: String,
        kind: CallKind,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<Value, PortFailure>>;

    /// Runs `operation` once on the user's paired device `device`, outside any
    /// conversation, while it is connected, and answers its JSON result.
    fn device_call<'a>(
        &'a self,
        device: &'a DeviceId,
        operation: &'a NativeOperation,
        args: Map<String, Value>,
        input: String,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<Value, PortFailure>>;

    /// Reads `reads` where `on` says in the form that never wakes the device;
    /// [`PortRefusal::NotRunning`] when it is not running, or, on the
    /// primary device of a device, when it is no longer that device's.
    fn read_device_files<'a>(
        &'a self,
        conversation: &'a ConversationId,
        on: &'a ReadOn,
        reads: Vec<DeviceRead>,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<Vec<DeviceFile>, PortFailure>>;

    /// Reads `reads` on the user's paired device `device`, for no
    /// conversation, in the form that never wakes it;
    /// [`PortRefusal::NotRunning`] when it is not running.
    fn read_paired_files<'a>(
        &'a self,
        device: &'a DeviceId,
        reads: Vec<DeviceRead>,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<Vec<DeviceFile>, PortFailure>>;

    /// Copies the file at `path` into `conversation`
    /// ([`PortMessage::AttachFile`]) as the upload of the agent whose job is
    /// `caller`, if any.
    fn attach_file<'a>(
        &'a self,
        conversation: &'a ConversationId,
        place: &'a Place,
        caller: Option<&'a JobCaller>,
        path: &'a str,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<ConversationAttachment, PortFailure>>;

    /// Writes the attachment `id` of `conversation` into `directory`, and
    /// answers its path ([`PortMessage::SaveAttachment`]).
    fn save_attachment<'a>(
        &'a self,
        conversation: &'a ConversationId,
        place: &'a Place,
        directory: &'a str,
        id: &'a str,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<String, PortFailure>>;

    /// What `plugin`'s search of the directory the main agent of
    /// `conversation` works in last found ([`PortMessage::WorkingDirectory`]).
    fn working_directory<'a>(
        &'a self,
        plugin: &'a PluginId,
        conversation: &'a ConversationId,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<Option<Value>, PortFailure>>;

    /// The subagents a plugin gives `conversation` may have changed: its
    /// agents' commands follow, before the plugin's request goes on.
    fn subagents_changed<'a>(&'a self, conversation: &'a ConversationId) -> LocalBoxFuture<'a, ()>;

    /// The models of `kind` of the user's provider entries, each with the
    /// entries that offer it.
    fn media_models(&self, kind: MediaKind) -> LocalBoxFuture<'_, Result<MediaListing, PortFailure>>;

    /// The core's devices, each with what its runner last reported and
    /// whether it is connected.
    fn devices(&self) -> LocalBoxFuture<'_, Result<Vec<CoreDevice>, PortFailure>>;

    /// What the user calls `device` and how it writes its paths.
    fn describe_device<'a>(&'a self, device: &'a DeviceId) -> LocalBoxFuture<'a, Result<DeviceFacts, PortFailure>>;

    /// The plugins' device directories changed, which each connected device
    /// receives in the background.
    fn directories_changed(&self);

    /// What `plugin`'s home search answers changed without a file changing:
    /// every home kept for it is searched again at its next use.
    fn home_searches_changed(&self, plugin: &PluginId);

    /// The devices the conversation reaches, as its device access admits
    /// them: its primary device first, then the others it reached, then those
    /// a live subagent works on. It asks no device.
    fn reached_devices<'a>(&'a self, conversation: &'a ConversationId) -> LocalBoxFuture<'a, Result<Vec<DeviceId>, PortFailure>>;

    /// The commit `url`'s default branch points to, as the user's paired
    /// device `device` reads it with its own `git`.
    fn device_git_head<'a>(&'a self, device: &'a DeviceId, url: &'a str) -> LocalBoxFuture<'a, Result<String, PortFailure>>;

    /// The newest commit of `url`'s default branch as `device` clones it
    /// with its own `git` ([`PortMessage::DeviceGitFetch`]).
    fn device_git_fetch<'a>(
        &'a self,
        device: &'a DeviceId,
        url: &'a str,
        marker: &'a str,
    ) -> LocalBoxFuture<'a, Result<GitTree, PortFailure>>;

    /// Makes the image `ask` names for the conversation, through the entry
    /// and account the providers choose; its usage ledger row names the
    /// agent and the turn of `caller`, the job that called the command, if
    /// any. A vendor's job is kept as [`ProductPort::make_video`] keeps it.
    fn make_image<'a>(
        &'a self,
        conversation: &'a ConversationId,
        caller: Option<&'a JobCaller>,
        call: &'a MediaCall,
        ask: ImageAsk,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<MadeImage, PortFailure>>;

    /// Asks for the video `ask` names for the conversation, through the
    /// entry and account the providers choose, and answers the job the
    /// vendor took with its steps; its usage ledger row names the agent and
    /// the turn of `caller`. A resumed `call` follows the job its first
    /// asked for. `cancel` stops the call and cancels the job where the
    /// vendor can, unless the product is closing.
    fn make_video<'a>(
        &'a self,
        conversation: &'a ConversationId,
        caller: Option<&'a JobCaller>,
        call: &'a MediaCall,
        ask: VideoAsk,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<(AskedVideo, VideoJob), PortFailure>>;

    /// Makes the audio `ask` names for the conversation, through the entry
    /// the providers choose; its usage ledger row names the agent and the
    /// turn of `caller`. A vendor's job is kept as
    /// [`ProductPort::make_video`] keeps it.
    fn make_audio<'a>(
        &'a self,
        conversation: &'a ConversationId,
        caller: Option<&'a JobCaller>,
        call: &'a MediaCall,
        ask: AudioAsk,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<MadeAudio, PortFailure>>;

    /// The voices of speech model `model`, as the entry a call of it takes
    /// lists them, narrowed by `search`.
    fn audio_voices<'a>(
        &'a self,
        conversation: &'a ConversationId,
        model: String,
        search: Option<String>,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<AudioVoices, PortFailure>>;

    /// Opens the realtime session `ask` offers through a subscription of the
    /// user's, for a program on `device` ([`PortMessage::StartRealtime`]).
    fn start_realtime<'a>(
        &'a self,
        device: Option<&'a DeviceId>,
        ask: RealtimeAsk,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<RealtimeSession, PortFailure>>;

    /// Wakes the main agent of `conversation` with `notice`, once for each
    /// id; nobody hears it in a conversation that is archived or gone.
    fn tell_agent<'a>(
        &'a self,
        conversation: &'a ConversationId,
        notice: AgentNotice,
    ) -> LocalBoxFuture<'a, Result<(), PortFailure>>;

    /// Stores `bytes` in the user's blob namespace.
    fn put_blob(&self, bytes: B64Bytes) -> LocalBoxFuture<'_, Result<BlobRef, PortFailure>>;

    fn get_blob(&self, blob: BlobRef) -> LocalBoxFuture<'_, Result<Option<B64Bytes>, PortFailure>>;

    /// `plaintext` sealed as `user`'s secret `name` of `plugin`, by the one
    /// owner of sealing (`crates/backend/src/config/secret.rs`).
    fn seal(&self, user: &UserId, plugin: &str, name: &str, plaintext: &[u8]) -> Vec<u8>;

    /// What `sealed` holds as that secret; none when it does not open.
    fn open(&self, user: &UserId, plugin: &str, name: &str, sealed: &[u8]) -> Option<Vec<u8>>;

    /// The client every outbound request of the plugins goes through: the core's, which sends only
    /// `https` and follows no redirect away from it.
    fn web_client(&self) -> reqwest::Client;

    /// Where the vendor of the plugin `plugin` sends the browser back to
    /// once the user signed in, the OAuth redirect URI; none while no
    /// address serves the sign-ins.
    fn sign_in_return(&self, plugin: &str) -> Option<Url>;

    /// The wall clock.
    fn now(&self) -> Timestamp;

    /// Runs `work` as a task of the user's core, which the core's close
    /// waits for: work that runs to its end though whoever started it went
    /// away, such as a token renewal that asked its vendor. A core already
    /// gone drops `work` unstarted.
    fn spawn(&self, work: LocalBoxFuture<'static, ()>);

    /// The call `call` of the plugin `plugin`, about `conversation`, waits
    /// for the user for `title`, or with none no longer does
    /// ([`PortMessage::WaitForUser`]).
    fn wait_for_user<'a>(
        &'a self,
        plugin: &'a str,
        conversation: &'a ConversationId,
        call: &'a str,
        title: Option<String>,
    ) -> LocalBoxFuture<'a, Result<(), PortFailure>>;

    /// What whoever runs the core makes of the message `message` of the
    /// plugin `plugin` ([`PortMessage::Starter`]).
    fn starter<'a>(&'a self, plugin: &'a str, message: Value) -> LocalBoxFuture<'a, Result<Value, PortFailure>>;

    /// Sends `message`, a plugin's, to `agent` of `conversation`, the main
    /// agent for none, as `delivery` says ([`PortMessage::Send`]); answers the
    /// agent that took it.
    fn send_message<'a>(
        &'a self,
        conversation: &'a ConversationId,
        agent: Option<NodeId>,
        delivery: Delivery,
        message: PluginMessage,
    ) -> LocalBoxFuture<'a, Result<NodeId, PortFailure>>;

    /// Where the turn `turn` of `agent` of `conversation` stands
    /// ([`PortMessage::Turn`]).
    fn turn<'a>(
        &'a self,
        conversation: &'a ConversationId,
        agent: Option<NodeId>,
        turn: TurnId,
    ) -> LocalBoxFuture<'a, Result<Option<TurnStanding>, PortFailure>>;

    /// Whether `conversation` runs now, and its main agent's latest ended
    /// turn ([`PortMessage::Running`]).
    fn running<'a>(
        &'a self,
        conversation: &'a ConversationId,
    ) -> LocalBoxFuture<'a, Result<(bool, Option<EndedTurn>), PortFailure>>;

    /// The agents of `conversation`, the main agent first.
    fn agents<'a>(&'a self, conversation: &'a ConversationId) -> LocalBoxFuture<'a, Result<Vec<AgentFacts>, PortFailure>>;

    /// Runs `command` where `agent` of `conversation` works
    /// ([`PortMessage::RunCommand`]), until `cancel`.
    fn run_command<'a>(
        &'a self,
        conversation: &'a ConversationId,
        agent: Option<NodeId>,
        command: CommandToRun,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<CommandRun, PortFailure>>;

    /// Writes `files` into the scratch directory of `conversation` where
    /// `agent` works ([`PortMessage::WriteScratch`]), until `cancel`.
    fn write_scratch<'a>(
        &'a self,
        conversation: &'a ConversationId,
        agent: Option<NodeId>,
        files: Vec<ScratchFile>,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<Vec<String>, PortFailure>>;

    /// The id of `conversation` as it spells it and where it works; none when
    /// it is gone ([`PortMessage::Conversation`]).
    fn conversation_facts<'a>(
        &'a self,
        conversation: &'a ConversationId,
    ) -> LocalBoxFuture<'a, Result<Option<ConversationFacts>, PortFailure>>;

    /// A page of the transcript of `agent` of `conversation`, the main
    /// agent's for none ([`PortMessage::Transcript`]).
    fn transcript<'a>(
        &'a self,
        conversation: &'a ConversationId,
        agent: Option<NodeId>,
        at: TranscriptAt,
    ) -> LocalBoxFuture<'a, Result<TranscriptPage, PortFailure>>;

    /// What the user's small model writes to `ask`, beside `conversation`,
    /// until `cancel` ([`PortMessage::AskModel`]).
    fn ask_model<'a>(
        &'a self,
        conversation: &'a ConversationId,
        ask: SmallAsk,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<String, PortFailure>>;

    /// Whether the device where `agent` of `conversation` works runs
    /// commands now ([`PortMessage::Reach`]), until `cancel`.
    fn reach<'a>(
        &'a self,
        conversation: &'a ConversationId,
        agent: Option<NodeId>,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<Reach, PortFailure>>;

    /// Runs `script` on `device` for the command `invocation` of
    /// `conversation`, with the command's standard output and, while
    /// `stdin`, its standard input; answers the exit status
    /// ([`PortMessage::RunOn`]). It stops as `rpc` does.
    fn run_on<'a>(
        &'a self,
        conversation: &'a ConversationId,
        invocation: &'a RpcInvocation,
        rpc: &'a RpcPort,
        script: ScriptOn,
    ) -> LocalBoxFuture<'a, Result<u8, PortFailure>>;

    /// Moves `conversation` to `target`, or its subagent `agent` alone
    /// ([`PortMessage::Move`]); answers the directory it works in now, none
    /// when it worked there already. `cancel` ends it until its commit
    /// starts.
    fn move_to<'a>(
        &'a self,
        conversation: &'a ConversationId,
        target: ConversationTarget,
        agent: Option<NodeId>,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<Option<String>, PortFailure>>;

    /// Takes `device` back from `conversation` ([`PortMessage::LeaveDevice`]).
    fn leave_device<'a>(&'a self, conversation: &'a ConversationId, device: DeviceId) -> LocalBoxFuture<'a, Result<(), PortFailure>>;
}

/// A script a plugin runs on a device ([`PortMessage::RunOn`]).
#[derive(Debug, Clone)]
pub struct ScriptOn {
    pub device: DeviceId,
    /// Where it starts; the device's home for none.
    pub directory: Option<String>,
    pub script: String,
    /// Whether the command's standard input is the script's.
    pub stdin: bool,
}

/// A plugin's message to an agent ([`PortMessage::Send`]).
#[derive(Debug, Clone, PartialEq)]
pub struct PluginMessage {
    pub id: TurnId,
    pub text: String,
    pub sent_by: SentBy,
    pub labels: Labels,
    pub assignment: Option<TurnId>,
}

/// A command a plugin runs where an agent works ([`PortMessage::RunCommand`]).
#[derive(Debug, Clone, PartialEq)]
pub struct CommandToRun {
    pub command: String,
    pub timeout: std::time::Duration,
    /// How many bytes of the output's end it answers.
    pub tail: u64,
    pub labels: Labels,
    pub assignment: Option<TurnId>,
}

/// Where a request copies a file from or writes an attachment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub device: DeviceId,
    /// The directory a relative path is read against, a command's on its own
    /// device; none where a path must be absolute.
    pub directory: Option<String>,
}

/// Where a request's reads of files go (`crates/plugin-interface/src/lib.rs`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadOn {
    /// The conversation's primary device.
    Primary,
    /// The device a search is of, while an agent of the conversation works
    /// on it.
    Searched(DeviceId),
    /// A device the plugin named, while the conversation reaches it.
    Named(DeviceId),
    /// A command's job: the device it runs on, the conversation's primary
    /// device or an attached one, with a relative path read against the
    /// job's directory.
    Job { device: DeviceId, directory: String },
}

/// A page's call of a plugin method.
#[derive(Debug, Clone)]
pub struct PageCall {
    pub plugin: String,
    pub method: String,
    /// The JSON body, which the method's schema checks.
    pub params: Value,
    /// The conversation of the route, for a method of the conversation
    /// scope.
    pub conversation: Option<ConversationId>,
    /// The device of the conversation the page asked about; none for its
    /// primary device.
    pub device: Option<DeviceId>,
    /// Whether the caller proved itself lately, which a method that says
    /// [`proved_lately`](jush_plugin_interface::Method::proved_lately)
    /// needs.
    pub proved_lately: bool,
}

/// Why a page call did not answer.
#[derive(Debug, thiserror::Error)]
pub enum PageCallError {
    #[error("No plugin \"{0}\"")]
    UnknownPlugin(String),
    #[error("The plugin \"{0}\" is off")]
    Disabled(String),
    #[error("The plugin \"{plugin}\" has no method \"{method}\" here")]
    UnknownMethod { plugin: String, method: String },
    /// The method needs a caller who proved itself lately, and this one did
    /// not.
    #[error("The method \"{method}\" of the plugin \"{plugin}\" needs a caller who proved itself lately")]
    NotProvedLately { plugin: String, method: String },
    #[error("{0}")]
    InvalidParams(String),
    #[error(transparent)]
    Plugin(#[from] PluginError),
}

/// Why a change of a work was refused.
#[derive(Debug, thiserror::Error)]
pub enum WorkError {
    #[error("No plugin the user has on declares the tab kind \"{0}\"")]
    UnknownKind(String),
    #[error("The conversation holds as many tabs, or as much of their data, as it can")]
    Full,
    #[error("The conversation's tabs would be over their size")]
    TooLarge,
    #[error("No conversation of that id")]
    Missing,
    #[error(transparent)]
    Storage(#[from] StoreError),
}

impl WorkError {
    /// The refusal as the port gives it to a plugin.
    fn refusal(self) -> PortFailure {
        let code = match &self {
            Self::UnknownKind(_) => ErrorCode::UnknownTabKind,
            Self::Full => ErrorCode::WorkFull,
            Self::TooLarge => ErrorCode::TooLarge,
            Self::Missing => ErrorCode::ConversationNotFound,
            Self::Storage(_) => {
                let Self::Storage(error) = self else {
                    unreachable!("matched as a storage failure")
                };
                return storage(error);
            }
        };
        PortFailure::Refused(PortRefusal::Work {
            code,
            message: self.to_string(),
        })
    }
}

/// Why a plugin could not be turned on or off.
#[derive(Debug, thiserror::Error)]
pub enum SwitchError {
    #[error("No plugin \"{0}\"")]
    UnknownPlugin(String),
    #[error("The plugin \"{0}\" is always on")]
    Fixed(String),
    #[error("The plugin \"{plugin}\" has no feature \"{feature}\"")]
    UnknownFeature { plugin: String, feature: String },
    #[error(transparent)]
    Storage(#[from] StoreError),
}

/// What follows from a plugin turned on or off that the product does.
#[derive(Debug)]
pub struct Switched {
    /// The packages whose residents every connected device stops, which ends
    /// what they hold for every conversation: those of a plugin turned off
    /// that no plugin still on binds.
    pub released: Vec<String>,
}

/// What a core does once its user's plugins adopted the program's newest
/// ([`UserPlugins::adopt`]).
pub struct Adopted {
    /// The plugins declared, declared again or removed since the last
    /// adoption.
    pub changed: Vec<PluginId>,
    /// A declaration that gave conversations an offer changed or went
    /// away, or a new one can take precedence over a previous offer.
    pub offers_changed: bool,
    /// The packages the removed plugins bound that no plugin on binds, whose
    /// residents stop.
    pub released: Vec<String>,
}

/// The commands and revision of the plugins a user has on, which a
/// conversation's tree opens with.
pub struct PluginToolset {
    pub commands: CommandSet,
    /// The ids of the plugins on that declare commands, in registration
    /// order: two sets of the same commands have the same revision.
    pub revision: String,
}

/// A plugin's instance while the user has it on.
#[derive(Clone)]
struct Live {
    instance: Rc<dyn Plugin>,
    /// Cancelled when the user turns the plugin off, which ends its requests
    /// under way and its open user streams.
    ended: CancellationToken,
}

/// What every request of the user's plugins shares.
pub(crate) struct Shared {
    /// The program's plugins, whose newest registry each read takes.
    plugins: Arc<Plugins>,
    /// The registry the core adopted last, which the next adoption tells
    /// what changed against.
    adopted: RefCell<Arc<Registry>>,
    pub(crate) user: UserId,
    /// The instance of each plugin the user has on, by its index and its
    /// version, none for its current one, once a request made it.
    lives: RefCell<HashMap<(usize, Option<String>), Live>>,
    pub(crate) product: Rc<dyn ProductPort>,
    pub(crate) store: Rc<dyn PluginStore>,
    /// The user's OAuth sign-ins under way, and the turns of their renewals.
    pub(crate) sign_ins: SignIns,
    changes: Rc<dyn PluginChanges>,
    /// The user's choice of each plugin, by its id, once read: every switch
    /// goes through this core, so the copy stays current. A plugin the user
    /// never chose for is on.
    switches: RefCell<Option<BTreeMap<String, bool>>>,
    /// The user's choice of each feature, by the plugin's id and the
    /// feature's, once read, as `switches` is.
    feature_switches: RefCell<Option<BTreeMap<(String, String), bool>>>,
    /// Held by a switch of a plugin or of a feature from its read of the
    /// choices until it applied its own, so two switches at once never
    /// apply one over the other.
    switching: tokio::sync::Mutex<()>,
    /// Cancelled when the user next turns a plugin on or off, which makes
    /// what a direct channel's introduction told of the user's streams out
    /// of date (`crates/runner-direct/src/lib.rs`).
    switched: RefCell<CancellationToken>,
    /// Each plugin's device directories for the user, by its id, once read:
    /// every change goes through this core.
    directories: RefCell<Option<BTreeMap<String, Vec<DeviceDirectory>>>>,
    /// How many times each plugin's conversation state changed since the
    /// core started, by the plugin's index and the conversation; a pair
    /// without an entry has changed none.
    revisions: RefCell<HashMap<(usize, ConversationId), u64>>,
    /// The conversations that run, as the shard last said.
    running: RefCell<HashSet<ConversationId>>,
    /// The conversations that run, as the plugins that follow it were
    /// last told: `running` a moment ago, until the telling caught up.
    told_running: RefCell<HashSet<ConversationId>>,
    /// Each conversation's main agent's latest ended turn, as the shard
    /// last said.
    last_turns: RefCell<HashMap<ConversationId, EndedTurn>>,
    /// The latest ended turn each conversation's last told stop carried.
    told_ends: RefCell<HashMap<ConversationId, BlockId>>,
}

impl Shared {
    /// The program's plugins now.
    pub(crate) fn registry(&self) -> Arc<Registry> {
        self.plugins.current()
    }

    /// Sends `request` to plugin `plugin`, with a port for the request's
    /// conversation and, for a command, the call's rpc port.
    pub(crate) async fn request(
        self: &Rc<Self>,
        plugin: usize,
        request: Request,
        conversation: Option<ConversationId>,
        rpc: Option<RpcPort>,
        cancel: CancellationToken,
    ) -> Result<Reply, PluginError> {
        self.request_on(plugin, request, conversation, None, rpc, cancel).await
    }

    /// [`Shared::request`], whose reads of the conversation's files are
    /// bound to the primary device of `device` when one is named.
    pub(crate) async fn request_on(
        self: &Rc<Self>,
        plugin: usize,
        request: Request,
        conversation: Option<ConversationId>,
        device: Option<DeviceId>,
        rpc: Option<RpcPort>,
        cancel: CancellationToken,
    ) -> Result<Reply, PluginError> {
        let (caller, read_on, call) = match (&request, device) {
            (Request::Command { invocation, .. }, _) => {
                let caller = invocation.caller.clone();
                // A device name that is no device's reads nowhere; the read
                // answers that the device is not running.
                let read_on = match DeviceId::try_from(invocation.device.as_str()) {
                    Ok(device) => ReadOn::Job { device, directory: invocation.cwd.clone() },
                    Err(_) => ReadOn::Primary,
                };
                let call = (!invocation.call_id.is_empty()).then(|| (invocation.call_id.clone(), invocation.resumed));
                (caller, read_on, call)
            }
            (_, Some(device)) => (None, ReadOn::Searched(device), None),
            (_, None) => (None, ReadOn::Primary, None),
        };
        let call = call.unwrap_or_else(|| (format!("{:032x}", rand::random::<u128>()), false));
        // The device the request is of (`PluginPort`): a command's job's, the
        // searched one, the one a page names, a closed tab's, or the one a
        // package spoke from.
        let searched = match &read_on {
            ReadOn::Searched(device) => Some(device.clone()),
            _ => None,
        };
        let device = match &request {
            Request::Command { invocation, .. } => DeviceId::try_from(invocation.device.as_str()).ok(),
            Request::ProjectSearch { .. } | Request::WorkingDirectorySearch { .. } | Request::HomeSearch { .. } => searched,
            Request::PageCall { device, .. } => device.clone(),
            Request::TabClosed { tab, .. } => tab.device.clone(),
            Request::PackageMessage { device, .. } | Request::PackageLost { device, .. } => Some(device.clone()),
            _ => None,
        };
        let invocation = match &request {
            Request::Command { invocation, .. } => Some(invocation.clone()),
            _ => None,
        };
        let transport = RequestPort {
            shared: self.clone(),
            plugin,
            conversation,
            rpc,
            cancel: cancel.clone(),
            offers: matches!(request, Request::Subagents { .. }),
            read_on,
            device,
            caller,
            invocation,
            call,
            media_asked: std::cell::Cell::new(0),
            video: RefCell::new(None),
            waits: std::cell::Cell::new(false),
        };
        let registry = self.registry();
        let enabled = self.enabled(&registry).await.map_err(PluginError::failed)?;
        // A conversation's agents' work, its context and whether it runs go
        // to the version it names of the plugin; everything else of the
        // plugin, what it keeps of a conversation included, to its current
        // declaration.
        let versioned = matches!(
            request,
            Request::Command { .. }
                | Request::BeforeCommand { .. }
                | Request::BeforeRun { .. }
                | Request::Subagents { .. }
                | Request::ReadableHistory { .. }
                | Request::ShellDevice { .. }
                | Request::Context { .. }
                | Request::ConversationRunning { .. }
        );
        let version = match &transport.conversation {
            Some(conversation) if versioned => self
                .versions_of(conversation)
                .await
                .map_err(PluginError::failed)?
                .get(registry.plugins[plugin].id().as_str())
                .cloned(),
            _ => None,
        };
        // A conversation's creation, deletion, fork or move reaches
        // a plugin that is off too, through an instance made for it alone, so
        // what it keeps of the conversation follows the conversation
        // whatever the switch says; so does a read of its reply blocks'
        // facts, as a block keeps its room while its plugin is off. An
        // offered plugin no program added is told the same way.
        let lifecycle = matches!(
            request,
            Request::ConversationCreated { .. }
                | Request::ConversationDeleted { .. }
                | Request::ConversationForked { .. }
                | Request::ConversationMoved { .. }
                | Request::ReplyBlocks { .. }
        );
        let live = match self.live(&registry, plugin, version.as_deref(), &enabled) {
            Some(live) => live,
            // A removed plugin keeps nothing of a conversation any more.
            None if lifecycle && registry.plugins[plugin].hears_of_conversations() => Live {
                instance: registry.plugins[plugin].factory.instance(&self.user),
                ended: CancellationToken::new(),
            },
            None => {
                let id = self.plugin_id(plugin);
                let message = match &version {
                    _ if !enabled[plugin] => format!("The plugin \"{id}\" is off"),
                    Some(version) => format!("No program declared the plugin \"{id}\" in the version \"{version}\""),
                    None => format!("No program declared the plugin \"{id}\" in its current version"),
                };
                return Err(PluginError::Ended { message });
            }
        };
        let transport = Rc::new(transport);
        let _wait_end = WaitEnd(transport.clone());
        let port = PluginPort::new(transport, cancel);
        // A request the switch cut off ends here, which drops what it was
        // doing; the instance goes once the last request holding it ended.
        tokio::select! {
            reply = live.instance.call(request, port) => reply,
            () = live.ended.cancelled() => Err(PluginError::Ended {
                message: format!("The plugin \"{}\" was turned off", self.plugin_id(plugin)),
            }),
        }
    }

    /// The instance of plugin `plugin` in `version`, its current one for
    /// none, made now when it has none; none while `enabled`, the user's
    /// switches in `registry`, has it off, or while that version is not
    /// declared.
    fn live(&self, registry: &Registry, plugin: usize, version: Option<&str>, enabled: &[bool]) -> Option<Live> {
        if !enabled[plugin] {
            return None;
        }
        let chosen = registry.plugins[plugin].chosen(version)?;
        let mut lives = self.lives.borrow_mut();
        let live = lives.entry((plugin, version.map(str::to_owned))).or_insert_with(|| Live {
            instance: chosen.factory.instance(&self.user),
            ended: CancellationToken::new(),
        });
        Some(live.clone())
    }

    /// The versions `conversation` names of the plugins, by their ids, as
    /// its record says now.
    pub(crate) async fn versions_of(&self, conversation: &ConversationId) -> Result<BTreeMap<String, String>, StoreError> {
        self.store.plugin_versions(conversation.clone()).await
    }

    /// Ends the instances of plugin `plugin` that `ends` takes, by their
    /// versions, none for the current one.
    fn end_lives(&self, plugin: usize, ends: impl Fn(Option<&str>) -> bool) {
        self.lives.borrow_mut().retain(|(index, version), live| {
            let ended = *index == plugin && ends(version.as_deref());
            if ended {
                live.ended.cancel();
            }
            !ended
        });
    }

    /// The user's choices of the plugins, by their ids.
    async fn switches(&self) -> Result<BTreeMap<String, bool>, StoreError> {
        if let Some(switches) = &*self.switches.borrow() {
            return Ok(switches.clone());
        }
        let switches = self.store.switches().await?;
        self.switches.replace(Some(switches.clone()));
        Ok(switches)
    }

    /// Whether the user has each plugin of `registry` on, by its index: one
    /// declared in no version is off, and a fixed one on.
    async fn enabled(&self, registry: &Registry) -> Result<Vec<bool>, StoreError> {
        let switches = self.switches().await?;
        Ok(registry
            .plugins
            .iter()
            .map(|registered| {
                registered.has_declaration()
                    && (registered.factory.manifest().fixed
                        || switches.get(registered.id().as_str()).copied().unwrap_or(true))
            })
            .collect())
    }

    /// The user's choices of the plugins' features, by the plugin's id and
    /// the feature's.
    async fn feature_switches(&self) -> Result<BTreeMap<(String, String), bool>, StoreError> {
        if let Some(switches) = &*self.feature_switches.borrow() {
            return Ok(switches.clone());
        }
        let switches = self.store.feature_switches().await?;
        self.feature_switches.replace(Some(switches.clone()));
        Ok(switches)
    }

    /// Whether the user has each feature of each plugin of `registry` on,
    /// by the plugin's index and the feature's.
    async fn features(&self, registry: &Registry) -> Result<Vec<Vec<bool>>, StoreError> {
        let switches = self.feature_switches().await?;
        Ok(registry
            .plugins
            .iter()
            .map(|registered| {
                let plugin = registered.id().as_str();
                registered
                    .factory
                    .manifest()
                    .features
                    .iter()
                    .map(|feature| feature_on(&switches, plugin, feature))
                    .collect()
            })
            .collect())
    }

    pub(crate) fn plugin_id(&self, plugin: usize) -> String {
        self.registry().plugins[plugin].id().as_str().to_owned()
    }

    /// The device the conversation works on, from the records: none for a
    /// Cloud conversation whose Cloud was never made. It asks no device.
    async fn primary_device(&self, conversation: &ConversationId) -> Result<Option<DeviceId>, PortFailure> {
        self.store.primary_device(conversation.clone()).await.map_err(storage)
    }

    fn revision(&self, plugin: usize, conversation: &ConversationId) -> u64 {
        let key = (plugin, conversation.clone());
        self.revisions.borrow().get(&key).copied().unwrap_or(0)
    }

    /// Marks plugin `plugin`'s page state of `scope` changed: the user's
    /// goes to every page of the user; a conversation's raises its revision,
    /// which the conversation's metadata carries.
    pub(crate) fn changed(&self, plugin: usize, conversation: Option<&ConversationId>) {
        match conversation {
            None => self.changes.plugin_changed(self.plugin_id(plugin)),
            Some(conversation) => {
                let key = (plugin, conversation.clone());
                *self.revisions.borrow_mut().entry(key).or_default() += 1;
                self.changes.metadata_changed(conversation.clone());
            }
        }
    }

    /// Applies `change` to the conversation's work and marks its entry in the
    /// list, which carries the work; answers the work's revision and what
    /// the change did.
    async fn apply_work(
        &self,
        conversation: &ConversationId,
        changes: Vec<WorkChange>,
    ) -> Result<(u64, Vec<WorkEffect>), WorkError> {
        match self
            .store
            .change_work(conversation.clone(), changes)
            .await?
        {
            WorkOutcome::Changed { revision, effects } => {
                self.changes.conversation_changed(conversation.clone());
                Ok((revision, effects))
            }
            WorkOutcome::Unchanged { revision } => Ok((revision, Vec::new())),
            WorkOutcome::Full => Err(WorkError::Full),
            WorkOutcome::TooLarge => Err(WorkError::TooLarge),
            WorkOutcome::Missing => Err(WorkError::Missing),
        }
    }

    /// Makes the tabs of `kind` on `device` the tabs `listed` the device has
    /// open (`WorkDocument::mirror`), and answers the listed ids whose tabs
    /// the user closed. A change of what the plugin owns tells no plugin.
    async fn mirror_work(
        &self,
        conversation: &ConversationId,
        kind: String,
        device: DeviceId,
        listed: Vec<CreateWorkTab>,
    ) -> Result<Vec<String>, WorkError> {
        match self
            .store
            .mirror_work(conversation.clone(), kind, device, listed)
            .await?
        {
            MirrorOutcome::Mirrored { changed, closed } => {
                if changed {
                    self.changes.conversation_changed(conversation.clone());
                }
                Ok(closed)
            }
            MirrorOutcome::Missing => Err(WorkError::Missing),
        }
    }

    /// Tells the plugin that owns the kind of the tab the user removed, if the
    /// user has it on, after the change is answered: the page never waits for
    /// the plugin's work, which may wake a device.
    ///
    /// A tab the user created is none of the plugin's business: the user
    /// creates tabs of the kinds no plugin owns, such as a file's, and the
    /// plugin its own.
    fn tell_owner(
        self: &Rc<Self>,
        conversation: ConversationId,
        effect: WorkEffect,
        enabled: &[bool],
    ) {
        let WorkEffect::Removed(tab) = effect else {
            return;
        };
        let Some(owner) = self
            .registry()
            .kind_owner(&tab.kind)
            .filter(|owner| enabled.get(*owner).copied().unwrap_or(false))
        else {
            return;
        };
        let request = Request::TabClosed {
            user: self.user.clone(),
            conversation: conversation.clone(),
            tab,
        };
        self.spawn_request(owner, request, conversation);
    }

    /// Sends `request` about `conversation` to plugin `plugin` without
    /// waiting for it; what it could not do is logged, since nobody waits
    /// for its answer.
    fn spawn_request(
        self: &Rc<Self>,
        plugin: usize,
        request: Request,
        conversation: ConversationId,
    ) {
        let shared = self.clone();
        tokio::task::spawn_local(async move {
            let asked = shared
                .request(
                    plugin,
                    request,
                    Some(conversation.clone()),
                    None,
                    CancellationToken::new(),
                )
                .await;
            if let Err(error) = asked {
                tracing::warn!(
                    event = "plugin_change.failed",
                    plugin = shared.plugin_id(plugin),
                    %conversation,
                    %error,
                    "a plugin could not do its part of a change"
                );
            }
        });
    }

    /// Each plugin's device directories, by its id.
    async fn directories(&self) -> Result<BTreeMap<String, Vec<DeviceDirectory>>, StoreError> {
        if let Some(directories) = &*self.directories.borrow() {
            return Ok(directories.clone());
        }
        let directories = self.store.directories().await?;
        self.directories.replace(Some(directories.clone()));
        Ok(directories)
    }

    /// Replaces plugin `plugin`'s device directories and answers each one's
    /// path on every device.
    async fn set_directories(
        &self,
        plugin: usize,
        directories: Vec<DeviceDirectory>,
    ) -> Result<Vec<DirectoryPath>, PortFailure> {
        DeviceDirectory::check_set(&directories).map_err(PortError::Failed)?;
        let mut current = self.directories().await.map_err(storage)?;
        let registry = self.registry();
        let id = registry.plugins[plugin].id();
        self.store
            .set_directories(id.as_str().to_owned(), directories.clone())
            .await
            .map_err(storage)?;
        let paths = directories
            .iter()
            .map(|directory| DirectoryPath {
                name: directory.name.clone(),
                path: directory.path(id),
            })
            .collect();
        current.insert(id.as_str().to_owned(), directories);
        self.directories.replace(Some(current));
        self.product.directories_changed();
        Ok(paths)
    }
}

/// One user's plugins. Cloning it is cheap.
#[derive(Clone)]
pub struct UserPlugins(Rc<Shared>);

/// What a package lost on a device (`crates/command-protocol/src/messages.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lost<'a> {
    /// The state of one package, whose resident ended unsaid.
    Package(&'a str),
    /// The state of every package, which a runner that started anew or a
    /// Cloud that stopped took with it.
    Every,
}

impl UserPlugins {
    /// An instance of every plugin of `plugins` for `user`, whose port
    /// reaches `product`, the user's values in `store` and the user's
    /// pages through `changes`.
    pub fn new(
        plugins: Arc<Plugins>,
        user: UserId,
        product: Rc<dyn ProductPort>,
        store: Rc<dyn PluginStore>,
        changes: Rc<dyn PluginChanges>,
    ) -> Self {
        let adopted = RefCell::new(plugins.current());
        Self(Rc::new(Shared {
            plugins,
            adopted,
            user,
            lives: RefCell::default(),
            product,
            store,
            sign_ins: SignIns::default(),
            changes,
            switches: RefCell::new(None),
            feature_switches: RefCell::new(None),
            switching: tokio::sync::Mutex::new(()),
            switched: RefCell::default(),
            directories: RefCell::new(None),
            revisions: RefCell::new(HashMap::new()),
            running: RefCell::default(),
            told_running: RefCell::default(),
            last_turns: RefCell::default(),
            told_ends: RefCell::default(),
        }))
    }

    async fn running_receivers(&self) -> Vec<usize> {
        self.receivers_of(|registered| {
            let running = |declared: &Registered| declared.factory.manifest().running;
            (registered.current && running(registered)) || registered.versions.values().any(running)
        }).await
    }

    /// Live changes can coalesce. A saved end cannot: its caller orders
    /// those handoffs per conversation and never substitutes a later turn.
    pub async fn conversation_saved(
        &self, conversation: &ConversationId, saved: jush_plugin_interface::SavedRest,
        asked_turn: Option<EndedTurn>, closing: CancellationToken,
    ) {
        let plugins = self.running_receivers().await;
        let running = self.0.running.borrow().contains(conversation);
        let last_turn = self.0.last_turns.borrow().get(conversation).cloned();
        let requests = plugins.into_iter().map(|plugin| {
            let request = Request::ConversationRunning {
                user: self.0.user.clone(), conversation: conversation.clone(), running,
                last_turn: last_turn.clone(), asked_turn: asked_turn.clone(), saved: Some(saved.clone()),
            };
            let closing = closing.child_token();
            async move {
                if let Err(error) = self.0.request(plugin, request, Some(conversation.clone()), None, closing).await {
                    tracing::warn!(event = "plugin_rest.failed", plugin = self.0.plugin_id(plugin), %conversation, %error);
                }
            }
        });
        futures_util::future::join_all(requests).await;
    }

    /// Read the state after reading subscriptions, so a fast start and
    /// stop can't publish a stale start last.
    pub fn conversation_running(
        &self,
        conversation: &ConversationId,
        running: bool,
        last_turn: Option<EndedTurn>,
    ) {
        let changed = if running {
            self.0.running.borrow_mut().insert(conversation.clone())
        } else {
            self.0.running.borrow_mut().remove(conversation)
        };
        let ended = last_turn.is_some_and(|turn| {
            let id = turn.id.clone();
            self.0.last_turns.borrow_mut().insert(conversation.clone(), turn).map(|before| before.id) != Some(id)
        });
        if !changed && !ended {
            return;
        }
        let this = Self(self.0.clone());
        let conversation = conversation.clone();
        tokio::task::spawn_local(async move {
            let plugins = this.running_receivers().await;
            let running = this.0.running.borrow().contains(&conversation);
            let last_turn = this.0.last_turns.borrow().get(&conversation).cloned();
            let told = if running {
                this.0.told_running.borrow_mut().insert(conversation.clone())
            } else {
                this.0.told_running.borrow_mut().remove(&conversation)
            };
            let ended_untold = !running
                && last_turn
                    .as_ref()
                    .is_some_and(|turn| this.0.told_ends.borrow().get(&conversation) != Some(&turn.id));
            if !told && !ended_untold {
                return;
            }
            if !running && let Some(turn) = &last_turn {
                this.0.told_ends.borrow_mut().insert(conversation.clone(), turn.id.clone());
            }
            for plugin in plugins {
                let request = Request::ConversationRunning {
                    user: this.0.user.clone(),
                    conversation: conversation.clone(),
                    running,
                    last_turn: last_turn.clone(),
                    asked_turn: None,
                    saved: None,
                };
                this.0.spawn_request(plugin, request, conversation.clone());
            }
        });
    }

    /// Tells each plugin the user has on that asks to hear it
    /// ([`Manifest::opened`](jush_plugin_interface::Manifest::opened)) that
    /// the core opened, and resolves once every one answered, which
    /// `closing`, cancelled as the core closes, stops. A failure is logged:
    /// nobody else waits for it.
    pub async fn opened(&self, closing: CancellationToken) {
        let plugins = self
            .receivers_of(|registered| registered.current && registered.factory.manifest().opened)
            .await;
        let requests = plugins.into_iter().map(|plugin| {
            let shared = self.0.clone();
            let closing = closing.clone();
            async move {
                let request = Request::Opened { user: shared.user.clone() };
                if let Err(error) = shared.request(plugin, request, None, None, closing).await {
                    tracing::warn!(
                        event = "plugin_opened.failed",
                        plugin = shared.plugin_id(plugin),
                        %error,
                        "a plugin could not do its part of the core's opening"
                    );
                }
            }
        });
        futures_util::future::join_all(requests).await;
    }

    /// Whether the user has each plugin of `registry` on, by its index.
    async fn enabled(&self, registry: &Registry) -> Result<Vec<bool>, StoreError> {
        self.0.enabled(registry).await
    }

    /// The program's plugins with whether the user has each on, for the
    /// settings page, which lists no fixed one.
    pub async fn entries(&self) -> Result<Vec<PluginEntry>, StoreError> {
        let registry = self.0.registry();
        let enabled = self.enabled(&registry).await?;
        let features = self.0.features(&registry).await?;
        Ok(registry
            .present()
            .filter(|(_, registered)| !registered.factory.manifest().fixed)
            .map(|(index, registered)| {
                let manifest = registered.factory.manifest();
                PluginEntry {
                    id: manifest.id.to_string(),
                    name: manifest.name.clone(),
                    description: manifest.description.clone(),
                    enabled: enabled[index],
                    features: manifest
                        .features
                        .iter()
                        .zip(&features[index])
                        .map(|(feature, on)| (feature.id.clone(), *on))
                        .collect(),
                    packages: registered.packages.iter().cloned().collect(),
                }
            })
            .collect())
    }

    /// Whether the program has `plugin` and the user has it on.
    pub async fn is_on(&self, plugin: &str) -> Result<bool, StoreError> {
        let registry = self.0.registry();
        let Some((index, _)) = registry.plugin(plugin) else {
            return Ok(false);
        };
        Ok(self.enabled(&registry).await?[index])
    }

    /// Takes the program's plugins as they are now, after an addition, a
    /// declaration or a removal of a plugin: a removed plugin loses its
    /// instance, its tabs and its packages, as one the user turns off does,
    /// and the plugin list and the changed plugins' states are marked as
    /// changed. Answers what the product does next, or none when nothing
    /// changed since the last adoption.
    ///
    /// A plugin declared again keeps its instance, and the requests it has
    /// under way go on.
    pub async fn adopt(&self) -> Result<Option<Adopted>, StoreError> {
        let _switching = self.0.switching.lock().await;
        let registry = self.0.registry();
        let before = self.0.adopted.borrow().clone();
        if Arc::ptr_eq(&before, &registry) {
            return Ok(None);
        }
        let mut changed = Vec::new();
        let mut offers_changed = false;
        let mut removed = Vec::new();
        for (index, registered) in registry.plugins.iter().enumerate() {
            let held = before.plugins.get(index);
            let declarations = |registered: &Registered| {
                let versions = registered.versions.iter().map(|(version, declared)| (version.clone(), declared.declaration));
                (registered.current, registered.declaration, versions.collect::<Vec<_>>())
            };
            if held.is_some_and(|held| declarations(held) == declarations(registered)) {
                continue;
            }
            changed.push(registered.id().clone());
            offers_changed |= registered.offers_subagents() || held.is_some_and(Registered::offers_subagents);
            self.0.end_lives(index, |version| registered.chosen(version).is_none());
            // Its tabs and packages are its current declaration's, which go
            // with it, whatever versions stay.
            if !registered.current && held.is_some_and(|held| held.current) {
                removed.push(index);
            }
        }
        let enabled = self.enabled(&registry).await?;
        let mut packages = Vec::new();
        for &index in &removed {
            self.close_tabs(&registry, index).await?;
            packages.extend(registry.plugins[index].packages.iter());
        }
        let released = Self::unbound(&registry, &enabled, packages.into_iter());
        // Only now: an adoption that failed is made again by the next one.
        self.0.adopted.replace(registry);
        let switched = std::mem::take(&mut *self.0.switched.borrow_mut());
        switched.cancel();
        self.0.product.directories_changed();
        self.0.changes.plugins_changed();
        for plugin in &changed {
            self.0.changes.plugin_changed(plugin.to_string());
        }
        Ok(Some(Adopted { changed, offers_changed, released }))
    }

    /// Turns `plugin` on or off for the user, and marks the plugin list and
    /// the plugin's state as changed; any change ends what
    /// [`Self::next_switch`] gave. Answers what the product does next, or none
    /// when the choice did not change.
    ///
    /// A plugin turned off loses its instance, which ends its requests under
    /// way, the tasks it started and its open user streams, and the tabs of
    /// its kinds in every conversation's work, an archived one's included.
    /// Its durable data stays.
    pub async fn switch(&self, plugin: &str, enabled: bool) -> Result<Option<Switched>, SwitchError> {
        let registry = self.0.registry();
        let Some((index, registered)) = registry.declared_plugin(plugin) else {
            return Err(SwitchError::UnknownPlugin(plugin.to_owned()));
        };
        if registered.factory.manifest().fixed {
            return Err(SwitchError::Fixed(plugin.to_owned()));
        }
        let _switching = self.0.switching.lock().await;
        let mut current = self.enabled(&registry).await?;
        if current[index] == enabled {
            return Ok(None);
        }
        self.0
            .store
            .set_switch(plugin.to_owned(), enabled)
            .await?;
        current[index] = enabled;
        let mut switches = self.0.switches().await?;
        switches.insert(plugin.to_owned(), enabled);
        self.0.switches.replace(Some(switches));
        let mut released = Vec::new();
        if !enabled {
            self.0.end_lives(index, |_| true);
            self.close_tabs(&registry, index).await?;
            released = Self::unbound(&registry, &current, registered.packages.iter());
        }
        let switched = std::mem::take(&mut *self.0.switched.borrow_mut());
        switched.cancel();
        self.0.product.directories_changed();
        self.0.changes.plugins_changed();
        self.0
            .changes.plugin_changed(registered.id().as_str().to_owned());
        Ok(Some(Switched { released }))
    }

    /// Turns `plugin`'s `feature` on or off for the user, and marks the
    /// plugin list as changed; any change ends what [`Self::next_switch`]
    /// gave. Answers whether the choice changed. A feature turned off only
    /// takes its leaves out of the command set: the plugin's instance, its
    /// tabs and its packages stay.
    pub async fn switch_feature(&self, plugin: &str, feature: &str, enabled: bool) -> Result<bool, SwitchError> {
        let registry = self.0.registry();
        let Some((index, registered)) = registry.plugin(plugin) else {
            return Err(SwitchError::UnknownPlugin(plugin.to_owned()));
        };
        let Some(position) = registered
            .factory
            .manifest()
            .features
            .iter()
            .position(|declared| declared.id == feature)
        else {
            return Err(SwitchError::UnknownFeature {
                plugin: plugin.to_owned(),
                feature: feature.to_owned(),
            });
        };
        let _switching = self.0.switching.lock().await;
        let current = self.0.features(&registry).await?;
        if current[index][position] == enabled {
            return Ok(false);
        }
        self.0
            .store
            .set_feature_switch(plugin.to_owned(), feature.to_owned(), enabled)
            .await?;
        if let Some(switches) = &mut *self.0.feature_switches.borrow_mut() {
            switches.insert((plugin.to_owned(), feature.to_owned()), enabled);
        }
        let switched = std::mem::take(&mut *self.0.switched.borrow_mut());
        switched.cancel();
        self.0.changes.plugins_changed();
        Ok(true)
    }

    /// The packages whose residents a device is to hold none of: those of every
    /// plugin the user has off that no plugin on binds. The runner stops them
    /// when it connects, as turning their plugin off stops them on a connected
    /// one. A list of what is off, not of what is on, since a device also runs
    /// packages no plugin binds.
    pub async fn stopped_packages(&self) -> Result<Vec<String>, StoreError> {
        let registry = self.0.registry();
        let current = self.enabled(&registry).await?;
        let off = registry
            .plugins
            .iter()
            .enumerate()
            .filter(|(index, _)| !current[*index])
            .flat_map(|(_, registered)| registered.packages.iter());
        Ok(Self::unbound(&registry, &current, off))
    }

    /// Of `packages`, those that no plugin turned on in `current` binds. A
    /// package two plugins bind stays while either is on.
    fn unbound<'a>(
        registry: &Registry,
        current: &[bool],
        packages: impl Iterator<Item = &'a String>,
    ) -> Vec<String> {
        let mut unbound: Vec<String> = packages
            .filter(|package| {
                !registry
                    .plugins
                    .iter()
                    .enumerate()
                    .any(|(other, registered)| current[other] && registered.packages.contains(*package))
            })
            .cloned()
            .collect();
        unbound.sort();
        unbound.dedup();
        unbound
    }

    /// Removes the tabs of plugin `plugin`'s kinds from every work of the
    /// user's conversations, archived ones included, and marks the entry in the
    /// list of each that changed.
    async fn close_tabs(&self, registry: &Registry, plugin: usize) -> Result<(), StoreError> {
        let Some(page) = &registry.plugins[plugin].page else {
            return Ok(());
        };
        let closed = self
            .0
            .store
            .close_tab_kinds(page.tab_kinds.clone())
            .await?;
        for conversation in closed {
            self.0.changes.conversation_changed(conversation);
        }
        Ok(())
    }

    /// The toolset of the plugins the user has on: their commands, each in
    /// the version `versions` names of it by its id or the current one, with
    /// the product's `product` groups under `jush`, of the plugins a
    /// conversation's list `commands` reaches; none reaches them all.
    ///
    /// A conversation's versions were checked with the others as it named
    /// them; a declaration since that takes a name another plugin's version
    /// takes refuses the conversation a toolset, with the name.
    pub async fn toolset(
        &self,
        product: Vec<GroupBuilder>,
        commands: Option<&CommandList>,
        versions: &BTreeMap<String, String>,
    ) -> Result<PluginToolset, ToolsetError> {
        let registry = self.0.registry();
        let enabled = Self::reached(&registry, self.enabled(&registry).await?, commands, versions);
        let switches = self.0.feature_switches().await?;
        let on = |index: usize, feature: &Feature| feature_on(&switches, registry.plugins[index].id().as_str(), feature);
        let commands = compose(&registry, Some(&self.0), product, versions, |index| enabled[index], on)?;
        Ok(PluginToolset {
            commands,
            revision: Self::revision_of(&registry, &enabled, &switches, versions),
        })
    }

    /// The active plugin command capabilities for a conversation now: those
    /// of the plugins the user has on, in the versions `versions` names, that
    /// the conversation's list `commands` reaches ([`toolset`](Self::toolset)),
    /// narrowed to enabled features and to the list, and sorted by command
    /// path.
    pub async fn capabilities(
        &self,
        commands: Option<&CommandList>,
        versions: &BTreeMap<String, String>,
    ) -> Result<Vec<PluginCapability>, StoreError> {
        let registry = self.0.registry();
        let enabled = Self::reached(&registry, self.enabled(&registry).await?, commands, versions);
        let switches = self.0.feature_switches().await?;
        let on = |index: usize, feature: &Feature| feature_on(&switches, registry.plugins[index].id().as_str(), feature);
        Ok(plugin_capabilities(&registry, versions, |index| enabled[index], on, commands))
    }

    /// The revision of the toolset the user's plugins give now, of the
    /// plugins `commands` reaches in the versions `versions` names
    /// ([`toolset`](Self::toolset)).
    pub async fn revision(&self, commands: Option<&CommandList>, versions: &BTreeMap<String, String>) -> Result<String, StoreError> {
        let registry = self.0.registry();
        let enabled = Self::reached(&registry, self.enabled(&registry).await?, commands, versions);
        let switches = self.0.feature_switches().await?;
        Ok(Self::revision_of(&registry, &enabled, &switches, versions))
    }

    /// Whether a conversation may name `versions` of the program's plugins
    /// ([`Registry::check_versions`]).
    pub fn check_versions(&self, versions: &BTreeMap<String, String>) -> Result<(), RegistryError> {
        self.0.registry().check_versions(versions)
    }

    /// `enabled`, the plugins the user has on, less those not declared in
    /// the version `versions` names of them, and those with commands that
    /// `commands` names none of; a plugin of no command is not the list's.
    fn reached(
        registry: &Registry,
        mut enabled: Vec<bool>,
        commands: Option<&CommandList>,
        versions: &BTreeMap<String, String>,
    ) -> Vec<bool> {
        let chosen: HashMap<usize, &Registered> = registry.chosen(versions).collect();
        for (index, on) in enabled.iter_mut().enumerate() {
            let Some(registered) = chosen.get(&index) else {
                *on = false;
                continue;
            };
            let Some(commands) = commands else {
                continue;
            };
            if !registered.commands.is_empty()
                && !registered
                    .commands
                    .iter()
                    .any(|declared| commands.names_any(&declared.tree, declared.placement == Placement::Jush))
            {
                *on = false;
            }
        }
        enabled
    }

    /// The plugins on that have commands, each in the version `versions`
    /// names of it, with the number of its program's declaration of it and
    /// the features it has off, such as `web!search`, `chat@3` or
    /// `chat~canary@5`.
    fn revision_of(
        registry: &Registry,
        enabled: &[bool],
        switches: &BTreeMap<(String, String), bool>,
        versions: &BTreeMap<String, String>,
    ) -> String {
        let parts: Vec<String> = registry
            .chosen(versions)
            .filter(|(index, registered)| enabled[*index] && !registered.commands.is_empty())
            .map(|(_, registered)| {
                let id = registered.id().as_str();
                let mut part = id.to_owned();
                if let Some(version) = versions.get(id) {
                    part.push('~');
                    part.push_str(version);
                }
                if let Some(declaration) = registered.declaration {
                    part.push('@');
                    part.push_str(&declaration.to_string());
                }
                for feature in &registered.factory.manifest().features {
                    if !feature_on(switches, id, feature) {
                        part.push('!');
                        part.push_str(&feature.id);
                    }
                }
                part
            })
            .collect();
        parts.join(",")
    }

    /// Whether some plugin of the program, in some version, decides on the
    /// agents' commands: without one, nobody is asked about any.
    pub fn decides_commands(&self) -> bool {
        self.0.registry().plugins.iter().any(|registered| registered.declares(|manifest| manifest.before_command))
    }

    /// Asks the plugins that decide on commands whether `asked` may run: why
    /// not, as its agent reads it, when one refuses.
    ///
    /// Every such plugin the user has on is asked, whatever commands the
    /// conversation names, in the version it names, and all of them at once;
    /// the first refusal in the order of the plugins is the answer. One that
    /// does not answer within [`DECISION_LIMIT`], or fails, refuses. So does
    /// a version the conversation names that no program declares, of a plugin
    /// that decides in another version: a program that is away lifts none of
    /// its rules.
    pub async fn before_command(&self, asked: CommandAsk) -> Result<(), String> {
        let request = Request::BeforeCommand {
            user: self.0.user.clone(),
            conversation: asked.conversation.clone(),
            agent: asked.agent,
            command: asked.command,
            args: asked.args,
            labels: asked.attribution.labels,
            assignment_id: asked.attribution.assignment_id,
        };
        let decides = |manifest: &Manifest| manifest.before_command;
        self.decided(&asked.conversation, decides, request, "the program did not say whether this command may run")
            .await
    }

    /// Whether what `asked` says starts in its conversation: every plugin the
    /// user has on that decides on it is asked, as [`Self::before_command`]
    /// asks about a command, and the first refusal is why not.
    pub async fn before_run(&self, asked: RunAsk) -> Result<(), String> {
        let decides = |manifest: &Manifest| manifest.before_run;
        // Most programs decide on nothing, and every message is asked about.
        if !self.0.registry().plugins.iter().any(|registered| registered.declares(decides)) {
            return Ok(());
        }
        let request = Request::BeforeRun {
            user: self.0.user.clone(),
            conversation: asked.conversation.clone(),
            action: asked.action,
            agent: asked.agent,
            message: asked.message,
            labels: asked.attribution.labels,
            assignment_id: asked.attribution.assignment_id,
        };
        self.decided(&asked.conversation, decides, request, "the program did not say whether this may start")
            .await
    }

    /// Asks each plugin whose manifest `decides` and that the user has on
    /// `request`, about `conversation`, all at once, and answers the first
    /// refusal in the plugins' order; `undecided` for one that did not
    /// decide in time.
    async fn decided(
        &self,
        conversation: &ConversationId,
        decides: fn(&Manifest) -> bool,
        request: Request,
        undecided: &str,
    ) -> Result<(), String> {
        let deadline = tokio::time::Instant::now() + DECISION_LIMIT;
        let registry = self.0.registry();
        let enabled = self.enabled(&registry).await.map_err(|error| error.to_string())?;
        let versions = self.0.versions_of(conversation).await.map_err(|error| error.to_string())?;
        let mut decisions: FuturesOrdered<_> = registry
            .plugins
            .iter()
            .enumerate()
            .filter(|(index, registered)| {
                let version = versions.get(registered.id().as_str()).map(String::as_str);
                enabled[*index]
                    && match registered.chosen(version) {
                        Some(chosen) => decides(chosen.factory.manifest()),
                        None => version.is_some() && registered.declares(decides),
                    }
            })
            .map(|(plugin, _)| self.decision(plugin, conversation, request.clone(), undecided, deadline))
            .collect();
        while let Some(decision) = decisions.next().await {
            decision?;
        }
        Ok(())
    }

    /// What plugin `plugin` decides on `request` by `deadline`.
    async fn decision(
        &self,
        plugin: usize,
        conversation: &ConversationId,
        request: Request,
        undecided: &str,
        deadline: tokio::time::Instant,
    ) -> Result<(), String> {
        let refused = |reason: &dyn std::fmt::Display| {
            tracing::warn!(
                event = "plugin_decision.missing",
                plugin = self.0.plugin_id(plugin),
                %conversation,
                %reason,
                "work was refused, as a plugin did not say whether it may start"
            );
            Err(undecided.to_owned())
        };
        let reply = tokio::select! {
            // The program's own wait for its lane ends no earlier.
            biased;
            () = tokio::time::sleep_until(deadline) => return refused(&"no answer in time"),
            reply = self.0.request(plugin, request, Some(conversation.clone()), None, CancellationToken::new()) => reply,
        };
        match reply {
            Ok(Reply::CommandDecision { refusal } | Reply::RunDecision { refusal }) => refusal.map_or(Ok(()), Err),
            Ok(reply) => refused(&format!("the plugin answered with {reply:?}")),
            Err(PluginError::Ended { message }) => refused(&message),
            Err(error) => Err(error.to_string()),
        }
    }

    /// The plugins the user has on that let agents read other conversations'
    /// history, by their indices, in the versions `versions` names.
    async fn opening_histories(&self, registry: &Registry, versions: &BTreeMap<String, String>) -> Result<Vec<usize>, StoreError> {
        if !registry.plugins.iter().any(|registered| registered.declares(|manifest| manifest.readable_history)) {
            return Ok(Vec::new());
        }
        let enabled = self.enabled(registry).await?;
        Ok(registry
            .chosen(versions)
            .filter(|(index, chosen)| enabled[*index] && chosen.factory.manifest().readable_history)
            .map(|(index, _)| index)
            .collect())
    }

    /// Whether a plugin the user has on may let the agents of a conversation
    /// that names `versions` read other conversations' history.
    pub async fn opens_histories(&self, versions: &BTreeMap<String, String>) -> Result<bool, StoreError> {
        Ok(!self.opening_histories(&self.0.registry(), versions).await?.is_empty())
    }

    /// Whether an agent of `conversation` may read the history of `other`: a
    /// plugin that says so is enough. One that fails, or does not answer
    /// within [`DECISION_LIMIT`], does not say so.
    pub async fn readable_history(&self, conversation: &ConversationId, other: &ConversationId) -> Result<bool, StoreError> {
        let versions = self.0.versions_of(conversation).await?;
        let opening = self.opening_histories(&self.0.registry(), &versions).await?;
        let deadline = tokio::time::Instant::now() + DECISION_LIMIT;
        let mut answers: FuturesUnordered<_> = opening
            .into_iter()
            .map(|plugin| async move {
                let request = Request::ReadableHistory {
                    user: self.0.user.clone(),
                    conversation: conversation.clone(),
                    other: other.clone(),
                };
                let asked = self.0.request(plugin, request, Some(conversation.clone()), None, CancellationToken::new());
                let reason = match tokio::time::timeout_at(deadline, asked).await {
                    Ok(Ok(Reply::ReadableHistory { readable })) => return readable,
                    Ok(Ok(reply)) => format!("the plugin answered with {reply:?}"),
                    Ok(Err(error)) => error.to_string(),
                    Err(_) => "no answer in time".to_owned(),
                };
                tracing::warn!(
                    event = "readable_history.missing",
                    plugin = self.0.plugin_id(plugin),
                    %conversation,
                    %other,
                    reason,
                    "a plugin did not say whether a history may be read, which refuses it"
                );
                false
            })
            .collect();
        while let Some(readable) = answers.next().await {
            if readable {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether some plugin of the program, in some version, says where a
    /// `shell` call that names a device runs: without one, the `shell` tool
    /// has no field `device`.
    pub fn names_devices(&self) -> bool {
        self.0.registry().plugins.iter().any(|registered| registered.declares(|manifest| manifest.shell_device))
    }

    /// Where the `shell` call of `agent` in `conversation` that names the
    /// device `name` runs: the first answer of the plugins the user has on
    /// that say, asked in their order, one after another, in the versions
    /// the conversation names. None when none answers. One that fails, or
    /// does not answer within [`DECISION_LIMIT`], refuses, so a program that
    /// is away opens no device.
    pub async fn shell_device(
        &self,
        conversation: &ConversationId,
        agent: CallingAgent,
        name: &str,
    ) -> Result<Option<ShellDevice>, String> {
        let registry = self.0.registry();
        let enabled = self.enabled(&registry).await.map_err(|error| error.to_string())?;
        let versions = self.0.versions_of(conversation).await.map_err(|error| error.to_string())?;
        let says: Vec<usize> = registry
            .plugins
            .iter()
            .enumerate()
            .filter(|(index, registered)| {
                let version = versions.get(registered.id().as_str()).map(String::as_str);
                enabled[*index]
                    && match registered.chosen(version) {
                        Some(chosen) => chosen.factory.manifest().shell_device,
                        None => version.is_some() && registered.declares(|manifest| manifest.shell_device),
                    }
            })
            .map(|(index, _)| index)
            .collect();
        for plugin in says {
            let request = Request::ShellDevice {
                user: self.0.user.clone(),
                conversation: conversation.clone(),
                agent: agent.clone(),
                name: name.to_owned(),
            };
            let asked = self.0.request(plugin, request, Some(conversation.clone()), None, CancellationToken::new());
            let reason = match tokio::time::timeout(DECISION_LIMIT, asked).await {
                Ok(Ok(Reply::ShellDevice { answer: None })) => continue,
                Ok(Ok(Reply::ShellDevice { answer: Some(answer) })) => return Ok(Some(answer)),
                Ok(Ok(reply)) => format!("the plugin answered with {reply:?}"),
                Ok(Err(PluginError::Ended { message })) => message,
                Ok(Err(error)) => return Ok(Some(ShellDevice::Refuse { refuse: format!("{name}: {error}") })),
                Err(_) => "no answer in time".to_owned(),
            };
            tracing::warn!(
                event = "shell_device.missing",
                plugin = self.0.plugin_id(plugin),
                %conversation,
                reason,
                "a plugin did not say where a shell call runs, which refuses it"
            );
            return Ok(Some(ShellDevice::Refuse {
                refuse: format!("{name}: the program did not say where this device is"),
            }));
        }
        Ok(None)
    }

    /// A change to this plugin can affect what an open conversation
    /// offers, even when the plugin itself has no page.
    pub fn contributes_offers(&self, plugin: &str) -> bool {
        self.0.registry().declared_plugin(plugin).is_some_and(|(_, registered)| registered.offers_subagents())
    }

    /// The subagents the plugins that give them have for `conversation`: the
    /// first offer in the order of the plugins; none when no plugin makes one.
    ///
    /// A plugin is asked while the user has it on, in the version the
    /// conversation names, and whatever commands the conversation's list names,
    /// as before a command: an offer also says what an agent may not start.
    /// One that fails, or an answer that takes the plugins longer than
    /// [`DECISION_LIMIT`] in all, fails the question, as does a version that no
    /// program declares, so that no agent starts a subagent the program would
    /// not have given.
    pub async fn subagents(&self, conversation: &ConversationId) -> Result<Option<SubagentOffer>, String> {
        let registry = self.0.registry();
        if !registry.plugins.iter().any(Registered::offers_subagents) {
            return Ok(None);
        }
        let deadline = tokio::time::Instant::now() + DECISION_LIMIT;
        let versions = self.0.versions_of(conversation).await.map_err(|error| error.to_string())?;
        let enabled = self.enabled(&registry).await.map_err(|error| error.to_string())?;
        for (index, registered) in registry.plugins.iter().enumerate() {
            if !enabled[index] || !registered.offers_subagents() {
                continue;
            }
            let id = registered.id().as_str();
            let version = versions.get(id).map(String::as_str);
            match (registered.chosen(version), version) {
                (Some(chosen), _) if chosen.factory.manifest().subagents => {}
                (None, Some(version)) => {
                    return Err(format!("No program declared the plugin \"{id}\" in the version \"{version}\""));
                }
                _ => continue,
            }
            let request = Request::Subagents {
                user: self.0.user.clone(),
                conversation: conversation.clone(),
            };
            let reply = tokio::select! {
                biased;
                () = tokio::time::sleep_until(deadline) => return Err(format!("the plugin \"{id}\" did not answer in time")),
                reply = self.0.request(index, request, Some(conversation.clone()), None, CancellationToken::new()) => reply,
            };
            match reply.map_err(|error| error.to_string())? {
                Reply::Subagents { offer: Some(offer) } => return Ok(Some(offer)),
                Reply::Subagents { offer: None } => {}
                reply => return Err(format!("the plugin \"{id}\" answered with {reply:?}")),
            }
        }
        Ok(None)
    }

    /// Asks the context source `plugin` for a node's new context block.
    ///
    /// While the user has `plugin` off, or the conversation's list
    /// `commands` names no command of it, emits nothing on a fresh window
    /// and emits one retirement notice if the current window previously
    /// received live context from this plugin.
    pub async fn context(
        &self,
        plugin: &PluginId,
        commands: Option<&CommandList>,
        asked: ContextAsk,
        cancel: CancellationToken,
    ) -> Result<Option<PluginBlock>, PluginError> {
        let registry = self.0.registry();
        let Some((index, registered)) = registry.declared_plugin(plugin.as_str()) else {
            return Ok(None);
        };
        // The conversation asks the version it names, while that one is a
        // context source.
        let versions = self.0.versions_of(&asked.conversation).await.map_err(PluginError::failed)?;
        let version = versions.get(plugin.as_str()).map(String::as_str);
        let Some(manifest) = registered.chosen(version).map(|chosen| chosen.factory.manifest()) else {
            return Ok(None);
        };
        let Some(kind) = manifest.context else {
            return Ok(None);
        };
        // The list names no `shell` call, so a plugin that says where one
        // runs tells the agent of its devices whatever the list names.
        let commands = commands.filter(|_| !manifest.shell_device);
        let enabled = Self::reached(&registry, self.enabled(&registry).await.map_err(PluginError::failed)?, commands, &versions);
        if !enabled[index] {
            let retired = format!(
                "The \"{}\" plugin is now disabled; its earlier context above no longer applies.",
                registered.id().as_str()
            );
            let had_live = asked.seen.last().is_some_and(|last| last != &retired);
            return Ok(had_live.then_some(PluginBlock { text: retired, kind, facts: None }));
        }
        let request = Request::Context {
            user: self.0.user.clone(),
            conversation: asked.conversation.clone(),
            agent: asked.agent,
            side: asked.side,
            cwd: asked.cwd,
            paths: asked.paths,
            turn: asked.turn,
            turn_started_at: asked.turn_started_at,
            turn_budget_seconds: asked.turn_budget_seconds,
            thinking_effort: asked.thinking_effort,
            seen: asked.seen,
            facts: asked.facts,
            project: asked.found.project,
            working_directory: asked.found.working_directory,
            home: asked.found.home,
        };
        let reply = self
            .0
            .request(index, request, Some(asked.conversation), None, cancel)
            .await?;
        match reply {
            Reply::Context { text, facts } => Ok(text.map(|text| PluginBlock { text, kind, facts })),
            reply => Err(PluginError::failed(format!(
                "the plugin answered a context request with {reply:?}"
            ))),
        }
    }

    /// The searches `plugin` does for a conversation now: those it declares,
    /// while the user has it on and the conversation's list `commands` names a
    /// command of it, and its home search only while the value its manifest
    /// names turns it on for the user.
    pub async fn searches(&self, plugin: &PluginId, commands: Option<&CommandList>) -> Result<Searches, StoreError> {
        let registry = self.0.registry();
        let Some((index, registered)) = registry.plugin(plugin.as_str()) else {
            return Ok(Searches::default());
        };
        let manifest = registered.factory.manifest();
        if !manifest.project_search && !manifest.working_directory_search && manifest.home_search.is_none() {
            return Ok(Searches::default());
        }
        let current = BTreeMap::new();
        if !Self::reached(&registry, self.enabled(&registry).await?, commands, &current)[index] {
            return Ok(Searches::default());
        }
        let home = match &manifest.home_search {
            Some(key) => self
                .0
                .store
                .value(registered.id().as_str().to_owned(), key.clone())
                .await?
                .is_some_and(|stored| stored.document == Value::Bool(true)),
            None => false,
        };
        Ok(Searches {
            project: manifest.project_search,
            working_directory: manifest.working_directory_search,
            home,
        })
    }

    /// The plugins the user has on that search the working directories and
    /// have a state of a conversation, which may show what they find.
    pub async fn shown_searches(&self) -> Vec<PluginId> {
        let registry = self.0.registry();
        let Ok(enabled) = self.enabled(&registry).await else {
            return Vec::new();
        };
        registry
            .present()
            .filter(|(index, registered)| {
                enabled[*index]
                    && registered.factory.manifest().working_directory_search
                    && registered.state(Scope::Conversation).is_some()
            })
            .map(|(_, registered)| registered.id().clone())
            .collect()
    }

    /// Asks `plugin`, which declares a project search, to search
    /// `directory`, the conversation's project directory on the primary device
    /// of `device`, which its reads are bound to: what it found and what
    /// tells of a change to it; none while the user has it off.
    pub async fn project_search(
        &self,
        plugin: &PluginId,
        conversation: &ConversationId,
        device: &DeviceId,
        directory: String,
        paths: jush_device_paths::DevicePaths,
        cancel: CancellationToken,
    ) -> Result<Option<(Value, Vec<WatchSubject>)>, PluginError> {
        let request = Request::ProjectSearch {
            user: self.0.user.clone(),
            conversation: conversation.clone(),
            directory,
            paths,
        };
        self.search(plugin, conversation, device, request, cancel).await
    }

    /// Asks `plugin`, which declares a working directory search, to search
    /// `directory`, one an agent of the conversation works in on `device`, as
    /// [`Self::project_search`] asks of a project's directory.
    pub async fn working_directory_search(
        &self,
        plugin: &PluginId,
        conversation: &ConversationId,
        device: &DeviceId,
        directory: String,
        project_directory: Option<String>,
        paths: jush_device_paths::DevicePaths,
        cancel: CancellationToken,
    ) -> Result<Option<(Value, Vec<WatchSubject>)>, PluginError> {
        let request = Request::WorkingDirectorySearch {
            user: self.0.user.clone(),
            conversation: conversation.clone(),
            directory,
            project_directory,
            paths,
        };
        self.search(plugin, conversation, device, request, cancel).await
    }

    /// Asks `plugin`, which declares a home search, to search `directory`,
    /// the home of `device`, the conversation's primary device, as
    /// [`Self::project_search`] asks of a project's directory.
    pub async fn home_search(
        &self,
        plugin: &PluginId,
        conversation: &ConversationId,
        device: &DeviceId,
        directory: String,
        paths: jush_device_paths::DevicePaths,
        cancel: CancellationToken,
    ) -> Result<Option<(Value, Vec<WatchSubject>)>, PluginError> {
        let request = Request::HomeSearch {
            user: self.0.user.clone(),
            conversation: conversation.clone(),
            directory,
            paths,
        };
        self.search(plugin, conversation, device, request, cancel).await
    }

    /// Sends `plugin` the search `request` on `device`; none while the user
    /// has it off.
    async fn search(
        &self,
        plugin: &PluginId,
        conversation: &ConversationId,
        device: &DeviceId,
        request: Request,
        cancel: CancellationToken,
    ) -> Result<Option<(Value, Vec<WatchSubject>)>, PluginError> {
        let registry = self.0.registry();
        let Some((index, _)) = registry.plugin(plugin.as_str()) else {
            return Ok(None);
        };
        let enabled = self.enabled(&registry).await.map_err(PluginError::failed)?;
        if !enabled[index] {
            return Ok(None);
        }
        let reply = self
            .0
            .request_on(index, request, Some(conversation.clone()), Some(device.clone()), None, cancel)
            .await?;
        match reply {
            Reply::Search { found, watch } => Ok(Some((found, watch))),
            reply => Err(PluginError::failed(format!(
                "the plugin answered a search with {reply:?}"
            ))),
        }
    }

    /// Every plugin's device directories for the user, which device access
    /// installs on each device in the background: a plugin the user has off
    /// has none, so a device loses its directories at its next installation.
    pub async fn directories(&self) -> Result<Vec<(PluginId, Vec<DeviceDirectory>)>, StoreError> {
        let registry = self.0.registry();
        let enabled = self.enabled(&registry).await?;
        let mut directories = self.0.directories().await?;
        Ok(registry
            .plugins
            .iter()
            .zip(enabled)
            .map(|(registered, enabled)| {
                let set = match directories.remove(registered.id().as_str()) {
                    Some(set) if enabled => set,
                    _ => Vec::new(),
                };
                (registered.id().clone(), set)
            })
            .collect())
    }

    /// What is cancelled when the user next turns a plugin on or off. Taken
    /// before the user's streams are read, it tells that what was read is
    /// out of date, such as a direct channel's introduction.
    pub fn next_switch(&self) -> CancellationToken {
        self.0.switched.borrow().clone()
    }

    /// What ends the user stream `name` once its plugin is turned off; none
    /// while the user has its plugin off, when the stream does not exist.
    pub async fn stream_end(&self, name: &str) -> Result<Option<CancellationToken>, StoreError> {
        let registry = self.0.registry();
        let Some(index) = registry.stream_owner(name) else {
            return Ok(None);
        };
        let enabled = self.enabled(&registry).await?;
        Ok(self.0.live(&registry, index, None, &enabled).map(|live| live.ended))
    }

    /// The user state of each plugin the user has on that declares one, by
    /// id, for the product state.
    pub async fn page_states(&self) -> Result<BTreeMap<String, Value>, PluginError> {
        let registry = self.0.registry();
        let enabled = self.enabled(&registry).await.map_err(PluginError::failed)?;
        let mut states = BTreeMap::new();
        for (index, registered) in registry.present() {
            if enabled[index] && registered.state(Scope::User).is_some() {
                // One plugin after another: the product state's read waits for them all.
                let started = std::time::Instant::now();
                let state = self.state_of(index, None, CancellationToken::new()).await?;
                tracing::info!(
                    event = "plugin_page_state.read",
                    plugin = registered.id().as_str(),
                    ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                    "a plugin's page state was read"
                );
                states.insert(registered.id().as_str().to_owned(), state);
            }
        }
        Ok(states)
    }

    /// The user state of `plugin`; none for a plugin the user has off or
    /// whose page declares none.
    pub async fn page_state(&self, plugin: &str) -> Result<Option<Value>, PluginError> {
        let registry = self.0.registry();
        let Some((index, registered)) = registry.plugin(plugin) else {
            return Ok(None);
        };
        let enabled = self.enabled(&registry).await.map_err(PluginError::failed)?;
        if !enabled[index] || registered.state(Scope::User).is_none() {
            return Ok(None);
        }
        self.state_of(index, None, CancellationToken::new())
            .await
            .map(Some)
    }

    /// The conversation state of `plugin` for `conversation`, with the
    /// revision it was read at: read after the revision, so a change made
    /// while it is read raises the revision past it.
    pub async fn conversation_state(
        &self,
        plugin: &str,
        conversation: ConversationId,
        cancel: CancellationToken,
    ) -> Result<PluginStateAnswer, PageCallError> {
        let registry = self.0.registry();
        let Some((index, registered)) = registry.plugin(plugin) else {
            return Err(PageCallError::UnknownPlugin(plugin.to_owned()));
        };
        if registered.state(Scope::Conversation).is_none() {
            return Err(PageCallError::UnknownPlugin(plugin.to_owned()));
        }
        let enabled = self.enabled(&registry).await.map_err(PluginError::failed)?;
        if !enabled[index] {
            return Err(PageCallError::Disabled(plugin.to_owned()));
        }
        let revision = self.0.revision(index, &conversation);
        let state = self.state_of(index, Some(conversation), cancel).await?;
        Ok(PluginStateAnswer { revision, state })
    }

    /// The revision of each plugin's conversation state for `conversation`,
    /// for the conversation's summary: every plugin that declares one, so
    /// turning a plugin on changes no summary.
    pub fn plugin_revisions(&self, conversation: &ConversationId) -> Vec<PluginRevision> {
        self.0
            .registry()
            .present()
            .filter(|(_, registered)| registered.state(Scope::Conversation).is_some())
            .map(|(index, registered)| PluginRevision {
                plugin: registered.id().as_str().to_owned(),
                revision: self.0.revision(index, conversation),
            })
            .collect()
    }

    /// The command package `package` said `message` about `conversation`
    /// from a resident on one of its devices: each plugin that binds it and
    /// that the user has on receives it, in the order the messages came
    /// (`crates/plugin-interface/src/request.rs`).
    pub async fn package_message(
        &self,
        package: &str,
        conversation: &ConversationId,
        device: &DeviceId,
        message: serde_json::Value,
    ) {
        for plugin in self.receivers(package).await {
            let request = Request::PackageMessage {
                user: self.0.user.clone(),
                conversation: conversation.clone(),
                device: device.clone(),
                message: message.clone(),
            };
            self.0.spawn_request(plugin, request, conversation.clone());
        }
    }

    /// What `lost` names was kept on a device of each of `conversations` and
    /// ended without its package saying so.
    ///
    /// Each plugin that binds such a package, that the user has on and that has
    /// work tabs in one of the conversations, receives `package_lost` for it
    /// (`crates/command-protocol/src/messages.rs`). A plugin that shows nothing
    /// of a conversation has nothing to correct.
    pub async fn package_lost(&self, device: &DeviceId, lost: Lost<'_>, conversations: &[ConversationId]) {
        let plugins = match lost {
            Lost::Package(package) => self.receivers(package).await,
            Lost::Every => self.receivers_of(|registered| !registered.packages.is_empty()).await,
        };
        if plugins.is_empty() {
            return;
        }
        let registry = self.0.registry();
        for conversation in conversations {
            let work = match self.0.store.work(conversation.clone()).await {
                Ok(work) => work,
                Err(error) => {
                    // The plugin then shows the lost state until its
                    // package next says something about the conversation.
                    tracing::warn!(event = "package_tabs.read_failed", %conversation, error = &error as &dyn std::error::Error, "a lost package's work could not be read");
                    continue;
                }
            };
            for &plugin in &plugins {
                let registered = &registry.plugins[plugin];
                if !work.tabs.iter().any(|tab| registered.owns_kind(&tab.kind)) {
                    continue;
                }
                let request = Request::PackageLost {
                    user: self.0.user.clone(),
                    conversation: conversation.clone(),
                    device: device.clone(),
                };
                self.0.spawn_request(plugin, request, conversation.clone());
            }
        }
    }

    /// The user deleted `conversation`: each plugin that keeps something of
    /// a conversation, on or off, is told (`Request::ConversationDeleted`),
    /// and the answer waits for every one; the first that failed is the
    /// answer's failure, which the deletion keeps pending for.
    pub async fn conversation_deleted(&self, conversation: &ConversationId) -> Result<(), PluginError> {
        let requests = self.keepers().into_iter().map(|plugin| {
            let request = Request::ConversationDeleted {
                user: self.0.user.clone(),
                conversation: conversation.clone(),
            };
            self.0.request(plugin, request, Some(conversation.clone()), None, CancellationToken::new())
        });
        for reply in futures_util::future::join_all(requests).await {
            reply?;
        }
        Ok(())
    }

    /// What `plugin`'s searches answer changed for `conversations`, which its
    /// state of each may show.
    pub fn search_changed<'a>(&self, plugin: &PluginId, conversations: impl IntoIterator<Item = &'a ConversationId>) {
        let registry = self.0.registry();
        if let Some((index, registered)) = registry.plugin(plugin.as_str())
            && registered.state(Scope::Conversation).is_some()
        {
            for conversation in conversations {
                self.0.changed(index, Some(conversation));
            }
        }
    }

    /// `conversation` was created, by an agent of `started_by` if one did:
    /// each plugin that keeps something of a conversation, on or off, is told
    /// with what `options` says to it (`Request::ConversationCreated`), and
    /// the answer waits for every one.
    pub async fn conversation_created(
        &self,
        conversation: &ConversationId,
        mut options: BTreeMap<String, Value>,
        started_by: Option<&ConversationId>,
    ) -> Result<(), PluginError> {
        let requests: Vec<_> = self
            .keepers()
            .into_iter()
            .map(|plugin| {
                let request = Request::ConversationCreated {
                    user: self.0.user.clone(),
                    conversation: conversation.clone(),
                    options: options.remove(&self.0.plugin_id(plugin)),
                    started_by: started_by.cloned(),
                };
                self.0.request(plugin, request, Some(conversation.clone()), None, CancellationToken::new())
            })
            .collect();
        for reply in futures_util::future::join_all(requests).await {
            reply?;
        }
        Ok(())
    }

    /// Whether `options`, a creation's for the plugins, name only plugins
    /// that keep something of a conversation; the first that does not
    /// otherwise.
    pub fn check_options(&self, options: &BTreeMap<String, Value>) -> Result<(), String> {
        let registry = self.0.registry();
        let keeps = |plugin: &str| registry.plugin(plugin).is_some_and(|(_, registered)| registered.factory.manifest().conversations);
        match options.keys().find(|plugin| !keeps(plugin)) {
            Some(plugin) => Err(plugin.clone()),
            None => Ok(()),
        }
    }

    /// `conversation` works in `to`'s directory on its device from now on,
    /// after `from`'s: each plugin that keeps something of a conversation, on
    /// or off, is told (`Request::ConversationMoved`), and the answer waits
    /// for every one, [`TOLD_LIMIT`] at most. A failure is logged: the move
    /// stands whatever a plugin answers.
    pub async fn conversation_moved(&self, conversation: &ConversationId, from: Option<(&DeviceId, &str)>, to: (Option<&DeviceId>, &str)) {
        let requests = self.keepers().into_iter().map(|plugin| {
            let request = Request::ConversationMoved {
                user: self.0.user.clone(),
                conversation: conversation.clone(),
                device: to.0.cloned(),
                directory: to.1.to_owned(),
                from_device: from.map(|(device, _)| device.clone()),
                from_directory: from.map(|(_, directory)| directory.to_owned()),
            };
            async move {
                let told = self.0.request(plugin, request, Some(conversation.clone()), None, CancellationToken::new());
                let error: Option<String> = match tokio::time::timeout(TOLD_LIMIT, told).await {
                    Ok(Ok(_)) => None,
                    Ok(Err(error)) => Some(error.to_string()),
                    Err(_) => Some("no answer in time".to_owned()),
                };
                if let Some(error) = error {
                    tracing::warn!(
                        event = "plugin_moved.failed",
                        plugin = self.0.plugin_id(plugin),
                        %conversation,
                        error,
                        "a plugin did not take that a conversation works in another directory"
                    );
                }
            }
        });
        futures_util::future::join_all(requests).await;
    }

    /// What the plugin `plugin` answers whoever runs the core's message
    /// `message` (`Request::Starter`); [`PluginError::Ended`] for a plugin
    /// the program does not have or the user has off.
    pub async fn starter_message(&self, plugin: &str, message: Value) -> Result<Value, PluginError> {
        let registry = self.0.registry();
        let Some((index, _)) = registry.plugin(plugin) else {
            return Err(PluginError::Ended { message: format!("No program declared the plugin \"{plugin}\"") });
        };
        let request = Request::Starter { user: self.0.user.clone(), message };
        match self.0.request(index, request, None, None, CancellationToken::new()).await? {
            Reply::Result { result } => Ok(result),
            reply => Err(PluginError::failed(format!("the plugin answered a starter's message with {reply:?}"))),
        }
    }

    /// The user forked `from` into `conversation`: each plugin that keeps
    /// something of a conversation, on or off, is told
    /// (`Request::ConversationForked`), and the answer waits for every one.
    pub async fn conversation_forked(&self, from: &ConversationId, conversation: &ConversationId) -> Result<(), PluginError> {
        let requests = self.keepers().into_iter().map(|plugin| {
            let request = Request::ConversationForked {
                user: self.0.user.clone(),
                conversation: conversation.clone(),
                from: from.clone(),
            };
            self.0.request(plugin, request, Some(conversation.clone()), None, CancellationToken::new())
        });
        for reply in futures_util::future::join_all(requests).await {
            reply?;
        }
        Ok(())
    }

    /// The facts of the reply blocks `ids` of `tag`, by id, null for one the
    /// user does not have, as the plugin whose page draws the tag answers
    /// them, on or off (`Request::ReplyBlocks`); none for a tag no plugin
    /// draws.
    pub async fn reply_block_facts(
        &self,
        tag: &str,
        ids: Vec<String>,
    ) -> Result<Option<Map<String, Value>>, PluginError> {
        let Some((plugin, _)) = self.reply_block(tag) else {
            return Ok(None);
        };
        let request = Request::ReplyBlocks { user: self.0.user.clone(), tag: tag.to_owned(), ids: ids.clone() };
        match self.0.request(plugin, request, None, None, CancellationToken::new()).await? {
            Reply::ReplyBlocks { mut facts } => {
                for id in ids {
                    facts.entry(id).or_insert(Value::Null);
                }
                Ok(Some(facts))
            }
            reply => Err(PluginError::failed(format!("the plugin answered its reply blocks with {reply:?}"))),
        }
    }

    /// Whether the plugin whose page draws reply blocks of `tag` is on; false
    /// for a tag no plugin draws.
    pub async fn reply_block_on(&self, tag: &str) -> Result<bool, PluginError> {
        let Some((plugin, _)) = self.reply_block(tag) else {
            return Ok(false);
        };
        let enabled = self.enabled(&self.0.registry()).await.map_err(PluginError::failed)?;
        Ok(enabled[plugin])
    }

    /// The HTML document of `plugin`'s reply block `id` of `tag`, while the
    /// plugin is on (`Request::ReplyBlockDocument`), for a program's page of
    /// `conversation` when named; none for a block the user, or that
    /// conversation, does not have.
    pub async fn reply_block_document(
        &self,
        plugin: &str,
        tag: &str,
        id: String,
        conversation: Option<ConversationId>,
        cancel: CancellationToken,
    ) -> Result<Option<String>, PageCallError> {
        let Some((index, block)) = self.reply_block(tag) else {
            return Ok(None);
        };
        if !block.document || self.0.plugin_id(index) != plugin {
            return Ok(None);
        }
        let enabled = self.enabled(&self.0.registry()).await.map_err(PluginError::failed)?;
        if !enabled[index] {
            return Err(PageCallError::Disabled(plugin.to_owned()));
        }
        let request = Request::ReplyBlockDocument { user: self.0.user.clone(), tag: tag.to_owned(), id, conversation };
        match self.0.request(index, request, None, None, cancel).await? {
            Reply::ReplyBlockDocument { document } => Ok(document),
            reply => Err(PluginError::failed(format!("the plugin answered a block's document with {reply:?}")).into()),
        }
    }

    /// The block of `plugin`'s `tag` that a Markdown document's fenced block
    /// `jush-<tag>` holding `source` draws as (`Request::SourceBlock`); none
    /// for a tag whose block takes no source, a plugin that is off, or a
    /// source the plugin cannot draw: the document shows its code.
    pub async fn source_block(
        &self,
        plugin: &str,
        tag: &str,
        source: String,
        cancel: CancellationToken,
    ) -> Result<Option<SourceBlock>, PageCallError> {
        let Some(index) = self.source_plugin(plugin, tag).await? else {
            return Ok(None);
        };
        let request = Request::SourceBlock { user: self.0.user.clone(), tag: tag.to_owned(), source };
        match self.0.request(index, request, None, None, cancel).await? {
            Reply::SourceBlock { block } => Ok(block),
            reply => Err(PluginError::failed(format!("the plugin answered a source's block with {reply:?}")).into()),
        }
    }

    /// Whether `plugin` draws the blocks of `tag` from their sources now:
    /// whether a document's block it drew before still draws, its document
    /// served, rather than showing its code.
    pub async fn draws_source_blocks(&self, plugin: &str, tag: &str) -> Result<bool, PageCallError> {
        Ok(self.source_plugin(plugin, tag).await?.is_some())
    }

    /// `plugin`'s index while it draws the blocks of `tag` from their sources:
    /// its block of `tag` takes a source, and the user has it on.
    async fn source_plugin(&self, plugin: &str, tag: &str) -> Result<Option<usize>, PageCallError> {
        let Some((index, block)) = self.reply_block(tag) else {
            return Ok(None);
        };
        if !block.source || self.0.plugin_id(index) != plugin {
            return Ok(None);
        }
        let enabled = self.enabled(&self.0.registry()).await.map_err(PluginError::failed)?;
        Ok(enabled[index].then_some(index))
    }

    /// The plugin whose page draws reply blocks of `tag`, by its index, and
    /// the block as its manifest declares it.
    fn reply_block(&self, tag: &str) -> Option<(usize, ReplyBlock)> {
        self.0.registry().present().find_map(|(index, registered)| {
            let block = registered.page.as_ref()?.blocks.iter().find(|block| block.tag == tag)?;
            Some((index, block.clone()))
        })
    }

    /// The plugins that keep something of a conversation, by their indices.
    fn keepers(&self) -> Vec<usize> {
        self.0
            .registry()
            .plugins
            .iter()
            .enumerate()
            .filter(|(_, registered)| registered.hears_of_conversations() && registered.factory.manifest().conversations)
            .map(|(index, _)| index)
            .collect()
    }

    /// The plugins that bind `package` and that the user has on.
    async fn receivers(&self, package: &str) -> Vec<usize> {
        // A plugin's packages are its current declaration's.
        self.receivers_of(|registered| registered.current && registered.packages.contains(package)).await
    }

    /// The plugins `bound` takes that the user has on, by their indices, of
    /// those declared in some version.
    async fn receivers_of(&self, bound: impl Fn(&Registered) -> bool) -> Vec<usize> {
        let registry = self.0.registry();
        let enabled = match self.enabled(&registry).await {
            Ok(enabled) => enabled,
            Err(error) => {
                tracing::warn!(event = "package_message.receivers_failed", %error, "the plugins a package message is for could not be read");
                return Vec::new();
            }
        };
        registry
            .plugins
            .iter()
            .enumerate()
            .filter(|(index, registered)| enabled[*index] && bound(registered))
            .map(|(index, _)| index)
            .collect()
    }

    /// The conversation's work.
    pub async fn work(&self, conversation: ConversationId) -> Result<Work, StoreError> {
        self.0.store.work(conversation).await
    }

    /// The held conversation states of the plugins the user has on whose
    /// conversation state is held, each as its plugin holds it now: a plugin
    /// that has none, or fails, adds nothing, and the page reads that state
    /// itself. The page has the work's tabs from the conversation's entry
    /// already.
    pub async fn held_states(
        &self,
        conversation: ConversationId,
        cancel: CancellationToken,
    ) -> Result<Vec<HeldState>, StoreError> {
        let registry = self.0.registry();
        let enabled = self.enabled(&registry).await?;
        let mut states = Vec::new();
        for (index, registered) in registry.present() {
            let held = registered.state(Scope::Conversation).is_some_and(|state| state.held);
            if !enabled[index] || !held {
                continue;
            }
            // Read after the revision, as `conversation_state` does.
            let revision = self.0.revision(index, &conversation);
            let request = Request::PageState {
                user: self.0.user.clone(),
                conversation: Some(conversation.clone()),
                held: true,
            };
            let reply = self
                .0
                .request(index, request, Some(conversation.clone()), None, cancel.clone())
                .await;
            if let Ok(Reply::State { state }) = reply {
                states.push(HeldState {
                    plugin: registered.id().as_str().to_owned(),
                    revision,
                    state,
                });
            }
        }
        Ok(states)
    }

    /// A page's changes of the conversation's work, all or none: each tab
    /// they create is of a kind a plugin the user has on declares.
    ///
    /// Answers the work's revision once the changes are in it and whether they
    /// changed it, and tells the kind's plugin of each tab the user created or
    /// removed.
    pub async fn change_work(
        &self,
        conversation: ConversationId,
        changes: Vec<WorkChange>,
    ) -> Result<(u64, bool), WorkError> {
        let registry = self.0.registry();
        let enabled = self.enabled(&registry).await?;
        for change in &changes {
            if let WorkChange::Create(create) = change {
                let owned = registry
                    .kind_owner(&create.kind)
                    .is_some_and(|owner| enabled[owner]);
                if !owned {
                    return Err(WorkError::UnknownKind(create.kind.clone()));
                }
            }
        }
        let (revision, effects) = self.0.apply_work(&conversation, changes).await?;
        let changed = !effects.is_empty();
        for effect in effects {
            self.0.tell_owner(conversation.clone(), effect, &enabled);
        }
        Ok((revision, changed))
    }

    /// The vendor sent the browser back to `plugin`'s OAuth callback: a sign-in this user started,
    /// of a plugin the user has on, is completed; answers the vendor's name.
    pub async fn oauth_callback(
        &self,
        plugin: &str,
        callback: Callback,
        cancel: CancellationToken,
    ) -> Result<String, CallbackError> {
        let unknown = || CallbackError::UnknownPlugin(plugin.to_owned());
        let registry = self.0.registry();
        let Some((index, _)) = registry.plugin(plugin) else {
            return Err(unknown());
        };
        if !self.enabled(&registry).await?[index] {
            return Err(unknown());
        }
        self.0.oauth_callback(index, callback, &cancel).await
    }

    async fn state_of(
        &self,
        plugin: usize,
        conversation: Option<ConversationId>,
        cancel: CancellationToken,
    ) -> Result<Value, PluginError> {
        let request = Request::PageState {
            user: self.0.user.clone(),
            conversation: conversation.clone(),
            held: false,
        };
        let reply = self
            .0
            .request(plugin, request, conversation, None, cancel)
            .await?;
        match reply {
            Reply::State { state } => Ok(state),
            reply => Err(PluginError::failed(format!(
                "the plugin answered its page state with {reply:?}"
            ))),
        }
    }

    /// Calls a page method: the plugin has it for the call's scope, and
    /// its parameters fit its schema.
    pub async fn page_call(
        &self,
        call: PageCall,
        cancel: CancellationToken,
    ) -> Result<Value, PageCallError> {
        let registry = self.0.registry();
        let Some((index, registered)) = registry.plugin(&call.plugin) else {
            return Err(PageCallError::UnknownPlugin(call.plugin));
        };
        let enabled = self.enabled(&registry).await.map_err(PluginError::failed)?;
        if !enabled[index] {
            return Err(PageCallError::Disabled(call.plugin));
        }
        let scope = match call.conversation {
            Some(_) => Scope::Conversation,
            None => Scope::User,
        };
        let method = registered.page.as_ref().and_then(|page| {
            page.methods
                .iter()
                .find(|method| method.name == call.method && method.scope == scope)
        });
        let Some(method) = method else {
            return Err(PageCallError::UnknownMethod {
                plugin: call.plugin,
                method: call.method,
            });
        };
        if method.proved_lately && !call.proved_lately {
            return Err(PageCallError::NotProvedLately {
                plugin: call.plugin,
                method: call.method,
            });
        }
        method
            .params
            .check(&call.params)
            .map_err(PageCallError::InvalidParams)?;
        let Value::Object(params) = call.params else {
            return Err(PageCallError::InvalidParams(
                "the parameters are not an object".into(),
            ));
        };
        let request = Request::PageCall {
            user: self.0.user.clone(),
            method: call.method,
            params,
            conversation: call.conversation.clone(),
            device: call.device,
        };
        let reply = self
            .0
            .request(index, request, call.conversation, None, cancel)
            .await?;
        match reply {
            Reply::Result { result } => Ok(result),
            reply => Err(PluginError::failed(format!(
                "the plugin answered a page call with {reply:?}"
            ))
            .into()),
        }
    }
}

/// How long the plugins that decide on commands have to answer about one in
/// all, for a program that restarts to come back included. A plugin's own
/// command waits as long for its program. Without a limit, a program that
/// hangs would hang every command of every agent.
const DECISION_LIMIT: Duration = Duration::from_secs(10);

/// How long a conversation's pages wait to hear of its move for the plugins
/// to take it: a program's plugin that is away must not hold them longer.
const TOLD_LIMIT: Duration = Duration::from_secs(10);

/// A command an agent is about to run, as the plugins that decide on
/// commands are asked about it.
pub struct CommandAsk {
    pub conversation: ConversationId,
    pub agent: CallingAgent,
    /// The command's path, such as `jush browser open`.
    pub command: String,
    /// Its arguments, valid against its input.
    pub args: Map<String, Value>,
    /// The labels and the assignment of the work it is part of.
    pub attribution: Attribution,
}

/// What is about to start in a conversation, as the plugins that decide on
/// it are asked.
pub struct RunAsk {
    pub conversation: ConversationId,
    pub action: RunAction,
    /// The subagent the message is for; none for the main agent.
    pub agent: Option<NodeId>,
    pub message: Option<RunMessage>,
    /// The labels and the assignment the message was given.
    pub attribution: Attribution,
}

/// What a node gives a context source before a provider request.
pub struct ContextAsk {
    pub conversation: ConversationId,
    /// The agent, the main one for a side question.
    pub agent: CallingAgent,
    /// Whether a side question asks.
    pub side: bool,
    /// The node's working directory.
    pub cwd: String,
    /// How the node's device writes its paths.
    pub paths: jush_device_paths::DevicePaths,
    /// The node's current input turn, and when it started.
    pub turn: TurnId,
    pub turn_started_at: Timestamp,
    /// The time the model's catalog gives a turn.
    pub turn_budget_seconds: Option<u32>,
    pub thinking_effort: Option<String>,
    /// The text of the source's own blocks the model receives, oldest
    /// first.
    pub seen: Vec<String>,
    /// What the source told the page of the newest of them.
    pub facts: Option<SourceFacts>,
    pub found: Found,
}

/// What a plugin's searches last found for an agent, each none for a plugin
/// that declares no such search or has it off, and before it answered.
#[derive(Debug, Default)]
pub struct Found {
    pub project: Option<Value>,
    pub working_directory: Option<Value>,
    pub home: Option<Value>,
}

/// Which searches a plugin does for a conversation now
/// ([`UserPlugins::searches`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Searches {
    pub project: bool,
    pub working_directory: bool,
    pub home: bool,
}

/// A context block a plugin gave for an agent's next request.
#[derive(Debug, Clone, PartialEq)]
pub struct PluginBlock {
    pub text: String,
    /// How a request sends it, as the plugin's manifest says.
    pub kind: ContextBlockKind,
    pub facts: Option<SourceFacts>,
}

/// One request's port: the call's rpc port for a command, the user's
/// values and pages, and the product's operations for the request's
/// conversation.
struct RequestPort {
    shared: Rc<Shared>,
    plugin: usize,
    conversation: Option<ConversationId>,
    rpc: Option<RpcPort>,
    cancel: CancellationToken,
    /// Whether it asks for a conversation's subagents, which a refresh of the
    /// agents' commands waits for.
    offers: bool,
    /// Where its reads of files go.
    read_on: ReadOn,
    /// The device the request is of, which its package calls, report and
    /// mirrored tabs are on unless the plugin names another; none for the
    /// conversation's primary device.
    device: Option<DeviceId>,
    /// The job that called the command, for a command an agent's job
    /// called.
    caller: Option<JobCaller>,
    /// The command the request runs, which a script on a device takes its
    /// pipes from; none for another request.
    invocation: Option<Box<RpcInvocation>>,
    /// The id of the request's call, and whether the runner sent it again.
    call: (String, bool),
    /// How many media requests it made.
    media_asked: std::cell::Cell<u32>,
    /// The request's video's job, from its ask to its video; dropped with
    /// the request.
    video: RefCell<Option<VideoJob>>,
    /// Whether its call said it waits for the user and did not say it no
    /// longer does.
    waits: std::cell::Cell<bool>,
}

/// Ends the wait for the user a request's call said, as the request ends,
/// however it ends: a plugin need not say that it no longer waits.
struct WaitEnd(Rc<RequestPort>);

impl Drop for WaitEnd {
    fn drop(&mut self) {
        let port = &self.0;
        if !port.waits.replace(false) {
            return;
        }
        let Some(conversation) = port.conversation.clone() else {
            return;
        };
        let plugin = port.shared.plugin_id(port.plugin);
        let call = port.call.0.clone();
        let product = port.shared.product.clone();
        port.shared.product.spawn(Box::pin(async move {
            if let Err(error) = product.wait_for_user(&plugin, &conversation, &call, None).await {
                tracing::warn!(event = "plugin_wait.end_failed", %plugin, %conversation, %error, "a plugin's wait for the user did not end with its request");
            }
        }));
    }
}

impl RequestPort {
    /// The call of the request's next media request.
    fn media_call(&self) -> MediaCall {
        let ordinal = self.media_asked.get();
        self.media_asked.set(ordinal + 1);
        MediaCall { id: self.call.0.clone(), ordinal, resumed: self.call.1, rpc: self.rpc.clone() }
    }

    async fn answer(&self, message: PortMessage) -> Result<PortAnswer, PortFailure> {
        let shared = &self.shared;
        let product = &*shared.product;
        let answer = match message {
            PortMessage::Rpc { request } => {
                let Some(rpc) = &self.rpc else {
                    return Err(PortError::Unexpected {
                        asked: "rpc",
                        answered: "no rpc port: the request is not a command",
                    }
                    .into());
                };
                PortAnswer::Rpc {
                    response: rpc.forward(request).await?,
                }
            }
            PortMessage::ReadValue { key } => {
                let value = shared
                    .store
                    .value(shared.plugin_id(self.plugin), key)
                    .await
                    .map_err(storage)?;
                PortAnswer::Value {
                    value: value.map(stored),
                }
            }
            PortMessage::ListValues => {
                let values = shared
                    .store
                    .values(shared.plugin_id(self.plugin))
                    .await
                    .map_err(storage)?;
                PortAnswer::Values {
                    values: values
                        .into_iter()
                        .map(|(key, value)| (key, stored(value)))
                        .collect(),
                }
            }
            PortMessage::WriteValue {
                key,
                value,
                revision,
                blobs,
            } => {
                let write = ValueWrite {
                    plugin: shared.plugin_id(self.plugin),
                    key,
                    document: value,
                    revision,
                    blobs,
                };
                let written = shared
                    .store
                    .write_value(write)
                    .await
                    .map_err(storage)?;
                match written {
                    Written::Revision(revision) => PortAnswer::Written { revision },
                    Written::Conflict => return Err(PortFailure::Refused(PortRefusal::Conflict)),
                }
            }
            PortMessage::RemoveValue { key, revision } => {
                let removed = shared
                    .store
                    .remove_value(
                        shared.plugin_id(self.plugin),
                        key,
                        revision,
                    )
                    .await
                    .map_err(storage)?;
                match removed {
                    Written::Revision(_) => PortAnswer::Done,
                    Written::Conflict => return Err(PortFailure::Refused(PortRefusal::Conflict)),
                }
            }
            PortMessage::PutBlob { bytes } => PortAnswer::Blob {
                blob: product.put_blob(bytes).await?,
            },
            PortMessage::GetBlob { blob } => PortAnswer::Bytes {
                bytes: product.get_blob(blob).await?,
            },
            PortMessage::SetDirectories { directories } => PortAnswer::Directories {
                paths: shared.set_directories(self.plugin, directories).await?,
            },
            PortMessage::HomeSearchesChanged => {
                product.home_searches_changed(shared.registry().plugins[self.plugin].id());
                PortAnswer::Done
            }
            PortMessage::ReadDeviceFiles { reads, device: None } if self.conversation.is_none() && self.device.is_some() => {
                let device = self.device.as_ref().expect("the guard checked the device");
                PortAnswer::DeviceFiles {
                    files: product.read_paired_files(device, reads, &self.cancel).await?,
                }
            }
            PortMessage::WorkingDirectory => {
                let registry = shared.registry();
                let plugin = registry.plugins[self.plugin].id();
                PortAnswer::Found {
                    found: product.working_directory(plugin, self.conversation()?, &self.cancel).await?,
                }
            }
            PortMessage::ReadDeviceFiles { reads, device } => {
                let named = device.map(ReadOn::Named);
                let on = named.as_ref().unwrap_or(&self.read_on);
                PortAnswer::DeviceFiles {
                    files: product.read_device_files(self.conversation()?, on, reads, &self.cancel).await?,
                }
            }
            PortMessage::AttachFile { path, device } => {
                let conversation = self.conversation()?;
                let place = self.place(device).await?;
                PortAnswer::Attachment {
                    attachment: product
                        .attach_file(conversation, &place, self.caller.as_ref(), &path, &self.cancel)
                        .await?,
                }
            }
            PortMessage::SaveAttachment { id, directory, device } => {
                let conversation = self.conversation()?;
                let place = self.place(device).await?;
                PortAnswer::SavedAttachment {
                    path: product.save_attachment(conversation, &place, &directory, &id, &self.cancel).await?,
                }
            }
            PortMessage::Changed { scope } => {
                let conversation = match scope {
                    Scope::User => None,
                    Scope::Conversation => Some(self.conversation()?),
                };
                shared.changed(self.plugin, conversation);
                PortAnswer::Done
            }
            PortMessage::SubagentsChanged => {
                if self.offers {
                    return Err(PortFailure::Refused(PortRefusal::Conversation {
                        message: "The subagents are being asked for: answer with them as they are now".to_owned(),
                    }));
                }
                product.subagents_changed(self.conversation()?).await;
                PortAnswer::Done
            }
            PortMessage::PackageCall {
                operation,
                args,
                input,
                kind,
                device,
            } => {
                let registry = shared.registry();
                let registered = &registry.plugins[self.plugin];
                if !registered.packages.contains(&operation.package) {
                    return Err(PortError::Unexpected {
                        asked: "package_call",
                        answered: "a package the plugin's commands do not bind",
                    }
                    .into());
                }
                let device = device.or_else(|| self.device.clone());
                let result = match (&self.conversation, &device) {
                    (Some(conversation), device) => {
                        product
                            .package_call(conversation, device.as_ref(), &operation, args, input, kind, &self.cancel)
                            .await?
                    }
                    // A paired device is not woken, so the kind tells nothing.
                    (None, Some(device)) => product.device_call(device, &operation, args, input, &self.cancel).await?,
                    (None, None) => return Err(PortFailure::Refused(PortRefusal::NoConversation)),
                };
                PortAnswer::Called { result }
            }
            PortMessage::ReadReport { device } => {
                let conversation = self.conversation()?;
                let report = match self.device_of(device).await? {
                    Some(device) => shared
                        .store
                        .report(shared.plugin_id(self.plugin), conversation.clone(), device)
                        .await
                        .map_err(storage)?,
                    None => None,
                };
                PortAnswer::Report {
                    report: report.map(|report| StoredReport {
                        revision: report.revision,
                        value: report.value,
                    }),
                }
            }
            PortMessage::ReadDevice { device } => PortAnswer::Device {
                device: self.device_of(device).await?,
            },
            PortMessage::ReadReports => {
                let conversation = self.conversation()?;
                let mut reports = Vec::new();
                for device in shared.product.reached_devices(&conversation).await? {
                    let report = shared
                        .store
                        .report(shared.plugin_id(self.plugin), conversation.clone(), device.clone())
                        .await
                        .map_err(storage)?;
                    if let Some(report) = report {
                        reports.push(DeviceReport {
                            device,
                            report: StoredReport { revision: report.revision, value: report.value },
                        });
                    }
                }
                PortAnswer::Reports { reports }
            }
            PortMessage::WriteReport { device, revision, value } => {
                let device = DeviceId::try_from(device.as_str()).map_err(|error| {
                    PortFailure::Refused(PortRefusal::Operation {
                        stderr: format!("the report names no device: {error}"),
                    })
                })?;
                let conversation = self.conversation()?;
                shared
                    .store
                    .keep_report(
                        shared.plugin_id(self.plugin),
                        conversation.clone(),
                        device.clone(),
                        revision,
                        value,
                    )
                    .await
                    .map_err(storage)?;
                PortAnswer::Done
            }
            PortMessage::Devices => PortAnswer::Devices {
                devices: product.devices().await?,
            },
            PortMessage::DescribeDevice { device } => PortAnswer::DeviceFacts {
                device: product.describe_device(&device).await?,
            },
            PortMessage::DeviceGitHead { device, url } => PortAnswer::GitHead {
                commit: product.device_git_head(&device, &url).await?,
            },
            PortMessage::DeviceGitFetch { device, url, marker } => PortAnswer::GitTree {
                tree: product.device_git_fetch(&device, &url, &marker).await?,
            },
            PortMessage::WorkTabs => {
                let registry = shared.registry();
                let registered = &registry.plugins[self.plugin];
                let mut work = shared
                    .store
                    .work(self.conversation()?.clone())
                    .await
                    .map_err(storage)?;
                work.tabs.retain(|tab| registered.owns_kind(&tab.kind));
                PortAnswer::Work { work }
            }
            PortMessage::CreateWorkTab { tab } => {
                if !shared.registry().plugins[self.plugin].owns_kind(&tab.kind) {
                    return Err(WorkError::UnknownKind(tab.kind).refusal());
                }
                self.work_change(WorkChange::Create(tab)).await?
            }
            PortMessage::UpdateWorkTab { id, data } => {
                self.own_tab(&id).await?;
                self.work_change(WorkChange::Update { id, data }).await?
            }
            PortMessage::RemoveWorkTab { id } => {
                self.own_tab(&id).await?;
                self.work_change(WorkChange::Remove { id }).await?
            }
            PortMessage::MirrorWorkTabs { kind, tabs, device } => {
                let registry = shared.registry();
                let registered = &registry.plugins[self.plugin];
                if let Some(other) = std::iter::once(&kind)
                    .chain(tabs.iter().map(|tab| &tab.kind))
                    .find(|kind| !registered.owns_kind(kind))
                {
                    return Err(WorkError::UnknownKind(other.clone()).refusal());
                }
                let Some(device) = self.device_of(device).await? else {
                    return Err(PortFailure::Refused(PortRefusal::NotRunning));
                };
                let closed = shared
                    .mirror_work(self.conversation()?, kind, device, tabs)
                    .await
                    .map_err(|error| error.refusal())?;
                PortAnswer::Mirrored { closed }
            }
            PortMessage::ReadSecret { name } => PortAnswer::Secret {
                secret: shared.read_secret(self.plugin, name.as_str()).await?,
            },
            PortMessage::WriteSecret {
                name,
                value,
                revision,
            } => PortAnswer::Written {
                revision: shared
                    .write_secret(self.plugin, name.as_str(), &value, revision)
                    .await?,
            },
            PortMessage::RemoveSecret { name, revision } => {
                shared
                    .remove_secret(self.plugin, name.as_str(), revision)
                    .await?;
                PortAnswer::Done
            }
            PortMessage::SendRequest { request } => {
                let registry = shared.registry();
                let id = registry.plugins[self.plugin].id();
                PortAnswer::Response {
                    response: web::send(&product.web_client(), id, request, &self.cancel).await?,
                }
            }
            PortMessage::OauthStart => PortAnswer::AuthorizationUrl {
                url: shared.oauth_start(self.plugin, &self.cancel).await?,
            },
            PortMessage::OauthToken { refused } => PortAnswer::AccessToken {
                token: shared
                    .oauth_token(self.plugin, refused.as_deref(), &self.cancel)
                    .await?,
            },
            PortMessage::OauthStoredToken => PortAnswer::AccessToken {
                token: shared.oauth_stored_token(self.plugin).await?,
            },
            PortMessage::OauthSignOut => {
                shared.oauth_sign_out(self.plugin, &self.cancel).await?;
                PortAnswer::Done
            }
            PortMessage::WaitForUser { title } => {
                let plugin = shared.plugin_id(self.plugin);
                self.waits.set(title.is_some());
                product
                    .wait_for_user(&plugin, self.conversation()?, &self.call.0, title)
                    .await?;
                PortAnswer::Done
            }
            PortMessage::Starter { message } => {
                let plugin = shared.plugin_id(self.plugin);
                PortAnswer::Starter {
                    answer: product.starter(&plugin, message).await?,
                }
            }
            PortMessage::Send { conversation, agent, id, text, delivery, labels, assignment, facts } => {
                let message = PluginMessage {
                    assignment: opened_assignment(assignment, &id),
                    id,
                    text,
                    sent_by: SentBy { plugin: shared.plugin_id(self.plugin), unread: delivery.unread(), facts },
                    labels,
                };
                PortAnswer::Sent {
                    agent: product.send_message(&conversation, agent, delivery, message).await?,
                }
            }
            PortMessage::Turn { conversation, agent, turn } => PortAnswer::Turn {
                turn: product.turn(&conversation, agent, turn).await?,
            },
            PortMessage::Running { conversation } => {
                let (running, last_turn) = product.running(&conversation).await?;
                PortAnswer::Running { running, last_turn }
            }
            PortMessage::Agents { conversation } => PortAnswer::Agents {
                agents: product.agents(&conversation).await?,
            },
            PortMessage::RunCommand { conversation, agent, command, timeout_ms, tail, labels, assignment } => {
                let command = CommandToRun {
                    command,
                    timeout: std::time::Duration::from_millis(timeout_ms),
                    tail,
                    labels,
                    assignment,
                };
                PortAnswer::Ran {
                    run: product.run_command(&conversation, agent, command, &self.cancel).await?,
                }
            }
            PortMessage::RunOn { device, directory, script, stdin } => {
                let (Some(invocation), Some(rpc)) = (&self.invocation, &self.rpc) else {
                    return Err(PortError::Unexpected {
                        asked: "run_on",
                        answered: "no command: only a command's request runs a script",
                    }
                    .into());
                };
                let conversation = self.conversation()?;
                let script = ScriptOn { device, directory, script, stdin };
                PortAnswer::Exit {
                    code: product.run_on(conversation, invocation, rpc, script).await?,
                }
            }
            PortMessage::Move { target, agent } => PortAnswer::Moved {
                directory: product.move_to(self.conversation()?, target, agent, &self.cancel).await?,
            },
            PortMessage::LeaveDevice { device } => {
                product.leave_device(self.conversation()?, device).await?;
                PortAnswer::Done
            }
            PortMessage::WriteScratch { conversation, agent, files } => PortAnswer::Paths {
                paths: product.write_scratch(&conversation, agent, files, &self.cancel).await?,
            },
            PortMessage::Conversation { conversation } => PortAnswer::Conversation {
                conversation: product.conversation_facts(&conversation).await?,
            },
            PortMessage::Transcript { conversation, agent, at } => PortAnswer::Transcript {
                page: Box::new(product.transcript(&conversation, agent, at).await?),
            },
            PortMessage::AskModel { conversation, ask } => PortAnswer::Asked {
                text: product.ask_model(&conversation, ask, &self.cancel).await?,
            },
            PortMessage::Reach { conversation, agent } => PortAnswer::Reach {
                reach: product.reach(&conversation, agent, &self.cancel).await?,
            },
            PortMessage::MediaModels { kind } => PortAnswer::MediaModels {
                listing: product.media_models(kind).await?,
            },
            PortMessage::MakeImage { ask } => {
                let call = self.media_call();
                PortAnswer::Image {
                    image: product
                        .make_image(self.conversation()?, self.caller.as_ref(), &call, ask, &self.cancel)
                        .await?,
                }
            }
            PortMessage::MakeVideo { ask } => {
                if self.video.borrow().is_some() {
                    return Err(Self::job_failure("the call has a video's job already"));
                }
                let call = self.media_call();
                let (asked, job) = product
                    .make_video(self.conversation()?, self.caller.as_ref(), &call, ask, &self.cancel)
                    .await?;
                self.video.replace(Some(job));
                PortAnswer::VideoAsked { asked }
            }
            PortMessage::MakeAudio { ask } => {
                let call = self.media_call();
                PortAnswer::Audio {
                    audio: product
                        .make_audio(self.conversation()?, self.caller.as_ref(), &call, ask, &self.cancel)
                        .await?,
                }
            }
            PortMessage::AudioVoices { model, search } => PortAnswer::AudioVoices {
                voices: product.audio_voices(self.conversation()?, model, search, &self.cancel).await?,
            },
            PortMessage::StartRealtime { device, ask } => {
                let device = self.device_of(device).await?;
                PortAnswer::RealtimeStarted {
                    session: product.start_realtime(device.as_ref(), ask, &self.cancel).await?,
                }
            }
            PortMessage::TellAgent { id, at, subject, content } => {
                let registry = shared.registry();
                let manifest = registry.plugins[self.plugin].factory.manifest();
                let notice = AgentNotice {
                    id: BlockId::try_from(format!("plugin:{}:{id}", manifest.id)).expect("the id is not empty"),
                    at,
                    content,
                    event: AgentMessageEvent::PluginNotice { plugin: manifest.name.clone(), subject },
                };
                product.tell_agent(self.conversation()?, notice).await?;
                PortAnswer::Done
            }
            PortMessage::VideoProgress => {
                // Taken out for the wait, so no borrow is held across it.
                let Some(mut job) = self.video.take() else {
                    return Err(Self::job_failure("the call has no video's job"));
                };
                let step = tokio::select! {
                    step = job.next() => step,
                    () = self.cancel.cancelled() => return Err(PortError::Ended("the call was stopped".into()).into()),
                };
                match step {
                    Some(Ok(step)) => {
                        // The job ends with its video; until then it waits
                        // for the next ask.
                        if !matches!(step, VideoStep::Made { .. }) {
                            self.video.replace(Some(job));
                        }
                        PortAnswer::VideoProgress { step }
                    }
                    Some(Err(failure)) => return Err(failure),
                    None => {
                        return Err(Self::job_failure("the video's job ended"));
                    }
                }
            }
        };
        Ok(answer)
    }

    /// Why a step of a video's job was not answered.
fn job_failure(message: &str) -> PortFailure {
    PortFailure::Refused(PortRefusal::Media { refusal: MediaRefusal::Failed { message: message.into() } })
}

/// Applies a plugin's change of the request's conversation's work.
    async fn work_change(&self, change: WorkChange) -> Result<PortAnswer, PortFailure> {
        let conversation = self.conversation()?;
        let (revision, _) = self
            .shared
            .apply_work(conversation, vec![change])
            .await
            .map_err(|error| error.refusal())?;
        Ok(PortAnswer::WorkRevision { revision })
    }

    /// Refuses a change of a tab of another plugin's kind; a tab the work
    /// no longer has is the change's to answer.
    async fn own_tab(&self, id: &str) -> Result<(), PortFailure> {
        let work = self
            .shared
            .store
            .work(self.conversation()?.clone())
            .await
            .map_err(storage)?;
        let registry = self.shared.registry();
        let registered = &registry.plugins[self.plugin];
        match work.tabs.iter().find(|tab| tab.id == id) {
            Some(tab) if !registered.owns_kind(&tab.kind) => {
                Err(WorkError::UnknownKind(tab.kind.clone()).refusal())
            }
            _ => Ok(()),
        }
    }

    fn conversation(&self) -> Result<&ConversationId, PortFailure> {
        self.conversation
            .as_ref()
            .ok_or(PortFailure::Refused(PortRefusal::NoConversation))
    }

    /// Where a message that names `device`, or no device, copies files.
    async fn place(&self, named: Option<DeviceId>) -> Result<Place, PortFailure> {
        let device = self.device_of(named).await?.ok_or(PortFailure::Refused(PortRefusal::NotRunning))?;
        let directory = match &self.read_on {
            ReadOn::Job { device: job, directory } if *job == device => Some(directory.clone()),
            _ => None,
        };
        Ok(Place { device, directory })
    }

    /// The device a message is about: the one it names, else the request's,
    /// else the conversation's primary device; none for a conversation whose
    /// device does not exist yet.
    async fn device_of(&self, named: Option<DeviceId>) -> Result<Option<DeviceId>, PortFailure> {
        match named.or_else(|| self.device.clone()) {
            Some(device) => Ok(Some(device)),
            None => self.shared.primary_device(self.conversation()?).await,
        }
    }
}

impl PluginTransport for RequestPort {
    fn request(&self, message: PortMessage) -> LocalBoxFuture<'_, Result<PortAnswer, PortError>> {
        Box::pin(async move {
            match self.answer(message).await {
                Ok(answer) => Ok(answer),
                Err(PortFailure::Refused(refusal)) => Ok(PortAnswer::Refused { refusal }),
                Err(PortFailure::Port(error)) => Err(error),
            }
        })
    }
}

fn stored(value: crate::store::PluginValue) -> StoredValue {
    StoredValue {
        value: value.document,
        revision: value.revision,
    }
}

/// A storage failure as the port reports it: the operation failed, which a
/// plugin cannot cause.
pub(crate) fn storage(error: StoreError) -> PortFailure {
    PortFailure::Port(PortError::Failed(error.to_string()))
}

/// Whether the user has `feature` of the plugin `plugin` on: as the user
/// switched it, else as the declaration that names it says by default, so
/// a feature only one version declares is that version's default.
fn feature_on(switches: &BTreeMap<(String, String), bool>, plugin: &str, feature: &Feature) -> bool {
    switches
        .get(&(plugin.to_owned(), feature.id.clone()))
        .copied()
        .unwrap_or(feature.on_by_default)
}

/// Why the plugins give a conversation no toolset.
#[derive(Debug, thiserror::Error)]
pub enum ToolsetError {
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The declarations it runs on take a name twice.
    #[error(transparent)]
    Commands(#[from] RegistryError),
}
