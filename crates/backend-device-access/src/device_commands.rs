//! The product's `jush device` group: commands on the devices a conversation
//! reaches.
//!
//! - `list` lists the user's devices, each with what it is to the calling
//!   conversation.
//! - `current` names its primary device.
//! - `shell --device` runs a script on one of them as one job there, attaching
//!   it first when the conversation does not reach it.
//! - `install-command` prints the command that installs the runner on a
//!   computer.
//! - `pair` pairs the computer whose installer shows a code and attaches it,
//!   optionally replacing an existing paired device in place (`--replace`) or
//!   marking it ephemeral (`--ephemeral`).
//! - `revoke` revokes a paired device by name or id, whether online or offline
//!   (main agent only).
//! - `attach` attaches a device at once.
//! - `detach` detaches a device at once, stopping the conversation's commands
//!   there except those of a subagent that works there.
//! - `move` makes a device and a directory where the calling agent works, at
//!   once, and answers once it is made: the main agent's moves the
//!   conversation, a subagent's moves only that subagent, as its `jush agent
//!   cwd` does, and the device stays unattached, reached through it.
//!
//! A call that names a device the conversation does not reach attaches it,
//! asking nothing, as the user attaches one on the page. Pairing attaches the
//! computer the agent paired.
//!
//! A `shell` job carries its invoking job's command context, caller and
//! commands. Its standard input and output are the calling command's. A script
//! read from stdin leaves the job none. The relayed pipes' far ends become the
//! job's device, so the bytes flow between the two devices through the
//! backend's pipes, never through a runner socket, and move to the two
//! runners' direct channel when they may talk directly. Like the agent's own jobs,
//! its admission installs the user's device directories there before it starts
//! and tells the shard when it ended.
//!
//! An agent pairs a computer it reaches without the user typing the code:
//!
//! 1. It runs the command `install-command` prints, the one Add Device shows,
//!    on the computer.
//! 2. It reads the pairing code the installer shows.
//! 3. It passes the code to `pair`, which claims it for the conversation's user
//!    as Add Device does and attaches the new device.
//!
//! The exchange looks like this:
//!
//! ```text
//! agent                          the computer                   backend
//!   | ssh ... '<install command>' -> runner starts, waits
//!   | <-- "Enter this pairing code in Add Device: WCXP-..."
//!   | jush device pair WCXP-... -----------------------------------> claim
//!   |                              runner gets its device token <-+
//!   | <-- "Paired as DESKTOP-PLU; attached as DESKTOP-PLU"
//! ```

use std::collections::BTreeMap;
use std::future::Future;
use std::rc::{Rc, Weak};

use jush_runner_protocol::pairs::PairRoute;
use jush_backend_database::conversation_index::{
    AttachedDeviceRecord, ExecutionTarget, RecordChange,
};
use jush_runner_client::{CallStreams, JobEnd, JobStart, Pipe, RemoteJob, Withdrawal};
use jush_command_declarations::MAX_STDIN_BODY;
use jush_device_interface::{
    Call, GroupBuilder, LeafBuilder, ProcessEnd, RpcError,
    RpcInvocation, RpcPort, TypedRpc,
};
use jush_web_api_protocol::conversations::ConversationTarget;
use jush_shared_types::{
    StreamKind, Timestamp,
    output::{Cell, Fields, Table, warning},
};
use jush_backend_runners::claims::{ClaimOptions, ClaimRefusal};
use jush_backend_runners::install::install_commands;
use jush_web_api_protocol::devices::{DeviceKind, DeviceState};
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use futures_util::future::LocalBoxFuture;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::{DeviceShard, root_of};
use crate::machine::Machine;
use crate::access::{DeviceRole, JobAgent, ReachableDevice};
use crate::transition::ChangeRefusal;

const SUMMARY: &str =
    "The devices this conversation reaches: list them with their machines and how busy each is, show one in full or the primary one, stream bytes to or from another, pair or replace a computer (optionally ephemeral), revoke a paired device, attach or detach one, move where you work to another device or directory, forward a port from one device to another.";

/// The group's entry in the model's capability index.
const ENTRY: &str = "Devices and their machines: list, show, stream bytes between two, attach, detach, move where you work, forward ports, pair, revoke.";

const MOVE_SUMMARY: &str = "Make another device where you work, or another directory there: `jush device move <device> <directory>`, the device by name or id from `jush device list` (`Cloud` for the user's Cloud), the directory an absolute path there. The main agent moves the conversation without asking the device: the directory is taken as typed and created by the first command there, a mistyped one too, and the device it leaves stays attached. A subagent moves only itself, to a directory that exists, and attaches nothing: a device only it works on is the conversation's while it works there. The move applies at once: commands already running finish where they are, every later command runs there.";

const ATTACH_SUMMARY: &str = "Attach one of the user's devices or the Cloud to this conversation, by name or id from `jush device list`, so a `shell` call's `device` reaches it; that call, `jush device shell` and the main agent's `jush device move` attach one themselves.";

const INSTALL_COMMAND_SUMMARY: &str = "The command that installs the runner on a computer, as Add Device shows it; run it there and pass the pairing code it shows to `jush device pair`.";

const PAIR_SUMMARY: &str = "Pair the computer whose installer shows `<code>` with the user's account and attach it to this conversation, so a `shell` call's `device` reaches it. With `--replace <device>` (main agent only), bind the waiting runner into an existing paired device's slot so it keeps its id, name, projects, conversations and port forwards while rotating its token. With `--ephemeral`, revoke the device automatically after staying offline for 10 minutes. With `--restricted`, block the device from calling account commands (credentials, other devices, conversations, agents, schedules, providers, attachments), starting outbound port forwards, receiving synced skills, fetching skills, routing provider requests, or serving as a conversation's primary device.";

const REVOKE_SUMMARY: &str = "Revoke a paired device, by name or id from `jush device list`, whether online or offline (main agent only). Its projects go with it while their files and conversations stay; if its runner is connected, the runner removes itself. Refused for the Cloud and for this conversation's primary device (move first).";

const DETACH_SUMMARY: &str = "Detach an attached device, by name or id from `jush device list`, at once; this conversation's commands that run there end, except those of a subagent that works there.";

const LIST_SUMMARY: &str = "List the user's devices and the Cloud, each with what it is to this conversation: name, id, status (a stopped Cloud wakes for work), role (primary, attached, subagent for a device only a subagent works on, or none), its system, CPU, memory and disk with how busy each is now, and the directory commands start in. A `shell` call's `device`, `jush device shell --device` and `jush device move` take any of them; all but a subagent's move attach one the conversation does not reach.";

const SHOW_SUMMARY: &str = "Show one device of `jush device list`, by name or id, in full: its system, processor, GPUs, memory, disk, uptime and runner release, with how busy it is now.";

const CURRENT_SUMMARY: &str = "Show the primary device, where a `shell` call without `device` runs: its name, id, status, project and directory.";

