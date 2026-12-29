//! Devices: the list, pairing, and a device's log.

use std::collections::BTreeMap;

use jush_runner_protocol::direct::CANDIDATE_CHARS;
/// The STUN servers' URLs, which the product state names to the page.
pub use jush_runner_protocol::direct::{NotAStunUrl, StunUrl};
use jush_runner_protocol::wire::{
    AutostartUnavailable, DeviceArtifact, DeviceDownload, Elevation, ElevationOutcome, OperatingSystem, RunnerPlatform,
};
use jush_shared_types::{MAX_SAFE_INTEGER, Nullable, Timestamp};
use garde::Validate;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::rust::{double_option, unwrap_or_skip};

use crate::ids::DeviceId;
use crate::text::Trimmed;

/// How a device came to be: `user` for one its user paired, `managed` for
/// the user's Cloud.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    User,
    Managed,
}

serde_plain::derive_display_from_serialize!(DeviceKind);
serde_plain::derive_fromstr_from_deserialize!(DeviceKind);

/// How pages reach a paired device (`packages/web/src/direct/index.ts`): `automatic`, over a direct channel while its path is not worse
/// than the relay's; `direct`, over one whenever it connects, Prefer
/// P2P; `server`, never over one, Relay Only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeviceRoute {
    Automatic,
    Direct,
    Server,
}

serde_plain::derive_display_from_serialize!(DeviceRoute);
serde_plain::derive_fromstr_from_deserialize!(DeviceRoute);

/// The logo of a device's mark: its system's, Apple for macOS, the Windows logo,
/// for Linux its distribution's, or Tux for any other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeviceLogo {
    Apple,
    Windows,
    Ubuntu,
    Debian,
    Fedora,
    Arch,
    Centos,
    Redhat,
    Mint,
    Tux,
}

serde_plain::derive_display_from_serialize!(DeviceLogo);
serde_plain::derive_fromstr_from_deserialize!(DeviceLogo);

impl DeviceLogo {
    /// The logo of a device on `platform` whose runner last reported `os`:
    /// before its runner first connected, a Linux device's distribution is
    /// unknown, and it shows Tux.
    pub fn of(platform: RunnerPlatform, os: Option<&OperatingSystem>) -> Self {
        match platform {
            RunnerPlatform::Darwin => Self::Apple,
            RunnerPlatform::Win32 => Self::Windows,
            RunnerPlatform::Linux => {
                match os.and_then(|os| os.distribution.as_deref()) {
                    Some("ubuntu") => Self::Ubuntu,
                    Some("debian") => Self::Debian,
                    Some("fedora") => Self::Fedora,
                    Some("arch") => Self::Arch,
                    Some("centos") => Self::Centos,
                    Some("rhel") => Self::Redhat,
                    Some("linuxmint") => Self::Mint,
                    _ => Self::Tux,
                }
            }
        }
    }
}

/// A paired device's mark: its logo, and its number among the user's
/// devices of that logo, none before its runner first connected. The page
/// shows the number only while another device has the same logo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeviceMark {
    pub logo: DeviceLogo,
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<u32>")]
    pub number: Option<u32>,
}

/// Whether a device's runner serves it: `online` while its runner is
/// connected, `offline` otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeviceState {
    Online,
    Offline,
}

/// Whether a listed device's runner serves it: as [`DeviceState`], or
/// `updating` while it replaces itself with the backend's runner release
/// (`crates/runner/src/update.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ListedDeviceState {
    Online,
    Updating,
    Offline,
}

/// What came of a request that a device's Windows runner run elevated
/// (`POST /api/devices/{id}/elevation`): whether a User Account Control
/// prompt shows on its desktop. The device's elevation says later what came
/// of the prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DeviceElevation {
    pub outcome: ElevationOutcome,
}

/// A device as a core knows it: an id its program chose, the program's
/// settings of it, and what its runner last reported.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DeviceDto {
    pub id: DeviceId,
    /// The name the agents call it by; its id until the program names it.
    pub name: String,
    /// What the program says about it beside its system, which the agents
    /// that work there read.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    pub about: Option<String>,
    /// How bytes between it and another device, or a page
    /// (`packages/web/src/direct/index.ts`), may go.
    pub route: DeviceRoute,
    pub state: DeviceState,
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<Timestamp>")]
    pub last_seen_at: Option<Timestamp>,
    /// Its system's logo, with which a page draws it.
    pub logo: DeviceLogo,
    #[serde(flatten)]
    pub runner: DeviceRunner,
}

/// What a device's runner reported of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DeviceRunner {
    /// Linux until its runner first connected.
    pub platform: RunnerPlatform,
    /// The home directory; null until its runner first connected.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    pub home: Option<String>,
    /// The operating system; null until its runner first connected.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<OperatingSystem>")]
    pub os: Option<OperatingSystem>,
    /// The runner's release; null until its runner first connected.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    pub runner_version: Option<String>,
    /// What its artifact cache holds, kept while it is offline
    /// (`crates/runner-command-packages/src/cache.rs`).
    pub installed: Vec<DeviceArtifact>,
    /// What it downloads into that cache now and how far each came, while
    /// its runner is connected.
    pub downloading: Vec<DeviceDownload>,
}

