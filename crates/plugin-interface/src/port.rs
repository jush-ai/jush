//! The plugin's side of a request: every
//! operation is one message and one answer, carried by a transport the
//! plugin host supplies. A refusal is an answer too, so it crosses a wire as
//! data.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use jush_command_declarations::NativeOperation;
use jush_device_interface::{DeviceFile, DeviceRead, PortError, PortRequest, PortResponse, PortTransport, RpcPort};
use jush_shared_types::{B64Bytes, BlobRef, MediaKind, Timestamp};
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::ids::{DeviceId, WorkspaceId};
use jush_web_api_protocol::work::{CreateWorkTab, Work};

use crate::{
    AskedVideo, AudioAsk, AudioVoices, ImageAsk, MadeAudio, MadeImage, MediaListing, MediaRefusal, PluginId, RealtimeAsk, RealtimeRefusal,
    RealtimeSession, Scope, SecretName, StoredSecret, VideoAsk, VideoStep, WebFailure, WebRequest, WebResponse,
};
use futures_util::future::LocalBoxFuture;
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
#[derive(Debug, Clone, Serialize, Deserialize)]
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
    /// Every value of the plugin's for the user whose key starts with
    /// `prefix`.
    ListValues {
        prefix: String,
    },
    /// Makes every change of the plugin's values, or none of them when one
    /// is no longer at the revision its change names.
    ChangeValues {
        changes: Vec<ValueChange>,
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
    /// Reads paths on the request's conversation's primary device, if it is
    /// running, without waking it.
    ReadDeviceFiles {
        reads: Vec<DeviceRead>,
    },
    /// Reads the directory `path` on the device of a command request's job,
    /// against the job's directory: every file below it as one of the user's
    /// blobs. A file or a directory whose name is in `except`, in any case, is
    /// left out.
    ReadJobDirectory {
        path: String,
        except: Vec<String>,
    },
    /// Writes `files` as the new directory `name` in the directory of a command
    /// request's job, on the job's device. What is there already stays, and
    /// the operation is refused.
    WriteJobDirectory {
        name: String,
        files: Vec<DirectoryFile>,
    },
    /// The plugin's page state of `scope` changed: the user's, or the
    /// request's conversation's.
    Changed {
        scope: Scope,
    },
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
        revision: u64,
        value: Value,
    },
    /// The request's conversation's work, with only the tabs of the
    /// plugin's own tab kinds.
    WorkTabs,
    /// The user's workspaces, and the one the request's conversation is in.
    Workspaces,
    /// The user's paired devices, each with whether its runner is connected.
    Devices,
    /// The commit `url`'s default branch points to, as the user's paired
    /// device `device` reads it with its own `git`
    /// (`crates/backend-device-access/src/device_git.rs`).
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
        revision: Option<u64>,
    },
    /// Removes the secret `name` if its revision is still `revision`.
    RemoveSecret {
        name: SecretName,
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
    /// Revokes the user's sign-in at the vendor when it offers revocation,
    /// and forgets it either way.
    OauthSignOut,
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
#[derive(Debug, Clone, Serialize, Deserialize)]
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
    /// The secret's new revision.
    Written {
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
    /// What the directory a command named holds.
    JobDirectory {
        directory: JobDirectory,
    },
    /// The full path of the directory written, as its device writes it.
    JobDirectoryWritten {
        path: String,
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
    Workspaces {
        workspaces: Workspaces,
    },
    Devices {
        devices: Vec<DeviceName>,
    },
    GitHead {
        commit: String,
    },
    GitTree {
        tree: GitTree,
    },
    /// The work's revision once a change is in it.
    WorkRevision {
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
            Self::JobDirectory { .. } => "job_directory",
            Self::JobDirectoryWritten { .. } => "job_directory_written",
            Self::Done => "done",
            Self::Called { .. } => "called",
            Self::Reports { .. } => "reports",
            Self::Device { .. } => "device",
            Self::Report { .. } => "report",
            Self::Work { .. } => "work",
            Self::Workspaces { .. } => "workspaces",
            Self::Devices { .. } => "devices",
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
            Self::Refused { .. } => "refused",
        }
    }
}

/// What a plugin's package on a device last reported of a conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StoredReport {
    /// The package's own count of its changes.
    pub revision: u64,
    pub value: Value,
}