const SHELL_SUMMARY: &str = "Stream bytes between this device and another one's bash, as ssh does; to run a script on a device, a `shell` call with `device` runs it without this device in between. `jush device shell --device <name|id> <script>`, or without the script argument, the script on stdin, so one with quotes of its own needs no escaping (`jush device shell --device ci <<'EOF'` … `EOF`). Any device `jush device list` shows: one this conversation does not reach is attached first. The script starts in that device's directory, which `jush device list` shows and no `cd` changes. With a script argument, this command's stdin and stdout are the script's, byte-faithfully and streaming, so archives pipe cleanly both ways (`jush device shell --device ci \"tar c -C /work .\" | tar x`, `tar c . | jush device shell --device ci \"tar x -C /work\"`); a script read from stdin has no stdin of its own. stderr and the exit code pass through.";

/// The input of a leaf that takes none, such as `jush device list`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoArgs {}

/// The input of `jush device show`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ShowArgs {
    /// Device name or id from jush device list
    device: String,
}

/// The input of `jush device attach`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AttachArgs {
    /// Device name or id from jush device list
    device: String,
}

/// A system the runner installs on.
#[derive(Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum System {
    Linux,
    Macos,
    Windows,
}

/// The input of `jush device install-command`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct InstallCommandArgs {
    /// Print only this system's command, bare, as `$(…)` takes it; without
    /// it, each system's, labelled
    system: Option<System>,
}

/// The input of `jush device pair`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PairArgs {
    /// The pairing code the computer's installer shows
    #[schemars(length(min = 1))]
    code: String,
    /// Replace this paired device (name or id from jush device list) in place instead of creating a new one (main agent only)
    replace: Option<String>,
    /// Revoke the paired device automatically after staying offline for 10 minutes
    ephemeral: Option<bool>,
    /// Restrict this paired device to attach-only execution with no account RPC commands, outbound port forwards, synced skills, skill fetching, or provider routing
    restricted: Option<bool>,
}

/// The input of `jush device revoke`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RevokeArgs {
    /// Paired device name or id from jush device list
    device: String,
}

/// The input of `jush device move`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MoveArgs {
    /// Device name or device id from jush device list; Cloud for the user's Cloud
    device: String,
    /// An absolute directory on that device: the main agent's is created by its first command there, a subagent's must exist
    #[schemars(length(min = 1))]
    directory: String,
}

/// The input of `jush device detach`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DetachArgs {
    /// Device name or device id from jush device list
    device: String,
}

/// The input of `jush device shell`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ShellArgs {
    /// Device name or device id from jush device list; Cloud for the user's Cloud
    device: String,
    /// One quoted shell script argument, to which stdin is streamed; without
    /// it, stdin is the script
    #[schemars(length(min = 1))]
    script: Option<String>,
}

/// Only a script argument leaves the pipe on stdin for the target. Without
/// one the backend has to read the script before the target can run.
pub fn call_streams(
    path: &[String],
    args: &serde_json::Map<String, serde_json::Value>,
) -> CallStreams {
    if path == [jush_device_interface::JUSH_ROOT, "device", "shell"] {
        CallStreams::Forwarded {
            stdin: args.get("script").is_some_and(serde_json::Value::is_string),
        }
    } else {
        CallStreams::Local
    }
}

/// The `device` group, whose handlers act in `shard`.
pub fn device_group(shard: Weak<dyn DeviceShard>) -> GroupBuilder {
    GroupBuilder::new("device", SUMMARY)
        .index_entry(ENTRY)
        .group(crate::forward_commands::forward_group(shard.clone()))
        .leaf(
            LeafBuilder::rpc("list", LIST_SUMMARY)
                .input::<NoArgs>()
                .json_output::<Vec<ListedDevice>>()
                .bind(TypedRpc::new(verb(shard.clone(), list))),
        )
        .leaf(
            LeafBuilder::rpc("show", SHOW_SUMMARY)
                .input::<ShowArgs>()
                .positionals(["device"])
                .json_output::<ListedDevice>()
                .bind(TypedRpc::new(verb(shard.clone(), show))),
        )
        .leaf(
            LeafBuilder::rpc("current", CURRENT_SUMMARY)
                .input::<NoArgs>()
                .json_output::<CurrentDevice>()
                .bind(TypedRpc::new(verb(shard.clone(), current))),
        )
        .leaf(
            LeafBuilder::rpc("shell", SHELL_SUMMARY)
                .input::<ShellArgs>()
                .positionals(["script"])
                .failure_output("writes the reason to stderr and exits non-zero (127 when the device cannot run bash)")
                .bind(TypedRpc::new(verb(shard.clone(), shell))),
        )
        .leaf(
            LeafBuilder::rpc("install-command", INSTALL_COMMAND_SUMMARY)
                .input::<InstallCommandArgs>()
                .bind(TypedRpc::new(verb(shard.clone(), install_command))),
        )
        .leaf(
            LeafBuilder::rpc("pair", PAIR_SUMMARY)
                .input::<PairArgs>()
                .positionals(["code"])
                .bind(TypedRpc::new(verb(shard.clone(), pair))),
        )
        .leaf(
            LeafBuilder::rpc("revoke", REVOKE_SUMMARY)
                .input::<RevokeArgs>()
                .positionals(["device"])
                .bind(TypedRpc::new(verb(shard.clone(), revoke))),
        )
        .leaf(
            LeafBuilder::rpc("attach", ATTACH_SUMMARY)
                .input::<AttachArgs>()
                .positionals(["device"])
                .bind(TypedRpc::new(verb(shard.clone(), attach))),
        )
        .leaf(
            LeafBuilder::rpc("detach", DETACH_SUMMARY)
                .input::<DetachArgs>()
                .positionals(["device"])
                .bind(TypedRpc::new(verb(shard.clone(), detach))),
        )
        .leaf(
            LeafBuilder::rpc("move", MOVE_SUMMARY)
                .input::<MoveArgs>()
                .positionals(["device", "directory"])
                .bind(TypedRpc::new(verb(shard, move_to))),
        )
}

/// A device a device name or id names: the device, and the name the user
/// knows it by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedDevice {
    pub device: DeviceId,
    pub name: String,
    /// Whether it is the user's Cloud.
    pub cloud: bool,
    /// Whether this paired device is restricted.
    pub restricted: bool,
}

/// The device `wanted` names, as a command's device argument names it.
///
/// Of the devices it may stand for, the first in this order wins:
///
/// 1. A device of the conversation, by the name it goes by there or its id.
/// 2. A device, by its id.
/// 3. A paired device, by its name.
/// 4. The user's Cloud, by `Cloud`, which makes its device on its first use.
pub async fn resolve_device(
    shard: &dyn DeviceShard,
    conversation: &ConversationId,
    wanted: &str,
) -> Result<NamedDevice, RpcError> {
    devices_named(shard, conversation, wanted)
        .await?
        .into_iter()
        .next()
        .ok_or_else(|| RpcError::Failed(format!("{wanted}: no device of this name or id (see `jush device list`)")))
}