/// A device as the web app lists it: the core's, with what the server keeps
/// of it and what only its page shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ListedDevice {
    pub id: DeviceId,
    pub kind: DeviceKind,
    pub name: String,
    pub claimed_at: Timestamp,
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<Timestamp>")]
    pub last_seen_at: Option<Timestamp>,
    pub state: ListedDeviceState,
    /// How much of a runner executable this backend has served it, while it
    /// serves one, as a device downloads its next runner ahead or updates
    /// (`crates/runner/src/update.rs`); null otherwise.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<u8>")]
    pub download_percent: Option<u8>,
    #[serde(flatten)]
    pub runner: DeviceRunner,
    /// Its mark; null for the Cloud.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<DeviceMark>")]
    pub mark: Option<DeviceMark>,
    /// How pages reach it (`packages/web/src/direct/index.ts`).
    pub route: DeviceRoute,
    /// What a person types in a terminal on a paired device to start its
    /// runner again; null for the Cloud.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    pub start_command: Option<String>,
    /// Why the device will not start its runner by itself after a restart, as
    /// its runner last reported it (`crates/runner/src/autostart.rs`); null
    /// when it does, or before its runner first said.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<AutostartUnavailable>")]
    pub autostart_unavailable: Option<AutostartUnavailable>,
    /// Whether its Windows runner runs elevated, as it last reported
    /// (`crates/runner/src/elevation.rs`); null on another system, or before
    /// it first said.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<Elevation>")]
    pub elevation: Option<Elevation>,
    /// Whether a prompt to elevate shows on its desktop now, while its runner
    /// is connected.
    pub elevation_prompt: bool,
    /// Whether it is revoked after staying offline past its grace window.
    #[serde(default)]
    pub ephemeral: bool,
    #[serde(default)]
    pub restricted: bool,
}

/// The commands that install and start the runner on a computer of each
/// system, which the Add Device dialog and `jush device install-command` show
/// as they are. They hold no credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InstallCommands {
    pub linux: String,
    pub macos: String,
    pub windows: String,
}

/// A core's devices, the first added first: its `GET /devices`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Devices {
    pub devices: Vec<DeviceDto>,
}

/// The server's `GET /devices`: the caller's paired devices, oldest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListedDevices {
    pub devices: Vec<ListedDevice>,
}

/// `POST /devices/claim`: the pairing code a waiting runner printed, spelled
/// in any case, with any spaces and dashes. When `replace` names a paired
/// device of the caller, the waiting runner takes that device's place instead
/// of creating a new one. When `ephemeral` is set, the device is revoked
/// automatically after staying offline past its grace window. When
/// `restricted` is set, the device cannot run account RPC commands, listen on
/// port forwards, receive synced skills, route provider requests, or serve as
/// a conversation's primary device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Claim {
    #[garde(length(chars, min = 1))]
    pub code: String,
    #[serde(default)]
    #[garde(skip)]
    pub replace: Option<DeviceId>,
    #[serde(default)]
    #[garde(skip)]
    pub ephemeral: bool,
    #[serde(default)]
    #[garde(skip)]
    pub restricted: bool,
}

/// `PATCH /devices/:id`: a paired device's new name, its route, its restricted
/// access level, or any combination; each applies when present.
#[derive(Debug, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChangeDevice {
    #[serde(default)]
    #[garde(inner(length(chars, min = 1)))]
    pub name: Option<Trimmed>,
    #[serde(default)]
    #[garde(skip)]
    pub route: Option<DeviceRoute>,
    #[serde(default)]
    #[garde(skip)]
    pub restricted: Option<bool>,
}

/// `{ device }`: the server's answer of a claim and of a change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListedDeviceAnswer {
    pub device: ListedDevice,
}

/// A core's `PATCH /devices/:id`: what the program sets of the device, each
/// that is present. The device's record is made when the core has none of it.
#[derive(Debug, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateDevice {
    #[serde(default)]
    #[garde(inner(length(chars, min = 1)))]
    pub name: Option<Trimmed>,
    /// The sentence about it, or null for none.
    #[serde(default, with = "double_option")]
    #[schemars(with = "Option<String>")]
    #[garde(inner(inner(custom(crate::not_blank))))]
    pub about: Option<Option<String>>,
    #[serde(default)]
    #[garde(skip)]
    pub route: Option<DeviceRoute>,
}

/// `{ device }`: a core's answer about one of its devices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeviceAnswer {
    pub device: DeviceDto,
}

/// A core's `POST /devices/:id/token`: the token a runner that dials the
/// process brings (`JUSH_DEVICE_TOKEN`), which ends the one before.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeviceTokenAnswer {
    pub token: String,
}

