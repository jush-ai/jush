//! The plugin's side of a request: every
//! operation is one message and one answer, carried by a transport the
//! plugin host supplies. A refusal is an answer too, so it crosses a wire as
//! data.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use jush_command_declarations::NativeOperation;
use jush_device_paths::DevicePaths;
use jush_device_interface::{DeviceFile, DeviceRead, PortError, PortRequest, PortResponse, PortTransport, RpcPort};
use jush_shared_types::{B64Bytes, BlobRef, Labels, MediaKind, NodeId, Timestamp, TurnId};
use jush_web_api_protocol::attachments::ConversationAttachment;
use jush_web_api_protocol::conversations::ConversationTarget;
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::conversations::TranscriptPage;
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use jush_web_api_protocol::small_requests::SmallAsk;
use jush_web_api_protocol::work::{CreateWorkTab, Work};

use crate::{
    AgentFacts, AskedVideo, AudioAsk, AudioVoices, CommandRun, ConversationFacts, Delivery, EndedTurn, ImageAsk, MadeAudio, MadeImage, MediaListing,
    MediaRefusal, PluginId, Reach, RealtimeAsk, RealtimeRefusal, RealtimeSession, Scope, ScratchFile, SecretName, StoredSecret, TranscriptAt, TurnStanding, VideoAsk, VideoStep,
    WebFailure, WebRequest, WebResponse,
};
use futures_util::future::LocalBoxFuture;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tokio_util::sync::{CancellationToken, WaitForCancellationFuture};

/// The key of the plugin value that holds what the user set of the plugin's
/// commands. Every command the user's jobs and pages run carries it, by the
/// plugin's id (`CommandContext::settings` in
/// `crates/command-protocol/src/invocation.rs`), so it holds no secret.
pub const COMMAND_SETTINGS: &str = "command_settings";