/// Resolves `wanted` for destructive lifecycle operations (`revoke`,
/// `pair --replace`): an exact device id always wins, while multiple devices
/// sharing the same name are refused so the caller picks the exact id from
/// `jush device list`.
async fn resolve_unique_device(
    shard: &dyn DeviceShard,
    conversation: &ConversationId,
    wanted: &str,
) -> Result<NamedDevice, RpcError> {
    let matches = devices_named(shard, conversation, wanted).await?;
    if let Some(exact) = matches.iter().find(|each| each.device.as_str() == wanted) {
        return Ok(exact.clone());
    }
    match matches.len() {
        0 => Err(RpcError::Failed(format!(
            "{wanted}: no device of this name or id (see `jush device list`)"
        ))),
        1 => Ok(matches.into_iter().next().expect("length checked")),
        _ => {
            let ids = matches
                .iter()
                .map(|each| each.device.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            Err(RpcError::Failed(format!(
                "{wanted}: multiple devices share this name ({ids}); pass the device id from `jush device list`"
            )))
        }
    }
}

/// The device `named` as the conversation reaches it, for a `shell` call that
/// runs there (`crates/agent-tools/src/product.rs`).
///
/// A device the conversation does not reach yet, or reaches only through a
/// subagent, is attached first. Such calls take turns
/// ([`ConversationSlot::bringing`](crate::access::ConversationSlot)).
pub async fn call_device(
    shard: &dyn DeviceShard,
    conversation: &ConversationId,
    named: &NamedDevice,
) -> Result<ReachableDevice, String> {
    let reached = async || {
        reachable(shard, conversation)
            .await
            .map(|devices| {
                devices
                    .into_iter()
                    .find(|each| each.device == named.device && each.role != DeviceRole::Agent)
            })
            .map_err(|error| error.to_string())
    };
    if let Some(device) = reached().await? {
        return Ok(device);
    }
    let _turn = shard.conversations().slot(conversation).bringing.acquire().await;
    // Another call brought it in while this one waited for its turn.
    if let Some(device) = reached().await? {
        return Ok(device);
    }
    attach_device(shard, conversation, &named.device, &named.name)
        .await
        .map_err(|error| error.to_string())?;
    reached()
        .await?
        .ok_or_else(|| format!("{}: not reachable from this conversation (see `jush device list`)", named.name))
}

/// Each of the user's devices `wanted` may name, in [`resolve_device`]'s order.
async fn devices_named(
    shard: &dyn DeviceShard,
    conversation: &ConversationId,
    wanted: &str,
) -> Result<Vec<NamedDevice>, RpcError> {
    let failed = |error: jush_backend_database::StorageError| RpcError::Failed(error.to_string());
    let control = shard.control();
    let mut found: Vec<NamedDevice> = Vec::new();
    let mut push = |named: NamedDevice| {
        if !found.iter().any(|each| each.device == named.device) {
            found.push(named);
        }
    };
    let cloud = control.managed_device(shard.user().clone()).await.map_err(failed)?;
    let is_cloud = |device: &DeviceId| cloud.as_ref().is_some_and(|cloud| cloud.id == *device);
    let paired = control.paired_devices(shard.user().clone()).await.map_err(failed)?;
    let is_restricted = |device: &DeviceId| paired.iter().any(|record| record.id == *device && record.restricted);
    for reached in reachable(shard, conversation).await? {
        if reached.name == wanted || reached.device.as_str() == wanted {
            push(NamedDevice {
                cloud: is_cloud(&reached.device),
                restricted: is_restricted(&reached.device),
                name: if is_cloud(&reached.device) { "Cloud".to_owned() } else { reached.name },
                device: reached.device,
            });
        }
    }
    for device in paired.iter().filter(|device| device.id.as_str() == wanted || device.name == wanted) {
        push(NamedDevice {
            device: device.id.clone(),
            name: device.name.clone(),
            cloud: false,
            restricted: device.restricted,
        });
    }
    let cloud = match cloud {
        Some(cloud) if cloud.id.as_str() == wanted => Some(cloud),
        _ if wanted == "Cloud" => Some(shard.cloud_shard().cloud_device().await.map_err(failed)?),
        _ => None,
    };
    if let Some(cloud) = cloud {
        push(NamedDevice {
            device: cloud.id,
            name: "Cloud".to_owned(),
            cloud: true,
            restricted: false,
        });
    }
    Ok(found)
}

/// A handler over the live shard; a call after the shard closed fails.
pub(crate) fn verb<A, F, Fut>(
    shard: Weak<dyn DeviceShard>,
    run: F,
) -> impl Fn(Call<A>, RpcPort) -> LocalBoxFuture<'static, Result<u8, RpcError>>
where
    A: 'static,
    F: Fn(Rc<dyn DeviceShard>, Call<A>, RpcPort) -> Fut + Clone + 'static,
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

/// The user's devices, each by the name `jush device list` gives it.
pub(crate) struct DeviceNames(Vec<jush_backend_database::devices::DeviceRecord>);

impl DeviceNames {
    /// The name of device `id`: `Cloud` for the Cloud, the id for a device the
    /// user no longer has.
    pub(crate) fn name(&self, id: &DeviceId) -> String {
        self.0
            .iter()
            .find(|device| device.id == *id)
            .map(|device| match device.kind {
                DeviceKind::Managed => "Cloud".to_owned(),
                DeviceKind::User => device.name.clone(),
            })
            .unwrap_or_else(|| id.to_string())
    }

    /// How the runners of devices `one` and `other` may talk; through the
    /// relay only when either is gone.
    fn pair_route(&self, one: &str, other: &str) -> PairRoute {
        let find = |id: &str| self.0.iter().find(|device| device.id.as_str() == id);
        find(one)
            .zip(find(other))
            .map_or(PairRoute::Relay, |(one, other)| one.pair_route(other))
    }
}

/// The user's devices, paired devices and the Cloud, for naming them.
pub(crate) async fn device_names(shard: &dyn DeviceShard) -> Result<DeviceNames, RpcError> {
    let control = shard.control();
    let failed = |error: jush_backend_database::StorageError| RpcError::Failed(error.to_string());
    let mut devices = control.paired_devices(shard.user().clone()).await.map_err(failed)?;
    devices.extend(control.managed_device(shard.user().clone()).await.map_err(failed)?);
    Ok(DeviceNames(devices))
}

pub fn conversation_of(invocation: &RpcInvocation) -> Result<ConversationId, RpcError> {
    ConversationId::try_from(invocation.context.conversation.as_str())
        .map_err(|_| RpcError::Failed("this session has no conversation".into()))
}

/// The devices the calling conversation reaches.
pub async fn reachable(
    shard: &dyn DeviceShard,
    conversation: &ConversationId,
) -> Result<Vec<ReachableDevice>, RpcError> {
    shard
        .conversation_devices(conversation)
        .await
        .map_err(|error| RpcError::Failed(error.to_string()))
}

/// The device of `devices` that `wanted` names: its name, or else its device's
/// id.
pub(crate) fn named_device<'a>(
    devices: &'a [ReachableDevice],
    wanted: &str,
) -> Option<&'a ReachableDevice> {
    devices
        .iter()
        .find(|reached| reached.name == wanted)
        .or_else(|| devices.iter().find(|reached| reached.device.as_str() == wanted))
}