/// A core's `POST /devices/:id/announcements`: what the agents whose
/// conversations reach the device read once, before their next request.
#[derive(Debug, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnounceDevice {
    #[garde(custom(crate::not_blank))]
    pub text: String,
}

/// What the core asks the program that starts and stops its devices, on the
/// lane `LaneTarget::Devices`. A call whose lane closes goes again, under its
/// number, on the program's next one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DeviceCall {
    /// Work needs `device`, and no runner serves it.
    Start {
        #[garde(range(max = MAX_SAFE_INTEGER))]
        call: u64,
        #[garde(skip)]
        device: DeviceId,
    },
    /// Nobody used `device` for the time the program named.
    Stop {
        #[garde(range(max = MAX_SAFE_INTEGER))]
        call: u64,
        #[garde(skip)]
        device: DeviceId,
    },
}

/// How the program answers a [`DeviceCall`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeviceCallAnswer {
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub call: u64,
    /// Why it failed, in the program's words; absent when it did not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub error: Option<String>,
}

/// `POST /devices/:id/exec`: a script a program runs on the device outside
/// any conversation, as the agent's shell runs a command
/// (`crates/core-device-access/src/scripts.rs`). The answer comes once it
/// ended.
#[derive(Debug, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeviceExec {
    #[garde(custom(crate::not_blank))]
    pub script: String,
    /// The directory it starts in; absent for the home directory the
    /// device's runner reported.
    #[serde(default, with = "unwrap_or_skip")]
    #[schemars(with = "String")]
    #[garde(inner(length(min = 1)))]
    pub cwd: Option<String>,
    /// The variables it starts with, above the device's own.
    #[serde(default)]
    #[garde(custom(jush_command_protocol::environment))]
    pub env: BTreeMap<String, String>,
    /// What it reads on its standard input, which then ends.
    #[serde(default)]
    #[garde(skip)]
    pub stdin: String,
    /// How long it may run before it is stopped, in milliseconds; absent for
    /// as long as it runs.
    #[serde(default, with = "unwrap_or_skip")]
    #[schemars(with = "u64")]
    #[garde(range(min = 1, max = MAX_SAFE_INTEGER))]
    pub timeout_ms: Option<u64>,
}

/// `{ exitCode, output }`: the answer of `POST /devices/:id/exec`, the exit
/// status as the agent's shell reports one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DeviceExecResult {
    pub exit_code: i32,
    pub output: ExecOutput,
}

/// What a script printed, read as UTF-8 with an invalid byte as U+FFFD.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase")]
pub struct ExecOutput {
    #[garde(skip)]
    pub stdout: String,
    #[garde(skip)]
    pub stderr: String,
    /// The bytes missing from both: the middle a device leaves out past the
    /// 16 MiB of a job's output it keeps, and what could not be read from it.
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub left_out_bytes: u64,
}

/// Which of the page's two peers with a device a signaling message is about
/// (`crates/runner-direct/src/lib.rs`): the one for files and calls,
/// or the one for live views, which the runner makes without SCTP's
/// congestion window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DirectPeer {
    Files,
    Live,
}

/// A message the page sends on a device's direct channel signaling lane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum DirectRequest {
    /// The page's offer for a new peer, which replaces that peer.
    Offer {
        #[garde(skip)]
        peer: DirectPeer,
        #[garde(length(min = 1))]
        sdp: String,
    },
    /// A candidate the browser found after the peer's offer, the
    /// `candidate:` line as it gives it; the runner checks it too.
    Candidate {
        #[garde(skip)]
        peer: DirectPeer,
        #[garde(length(min = 1, max = CANDIDATE_CHARS))]
        candidate: String,
    },
    /// The page closed the peer: the runner closes its side.
    Close {
        #[garde(skip)]
        peer: DirectPeer,
    },
    /// A probe of the relay path, which measures it beside the `files`
    /// peer (`packages/web/src/direct/measure.ts`).
    Ping {
        #[garde(skip)]
        id: u32,
    },
}


/// A message the backend sends on a direct channel signaling lane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DirectMessage {
    /// The runner's answer to the page's last offer for `peer`.
    Answer { peer: DirectPeer, sdp: String },
    /// A candidate the runner found after its answer, such as the address a
    /// STUN server saw it at; it may come before the answer.
    Candidate { peer: DirectPeer, candidate: String },
    /// The runner's answer to the page's probe `id`.
    Pong { id: u32 },
    /// The runner did not answer the page's last offer for `peer`.
    Unanswered { peer: DirectPeer, code: Unanswered },
    /// The runner closed `peer`, since the user turned a plugin on or off:
    /// the page makes a new offer for it at once, whose introduction carries
    /// the user's streams as they are now.
    Closed { peer: DirectPeer },
}

/// Why an offer has no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Unanswered {
    /// The runner keeps as many peers as it may.
    Busy,
    /// The runner could not answer the offer.
    InvalidOffer,
    /// The runner did not answer within 10 seconds.
    Timeout,
}