/// One operation a plugin asks of Jush.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum PortMessage {
    /// An operation of a command request's rpc port: its IO.
    Rpc {
        request: PortRequest,
    },
    /// The plugin's value `key` for the user.
    ReadValue {
        key: String,
    },
    /// Every value of the plugin's for the user.
    ListValues,
    /// Writes `key` if its revision is still `revision`; none for a value
    /// that does not exist yet. `blobs` are the blobs the value names, which
    /// stay while it names them.
    WriteValue {
        key: String,
        value: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
        revision: Option<u64>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        blobs: Vec<BlobRef>,
    },
    /// Removes `key` if its revision is still `revision`.
    RemoveValue {
        key: String,
        #[schemars(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
        revision: u64,
    },
    /// Stores `bytes` in the user's blob namespace.
    PutBlob {
        bytes: B64Bytes,
    },
    /// The bytes of the user's blob `blob`.
    GetBlob {
        blob: BlobRef,
    },
    /// Replaces the plugin's set of device directories for the user.
    SetDirectories {
        directories: Vec<DeviceDirectory>,
    },
    /// What the plugin's home search answers changed for the user without
    /// a file changing, such as by a setting of its own.
    HomeSearchesChanged,
    /// Reads paths on `device`, one the request's conversation reaches, or
    /// without one on the request's device, if it is running, without waking
    /// it. The request's device is the job's of a command, the searched one of
    /// a search, and the conversation's primary device of another request.
    ReadDeviceFiles {
        reads: Vec<DeviceRead>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device: Option<DeviceId>,
    },
    /// Copies the file at `path` on `device`, one the request's conversation
    /// reaches, or without one on the request's device, into that
    /// conversation as an attachment. A file with the same bytes as an
    /// attachment answers that attachment. A command's relative path starts at
    /// its working directory while it names no other device; any other path is
    /// absolute. It streams with no size cap, and wakes a stopped Cloud as a
    /// command does.
    AttachFile {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device: Option<DeviceId>,
    },
    /// Writes the attachment `id` of the request's conversation, such as
    /// `a3`, into `directory` on the device that [`PortMessage::AttachFile`]
    /// would read, under the attachment's name or the first free one after
    /// it; the same file already there is that file. `directory` is read as
    /// that message reads its path.
    SaveAttachment {
        id: String,
        directory: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device: Option<DeviceId>,
    },
    /// What the plugin's search of the directory the main agent of the
    /// request's conversation works in last found, which waits for a first
    /// search as a context request does.
    WorkingDirectory,
    /// The plugin's page state of `scope` changed: the user's, or the
    /// request's conversation's.
    Changed {
        scope: Scope,
    },
    /// The subagents the plugin gives the request's conversation changed. The
    /// answer waits until its agents' commands follow, so a script that
    /// changes them can start one in its next line; without the message, they
    /// follow before the agents' next request.
    SubagentsChanged,
    /// Runs one operation of a package the plugin's commands bind, on
    /// `device` or the request's device ([`PluginPort::on`]), which for a
    /// request of no conversation is a paired device of the user's that
    /// `device` names, while it is connected; with `input` as
    /// what it reads: bulk content, such as a document, goes there rather
    /// than in `args`, which the command protocol bounds as metadata.
    PackageCall {
        operation: NativeOperation,
        args: Map<String, Value>,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        input: String,
        kind: CallKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device: Option<DeviceId>,
    },
    /// What the plugin's package last reported of the request's conversation
    /// on `device` or the request's device.
    ReadReport {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device: Option<DeviceId>,
    },
    /// What the plugin's package last reported of the request's conversation
    /// on each device the conversation reaches.
    ReadReports,
    /// Which device `device`, or the request's device, is: the conversation's
    /// primary device when the request names none.
    ReadDevice {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device: Option<DeviceId>,
    },
    /// Keeps `value` as what the plugin's package on the device `device`
    /// reported of the request's conversation, at the package's `revision`.
    WriteReport {
        device: String,
        #[schemars(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
        revision: u64,
        value: Value,
    },
    /// The request's conversation's work, with only the tabs of the
    /// plugin's own tab kinds.
    WorkTabs,
    /// The core's devices, each with what its runner last reported and
    /// whether it is connected.
    Devices,
    /// What the user calls `device` and how it writes its paths; any device of
    /// the user's, a Cloud included. It asks no device.
    DescribeDevice {
        device: DeviceId,
    },
    /// The commit `url`'s default branch points to, as the user's paired
    /// device `device` reads it with its own `git`
    /// (`crates/core-device-access/src/device_git.rs`).
    DeviceGitHead {
        device: DeviceId,
        url: String,
    },
    /// The newest commit of `url`'s default branch as the user's paired
    /// device `device` clones it with its own `git`: every file's path, and
    /// those of each directory a file named `marker` marks stored as the
    /// user's blobs.
    DeviceGitFetch {
        device: DeviceId,
        url: String,
        marker: String,
    },
    /// Creates a tab of one of the plugin's tab kinds.
    CreateWorkTab {
        tab: CreateWorkTab,
    },
    /// Sets the fields of `data` in the tab's data, removing the null ones.
    UpdateWorkTab {
        id: String,
        data: Map<String, Value>,
    },
    RemoveWorkTab {
        id: String,
    },
    /// Makes the tabs of the plugin's tab kind `kind` on `device`, or the
    /// request's device, the tabs that device has open, as one change of the
    /// work.
    MirrorWorkTabs {
        kind: String,
        tabs: Vec<CreateWorkTab>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device: Option<DeviceId>,
    },
    /// The plugin's secret `name` for the user.
    ReadSecret {
        name: SecretName,
    },
    /// Writes the secret `name` if its revision is still `revision`; none
    /// for a secret that does not exist yet.
    WriteSecret {
        name: SecretName,
        value: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
        revision: Option<u64>,
    },
    /// Removes the secret `name` if its revision is still `revision`.
    RemoveSecret {
        name: SecretName,
        #[schemars(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
        revision: u64,
    },
    /// Sends one outbound HTTPS request.
    SendRequest {
        request: WebRequest,
    },
    /// Starts the user's sign-in to the vendor the manifest names, and
    /// answers the authorization URL the page opens.
    OauthStart,
    /// A live access token of the user's sign-in, renewed first when it
    /// expires within a minute, or when it is the `refused` one the
    /// vendor's resource server refused; a `refused` token already
    /// replaced answers the current one without renewing.
    OauthToken {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refused: Option<String>,
    },
    /// The access token of the user's sign-in as it is stored, live or
    /// expired, without a request to the vendor.
    OauthStoredToken,
    /// Revokes the user's sign-in at the vendor when it offers revocation,
    /// and forgets it either way.
    OauthSignOut,
    /// The request's call waits for the user of its conversation, for
    /// `title`, such as the name of what it asks for; `null` once it no
    /// longer does. Until the user reads the conversation, the backend marks
    /// it as needing them and tells an ACP client that follows it. The wait
    /// also ends with the request, when the conversation is archived and
    /// when the core opens again.
    WaitForUser {
        title: Option<String>,
    },
    /// A message to whoever runs the core, the server or a program, which
    /// answers what it makes of it; [`PortRefusal::Starter`] when it takes
    /// none from the plugin.
    Starter {
        message: Value,
    },
    /// Sends a message to an agent of `conversation`, which reaches the
    /// agent as `delivery` says. The main agent takes it when `agent` names
    /// none or a side question's node; a subagent that ended goes on with
    /// it. The conversation takes a message under `id` once. A retry must
    /// repeat the same message. A message that waits or is sent now opens a turn
    /// of that id. Its block names the plugin, with `facts`
    /// ([`jush_shared_types::SentBy`]), and the turn it opens is not one the
    /// user asked for, unless it continues one or asks to notify. Answers
    /// [`PortAnswer::Sent`] once the conversation holds it.
    Send {
        conversation: ConversationId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<NodeId>,
        id: TurnId,
        text: String,
        #[serde(default)]
        delivery: Delivery,
        /// The message's labels, as `send` takes them.
        #[serde(default, skip_serializing_if = "Labels::is_empty")]
        labels: Labels,
        /// The earlier work it continues; none to open work of its own id.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assignment: Option<TurnId>,
        #[serde(default, skip_serializing_if = "Map::is_empty")]
        facts: Map<String, Value>,
    },
    /// Where the turn `turn` of `agent`, the main agent for none, stands, by
    /// the id of the message that opened it. For a message that joined a
    /// turn, that turn as it goes on after the message. None once the agent
    /// no longer holds the message, as after an edit before it.
    Turn {
        conversation: ConversationId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<NodeId>,
        turn: TurnId,
    },
    /// Whether `conversation` runs now, with its main agent's latest ended
    /// turn, as [`crate::Request::ConversationRunning`] tells each change.
    /// It opens the conversation, so work a closed core left goes on, and
    /// its end is told.
    Running {
        conversation: ConversationId,
    },
    /// The agents of `conversation`, the main agent first.
    Agents {
        conversation: ConversationId,
    },
    /// Runs `command` where `agent`, the main agent for none, works: on its
    /// device, in its directory, as its shell runs one, `jush` commands
    /// included, whose work carries `labels` and `assignment`. It is stopped
    /// after `timeoutMs` and when the plugin drops the call, and answers
    /// [`PortAnswer::Ran`] with the last `tail` bytes of its output.
    RunCommand {
        conversation: ConversationId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<NodeId>,
        command: String,
        #[schemars(range(min = 1, max = jush_shared_types::MAX_SAFE_INTEGER))]
        timeout_ms: u64,
        #[schemars(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
        tail: u64,
        #[serde(default, skip_serializing_if = "Labels::is_empty")]
        labels: Labels,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assignment: Option<TurnId>,
    },
    /// Writes `files` into the conversation's scratch directory on the
    /// device where `agent`, the main agent for none, works, never into its
    /// project, and answers each file's path.
    WriteScratch {
        conversation: ConversationId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<NodeId>,
        files: Vec<ScratchFile>,
    },
    /// The id of `conversation` as it spells it, and where it works; none
    /// when it is gone.
    Conversation {
        conversation: ConversationId,
    },
    /// A page of the transcript of `agent`, the main agent for none, of
    /// `conversation`, as its pages read it.
    Transcript {
        conversation: ConversationId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<NodeId>,
        #[serde(default)]
        at: TranscriptAt,
    },
    /// Asks the user's small model once, beside `conversation`, which counts
    /// what it costs. The request ends with the plugin's.
    AskModel {
        conversation: ConversationId,
        ask: SmallAsk,
    },
    /// Whether the device where `agent`, the main agent for none, works runs
    /// commands now, answered once a device coming back returned or its
    /// wait ended. It leaves the port when devices leave the core.
    Reach {
        conversation: ConversationId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<NodeId>,
    },
    /// Runs `script` on `device`, starting in `directory` there, or in its
    /// home for none, with the standard output of the request's command, and
    /// its standard input while `stdin`, and answers the script's exit
    /// status. The bytes go between the two devices, never through the
    /// plugin, and the script stops with the command. Only a command's
    /// request runs one.
    RunOn {
        device: DeviceId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        directory: Option<String>,
        script: String,
        #[serde(default = "yes")]
        stdin: bool,
    },
    /// Moves the request's conversation to `target`, as a page's move does,
    /// or, with `agent`, that subagent alone, to a directory that exists
    /// there. The answer is the directory it works in now; none when it works
    /// there already.
    Move {
        target: ConversationTarget,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<NodeId>,
    },
    /// Takes `device` back from the request's conversation: what the
    /// conversation runs there stops, but what a subagent that works there
    /// runs, and its browser there closes. The files it wrote there stay.
    LeaveDevice {
        device: DeviceId,
    },
    /// The models of `kind` of the user's provider entries, each with the
    /// entries that offer it.
    MediaModels {
        kind: MediaKind,
    },
    /// Makes one image through an entry's account, for the request's
    /// conversation and the agent that called the command.
    MakeImage {
        ask: ImageAsk,
    },
    /// Asks for one video through an entry's account, for the request's
    /// conversation and the agent that called the command.
    ///
    /// The port answers once the vendor took the job, which the request then
    /// follows with [`PortMessage::VideoProgress`]. A request has one job at
    /// most, and it ends with the request: stopped before its video, it is
    /// cancelled at the vendor where the vendor can cancel one.
    MakeVideo {
        ask: VideoAsk,
    },
    /// Waits for the request's job's next state, or its video.
    VideoProgress,
    /// Makes one audio file through an entry's key, for the request's
    /// conversation and the agent that called the command.
    MakeAudio {
        ask: AudioAsk,
    },
    /// The voices speech model `model` speaks in, as the entry a call of it
    /// takes now lists them, `search` narrowing them where given.
    AudioVoices {
        model: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        search: Option<String>,
    },
    /// Opens a realtime session through a subscription of the user's, for a
    /// program on `device`, the request's own without one.
    ///
    /// The offer goes out as every request of the subscription does. Where
    /// the vendor refuses that place, it goes out from the device, when both
    /// the subscription and the device are the user's own.
    StartRealtime {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device: Option<DeviceId>,
        ask: RealtimeAsk,
    },
    /// Tells the main agent of the request's conversation `content`, which
    /// happened in the plugin at `at` without it, and wakes it. One told
    /// again under its `id`, the same in every part, is told once.
    ///
    /// Done as well when nobody is there to hear it: the conversation is
    /// archived or gone.
    TellAgent {
        id: String,
        at: Timestamp,
        /// What it is about, by the name the user knows it by.
        subject: String,
        content: String,
    },
}