/// A device as `jush device list` lists it.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ListedDevice {
    /// The name `--device` takes: the one this conversation reaches it by,
    /// `Cloud` for the Cloud.
    name: String,
    /// Its device's id, which `--device` takes too.
    id: String,
    /// `online`, `updating`, `offline`, or `stopped` for a Cloud that wakes
    /// for work.
    status: &'static str,
    /// What it is to this conversation: `primary`, `attached`, or `subagent`
    /// for a device only a subagent works on; null for none.
    role: Option<&'static str>,
    /// Where a shell there starts; null for a device the conversation does
    /// not reach, or one whose directory is not known yet.
    directory: Option<String>,
    #[serde(flatten)]
    machine: Machine,
    /// The runner release it last connected with; null before its first.
    runner: Option<String>,
    /// When its runner was last connected; null before its first.
    last_seen: Option<Timestamp>,
    /// Whether this paired device is revoked automatically after staying
    /// offline for 10 minutes.
    ephemeral: bool,
    /// Whether this paired device is restricted.
    restricted: bool,
}

fn role_word(role: DeviceRole) -> &'static str {
    match role {
        DeviceRole::Primary => "primary",
        DeviceRole::Attached => "attached",
        DeviceRole::Agent => "subagent",
    }
}

/// What a device is to the user as `list` shows it: the Cloud, or a paired
/// device, with its state.
fn device_state(kind: DeviceKind, state: DeviceState) -> &'static str {
    match (kind, state) {
        (_, DeviceState::Online) => "online",
        (_, DeviceState::Updating) => "updating",
        (DeviceKind::Managed, DeviceState::Offline) => "stopped",
        (DeviceKind::User, DeviceState::Offline) => "offline",
    }
}

/// Lists the user's devices, those the conversation reaches first, in the
/// order of their roles.
async fn list(shard: Rc<dyn DeviceShard>, call: Call<NoArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let conversation = conversation_of(&call.invocation)?;
    let (listed, cloud) = listed_devices(&*shard, &conversation).await?;
    if !cloud {
        let note = "the Cloud is not created yet; it is made when a conversation first runs there";
        port.stderr(warning(&call.invocation.path.join(" "), note)).await?;
    }
    if call.invocation.json {
        return print_json(&port, &listed).await;
    }
    let mut table = Table::new(["name", "id", "status", "role", "restricted", "ephemeral", "system", "cpu", "memory", "disk", "directory"]);
    for device in &listed {
        table.row::<Cell>([
            device.name.as_str().into(),
            device.id.as_str().into(),
            device.status.into(),
            device.role.into(),
            device.restricted.then_some("yes").into(),
            device.ephemeral.then_some("yes").into(),
            device.machine.system_cell().into(),
            device.machine.cpu_cell().into(),
            device.machine.memory_cell().into(),
            device.machine.disk_cell().into(),
            device.directory.as_deref().into(),
        ]);
    }
    port.stdout(table.render()).await?;
    Ok(0)
}

/// Shows the device `list` lists by the name or id given: by the name the
/// conversation reaches it by first, then by its id, then by its own name.
async fn show(shard: Rc<dyn DeviceShard>, call: Call<ShowArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let conversation = conversation_of(&call.invocation)?;
    let (listed, _) = listed_devices(&*shard, &conversation).await?;
    let wanted = call.args.device.as_str();
    let Some(device) = listed
        .iter()
        .find(|device| device.name == wanted)
        .or_else(|| listed.iter().find(|device| device.id == wanted))
    else {
        return Err(RpcError::Failed(format!("{wanted}: no device of this name or id (see `jush device list`)")));
    };
    if call.invocation.json {
        return print_json(&port, device).await;
    }
    let machine = &device.machine;
    let mut fields = Fields::new();
    fields
        .field("Name", device.name.as_str())
        .field("ID", device.id.as_str())
        .field("Status", device.status)
        .field("Role", device.role)
        .field("Directory", device.directory.as_deref())
        .field("System", machine.system_line())
        .field("CPU", machine.cpu_line());
    let gpus = machine.gpu_lines();
    if gpus.is_empty() {
        fields.field("GPU", None::<String>);
    }
    for gpu in gpus {
        fields.field("GPU", gpu);
    }
    fields
        .field("Memory", machine.memory_line())
        .field("Disk", machine.disk_line())
        .field("Up", machine.up_line())
        .field("Runner", device.runner.as_deref());
    fields.field(
        "Access",
        if device.restricted {
            "restricted (no account commands, credentials, outbound forwards, or synced skills)"
        } else {
            "full"
        },
    );
    if device.ephemeral {
        fields.field("Lifecycle", "ephemeral (revoked after 10 min offline)");
    }
    if machine.usage.is_none() {
        fields.field("Last seen", device.last_seen);
    }
    port.stdout(fields.render()).await?;
    Ok(0)
}

/// The user's devices as `list` and `show` tell them, those the conversation
/// reaches first, in the order of their roles, and whether the Cloud is made
/// yet.
async fn listed_devices(
    shard: &dyn DeviceShard,
    conversation: &ConversationId,
) -> Result<(Vec<ListedDevice>, bool), RpcError> {
    let reached = reachable(shard, conversation).await?;
    let control = shard.control();
    let failed = |error: jush_backend_database::StorageError| RpcError::Failed(error.to_string());
    let cloud = control
        .managed_device(shard.user().clone())
        .await
        .map_err(failed)?;
    let paired = control
        .paired_devices(shard.user().clone())
        .await
        .map_err(failed)?;
    let now = shard.clock().now();
    let mut listed: Vec<(Option<DeviceRole>, ListedDevice)> = cloud
        .iter()
        .chain(&paired)
        .map(|device| {
            let reach = reached.iter().find(|reach| reach.device == device.id);
            let name = match (reach, device.kind) {
                (Some(reach), DeviceKind::User) => reach.name.clone(),
                (None, DeviceKind::User) => device.name.clone(),
                (_, DeviceKind::Managed) => "Cloud".to_owned(),
            };
            (
                reach.map(|reach| reach.role),
                ListedDevice {
                    name,
                    id: device.id.to_string(),
                    status: device_state(device.kind, shard.devices().state(&device.id)),
                    role: reach.map(|reach| role_word(reach.role)),
                    directory: reach.map(|reach| reach.path.clone()).filter(|path| !path.is_empty()),
                    machine: Machine::of(device, shard.devices().link(&device.id).as_ref(), now),
                    runner: device.runner_version.clone(),
                    last_seen: device.last_seen_at,
                    ephemeral: device.ephemeral,
                    restricted: device.restricted,
                },
            )
        })
        .collect();
    listed.sort_by_key(|(role, _)| match role {
        Some(DeviceRole::Primary) => 0,
        Some(DeviceRole::Attached) => 1,
        Some(DeviceRole::Agent) => 2,
        None => 3,
    });
    Ok((listed.into_iter().map(|(_, listed)| listed).collect(), cloud.is_some()))
}