/// What a plugin's package on `device` last reported of a conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeviceReport {
    pub device: DeviceId,
    pub report: StoredReport,
}

/// One change of a plugin's value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ValueChange {
    /// Writes `key` if its revision is still `revision`; none for a value
    /// that does not exist yet. `blobs` are the blobs the value names, which
    /// stay while it names them.
    Write {
        key: String,
        value: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revision: Option<u64>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        blobs: Vec<BlobRef>,
    },
    /// Removes `key` if its revision is still `revision`.
    Remove { key: String, revision: u64 },
}

/// A directory of a device as a command read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobDirectory {
    /// In the order of their paths.
    pub files: Vec<DirectoryFile>,
    /// The bytes of the files together.
    pub size: u64,
    /// The paths in it that were left out.
    pub left_out: Vec<String>,
    /// Whether the device keeps which files are executable; where it does
    /// not, as on Windows, none of `files` is.
    pub keeps_executable: bool,
}

/// A stored value and the revision a write of it names.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StoredValue {
    pub value: Value,
    pub revision: u64,
}

/// A directory the plugin keeps on every device its user's jobs run on, or
/// only on those the jobs of one workspace's conversations run on
/// (`crates/backend-device-access/src/plugin_files.rs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeviceDirectory {
    /// 1 to 64 lowercase letters, digits and hyphens.
    pub name: String,
    pub files: Vec<DirectoryFile>,
    /// The workspace whose conversations' devices receive it; none for every
    /// device's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<WorkspaceId>,
}

/// The user's workspaces, in the user's order, and the one a request's
/// conversation is in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Workspaces {
    pub workspaces: Vec<WorkspaceName>,
    /// None for a request of no conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<WorkspaceId>,
}

/// A paired device of the user's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeviceName {
    pub id: DeviceId,
    pub name: String,
    /// Its runner is connected.
    pub online: bool,
    /// Restricted devices cannot fetch skills.
    #[serde(default)]
    pub restricted: bool,
}