/// The answer to one [`PortMessage`].
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum PortAnswer {
    Rpc {
        response: PortResponse,
    },
    Value {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<StoredValue>,
    },
    Values {
        values: BTreeMap<String, StoredValue>,
    },
    /// The value's new revision.
    Written {
        #[schemars(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
        revision: u64,
    },
    /// The name of a blob the plugin put.
    Blob {
        blob: BlobRef,
    },
    /// A blob's bytes; none for a blob the user's namespace lacks.
    Bytes {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bytes: Option<B64Bytes>,
    },
    /// Each directory's path on every device, in the order of the set.
    Directories {
        paths: Vec<DirectoryPath>,
    },
    /// What each read found, in the order of the reads.
    DeviceFiles {
        files: Vec<DeviceFile>,
    },
    /// The attachment a file is, as a reply shows one.
    Attachment {
        attachment: ConversationAttachment,
    },
    /// Where an attachment was written: the directory as it was given, joined
    /// with the name it took.
    SavedAttachment {
        path: String,
    },
    /// What a search last found; none until one answered.
    Found {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        found: Option<Value>,
    },
    /// The operation is done and answers nothing.
    Done,
    /// A package call's JSON result.
    Called {
        result: Value,
    },
    /// A report; none before the package made one.
    Report {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        report: Option<StoredReport>,
    },
    /// The reports of the devices the conversation reaches, its primary
    /// device's first; a device whose package never reported has none.
    Reports {
        reports: Vec<DeviceReport>,
    },
    /// A device; none for a conversation whose device does not exist yet.
    Device {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device: Option<DeviceId>,
    },
    Work {
        work: Work,
    },
    Devices {
        devices: Vec<CoreDevice>,
    },
    DeviceFacts {
        device: DeviceFacts,
    },
    GitHead {
        commit: String,
    },
    GitTree {
        tree: GitTree,
    },
    /// The work's revision once a change is in it.
    WorkRevision {
        #[schemars(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
        revision: u64,
    },
    /// The listed ids whose tabs the user closed, once a mirroring is in
    /// the work.
    Mirrored {
        closed: Vec<String>,
    },
    /// A secret; none for one the plugin does not have.
    Secret {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        secret: Option<StoredSecret>,
    },
    Response {
        response: WebResponse,
    },
    /// Where the page sends the browser to sign in.
    AuthorizationUrl {
        url: String,
    },
    AccessToken {
        token: String,
    },
    MediaModels {
        listing: MediaListing,
    },
    Image {
        image: MadeImage,
    },
    VideoAsked {
        asked: AskedVideo,
    },
    VideoProgress {
        step: VideoStep,
    },
    Audio {
        audio: MadeAudio,
    },
    AudioVoices {
        voices: AudioVoices,
    },
    RealtimeStarted {
        session: RealtimeSession,
    },
    Starter {
        answer: Value,
    },
    /// The agent that took a message.
    Sent {
        agent: NodeId,
    },
    /// Where a turn stands; none when its message left the queue without
    /// running, or the agent holds no turn of it.
    Turn {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<TurnStanding>,
    },
    Running {
        running: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_turn: Option<EndedTurn>,
    },
    Agents {
        agents: Vec<AgentFacts>,
    },
    Ran {
        run: CommandRun,
    },
    /// Each written file's path, in the order of the files.
    Paths {
        paths: Vec<String>,
    },
    Conversation {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conversation: Option<ConversationFacts>,
    },
    Transcript {
        page: Box<TranscriptPage>,
    },
    /// What the small model wrote.
    Asked {
        text: String,
    },
    Reach {
        reach: Reach,
    },
    /// A script's exit status.
    Exit {
        code: u8,
    },
    /// The directory an agent works in after a move; none when it worked
    /// there already.
    Moved {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        directory: Option<String>,
    },
    Refused {
        refusal: PortRefusal,
    },
}

impl PortAnswer {
    fn name(&self) -> &'static str {
        match self {
            Self::Rpc { .. } => "rpc",
            Self::Value { .. } => "value",
            Self::Values { .. } => "values",
            Self::Written { .. } => "written",
            Self::Blob { .. } => "blob",
            Self::Bytes { .. } => "bytes",
            Self::Directories { .. } => "directories",
            Self::DeviceFiles { .. } => "device_files",
            Self::Attachment { .. } => "attachment",
            Self::SavedAttachment { .. } => "saved_attachment",
            Self::Done => "done",
            Self::Called { .. } => "called",
            Self::Reports { .. } => "reports",
            Self::Device { .. } => "device",
            Self::Report { .. } => "report",
            Self::Work { .. } => "work",
            Self::Devices { .. } => "devices",
            Self::DeviceFacts { .. } => "device_facts",
            Self::Found { .. } => "found",
            Self::GitHead { .. } => "git_head",
            Self::GitTree { .. } => "git_tree",
            Self::WorkRevision { .. } => "work_revision",
            Self::Mirrored { .. } => "mirrored",
            Self::Secret { .. } => "secret",
            Self::Response { .. } => "response",
            Self::AuthorizationUrl { .. } => "authorization_url",
            Self::AccessToken { .. } => "access_token",
            Self::MediaModels { .. } => "media_models",
            Self::Image { .. } => "image",
            Self::VideoAsked { .. } => "video_asked",
            Self::VideoProgress { .. } => "video_progress",
            Self::Audio { .. } => "audio",
            Self::AudioVoices { .. } => "audio_voices",
            Self::RealtimeStarted { .. } => "realtime_started",
            Self::Starter { .. } => "starter",
            Self::Sent { .. } => "sent",
            Self::Turn { .. } => "turn",
            Self::Running { .. } => "running",
            Self::Agents { .. } => "agents",
            Self::Ran { .. } => "ran",
            Self::Paths { .. } => "paths",
            Self::Conversation { .. } => "conversation",
            Self::Transcript { .. } => "transcript",
            Self::Asked { .. } => "asked",
            Self::Reach { .. } => "reach",
            Self::Exit { .. } => "exit",
            Self::Moved { .. } => "moved",
            Self::Refused { .. } => "refused",
        }
    }
}

/// What a plugin's package on a device last reported of a conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StoredReport {
    /// The package's own count of its changes.
    #[schemars(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
    pub revision: u64,
    pub value: Value,
}

/// What a plugin's package on `device` last reported of a conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeviceReport {
    pub device: DeviceId,
    pub report: StoredReport,
}

/// A stored value and the revision a write of it names.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StoredValue {
    pub value: Value,
    #[schemars(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
    pub revision: u64,
}

/// A directory the plugin keeps on every device its user's jobs run on, or
/// only on those of one scope
/// (`crates/core-device-access/src/plugin_files.rs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeviceDirectory {
    /// 1 to 64 lowercase letters, digits and hyphens, unique in the set.
    pub name: String,
    pub files: Vec<DirectoryFile>,
    /// The scope whose devices alone receive it, by the name whoever runs
    /// the core gives it, such as a workspace of Jush's server; none for
    /// every device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

/// A device of the core.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CoreDevice {
    pub id: DeviceId,
    pub name: String,
    /// Its runner is connected.
    pub online: bool,
    /// What the program says about it beside its system.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    /// Its home as its runner last reported it; none before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
    /// The runner release it last connected with; none before its first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<Timestamp>,
    pub machine: Machine,
    /// It runs what the conversations send it and nothing else: its commands
    /// reach no command of Jush's, and nothing is read from it for an agent.
    #[serde(default)]
    pub restricted: bool,
}