/// Prints `value` as one JSON value.
pub(crate) async fn print_json(port: &RpcPort, value: &impl Serialize) -> Result<u8, RpcError> {
    let text = serde_json::to_string(value).map_err(|error| RpcError::Failed(error.to_string()))?;
    port.stdout(format!("{text}\n")).await?;
    Ok(0)
}

async fn attach(
    shard: Rc<dyn DeviceShard>,
    call: Call<AttachArgs>,
    port: RpcPort,
) -> Result<u8, RpcError> {
    let Call { invocation, args } = call;
    let conversation = conversation_of(&invocation)?;
    let named = resolve_device(&*shard, &conversation, &args.device).await?;
    let attached = attach_device(&*shard, &conversation, &named.device, &named.name).await?;
    port.stdout(format!(
        "Attached {} as {attached}; run commands there with a `shell` call's `device: {attached}`.\n",
        named.name
    ))
    .await?;
    Ok(0)
}

/// Attaches the user's device `device`, named `device_name`, to the
/// conversation, and answers the name the conversation reaches it by: the
/// device's, with a suffix when a device attached before goes by it already.
async fn attach_device(
    shard: &dyn DeviceShard,
    conversation: &ConversationId,
    device: &DeviceId,
    device_name: &str,
) -> Result<String, RpcError> {
    let change = RecordChange::Attach(AttachedDeviceRecord {
        device: device.clone(),
        cwd: None,
    });
    match shard.transition(conversation, change.into()).await {
        Ok(()) => {}
        Err(ChangeRefusal::DeviceIsPrimary) => {
            return Err(RpcError::Failed(format!(
                "{device_name}: this conversation's primary device already"
            )));
        }
        Err(refusal) => return Err(RpcError::Failed(format!("{device_name}: {refusal}"))),
    }
    let devices = reachable(shard, conversation).await?;
    Ok(devices
        .iter()
        .find(|reached| reached.device == *device)
        .map_or(device_name, |reached| reached.name.as_str())
        .to_owned())
}

async fn install_command(
    shard: Rc<dyn DeviceShard>,
    call: Call<InstallCommandArgs>,
    port: RpcPort,
) -> Result<u8, RpcError> {
    let backend = shard
        .public_url()
        .get()
        .ok_or_else(|| RpcError::Failed("the backend is not listening yet".into()))?;
    let commands = install_commands(backend.url());
    let text = match call.args.system {
        Some(System::Linux) => commands.linux,
        Some(System::Macos) => commands.macos,
        Some(System::Windows) => commands.windows,
        None => format!(
            "linux: {}\nmacos: {}\nwindows: {}",
            commands.linux, commands.macos, commands.windows
        ),
    };
    port.stdout(format!("{text}\n")).await?;
    Ok(0)
}

async fn pair(shard: Rc<dyn DeviceShard>, call: Call<PairArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let Call {
        args: PairArgs {
            code,
            replace,
            ephemeral,
            restricted,
        },
        invocation,
    } = call;
    let conversation = conversation_of(&invocation)?;
    let replace_target = match replace {
        Some(wanted) => {
            if invocation
                .caller
                .as_ref()
                .is_none_or(|caller| caller.node != root_of(&conversation))
            {
                return Err(RpcError::Failed(
                    "only the main agent can replace a device".into(),
                ));
            }
            if wanted == "Cloud" {
                return Err(RpcError::Failed(
                    "the Cloud cannot be replaced by pairing".into(),
                ));
            }
            let named = resolve_unique_device(&*shard, &conversation, &wanted).await?;
            if named.cloud {
                return Err(RpcError::Failed(
                    "the Cloud cannot be replaced by pairing".into(),
                ));
            }
            if invocation.device == named.device.as_str() {
                return Err(RpcError::Failed(format!(
                    "{}: cannot replace the device running this command; move the conversation or run from another device first",
                    named.name
                )));
            }
            Some(named)
        }
        None => None,
    };
    let options = ClaimOptions {
        replace: replace_target.as_ref().map(|named| named.device.clone()),
        ephemeral: ephemeral.unwrap_or(false),
        restricted: restricted.unwrap_or(false),
    };
    let device = match shard
        .claims()
        .claim(shard.control(), shard.user(), &code, options)
        .await
    {
        Ok(device) => device,
        Err(ClaimRefusal::UnknownCode) => {
            return Err(RpcError::Failed(format!(
                "{code}: no computer waits under this pairing code; it expired or was never issued. The installer shows a new code when one expires: read the newest one it shows and pass that."
            )));
        }
        Err(ClaimRefusal::TooManyAttempts) => {
            return Err(RpcError::Failed(
                "Too many pairing codes were tried in the last minute; wait a minute, then pass the newest code the installer shows.".into(),
            ));
        }
        Err(ClaimRefusal::DeviceNotFound) => {
            return Err(RpcError::Failed(
                "the device to replace no longer exists (see `jush device list`)".into(),
            ));
        }
        Err(ClaimRefusal::DeviceManaged) => {
            return Err(RpcError::Failed(
                "the Cloud cannot be replaced by pairing".into(),
            ));
        }
        Err(ClaimRefusal::Storage(error)) => return Err(RpcError::Failed(error.to_string())),
    };
    let mut notes = Vec::new();
    if device.restricted {
        notes.push("restricted");
    }
    if device.ephemeral {
        notes.push("ephemeral; revoked after 10 min offline");
    }
    let note = if notes.is_empty() {
        String::new()
    } else {
        format!(" ({})", notes.join("; "))
    };
    if replace_target.is_some() {
        let reached = reachable(&*shard, &conversation).await?;
        let existing = reached
            .iter()
            .find(|each| each.device == device.id && each.role != DeviceRole::Agent);
        match existing {
            Some(each) if each.role == DeviceRole::Primary => {
                port.stdout(format!(
                    "Replaced {} (id {}){note}; it stays this conversation's primary device.\n",
                    device.name, device.id
                ))
                .await?;
            }
            Some(each) => {
                port.stdout(format!(
                    "Replaced {} (id {}){note}; still attached as {}.\n",
                    device.name, device.id, each.name
                ))
                .await?;
            }
            None => {
                let attached = attach_device(&*shard, &conversation, &device.id, &device.name)
                    .await
                    .map_err(|error| {
                        RpcError::Failed(format!(
                            "Replaced {} (id {}), but it could not be attached: {error}",
                            device.name, device.id
                        ))
                    })?;
                port.stdout(format!(
                    "Replaced {} (id {}){note}; attached as {attached}.\n",
                    device.name, device.id
                ))
                .await?;
            }
        }
        return Ok(0);
    }
    let attached = attach_device(&*shard, &conversation, &device.id, &device.name)
        .await
        .map_err(|error| {
            RpcError::Failed(format!(
                "Paired as {}, but it could not be attached: {error}",
                device.name
            ))
        })?;
    port.stdout(format!(
        "Paired as {}{note}; attached as {attached}.\n",
        device.name
    ))
    .await?;
    Ok(0)
}