/// A commit's tree as a device's `git` read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GitTree {
    pub commit: String,
    /// Every file of the tree.
    pub entries: Vec<GitEntry>,
    /// The files that were asked for, by path.
    pub files: Vec<GitFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GitEntry {
    /// In the repository, with `/` between its parts.
    pub path: String,
    pub executable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GitFile {
    pub path: String,
    /// The user's blob that holds its bytes.
    pub blob: BlobRef,
}

/// Why a device's `git` answered nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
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

/// A workspace and its name as Jush's commands say it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkspaceName {
    pub id: WorkspaceId,
    pub name: String,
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

    /// Refuses a set that holds a directory twice, or a name or a file path
    /// that breaks its rule. Two directories of one name and different files
    /// are two directories, such as a skill's version in use and the one it
    /// replaced.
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
            if !names.insert(directory.device_name()) {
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DirectoryFile {
    /// Relative, with `/` between its parts.
    pub path: String,
    pub executable: bool,
    pub blob: BlobRef,
}

/// Where a directory of the set is on every device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DirectoryPath {
    pub name: String,
    /// Below the device's home, as `~/.jush/plugins/skills/tdd-9f2c1a7b3e40`.
    pub path: String,
}

/// What a package call does on the device, which decides whether it wakes a
/// stopped Cloud and whether it is activity (`backend-user-shard`'s
/// `crates/backend-user-shard/src/lifecycle/mod.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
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
    /// A directory a command named cannot be read or written, and why.
    #[error("{message}")]
    Directory { message: String },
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
/// Its package calls, its report and the tabs it mirrors are of one device
/// of the request's conversation: the request's own, unless [`Self::on`]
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

    /// The port of the same request whose package calls, report and
    /// mirrored tabs are on `device`, which the conversation must reach.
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

    /// The plugin's values whose keys start with `prefix`, by their whole
    /// keys.
    pub async fn values(&self, prefix: &str) -> Result<BTreeMap<String, StoredValue>, PortFailure> {
        match self.ask(PortMessage::ListValues { prefix: prefix.to_owned() }).await? {
            PortAnswer::Values { values } => Ok(values),
            answer => Err(unexpected("list_values", &answer)),
        }
    }

    /// Makes every one of `changes`, or none of them:
    /// [`PortRefusal::Conflict`] when another write of one of the values came
    /// first.
    pub async fn change_values(&self, changes: Vec<ValueChange>) -> Result<(), PortFailure> {
        self.done("change_values", PortMessage::ChangeValues { changes }).await
    }

    /// Writes `key` if it is still at `revision`, none for a new value;
    /// [`PortRefusal::Conflict`] when another write came first.
    pub async fn write_value(
        &self,
        key: impl Into<String>,
        value: Value,
        revision: Option<u64>,
    ) -> Result<(), PortFailure> {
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
    ) -> Result<(), PortFailure> {
        let key = key.into();
        self.change_values(vec![ValueChange::Write { key, value, revision, blobs }]).await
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

    /// Reads `reads` on the conversation's primary device, one answer per read;
    /// [`PortRefusal::NotRunning`] when the device is not running.
    pub async fn read_device_files(
        &self,
        reads: Vec<DeviceRead>,
    ) -> Result<Vec<DeviceFile>, PortFailure> {
        match self.ask(PortMessage::ReadDeviceFiles { reads }).await? {
            PortAnswer::DeviceFiles { files } => Ok(files),
            answer => Err(unexpected("read_device_files", &answer)),
        }
    }

    /// Reads the directory `path` of a command's job, without the files and
    /// directories named in `except`.
    pub async fn read_job_directory(&self, path: String, except: Vec<String>) -> Result<JobDirectory, PortFailure> {
        match self.ask(PortMessage::ReadJobDirectory { path, except }).await? {
            PortAnswer::JobDirectory { directory } => Ok(directory),
            answer => Err(unexpected("read_job_directory", &answer)),
        }
    }

    /// Writes `files` as the new directory `name` in the directory of a
    /// command's job, and answers its full path.
    pub async fn write_job_directory(&self, name: String, files: Vec<DirectoryFile>) -> Result<String, PortFailure> {
        match self.ask(PortMessage::WriteJobDirectory { name, files }).await? {
            PortAnswer::JobDirectoryWritten { path } => Ok(path),
            answer => Err(unexpected("write_job_directory", &answer)),
        }
    }

    /// Removes `key` if it is still at `revision`;
    /// [`PortRefusal::Conflict`] when another write came first.
    pub async fn remove_value(
        &self,
        key: impl Into<String>,
        revision: u64,
    ) -> Result<(), PortFailure> {
        let key = key.into();
        self.change_values(vec![ValueChange::Remove { key, revision }]).await
    }

    /// Marks the plugin's page state of `scope` as changed, so the pages
    /// that show it read it again; [`PortRefusal::NoConversation`] for the
    /// conversation scope of a request without one.
    pub async fn changed(&self, scope: Scope) -> Result<(), PortFailure> {
        self.done("changed", PortMessage::Changed { scope }).await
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

    /// The user's paired devices.
    pub async fn devices(&self) -> Result<Vec<DeviceName>, PortFailure> {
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

    /// The user's workspaces, and the one the request's conversation is in.
    pub async fn workspaces(&self) -> Result<Workspaces, PortFailure> {
        match self.ask(PortMessage::Workspaces).await? {
            PortAnswer::Workspaces { workspaces } => Ok(workspaces),
            answer => Err(unexpected("workspaces", &answer)),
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