/// What a device's machine is, as its runner last reported it, and how busy
/// it is now.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Machine {
    /// Its operating system, such as `Ubuntu 24.04 (WSL)` or `macOS 26.5`;
    /// null before its runner first connected.
    pub system: Option<String>,
    /// The processor architecture, such as `x86_64` or `aarch64`.
    pub arch: Option<String>,
    /// The processor's name; null when the system does not tell it, or
    /// before its runner first reported it.
    pub cpu: Option<String>,
    /// Logical cores, which `usage.cpu_percent` is a share of.
    pub cores: Option<u32>,
    #[schemars(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
    pub memory_bytes: Option<u64>,
    /// The size of the volume that holds the device's home.
    #[schemars(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
    pub disk_bytes: Option<u64>,
    pub gpus: Vec<MachineGpu>,
    /// How busy it is, as its runner reported in the last 10 seconds; null
    /// for a device that is not connected.
    pub usage: Option<MachineUsage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MachineGpu {
    pub name: String,
    /// Its own memory; null for a GPU that shares the system's.
    #[schemars(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
    pub memory_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MachineUsage {
    /// The whole machine's processor use, 0 to 100, over the last 10
    /// seconds.
    #[schemars(with = "f64")]
    pub cpu_percent: f32,
    #[schemars(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
    pub memory_used_bytes: u64,
    /// Free space on the home's volume, read every 5 minutes.
    #[schemars(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
    pub disk_available_bytes: Option<u64>,
    /// Seconds since the machine started.
    #[schemars(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
    pub up_seconds: u64,
}

/// A device of the user's, as a plugin names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeviceFacts {
    /// What the user calls it, `Cloud` for a Cloud; its id for a device that
    /// is gone.
    pub name: String,
    /// How it writes its paths; none for a device that is gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paths: Option<DevicePaths>,
    /// It is restricted ([`CoreDevice::restricted`]).
    #[serde(default)]
    pub restricted: bool,
}

/// A commit's tree as a device's `git` read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GitTree {
    pub commit: String,
    /// Every file of the tree.
    pub entries: Vec<GitEntry>,
    /// The files that were asked for, by path.
    pub files: Vec<GitFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GitEntry {
    /// In the repository, with `/` between its parts.
    pub path: String,
    pub executable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GitFile {
    pub path: String,
    /// The user's blob that holds its bytes.
    pub blob: BlobRef,
}

/// Why a device's `git` answered nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error, JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum GitRefusal {
    /// The device is not one of the user's paired devices.
    #[error("the device is not paired")]
    NotFound,
    /// Its runner is not connected.
    #[error("the device is offline")]
    Offline,
    /// `git` or the device failed, in their words.
    #[error("{message}")]
    Failed { message: String },
}

impl DeviceDirectory {
    /// The SHA-256 of its listing, each file's mode, SHA-256 and path in
    /// path order, in hexadecimal: two directories of the same files have
    /// the same digest.
    pub fn digest(&self) -> String {
        let mut files: Vec<&DirectoryFile> = self.files.iter().collect();
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let mut listing = Sha256::new();
        for file in files {
            let mode = if file.executable { "755" } else { "644" };
            listing.update(format!("{mode} {} {}\n", file.blob.as_str(), file.path));
        }
        format!("{:x}", listing.finalize())
    }

    /// Its name on a device: its name and the first 12 digits of its digest,
    /// which tell two contents of one name apart.
    pub fn device_name(&self) -> String {
        format!("{}-{}", self.name, &self.digest()[..12])
    }

    /// Its path on every device, below the device's home, in the directory of
    /// `plugin`.
    pub fn path(&self, plugin: &PluginId) -> String {
        format!("~/.jush/plugins/{plugin}/{}", self.device_name())
    }

    /// Refuses a set that names a directory twice, or a name or a file path
    /// that breaks its rule.
    pub fn check_set(directories: &[DeviceDirectory]) -> Result<(), String> {
        let mut names = BTreeSet::new();
        for directory in directories {
            let name = &directory.name;
            let valid = (1..=64).contains(&name.len())
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
            if !valid {
                return Err(format!(
                    "\"{name}\" is not a directory name: 1 to 64 lowercase letters, digits and hyphens"
                ));
            }
            if !names.insert(name) {
                return Err(format!("the directory \"{name}\" is named twice"));
            }
            let mut paths = BTreeSet::new();
            for file in &directory.files {
                let path = &file.path;
                let relative = !path.is_empty()
                    && path
                        .split('/')
                        .all(|part| !part.is_empty() && part != "." && part != "..");
                if !relative {
                    return Err(format!("\"{path}\" in \"{name}\" is not a relative path"));
                }
                if !paths.insert(path) {
                    return Err(format!("\"{path}\" is in \"{name}\" twice"));
                }
            }
        }
        Ok(())
    }
}

/// A file of a [`DeviceDirectory`], whose bytes are a blob the plugin put.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DirectoryFile {
    /// Relative, with `/` between its parts.
    pub path: String,
    pub executable: bool,
    pub blob: BlobRef,
}

/// Where a directory of the set is on every device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DirectoryPath {
    pub name: String,
    /// Below the device's home, as `~/.jush/plugins/skills/tdd-9f2c1a7b3e40`.
    pub path: String,
}

/// What a package call does on the device, which decides whether it wakes a
/// stopped Cloud and whether it is activity (`backend-user-shard`'s
/// `crates/core/src/lifecycle/mod.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CallKind {
    /// Work the user starts, such as opening a tab: it wakes a stopped
    /// Cloud.
    Starts,
    /// An operation on what runs there, such as closing a tab: activity,
    /// but a stopped Cloud is refused rather than woken.
    Operates,
    /// A look, such as listing the tabs, or upkeep nobody is there for, such
    /// as closing the tabs a conversation's agents left: a stopped Cloud is
    /// refused, and the call is no activity.
    Looks,
}

/// Why Jush refused a port operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error, JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum PortRefusal {
    /// The conversation's device access refused, as its routes would: a page
    /// call that passes it on answers with its code and status.
    #[error("{message}")]
    Device {
        code: ErrorCode,
        status: u16,
        message: String,
    },
    /// The package operation exited nonzero, with what it wrote to its
    /// standard error.
    #[error("the operation failed: {stderr}")]
    Operation { stderr: String },
    /// The device could not start the operation: its package's resident did
    /// not start, or the runner refused to start it, in the runner's words
    /// (`crates/runner-jobs/src/commands/streams.rs`).
    #[error("{message}")]
    Resident { message: String },
    /// The file was not copied into the conversation, or the attachment not
    /// written on the device.
    #[error("{message}")]
    Attachment { message: String },
    /// Another write of the value came first.
    #[error("the value changed since it was read")]
    Conflict,
    /// The operation needs a conversation, and the request has none.
    #[error("the request has no conversation")]
    NoConversation,
    /// The conversation's primary device is not running: a stopped Cloud, or a
    /// device whose runner is not connected. A read never wakes it.
    #[error("the conversation's device is not running")]
    NotRunning,
    /// A change of the work was refused, as its routes would refuse
    /// it, such as `work_full`.
    #[error("{message}")]
    Work { code: ErrorCode, message: String },
    /// An outbound request, or a step of an OAuth sign-in that reaches the
    /// vendor, did not answer.
    #[error("{failure}")]
    Web { failure: WebFailure },
    /// The user is not signed in to the plugin's vendor: never, signed out,
    /// or the vendor refused to renew the sign-in, which the device then
    /// forgot.
    #[error("the user is not signed in")]
    SignedOut,
    /// No image, video or audio was made.
    #[error("{refusal}")]
    Media { refusal: MediaRefusal },
    /// A device's `git` answered nothing.
    #[error("{refusal}")]
    Git { refusal: GitRefusal },
    /// Whoever runs the core takes no message from the plugin, or not this
    /// one, in its words.
    #[error("{message}")]
    Starter { message: String },
    /// The user has no conversation of that id.
    #[error("the user has no such conversation")]
    NoSuchConversation,
    /// A plugin that decides what starts refused the message
    /// ([`crate::Request::BeforeRun`]), in its words.
    #[error("{message}")]
    RunRefused { message: String },
    /// The conversation did not take the message, or could not do what was
    /// asked of it, in the core's words.
    #[error("{message}")]
    Conversation { message: String },
    /// A script did not run on its device, or did not end there, in the
    /// core's words.
    #[error("{message}")]
    Script { message: String },
    /// No realtime session was opened.
    #[error("{refusal}")]
    Realtime { refusal: RealtimeRefusal },
}