async fn revoke(
    shard: Rc<dyn DeviceShard>,
    call: Call<RevokeArgs>,
    port: RpcPort,
) -> Result<u8, RpcError> {
    let Call {
        args: RevokeArgs { device: wanted },
        invocation,
    } = call;
    let conversation = conversation_of(&invocation)?;
    if invocation
        .caller
        .as_ref()
        .is_none_or(|caller| caller.node != root_of(&conversation))
    {
        return Err(RpcError::Failed(
            "only the main agent can revoke a device".into(),
        ));
    }
    if wanted == "Cloud" {
        return Err(RpcError::Failed("the Cloud cannot be revoked".into()));
    }
    let named = resolve_unique_device(&*shard, &conversation, &wanted).await?;
    if named.cloud {
        return Err(RpcError::Failed("the Cloud cannot be revoked".into()));
    }
    let reached = reachable(&*shard, &conversation).await?;
    if reached
        .iter()
        .any(|each| each.device == named.device && each.role == DeviceRole::Primary)
    {
        return Err(RpcError::Failed(format!(
            "{}: this conversation's primary device, which cannot be revoked from itself; move the conversation to another device with `jush device move` first",
            named.name
        )));
    }
    if invocation.device == named.device.as_str() {
        return Err(RpcError::Failed(format!(
            "{}: cannot revoke the device running this command; run from another device instead",
            named.name
        )));
    }
    let removal = shard
        .revoke_device(named.device.clone())
        .await
        .map_err(RpcError::Failed)?;
    let count = removal.projects.len();
    if count > 0 {
        let noun = if count == 1 { "project" } else { "projects" };
        port.stdout(format!(
            "Revoked {} (id {}); removed {count} {noun} (files and conversations kept).\n",
            named.name, named.device
        ))
        .await?;
    } else {
        port.stdout(format!("Revoked {} (id {}).\n", named.name, named.device))
            .await?;
    }
    Ok(0)
}

async fn detach(
    shard: Rc<dyn DeviceShard>,
    call: Call<DetachArgs>,
    port: RpcPort,
) -> Result<u8, RpcError> {
    let conversation = conversation_of(&call.invocation)?;
    let devices = reachable(&*shard, &conversation).await?;
    let wanted = &call.args.device;
    let Some(reached) = named_device(&devices, wanted) else {
        return Err(RpcError::Failed(format!(
            "{wanted}: not attached to this conversation (see `jush device list`)"
        )));
    };
    if reached.role == DeviceRole::Primary {
        return Err(RpcError::Failed(format!(
            "{}: this conversation's primary device, which cannot be detached",
            reached.name
        )));
    }
    if reached.role == DeviceRole::Agent {
        return Err(RpcError::Failed(format!(
            "{}: not attached to this conversation; a subagent works there",
            reached.name
        )));
    }
    shard
        .transition(&conversation, RecordChange::Detach(reached.device.clone()).into())
        .await
        .map_err(|refusal| RpcError::Failed(format!("{}: {refusal}", reached.name)))?;
    port.stdout(format!("{} is detached.\n", reached.name)).await?;
    Ok(0)
}

/// `jush device move`: moves the conversation to the directory on the device
/// through the one move operation, which takes the directory as typed without
/// asking the device (`directories.rs`), and answers once it is made. A
/// command stopped before the move's commit starts moves nothing.
async fn move_to(shard: Rc<dyn DeviceShard>, call: Call<MoveArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let Call {
        args: MoveArgs { device, directory },
        invocation,
    } = call;
    let conversation = conversation_of(&invocation)?;
    if invocation
        .caller
        .as_ref()
        .is_some_and(|caller| caller.node != root_of(&conversation))
    {
        return Err(RpcError::Failed(
            "a side question cannot change its working directory".to_owned(),
        ));
    }
    let named = resolve_device(&*shard, &conversation, &device).await?;
    if named.restricted {
        return Err(RpcError::Failed(format!(
            "{} is restricted and cannot be a conversation's primary device; attach it and run commands there with shell(device: \"{}\")",
            named.name, named.name
        )));
    }
    let target = if named.cloud {
        ConversationTarget::Cloud {
            path: Some(directory),
        }
    } else {
        ConversationTarget::Device {
            device_id: named.device,
            path: directory,
        }
    };
    let cancel = CancellationToken::new();
    let moving = shard.move_conversation(&conversation, target, &cancel);
    tokio::pin!(moving);
    let moved = loop {
        tokio::select! {
            moved = &mut moving => break moved,
            () = port.cancelled(), if !cancel.is_cancelled() => cancel.cancel(),
        }
    };
    match moved.map_err(|refusal| RpcError::Failed(refusal.to_string()))? {
        None => port.stdout("This conversation runs there already.\n").await?,
        Some(switched) => {
            port.stdout(format!("Moved to {} ({}).\n", named.name, switched.switch.to.path()))
                .await?;
        }
    }
    Ok(0)
}


async fn current(
    shard: Rc<dyn DeviceShard>,
    call: Call<NoArgs>,
    port: RpcPort,
) -> Result<u8, RpcError> {
    let conversation = conversation_of(&call.invocation)?;
    let control = shard.control();
    let record = shard
        .owned_conversation(&conversation)
        .await
        .map_err(|error| RpcError::Failed(error.to_string()))?;
    let target = shard
        .resolve_target(&record)
        .await
        .map_err(|error| RpcError::Failed(error.to_string()))?;
    let directory = Some(target.path().to_owned()).filter(|path| !path.is_empty());
    let shown = match target.device() {
        None => CurrentDevice {
            name: "Cloud".to_owned(),
            id: None,
            status: "not allocated",
            project: None,
            directory,
        },
        Some(device) => {
            let name = control
                .device(device.clone())
                .await
                .map_err(|error| RpcError::Failed(error.to_string()))?
                .map_or_else(|| device.to_string(), |device| device.name);
            let project = match &target {
                ExecutionTarget::Project { project_id, .. } => Some(
                    control
                        .project(project_id.clone())
                        .await
                        .map_err(|error| RpcError::Failed(error.to_string()))?
                        .map_or_else(|| project_id.to_string(), |project| project.name),
                ),
                ExecutionTarget::Cloud { .. } | ExecutionTarget::Device { .. } => None,
            };
            CurrentDevice {
                name,
                id: Some(device.to_string()),
                status: if shard.devices().online(device) { "online" } else { "offline" },
                project,
                directory,
            }
        }
    };
    if call.invocation.json {
        return print_json(&port, &shown).await;
    }
    let mut fields = Fields::new();
    fields
        .field("Name", shown.name.as_str())
        .field("ID", shown.id.as_deref())
        .field("Status", shown.status)
        .field("Project", shown.project.as_deref())
        .field("Directory", shown.directory.as_deref());
    port.stdout(fields.render()).await?;
    Ok(0)
}

/// `jush device current`: the primary device.
#[derive(Serialize, JsonSchema)]
struct CurrentDevice {
    name: String,
    /// Its device's id; null for a Cloud not allocated yet.
    id: Option<String>,
    /// `online`, `offline` or `not allocated`.
    status: &'static str,
    /// The project the conversation is in; null for none.
    project: Option<String>,
    /// Where its commands start; null for the home directory.
    directory: Option<String>,
}

async fn shell(
    shard: Rc<dyn DeviceShard>,
    call: Call<ShellArgs>,
    port: RpcPort,
) -> Result<u8, RpcError> {
    let Call {
        args: ShellArgs { device, script },
        invocation,
    } = call;
    // The first read can outlive a connection too. Register the caller
    // before it and race the preparation (including auto-attach's gate)
    // with a transition that waits for that registration to go away.
    let conversation = conversation_of(&invocation)?;
    let caller = DeviceId::try_from(invocation.device.clone()).map_err(|error| RpcError::Failed(error.to_string()))?;
    let slot = shard.conversations().slot(&conversation);
    let from = slot.transfers.open().map_err(|error| RpcError::Failed(error.to_string()))?;
    from.bind(&caller).map_err(|_| RpcError::Failed("the calling device is being detached".into()))?;
    let prepare = async {
        // A script argument leaves stdin for the far process. Otherwise
        // this reader consumes the script itself, before dispatch.
        let script = match script {
            Some(script) => script,
            None => script_from_stdin(&port).await?,
        };
        let wanted = resolve_device(&*shard, &conversation, &device).await?;
        // A device only a subagent works on is not the conversation's own, and
        // is attached as any other.
        let reached = |devices: &[ReachableDevice]| {
            devices
                .iter()
                .position(|each| each.device == wanted.device && each.role != DeviceRole::Agent)
        };
        let mut devices = reachable(&*shard, &conversation).await?;
        if reached(&devices).is_none() {
            attach_device(&*shard, &conversation, &wanted.device, &wanted.name).await?;
            devices = reachable(&*shard, &conversation).await?;
        }
        let Some(target) = reached(&devices).map(|at| devices.swap_remove(at)) else {
            return Err(RpcError::Failed(format!(
                "{}: not reachable from this conversation (see `jush device list`)",
                wanted.name
            )));
        };
        Ok((script, target))
    };
    let (script, target) = tokio::select! {
        biased;
        () = port.cancelled() => return Ok(130),
        () = from.ended.cancelled() => return Err(RpcError::Failed("the calling device changed".into())),
        prepared = prepare => prepared?,
    };
    run_on_device(
        &*shard,
        &conversation,
        &target,
        &caller,
        &from,
        script,
        &invocation,
        &port,
    )
    .await
    .map_err(RpcError::Failed)
}