/// Why a typed port operation did not answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PortFailure {
    #[error(transparent)]
    Port(#[from] PortError),
    #[error(transparent)]
    Refused(PortRefusal),
}

/// What carries a port's messages: the plugin host's answers in process, a
/// wire to a plugin process, or a test's.
pub trait PluginTransport {
    fn request(&self, message: PortMessage) -> LocalBoxFuture<'_, Result<PortAnswer, PortError>>;
}

/// The plugin's side of one request.
///
/// Its package calls, its reads of files, the attachments it copies and
/// writes, its report and the tabs it mirrors are of one device of the request's conversation: the request's own, unless [`Self::on`]
/// names another. A command's is the device its job runs on; a page's call
/// names its device or none; a tab's close is its tab's device; a package's
/// word is the device it came from. Without one, it is the conversation's
/// primary device.
#[derive(Clone)]
pub struct PluginPort {
    transport: Rc<dyn PluginTransport>,
    cancel: CancellationToken,
    /// The device [`Self::on`] named; none for the request's own.
    device: Option<DeviceId>,
}

impl PluginPort {
    pub fn new(transport: Rc<dyn PluginTransport>, cancel: CancellationToken) -> Self {
        Self { transport, cancel, device: None }
    }

    /// The port of the same request whose package calls, reads of files,
    /// attachments, report and mirrored tabs are on `device`, which the
    /// conversation must reach.
    pub fn on(&self, device: DeviceId) -> Self {
        Self { device: Some(device), ..self.clone() }
    }

    /// A command request's rpc port, whose operations travel as
    /// [`PortMessage::Rpc`].
    pub fn rpc(&self) -> RpcPort {
        RpcPort::new(
            Rc::new(RpcMessages(self.transport.clone())),
            self.cancel.clone(),
        )
    }