/// The whole of the call's stdin, as a script, up to the limit of a stdin
/// body; reading stops at the limit, so an endless producer is not drained.
async fn script_from_stdin(port: &RpcPort) -> Result<String, RpcError> {
    let mut bytes = Vec::new();
    while let Some(chunk) = port.read_stdin().await? {
        if bytes.len() + chunk.len() > MAX_STDIN_BODY {
            return Err(RpcError::Failed(
                "the script on stdin exceeds 1 MiB: copy a long one to the device as a file and run that".into(),
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.is_empty() {
        return Err(RpcError::Failed(
            "no script: give it as an argument or on stdin, as a quoted heredoc".into(),
        ));
    }
    String::from_utf8(bytes)
        .map_err(|_| RpcError::Failed("the script on stdin is not UTF-8 text".into()))
}

/// Runs `script` as one job on `target` through the conversation's device
/// access, with the calling command's standard output, and its standard
/// input when the call hands it on.
async fn run_on_device(
    shard: &dyn DeviceShard,
    conversation: &ConversationId,
    target: &ReachableDevice,
    caller: &DeviceId,
    from: &crate::transfer::OpenTransfer,
    script: String,
    invocation: &RpcInvocation,
    port: &RpcPort,
) -> Result<u8, String> {
    let node = invocation
        .caller
        .as_ref()
        .map(|caller| caller.node.as_str())
        .ok_or("device shell runs for an agent")?;
    let commands = shard.commands().selection_of(node, conversation);
    let relayed = invocation
        .pipes
        .as_ref()
        .ok_or("cross-device execution requires a machine job")?;
    let stdout = shard
        .pipes()
        .pipe(&relayed.stdout)
        .ok_or("the command's standard output is gone")?;
    let stdin = match relayed.stdin.as_ref() {
        Some(id) => Some(
            shard
                .pipes()
                .pipe(id)
                .ok_or("the command's standard input is gone")?,
        ),
        None => None,
    };
    let device = target.device.as_str();
    let slot = shard.conversations().slot(conversation);
    let to = slot.transfers.open().map_err(|error| error.to_string())?;
    to.bind(&target.device).map_err(|_| "the target device is being detached")?;
    let ready = async {
        stdout.caller_ready().await?;
        if let Some(input) = &stdin { input.caller_ready().await?; }
        Ok::<_, String>(())
    };
    tokio::select! {
        biased;
        () = port.cancelled() => return Ok(130),
        () = from.ended.cancelled() => return Err("the calling device changed".into()),
        () = to.ended.cancelled() => return Err("the target device changed".into()),
        result = ready => result?,
    }
    // Between two devices whose runners may talk directly, the bytes move to
    // their direct channel once it is up.
    if invocation.device != device {
        let names = device_names(shard).await.map_err(|error| error.to_string())?;
        let route = names.pair_route(&invocation.device, device);
        if route != PairRoute::Relay {
            stdout.may_go_direct(route);
            if let Some(stdin) = &stdin {
                stdin.may_go_direct(route);
            }
        }
    }
    let withdrawal = Rc::new(Withdrawal::default());
    // A transition can end either binding while admission waits for its
    // gate. Keep the stop signal through the job, not just the wait.
    let cancel = port.cancellation().child_token();
    let _stop = tokio_util::task::AbortOnDropHandle::new(shard.tasks().spawn_local({
        let caller = from.ended.clone();
        let target = to.ended.clone();
        let cancel = cancel.clone();
        let output = stdout.failed();
        let input = stdin.as_ref().map(Pipe::failed);
        async move {
            tokio::select! {
                () = caller.cancelled() => {}
                () = target.cancelled() => {}
                _ = output => {}
                _ = async { match input { Some(input) => input.await, None => std::future::pending().await } } => {}
            }
            cancel.cancel();
        }
    }));
    let ran = shard
        .with_device(conversation, Some(&target.device), &cancel, async |admitted| {
            if port.is_cancelled() {
                return Ok(None);
            }
            if !admitted.device.online() {
                // The primary device, admitted while its runner is away,
                // answers with its offline error as an attached one is
                // refused with it.
                return Err(match shard.control().device(target.device.clone()).await {
                    Ok(Some(record)) => shard.offline(&record).message,
                    _ => format!("{} is offline", target.name),
                });
            }
            // The detach of its device ends it, as it ends the root's jobs
            // there.
            let _held = shard
                .conversations()
                .slot(conversation)
                .hold_job(target.device.clone(), JobAgent::Following, None, withdrawal.clone());
            // A detach of the device that committed since the admission ends
            // the call here, before the job starts.
            shard
                .reaches(conversation, &target.device, &withdrawal)
                .await
                .map_err(|error| error.message)?;
            shard.check_installed(&target.device);
            let mut env = BTreeMap::new();
            if let Some(caller_agent) = invocation.context.caller.agent_number() {
                let agent_number =
                    crate::shells::agent_env_number(shard.control(), conversation, caller_agent)
                        .await
                        .map_err(|error| error.to_string())?;
                env.insert(
                    jush_command_protocol::AGENT_ENV.to_owned(),
                    agent_number.to_string(),
                );
            }
            if cancel.is_cancelled() || from.ended.is_cancelled() || to.ended.is_cancelled() {
                return Err("the device shell was stopped before it started".into());
            }
            let session = shard.devices().session(&target.device);
            let caller_gone = shard.devices().session(caller).interrupted();
            let target_gone = session.interrupted();
            if let Some(input) = &stdin { input.sink_to(device, &target.name).map_err(|error| error.to_string())?; }
            stdout.source_from(device, &target.name).map_err(|error| error.to_string())?;
            let start = JobStart {
                invoking_job: Some(invocation.job_id.clone()),
                id: jush_runner_client::RemoteDevice::job_id(),
                script,
                cwd: target.path.clone(),
                env,
                context: invocation.context.clone(),
                // No result attaches the far job's media: its stdout is the
                // calling command's.
                viewable: None,
                caller: invocation.caller.clone(),
                commands,
                stdin: stdin.as_ref().map(|input| input.bind_sink(&session)).transpose()?,
                stdout: Some(stdout.bind_source(&session)?),
                // The far job stops as the call that started it does.
                stop: cancel.clone(),
            };
            let job = admitted
                .device
                .start_job(start)
                .await
                .map_err(|error| error.message)?;
            let ending = settle(
                &job, &stdout, stdin.as_ref(), &cancel, &withdrawal, caller_gone, target_gone,
            );
            // The far job's view carries the first bytes of its standard
            // error; its standard output is the pipe. A message without bytes
            // says only that the stream grows.
            let view = async {
                while let Some(output) = job.next_output().await {
                    if output.stream == StreamKind::Stderr && !output.bytes.is_empty() {
                        // A caller that went away reads nothing more.
                        let _ = port.stderr(output.bytes).await;
                    }
                }
            };
            let (end, ()) = tokio::join!(ending, view);
            // The end and the output are read, stopped or not: the runner
            // may remove the job's directory.
            job.release().await;
            end.map(Some)
        })
        .await
        .map_err(|error| error.to_string())
        .and_then(|ran| ran);
    // A far job that never started never takes its pipes: they end with
    // why, or the calling command would read them until their arrival
    // deadline.
    let ran = ran.inspect_err(|reason| {
        stdout.fail(reason);
        if let Some(stdin) = &stdin {
            stdin.fail(reason);
        }
    })?;
    // Stopped before it started.
    let Some(ran) = ran else {
        return Ok(130);
    };
    // Its device was detached: the caller reads why as the call's failure.
    if let Some(reason) = withdrawal.reason() {
        return Err(reason);
    }
    match ran.status {
        ProcessEnd::NotStarted(error) => {
            let detail = error
                .detail
                .map(|detail| format!(" — {detail}"))
                .unwrap_or_default();
            // Bash could not run the script at all: 127, as a shell answers.
            // A caller that went away reads nothing more.
            let _ = port
                .stderr(format!(
                    "{}: {}{detail}\n",
                    invocation.path.join(" "),
                    error.kind
                ))
                .await;
            Ok(127)
        }
        _ if port.is_cancelled() => Ok(130),
        ProcessEnd::Exited(code) => Ok(u8::try_from(code).unwrap_or(1)),
        ProcessEnd::Signalled(_) => Ok(1),
        ProcessEnd::Lost(reason) => Err(reason),
    }
}

/// A process can exit before its stdout reaches the caller, and `head`
/// can abandon stdin while it runs. Neither condition ends the other wait.
async fn settle(
    job: &RemoteJob,
    stdout: &Pipe,
    stdin: Option<&Pipe>,
    cancel: &CancellationToken,
    withdrawal: &Withdrawal,
    caller_gone: impl Future<Output = ()>,
    target_gone: impl Future<Output = ()>,
) -> Result<JobEnd, String> {
    let receipt = async {
        let input = async {
            if let Some(input) = stdin {
                input.done().await.map_err(|error| format!("input stopped: {}", error.reason()))?;
            }
            Ok::<_, String>(())
        };
        let output = async { stdout.done().await.map_err(|error| format!("output stopped: {}", error.reason())) };
        tokio::try_join!(input, output).map(|_| ())
    };
    tokio::pin!(receipt, caller_gone, target_gone);
    let mut delivered = false;
    let mut result = None;
    let reason = loop {
        tokio::select! {
            biased;
            end = job.end(), if result.is_none() => {
                match &end.status {
                    ProcessEnd::NotStarted(_) => {
                        if let Some(input) = stdin { input.not_started(); }
                        stdout.not_started();
                        return Ok(end);
                    }
                    ProcessEnd::Lost(reason) => break reason.clone(),
                    _ => result = Some(end),
                }
            }
            receipt = &mut receipt, if !delivered => match receipt {
                Ok(()) => delivered = true,
                Err(reason) => break reason,
            },
            reason = withdrawal.asked() => break reason,
            () = cancel.cancelled() => break "the command was stopped".into(),
            () = &mut caller_gone => break "the calling device did not reconnect".into(),
            () = &mut target_gone => break "the target device did not reconnect".into(),
        }
        if delivered && let Some(end) = result.take() { return Ok(end); }
    };
    stdout.fail(&reason);
    if let Some(input) = stdin { input.fail(&reason); }
    let end = match result {
        Some(end) => end,
        None => job.stop_unless_away(&reason).await,
    };
    Err(match end.status {
        ProcessEnd::Exited(code) => format!("The script exited with status {code}, but {reason}"),
        ProcessEnd::Signalled(signal) => format!("The script ended with signal {signal}, but {reason}"),
        ProcessEnd::NotStarted(_) => format!("The script did not start: {reason}"),
        ProcessEnd::Lost(ref cause) if cause == jush_runner_client::NEVER_RECEIVED => {
            "The script did not start: the device never received it".into()
        }
        ProcessEnd::Lost(_) => format!("The script may have run: {reason}"),
    })
}