    /// Sends `message` as it is and answers what came back, for a plugin
    /// that carries its port's messages elsewhere, such as a program's over
    /// a wire.
    pub fn relay(&self, message: PortMessage) -> LocalBoxFuture<'_, Result<PortAnswer, PortError>> {
        self.transport.request(message)
    }

    /// Completes once the request is stopped.
    pub fn cancelled(&self) -> WaitForCancellationFuture<'_> {
        self.cancel.cancelled()
    }

    /// Sends `message`; a refusal is the operation's failure.
    async fn ask(&self, message: PortMessage) -> Result<PortAnswer, PortFailure> {
        match self.transport.request(message).await? {
            PortAnswer::Refused { refusal } => Err(PortFailure::Refused(refusal)),
            answer => Ok(answer),
        }
    }

    pub async fn value(&self, key: impl Into<String>) -> Result<Option<StoredValue>, PortFailure> {
        match self.ask(PortMessage::ReadValue { key: key.into() }).await? {
            PortAnswer::Value { value } => Ok(value),
            answer => Err(unexpected("read_value", &answer)),
        }
    }

    pub async fn values(&self) -> Result<BTreeMap<String, StoredValue>, PortFailure> {
        match self.ask(PortMessage::ListValues).await? {
            PortAnswer::Values { values } => Ok(values),
            answer => Err(unexpected("list_values", &answer)),
        }
    }

    /// Writes `key` if it is still at `revision`, none for a new value, and
    /// answers its new revision; [`PortRefusal::Conflict`] when another
    /// write came first.
    pub async fn write_value(
        &self,
        key: impl Into<String>,
        value: Value,
        revision: Option<u64>,
    ) -> Result<u64, PortFailure> {
        self.write_value_naming(key, value, revision, Vec::new())
            .await
    }

    /// Writes `key` as [`write_value`](Self::write_value) does, for a value
    /// that names `blobs`.
    pub async fn write_value_naming(
        &self,
        key: impl Into<String>,
        value: Value,
        revision: Option<u64>,
        blobs: Vec<BlobRef>,
    ) -> Result<u64, PortFailure> {
        let message = PortMessage::WriteValue {
            key: key.into(),
            value,
            revision,
            blobs,
        };
        match self.ask(message).await? {
            PortAnswer::Written { revision } => Ok(revision),
            answer => Err(unexpected("write_value", &answer)),
        }
    }

    pub async fn put_blob(&self, bytes: B64Bytes) -> Result<BlobRef, PortFailure> {
        match self.ask(PortMessage::PutBlob { bytes }).await? {
            PortAnswer::Blob { blob } => Ok(blob),
            answer => Err(unexpected("put_blob", &answer)),
        }
    }

    pub async fn blob(&self, blob: BlobRef) -> Result<Option<B64Bytes>, PortFailure> {
        match self.ask(PortMessage::GetBlob { blob }).await? {
            PortAnswer::Bytes { bytes } => Ok(bytes),
            answer => Err(unexpected("get_blob", &answer)),
        }
    }

    /// Replaces the plugin's device directories for the user, and answers
    /// each one's path on every device.
    pub async fn set_directories(
        &self,
        directories: Vec<DeviceDirectory>,
    ) -> Result<Vec<DirectoryPath>, PortFailure> {
        match self
            .ask(PortMessage::SetDirectories { directories })
            .await?
        {
            PortAnswer::Directories { paths } => Ok(paths),
            answer => Err(unexpected("set_directories", &answer)),
        }
    }

    /// Tells the backend that what the plugin's home search answers changed
    /// without a file changing: every home it keeps is searched again.
    pub async fn home_searches_changed(&self) -> Result<(), PortFailure> {
        self.done("home_searches_changed", PortMessage::HomeSearchesChanged).await
    }

    /// Reads `reads` on the port's device, one answer per read;
    /// [`PortRefusal::NotRunning`] when the device is not running.
    pub async fn read_device_files(
        &self,
        reads: Vec<DeviceRead>,
    ) -> Result<Vec<DeviceFile>, PortFailure> {
        match self.ask(PortMessage::ReadDeviceFiles { reads, device: self.device.clone() }).await? {
            PortAnswer::DeviceFiles { files } => Ok(files),
            answer => Err(unexpected("read_device_files", &answer)),
        }
    }

    /// Copies the file at `path` on the port's device into the request's
    /// conversation ([`PortMessage::AttachFile`]); [`PortRefusal::Attachment`]
    /// when it cannot.
    pub async fn attach_file(&self, path: impl Into<String>) -> Result<ConversationAttachment, PortFailure> {
        match self.ask(PortMessage::AttachFile { path: path.into(), device: self.device.clone() }).await? {
            PortAnswer::Attachment { attachment } => Ok(attachment),
            answer => Err(unexpected("attach_file", &answer)),
        }
    }

    /// Writes the attachment `id` of the request's conversation into
    /// `directory` on the port's device, and answers its path
    /// ([`PortMessage::SaveAttachment`]); [`PortRefusal::Attachment`] when it
    /// cannot.
    pub async fn save_attachment(
        &self,
        id: impl Into<String>,
        directory: impl Into<String>,
    ) -> Result<String, PortFailure> {
        let message = PortMessage::SaveAttachment {
            id: id.into(),
            directory: directory.into(),
            device: self.device.clone(),
        };
        match self.ask(message).await? {
            PortAnswer::SavedAttachment { path } => Ok(path),
            answer => Err(unexpected("save_attachment", &answer)),
        }
    }

    /// Removes `key` if it is still at `revision`;
    /// [`PortRefusal::Conflict`] when another write came first.
    pub async fn remove_value(
        &self,
        key: impl Into<String>,
        revision: u64,
    ) -> Result<(), PortFailure> {
        let message = PortMessage::RemoveValue {
            key: key.into(),
            revision,
        };
        self.done("remove_value", message).await
    }

    /// Marks the plugin's page state of `scope` as changed, so the pages
    /// that show it read it again; [`PortRefusal::NoConversation`] for the
    /// conversation scope of a request without one.
    pub async fn changed(&self, scope: Scope) -> Result<(), PortFailure> {
        self.done("changed", PortMessage::Changed { scope }).await
    }

    /// Tells the core that the subagents the plugin gives the request's
    /// conversation changed, and waits until its agents' commands follow.
    pub async fn subagents_changed(&self) -> Result<(), PortFailure> {
        self.done("subagents_changed", PortMessage::SubagentsChanged).await
    }

    pub async fn package_call(
        &self,
        operation: NativeOperation,
        args: Map<String, Value>,
        kind: CallKind,
    ) -> Result<Value, PortFailure> {
        self.package_call_reading(operation, args, String::new(), kind).await
    }

    /// [`Self::package_call`] of an operation that reads `input`, such as a
    /// document too large for its arguments.
    pub async fn package_call_reading(
        &self,
        operation: NativeOperation,
        args: Map<String, Value>,
        input: String,
        kind: CallKind,
    ) -> Result<Value, PortFailure> {
        let message = PortMessage::PackageCall {
            operation,
            args,
            input,
            kind,
            device: self.device.clone(),
        };
        match self.ask(message).await? {
            PortAnswer::Called { result } => Ok(result),
            answer => Err(unexpected("package_call", &answer)),
        }
    }

    /// What the plugin's package last reported of the request's conversation
    /// on the port's device, which the backend keeps; none before it did. It
    /// asks no device.
    pub async fn report(&self) -> Result<Option<StoredReport>, PortFailure> {
        match self.ask(PortMessage::ReadReport { device: self.device.clone() }).await? {
            PortAnswer::Report { report } => Ok(report),
            answer => Err(unexpected("read_report", &answer)),
        }
    }

    /// The port's device: the one [`Self::on`] named, the request's, or the
    /// conversation's primary device; none for a conversation whose device
    /// does not exist yet. It asks no device.
    pub async fn device(&self) -> Result<Option<DeviceId>, PortFailure> {
        match self.ask(PortMessage::ReadDevice { device: self.device.clone() }).await? {
            PortAnswer::Device { device } => Ok(device),
            answer => Err(unexpected("read_device", &answer)),
        }
    }

    /// What the plugin's package last reported of the request's conversation
    /// on each device the conversation reaches, its primary device's first.
    /// It asks no device.
    pub async fn reports(&self) -> Result<Vec<DeviceReport>, PortFailure> {
        match self.ask(PortMessage::ReadReports).await? {
            PortAnswer::Reports { reports } => Ok(reports),
            answer => Err(unexpected("read_reports", &answer)),
        }
    }

    /// Keeps what the plugin's package on the device `device` reported of the
    /// request's conversation, whole, at its `revision`. The report of a device
    /// the conversation does not reach is kept too, and read once it does.
    pub async fn keep_report(
        &self,
        device: impl Into<String>,
        revision: u64,
        value: Value,
    ) -> Result<(), PortFailure> {
        let message = PortMessage::WriteReport { device: device.into(), revision, value };
        self.done("write_report", message).await
    }

    /// What the plugin's working directory search last found for the main
    /// agent of the request's conversation; none until one answered.
    pub async fn working_directory(&self) -> Result<Option<Value>, PortFailure> {
        match self.ask(PortMessage::WorkingDirectory).await? {
            PortAnswer::Found { found } => Ok(found),
            answer => Err(unexpected("working_directory", &answer)),
        }
    }

    /// What the user calls `device` and how it writes its paths.
    pub async fn describe_device(&self, device: DeviceId) -> Result<DeviceFacts, PortFailure> {
        match self.ask(PortMessage::DescribeDevice { device }).await? {
            PortAnswer::DeviceFacts { device } => Ok(device),
            answer => Err(unexpected("describe_device", &answer)),
        }
    }

    /// The user's paired devices.
    pub async fn devices(&self) -> Result<Vec<CoreDevice>, PortFailure> {
        match self.ask(PortMessage::Devices).await? {
            PortAnswer::Devices { devices } => Ok(devices),
            answer => Err(unexpected("devices", &answer)),
        }
    }

    /// The commit `url`'s default branch points to, as `device` reads it.
    pub async fn device_git_head(&self, device: DeviceId, url: String) -> Result<String, PortFailure> {
        match self.ask(PortMessage::DeviceGitHead { device, url }).await? {
            PortAnswer::GitHead { commit } => Ok(commit),
            answer => Err(unexpected("device_git_head", &answer)),
        }
    }

    /// The newest commit of `url`'s default branch as `device` clones it
    /// ([`PortMessage::DeviceGitFetch`]).
    pub async fn device_git_fetch(
        &self,
        device: DeviceId,
        url: String,
        marker: String,
    ) -> Result<GitTree, PortFailure> {
        let message = PortMessage::DeviceGitFetch { device, url, marker };
        match self.ask(message).await? {
            PortAnswer::GitTree { tree } => Ok(tree),
            answer => Err(unexpected("device_git_fetch", &answer)),
        }
    }

    /// The request's conversation's work, with the tabs of the
    /// plugin's own tab kinds.
    pub async fn work_tabs(&self) -> Result<Work, PortFailure> {
        match self.ask(PortMessage::WorkTabs).await? {
            PortAnswer::Work { work } => Ok(work),
            answer => Err(unexpected("work_tabs", &answer)),
        }
    }

    /// Creates a tab of one of the plugin's tab kinds, and answers the
    /// work's revision; nothing changes for an id the work has or had.
    pub async fn create_tab(&self, tab: CreateWorkTab) -> Result<u64, PortFailure> {
        self.work_change("create_tab", PortMessage::CreateWorkTab { tab })
            .await
    }

    /// Sets the fields of `data` in the tab's data, removing the null ones,
    /// and answers the work's revision; nothing changes for a tab the work
    /// no longer has.
    pub async fn update_tab(
        &self,
        id: impl Into<String>,
        data: Map<String, Value>,
    ) -> Result<u64, PortFailure> {
        let message = PortMessage::UpdateWorkTab {
            id: id.into(),
            data,
        };
        self.work_change("update_tab", message).await
    }

    pub async fn remove_tab(&self, id: impl Into<String>) -> Result<u64, PortFailure> {
        let message = PortMessage::RemoveWorkTab { id: id.into() };
        self.work_change("remove_tab", message).await
    }

    /// Makes the work's tabs of `kind`, one of the plugin's tab kinds, on the
    /// port's device the tabs that device has open, `listed`, in the list's
    /// order, as one change: each listed tab is created on the device as
    /// given or has its data set to the given data, and each tab of the kind
    /// on the device the list does not name is removed. Answers the listed
    /// ids whose tabs the user closed, which the plugin closes on the device:
    /// the device did not hear of it.
    pub async fn mirror_tabs(
        &self,
        kind: impl Into<String>,
        listed: Vec<CreateWorkTab>,
    ) -> Result<Vec<String>, PortFailure> {
        let message = PortMessage::MirrorWorkTabs {
            kind: kind.into(),
            tabs: listed,
            device: self.device.clone(),
        };
        match self.ask(message).await? {
            PortAnswer::Mirrored { closed } => Ok(closed),
            answer => Err(unexpected("mirror_tabs", &answer)),
        }
    }

    /// The plugin's secret `name` for the user, if it has one.
    pub async fn secret(&self, name: SecretName) -> Result<Option<StoredSecret>, PortFailure> {
        match self.ask(PortMessage::ReadSecret { name }).await? {
            PortAnswer::Secret { secret } => Ok(secret),
            answer => Err(unexpected("read_secret", &answer)),
        }
    }

    /// Writes the secret `name` if it is still at `revision`, none for a
    /// new secret, and answers its new revision; [`PortRefusal::Conflict`]
    /// when another write came first.
    pub async fn write_secret(
        &self,
        name: SecretName,
        value: String,
        revision: Option<u64>,
    ) -> Result<u64, PortFailure> {
        let message = PortMessage::WriteSecret {
            name,
            value,
            revision,
        };
        match self.ask(message).await? {
            PortAnswer::Written { revision } => Ok(revision),
            answer => Err(unexpected("write_secret", &answer)),
        }
    }

    /// Removes the secret `name` if it is still at `revision`;
    /// [`PortRefusal::Conflict`] when another write came first.
    pub async fn remove_secret(&self, name: SecretName, revision: u64) -> Result<(), PortFailure> {
        self.done("remove_secret", PortMessage::RemoveSecret { name, revision })
            .await
    }

    /// Says that the request's call waits for the user of its conversation,
    /// for `title`, or with none that it no longer does.
    pub async fn wait_for_user(&self, title: Option<String>) -> Result<(), PortFailure> {
        self.done("wait_for_user", PortMessage::WaitForUser { title }).await
    }

    /// Sends `message` to whoever runs the core and answers what it made
    /// of it.
    pub async fn starter(&self, message: Value) -> Result<Value, PortFailure> {
        match self.ask(PortMessage::Starter { message }).await? {
            PortAnswer::Starter { answer } => Ok(answer),
            answer => Err(unexpected("starter", &answer)),
        }
    }

    /// Sends a message to an agent of a conversation
    /// ([`PortMessage::Send`]), and answers the agent that took it.
    pub async fn send_message(
        &self,
        conversation: ConversationId,
        agent: Option<NodeId>,
        id: TurnId,
        text: String,
        delivery: Delivery,
        labels: Labels,
        assignment: Option<TurnId>,
        facts: Map<String, Value>,
    ) -> Result<NodeId, PortFailure> {
        let message = PortMessage::Send { conversation, agent, id, text, delivery, labels, assignment, facts };
        match self.ask(message).await? {
            PortAnswer::Sent { agent } => Ok(agent),
            answer => Err(unexpected("send", &answer)),
        }
    }

    /// Where a turn stands ([`PortMessage::Turn`]); none when the agent does
    /// not hold its message, as when it left the queue without running.
    pub async fn turn(
        &self,
        conversation: ConversationId,
        agent: Option<NodeId>,
        turn: TurnId,
    ) -> Result<Option<TurnStanding>, PortFailure> {
        match self.ask(PortMessage::Turn { conversation, agent, turn }).await? {
            PortAnswer::Turn { turn } => Ok(turn),
            answer => Err(unexpected("turn", &answer)),
        }
    }

    /// Whether a conversation runs now, and its main agent's latest ended
    /// turn ([`PortMessage::Running`]).
    pub async fn running(&self, conversation: ConversationId) -> Result<(bool, Option<EndedTurn>), PortFailure> {
        match self.ask(PortMessage::Running { conversation }).await? {
            PortAnswer::Running { running, last_turn } => Ok((running, last_turn)),
            answer => Err(unexpected("running", &answer)),
        }
    }

    /// The agents of a conversation, the main agent first.
    pub async fn agents(&self, conversation: ConversationId) -> Result<Vec<AgentFacts>, PortFailure> {
        match self.ask(PortMessage::Agents { conversation }).await? {
            PortAnswer::Agents { agents } => Ok(agents),
            answer => Err(unexpected("agents", &answer)),
        }
    }

    /// Runs a command where an agent works ([`PortMessage::RunCommand`]).
    pub async fn run_command(
        &self,
        conversation: ConversationId,
        agent: Option<NodeId>,
        command: String,
        timeout: std::time::Duration,
        tail: u64,
        labels: Labels,
        assignment: Option<TurnId>,
    ) -> Result<CommandRun, PortFailure> {
        let timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX).max(1);
        let message = PortMessage::RunCommand { conversation, agent, command, timeout_ms, tail, labels, assignment };
        match self.ask(message).await? {
            PortAnswer::Ran { run } => Ok(run),
            answer => Err(unexpected("run_command", &answer)),
        }
    }

    /// Writes files into a conversation's scratch directory where an agent
    /// works, and answers each one's path.
    pub async fn write_scratch(
        &self,
        conversation: ConversationId,
        agent: Option<NodeId>,
        files: Vec<ScratchFile>,
    ) -> Result<Vec<String>, PortFailure> {
        match self.ask(PortMessage::WriteScratch { conversation, agent, files }).await? {
            PortAnswer::Paths { paths } => Ok(paths),
            answer => Err(unexpected("write_scratch", &answer)),
        }
    }

    /// The facts of a conversation; none when it is gone. It asks no device.
    pub async fn conversation(&self, conversation: ConversationId) -> Result<Option<ConversationFacts>, PortFailure> {
        match self.ask(PortMessage::Conversation { conversation }).await? {
            PortAnswer::Conversation { conversation } => Ok(conversation),
            answer => Err(unexpected("conversation", &answer)),
        }
    }

    /// A page of an agent's transcript, the main agent's for none.
    pub async fn transcript(
        &self,
        conversation: ConversationId,
        agent: Option<NodeId>,
        at: TranscriptAt,
    ) -> Result<TranscriptPage, PortFailure> {
        match self.ask(PortMessage::Transcript { conversation, agent, at }).await? {
            PortAnswer::Transcript { page } => Ok(*page),
            answer => Err(unexpected("transcript", &answer)),
        }
    }

    /// What the user's small model writes to `ask`.
    pub async fn ask_model(&self, conversation: ConversationId, ask: SmallAsk) -> Result<String, PortFailure> {
        match self.ask(PortMessage::AskModel { conversation, ask }).await? {
            PortAnswer::Asked { text } => Ok(text),
            answer => Err(unexpected("asked", &answer)),
        }
    }

    /// Whether the device where an agent works runs commands now.
    pub async fn reach(&self, conversation: ConversationId, agent: Option<NodeId>) -> Result<Reach, PortFailure> {
        match self.ask(PortMessage::Reach { conversation, agent }).await? {
            PortAnswer::Reach { reach } => Ok(reach),
            answer => Err(unexpected("reach", &answer)),
        }
    }

    /// Runs `script` on `device` with the request's command's standard
    /// output, and its standard input while `stdin`; answers its exit status.
    pub async fn run_on(
        &self,
        device: DeviceId,
        directory: Option<String>,
        script: String,
        stdin: bool,
    ) -> Result<u8, PortFailure> {
        match self.ask(PortMessage::RunOn { device, directory, script, stdin }).await? {
            PortAnswer::Exit { code } => Ok(code),
            answer => Err(unexpected("run_on", &answer)),
        }
    }

    /// Moves the request's conversation to `target`, or `agent` alone;
    /// answers the directory it works in now, none when it worked there
    /// already.
    pub async fn move_to(&self, target: ConversationTarget, agent: Option<NodeId>) -> Result<Option<String>, PortFailure> {
        match self.ask(PortMessage::Move { target, agent }).await? {
            PortAnswer::Moved { directory } => Ok(directory),
            answer => Err(unexpected("move", &answer)),
        }
    }

    /// Takes `device` back from the request's conversation.
    pub async fn leave_device(&self, device: DeviceId) -> Result<(), PortFailure> {
        match self.ask(PortMessage::LeaveDevice { device }).await? {
            PortAnswer::Done => Ok(()),
            answer => Err(unexpected("leave_device", &answer)),
        }
    }

    /// Sends `request`, and answers the vendor's response whatever its
    /// status; [`PortRefusal::Web`] when none came.
    pub async fn send(&self, request: WebRequest) -> Result<WebResponse, PortFailure> {
        match self.ask(PortMessage::SendRequest { request }).await? {
            PortAnswer::Response { response } => Ok(response),
            answer => Err(unexpected("send_request", &answer)),
        }
    }

    /// Starts the user's sign-in and answers the authorization URL, which
    /// the page opens in a new tab.
    pub async fn oauth_start(&self) -> Result<String, PortFailure> {
        match self.ask(PortMessage::OauthStart).await? {
            PortAnswer::AuthorizationUrl { url } => Ok(url),
            answer => Err(unexpected("oauth_start", &answer)),
        }
    }

    /// A live access token of the user's sign-in; [`PortRefusal::SignedOut`]
    /// when the user is not signed in.
    pub async fn oauth_token(&self) -> Result<String, PortFailure> {
        self.access_token(None).await
    }

    /// The access token of the user's sign-in as it is stored, for what it
    /// says of the account; none when the user is not signed in. It may have
    /// expired. It asks the vendor nothing, so a page state that reads it
    /// neither waits for the vendor nor fails with it.
    pub async fn oauth_stored_token(&self) -> Result<Option<String>, PortFailure> {
        match self.ask(PortMessage::OauthStoredToken).await {
            Ok(PortAnswer::AccessToken { token }) => Ok(Some(token)),
            Ok(answer) => Err(unexpected("oauth_stored_token", &answer)),
            Err(PortFailure::Refused(PortRefusal::SignedOut)) => Ok(None),
            Err(failure) => Err(failure),
        }
    }

    /// The access token to send in place of `refused`, which the vendor's
    /// resource server refused with 401: renewed now, or the current one
    /// when `refused` was already replaced. [`PortRefusal::SignedOut`] when
    /// the vendor refused the refresh token, which forgets the sign-in.
    pub async fn oauth_renew(&self, refused: &str) -> Result<String, PortFailure> {
        self.access_token(Some(refused.to_owned())).await
    }

    async fn access_token(&self, refused: Option<String>) -> Result<String, PortFailure> {
        match self.ask(PortMessage::OauthToken { refused }).await? {
            PortAnswer::AccessToken { token } => Ok(token),
            answer => Err(unexpected("oauth_token", &answer)),
        }
    }

    /// Signs the user out: the vendor revokes the tokens when it offers
    /// revocation, and the device forgets them either way.
    pub async fn oauth_sign_out(&self) -> Result<(), PortFailure> {
        self.done("oauth_sign_out", PortMessage::OauthSignOut).await
    }

    /// The models of `kind` of the user's provider entries, each with the
    /// entries that offer it.
    pub async fn media_models(&self, kind: MediaKind) -> Result<MediaListing, PortFailure> {
        match self.ask(PortMessage::MediaModels { kind }).await? {
            PortAnswer::MediaModels { listing } => Ok(listing),
            answer => Err(unexpected("media_models", &answer)),
        }
    }

    /// Makes the image `ask` names; [`PortRefusal::Media`] when none was
    /// made.
    pub async fn make_image(&self, ask: ImageAsk) -> Result<MadeImage, PortFailure> {
        match self.ask(PortMessage::MakeImage { ask }).await? {
            PortAnswer::Image { image } => Ok(image),
            answer => Err(unexpected("make_image", &answer)),
        }
    }

    /// Asks for the video `ask` names and answers the job the vendor took;
    /// [`PortRefusal::Media`] when none was taken.
    pub async fn make_video(&self, ask: VideoAsk) -> Result<AskedVideo, PortFailure> {
        match self.ask(PortMessage::MakeVideo { ask }).await? {
            PortAnswer::VideoAsked { asked } => Ok(asked),
            answer => Err(unexpected("make_video", &answer)),
        }
    }

    /// The request's job's next state, or its video; [`PortRefusal::Media`]
    /// when the job failed, expired or outlasted the call's bound.
    pub async fn video_progress(&self) -> Result<VideoStep, PortFailure> {
        match self.ask(PortMessage::VideoProgress).await? {
            PortAnswer::VideoProgress { step } => Ok(step),
            answer => Err(unexpected("video_progress", &answer)),
        }
    }

    /// Makes the audio `ask` names; [`PortRefusal::Media`] when none was
    /// made.
    pub async fn make_audio(&self, ask: AudioAsk) -> Result<MadeAudio, PortFailure> {
        match self.ask(PortMessage::MakeAudio { ask }).await? {
            PortAnswer::Audio { audio } => Ok(audio),
            answer => Err(unexpected("make_audio", &answer)),
        }
    }

    /// The voices of speech model `model`, narrowed by `search`;
    /// [`PortRefusal::Media`] when no entry can list them.
    pub async fn audio_voices(&self, model: String, search: Option<String>) -> Result<AudioVoices, PortFailure> {
        match self.ask(PortMessage::AudioVoices { model, search }).await? {
            PortAnswer::AudioVoices { voices } => Ok(voices),
            answer => Err(unexpected("audio_voices", &answer)),
        }
    }

    /// Opens the realtime session `ask` offers for a program on the port's
    /// device; [`PortRefusal::Realtime`] when none was opened.
    pub async fn start_realtime(&self, ask: RealtimeAsk) -> Result<RealtimeSession, PortFailure> {
        let message = PortMessage::StartRealtime { device: self.device.clone(), ask };
        match self.ask(message).await? {
            PortAnswer::RealtimeStarted { session } => Ok(session),
            answer => Err(unexpected("start_realtime", &answer)),
        }
    }

    /// Wakes the main agent of the request's conversation with `content`
    /// ([`PortMessage::TellAgent`]).
    pub async fn tell_agent(
        &self,
        id: impl Into<String>,
        at: Timestamp,
        subject: impl Into<String>,
        content: impl Into<String>,
    ) -> Result<(), PortFailure> {
        let message =
            PortMessage::TellAgent { id: id.into(), at, subject: subject.into(), content: content.into() };
        self.done("tell_agent", message).await
    }

    async fn work_change(
        &self,
        asked: &'static str,
        message: PortMessage,
    ) -> Result<u64, PortFailure> {
        match self.ask(message).await? {
            PortAnswer::WorkRevision { revision } => Ok(revision),
            answer => Err(unexpected(asked, &answer)),
        }
    }

    async fn done(&self, asked: &'static str, message: PortMessage) -> Result<(), PortFailure> {
        match self.ask(message).await? {
            PortAnswer::Done => Ok(()),
            answer => Err(unexpected(asked, &answer)),
        }
    }
}

fn unexpected(asked: &'static str, answer: &PortAnswer) -> PortFailure {
    PortFailure::Port(PortError::Unexpected {
        asked,
        answered: answer.name(),
    })
}

/// An rpc port's operations as port messages.
struct RpcMessages(Rc<dyn PluginTransport>);

impl PortTransport for RpcMessages {
    fn request(&self, request: PortRequest) -> LocalBoxFuture<'_, Result<PortResponse, PortError>> {
        Box::pin(async move {
            match self.0.request(PortMessage::Rpc { request }).await? {
                PortAnswer::Rpc { response } => Ok(response),
                answer => Err(PortError::Unexpected {
                    asked: "rpc",
                    answered: answer.name(),
                }),
            }
        })
    }
}

/// A switch that is on unless a message says otherwise.
fn yes() -> bool {
    true
}
