//! The `jush device` group: commands on the user's devices.
//!
//! - `list` lists the user's devices, each with what it is to the calling
//!   conversation; `show` shows one in full, `current` the primary one.
//! - `shell --device` runs a script on one of them as one job there, through
//!   the core ([`PluginPort::run_on`]), attaching it first when the
//!   conversation does not have it: the bytes go between the two devices and
//!   not through the plugin.
//! - `install-command` prints the command that installs the runner on a
//!   computer, and `pair` pairs the computer whose installer shows a code and
//!   attaches it, optionally in the place of a paired device (`--replace`),
//!   revoked once it is offline (`--ephemeral`) or restricted
//!   (`--restricted`), which no command takes back.
//! - `revoke` revokes a paired device (main agent only).
//! - `attach` and `detach` attach and detach a device at once; a detach
//!   stops the conversation's commands there, except those of a subagent that
//!   works there ([`PluginPort::leave_device`]).
//! - `move` makes a device and a directory where the calling agent works: the
//!   main agent's moves the conversation, a subagent's only that subagent.
//! - `forward` lists, adds and removes the user's port forwards.
//!
//! Pairing, revoking, the installers, the Cloud and port forwards are the
//! server's (`server.rs`).
//!
//! An agent pairs a computer it reaches without the user typing the code:
//!
//! ```text
//! agent                          the computer                   server
//!   | ssh ... '<install command>' -> runner starts, waits
//!   | <-- "Enter this pairing code in Add Device: WCXP-..."
//!   | jush device pair WCXP-... -----------------------------------> claim
//!   |                              runner gets its device token <-+
//!   | <-- "Paired as DESKTOP-PLU; attached as DESKTOP-PLU"
//! ```

use jush_command_declarations::MAX_STDIN_BODY;
use jush_device_interface::{GroupBuilder, LeafBuilder, RpcInvocation};
use jush_plugin_interface::{CommandPlugin, CoreDevice, Machine, Placement, PluginError, PluginPort, PortHandled, decode_args};
use jush_runner_protocol::forward::ForwardRunState;
use jush_shared_types::Timestamp;
use jush_shared_types::output::{Cell, Fields, MISSING, Table, warning};
use jush_web_api_protocol::conversations::ConversationTarget;
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use jush_web_api_protocol::port_forwards::{ForwardAddress, PortForwardDto, PortForwardPatch};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::machine;
use crate::server::{Forwards, Installers, PairedDevice, Revoked, ServerFacts, ToServer, ask};
use crate::store::{Attached, Store};

const SUMMARY: &str =
    "The devices this conversation reaches: list them with their machines and how busy each is, show one in full or the primary one, stream bytes to or from another, pair or replace a computer (optionally ephemeral), revoke a paired device, attach or detach one, move where you work to another device or directory, forward a port from one device to another.";

/// The group's entry in the model's capability index.
const ENTRY: &str = "Devices and their machines: list, show, stream bytes between two, attach, detach, move where you work, forward ports, pair, revoke.";

const MOVE_SUMMARY: &str = "Make another device where you work, or another directory there: `jush device move <device> <directory>`, the device by name or id from `jush device list` (`Cloud` for the user's Cloud), the directory an absolute path there. The main agent moves the conversation without asking the device: the directory is taken as typed and created by the first command there, a mistyped one too, and the device it leaves stays attached. A subagent moves only itself, to a directory that exists, and attaches nothing. The move applies at once: commands already running finish where they are, every later command runs there.";

const ATTACH_SUMMARY: &str = "Attach one of the user's devices or the Cloud to this conversation, by name or id from `jush device list`, so a `shell` call's `device` reaches it; that call, `jush device shell` and the main agent's `jush device move` attach one themselves.";

const INSTALL_COMMAND_SUMMARY: &str = "The command that installs the runner on a computer, as Add Device shows it; run it there and pass the pairing code it shows to `jush device pair`.";

const PAIR_SUMMARY: &str = "Pair the computer whose installer shows `<code>` with the user's account and attach it to this conversation, so a `shell` call's `device` reaches it. With `--replace <device>` (main agent only), bind the waiting runner into an existing paired device's slot so it keeps its id, name, projects, conversations and port forwards while rotating its token. With `--ephemeral`, revoke the device automatically after staying offline for 10 minutes. With `--restricted`, block the device from calling account commands (credentials, other devices, conversations, agents, schedules, providers, attachments), starting outbound port forwards, receiving synced skills, fetching skills, routing provider requests, or serving as a conversation's primary device.";

const REVOKE_SUMMARY: &str = "Revoke a paired device, by name or id from `jush device list`, whether online or offline (main agent only). Its projects go with it while their files and conversations stay; if its runner is connected, the runner removes itself. Refused for the Cloud and for this conversation's primary device (move first).";

const DETACH_SUMMARY: &str = "Detach an attached device, by name or id from `jush device list`, at once; this conversation's commands that run there end, except those of a subagent that works there.";

const LIST_SUMMARY: &str = "List the user's devices and the Cloud, each with what it is to this conversation: name, id, status (a stopped Cloud wakes for work), role (primary, attached, or none), its system, CPU, memory and disk with how busy each is now, and the directory commands start in. A `shell` call's `device`, `jush device shell --device` and `jush device move` take any of them; all but a subagent's move attach one the conversation does not reach.";

const SHOW_SUMMARY: &str = "Show one device of `jush device list`, by name or id, in full: its system, processor, GPUs, memory, disk, uptime and runner release, with how busy it is now.";

const CURRENT_SUMMARY: &str = "Show the primary device, where a `shell` call without `device` runs: its name, id, status and directory.";

const SHELL_SUMMARY: &str = "Stream bytes between this device and another one's bash, as ssh does; to run a script on a device, a `shell` call with `device` runs it without this device in between. `jush device shell --device <name|id> <script>`, or without the script argument, the script on stdin, so one with quotes of its own needs no escaping (`jush device shell --device ci <<'EOF'` … `EOF`). Any device `jush device list` shows: one this conversation does not reach is attached first. The script starts in that device's directory, which `jush device list` shows and no `cd` changes. With a script argument, this command's stdin and stdout are the script's, byte-faithfully and streaming, so archives pipe cleanly both ways (`jush device shell --device ci \"tar c -C /work .\" | tar x`, `tar c . | jush device shell --device ci \"tar x -C /work\"`); a script read from stdin has no stdin of its own. stderr and the exit code pass through.";

const FORWARD_SUMMARY: &str = "The user's port forwards between their devices, as ssh -L makes one: list, add and remove them.";

const FORWARD_LIST_SUMMARY: &str = "The user's port forwards: id, where it listens (<device>:<port>), where it connects (<device>:<address>, - for a device not chosen yet), and what it is doing.";

const FORWARD_ADD_SUMMARY: &str = "Add a port forward: a program on the --listen device that connects to 127.0.0.1:<port> reaches <address> as the --connect device reaches it, such as `jush device forward add --listen Cloud:11434 --connect \"MacBook Pro:localhost:11434\"`. It runs whenever its listening device's runner runs, until it is removed. Prints the new forward as list shows it, as labelled lines.";

const FORWARD_REMOVE_SUMMARY: &str = "Remove a port forward, by its id or where it listens: its listener closes and its connections end.";

/// The name of the user's Cloud.
const CLOUD: &str = "Cloud";

/// The input of a leaf that takes none, such as `jush device list`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

/// The input of `jush device show`, `attach`, `detach` and `revoke`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DeviceArgs {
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

/// The input of `jush device forward add`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AddArgs {
    /// <device>:<port>: the device that listens, by name or id from jush device
    /// list (Cloud for the user's Cloud), and the port it listens on, on
    /// 127.0.0.1
    #[schemars(length(min = 3))]
    listen: String,
    /// <device>:<address>: the device that connects, and the host:port it
    /// connects to, such as "MacBook Pro:localhost:11434"
    #[schemars(length(min = 3))]
    connect: String,
}

/// The input of `jush device forward remove`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RemoveArgs {
    /// The forward's id from jush device forward list, or where it listens,
    /// <device>:<port>, when one forward listens there
    #[schemars(length(min = 1))]
    forward: String,
}

/// A device as `jush device list` lists it.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ListedDevice {
    /// The name `--device` takes.
    name: String,
    /// Its device's id, which `--device` takes too.
    id: String,
    /// `online`, `updating`, `offline`, or `stopped` for a Cloud that wakes
    /// for work.
    status: &'static str,
    /// What it is to this conversation: `primary` or `attached`; null for
    /// none.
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

/// `jush device current`: the primary device.
#[derive(Serialize, JsonSchema)]
struct CurrentDevice {
    name: String,
    /// Its device's id.
    id: String,
    /// `online` or `offline`.
    status: &'static str,
    /// Where its commands start.
    directory: String,
}

/// A forward as `forward list` and `forward add` print it, and their `--json`.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ListedForward {
    id: String,
    /// The device that listens, by its name.
    listen_device: String,
    listen_device_id: String,
    /// The port it listens on, on 127.0.0.1.
    listen_port: u16,
    /// The device that connects; null while none is chosen.
    connect_device: Option<String>,
    connect_device_id: Option<String>,
    /// The host:port it connects to, as that device reaches it.
    connect_address: String,
    enabled: bool,
    /// What it is doing, in the words of its row in Settings.
    state: String,
}

impl ListedForward {
    /// `<device>:<port>`.
    fn listen(&self) -> String {
        format!("{}:{}", self.listen_device, self.listen_port)
    }

    /// `<device>:<address>`, the device `-` while none is chosen.
    fn connect(&self) -> String {
        format!("{}:{}", self.connect_device.as_deref().unwrap_or(MISSING), self.connect_address)
    }
}

/// The plugin's commands: the `jush device` group.
pub(crate) fn commands() -> CommandPlugin {
    CommandPlugin::new(Placement::Jush, vec![device_group()]).expect("the device group is a valid declaration")
}

fn device_group() -> GroupBuilder {
    let forward = GroupBuilder::new("forward", FORWARD_SUMMARY)
        .leaf(
            LeafBuilder::rpc("list", FORWARD_LIST_SUMMARY)
                .input::<NoArgs>()
                .json_output::<Vec<ListedForward>>()
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("add", FORWARD_ADD_SUMMARY)
                .input::<AddArgs>()
                .json_output::<ListedForward>()
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("remove", FORWARD_REMOVE_SUMMARY)
                .input::<RemoveArgs>()
                .positionals(["forward"])
                .bind(PortHandled),
        );
    GroupBuilder::new("device", SUMMARY)
        .index_entry(ENTRY)
        .group(forward)
        .leaf(LeafBuilder::rpc("list", LIST_SUMMARY).input::<NoArgs>().json_output::<Vec<ListedDevice>>().bind(PortHandled))
        .leaf(
            LeafBuilder::rpc("show", SHOW_SUMMARY)
                .input::<DeviceArgs>()
                .positionals(["device"])
                .json_output::<ListedDevice>()
                .bind(PortHandled),
        )
        .leaf(LeafBuilder::rpc("current", CURRENT_SUMMARY).input::<NoArgs>().json_output::<CurrentDevice>().bind(PortHandled))
        .leaf(
            LeafBuilder::rpc("shell", SHELL_SUMMARY)
                .input::<ShellArgs>()
                .positionals(["script"])
                .failure("writes the reason to stderr and exits non-zero (127 when the device cannot run bash)")
                .bind(PortHandled),
        )
        .leaf(LeafBuilder::rpc("install-command", INSTALL_COMMAND_SUMMARY).input::<InstallCommandArgs>().bind(PortHandled))
        .leaf(LeafBuilder::rpc("pair", PAIR_SUMMARY).input::<PairArgs>().positionals(["code"]).bind(PortHandled))
        .leaf(LeafBuilder::rpc("revoke", REVOKE_SUMMARY).input::<DeviceArgs>().positionals(["device"]).bind(PortHandled))
        .leaf(LeafBuilder::rpc("attach", ATTACH_SUMMARY).input::<DeviceArgs>().positionals(["device"]).bind(PortHandled))
        .leaf(LeafBuilder::rpc("detach", DETACH_SUMMARY).input::<DeviceArgs>().positionals(["device"]).bind(PortHandled))
        .leaf(LeafBuilder::rpc("move", MOVE_SUMMARY).input::<MoveArgs>().positionals(["device", "directory"]).bind(PortHandled))
}

/// Runs the leaf `invocation` names, which [`CommandPlugin::check`] passed.
pub(crate) async fn run(store: &Store, invocation: RpcInvocation, port: &PluginPort) -> Result<u8, PluginError> {
    let conversation = ConversationId::try_from(invocation.context.conversation.as_str())
        .map_err(|_| PluginError::failed("this session has no conversation"))?;
    let call = Call { store, invocation: &invocation, conversation: &conversation, port };
    let path: Vec<&str> = invocation.path.iter().map(String::as_str).collect();
    match path.as_slice() {
        [.., "forward", "list"] => call.forward_list().await,
        [.., "forward", "add"] => call.forward_add().await,
        [.., "forward", "remove"] => call.forward_remove().await,
        [.., "list"] => call.list().await,
        [.., "show"] => call.show().await,
        [.., "current"] => call.current().await,
        [.., "shell"] => call.shell().await,
        [.., "install-command"] => call.install_command().await,
        [.., "pair"] => call.pair().await,
        [.., "revoke"] => call.revoke().await,
        [.., "attach"] => call.attach().await,
        [.., "detach"] => call.detach().await,
        [.., "move"] => call.move_to().await,
        _ => Err(PluginError::failed(format!("the plugin has no command \"{}\"", path.join(" ")))),
    }
}

fn refused(message: impl Into<String>) -> PluginError {
    PluginError::Usage { message: message.into() }
}

/// What a device is to a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Role {
    Primary,
    Attached,
}

impl Role {
    fn word(self) -> &'static str {
        match self {
            Self::Primary => "primary",
            Self::Attached => "attached",
        }
    }
}

/// The user's devices as a call of a conversation sees them.
pub(crate) struct View {
    pub devices: Vec<CoreDevice>,
    pub facts: ServerFacts,
    /// The conversation's primary device and its directory there; none for a
    /// Cloud that was never made.
    pub primary: Option<(DeviceId, String)>,
    pub attached: Attached,
}

impl View {
    pub(crate) async fn of(store: &Store, port: &PluginPort, conversation: &ConversationId) -> Result<Self, PluginError> {
        let facts = port
            .conversation(conversation.clone())
            .await?
            .ok_or_else(|| PluginError::failed("no such conversation"))?;
        let devices = port.devices().await?;
        let mut attached = store.attached(port, conversation).await?;
        // One removed since is none of the user's.
        attached.devices.retain(|each| devices.iter().any(|device| device.id == each.device));
        Ok(Self {
            devices,
            facts: ask(port, ToServer::Facts).await?,
            primary: facts.device.map(|device| (device, facts.directory)),
            attached,
        })
    }

    fn device(&self, id: &DeviceId) -> Option<&CoreDevice> {
        self.devices.iter().find(|device| device.id == *id)
    }

    /// What the conversation calls `id` ([`Attached::names`]), its name for
    /// a device it does not reach, and the id for one the user no longer
    /// has.
    fn name(&self, id: &DeviceId) -> String {
        let primary = self.primary.as_ref().map(|(id, _)| id);
        self.attached
            .names(primary, &self.devices)
            .remove(id)
            .or_else(|| self.device(id).map(|device| device.name.clone()))
            .unwrap_or_else(|| id.to_string())
    }

    fn online(&self, id: &DeviceId) -> bool {
        self.device(id).is_some_and(|device| device.online)
    }

    fn is_cloud(&self, id: &DeviceId) -> bool {
        self.facts.cloud.as_ref() == Some(id)
    }

    /// The device `wanted` names, the first of [`Self::named`]; `Cloud`
    /// makes the user's Cloud on its first use.
    pub(crate) async fn resolve(&mut self, port: &PluginPort, wanted: &str) -> Result<Option<DeviceId>, PluginError> {
        if self.facts.cloud.is_none() && wanted == CLOUD {
            let cloud: DeviceId = ask(port, ToServer::Cloud).await?;
            self.facts.cloud = Some(cloud);
            self.devices = port.devices().await?;
        }
        Ok(self.named(wanted).into_iter().next())
    }

    /// Whether `id` runs a command now: it is connected, or it is the Cloud,
    /// which the server starts for the work.
    pub(crate) fn can_run(&self, id: &DeviceId) -> bool {
        self.online(id) || self.is_cloud(id)
    }

    /// What `id` is to the conversation, and where its commands start.
    pub(crate) fn role(&self, id: &DeviceId) -> Option<(Role, Option<String>)> {
        if let Some((primary, directory)) = &self.primary
            && primary == id
        {
            return Some((Role::Primary, Some(directory.clone())));
        }
        let attached = self.attached.devices.iter().find(|each| each.device == *id)?;
        let directory = attached.directory.clone().or_else(|| self.device(id).and_then(|device| device.home.clone()));
        Some((Role::Attached, directory))
    }

    /// The devices `wanted` may name, first the conversation's, by name or
    /// id, then any by its id, then any by its name, the Cloud after a paired
    /// device of its name.
    fn named(&self, wanted: &str) -> Vec<DeviceId> {
        let mut found: Vec<DeviceId> = Vec::new();
        let mut push = |id: &DeviceId| {
            if !found.contains(id) {
                found.push(id.clone());
            }
        };
        let reached = self.primary.iter().map(|(id, _)| id).chain(self.attached.devices.iter().map(|each| &each.device));
        for id in reached {
            if id.as_str() == wanted || self.name(id) == wanted {
                push(id);
            }
        }
        let mut devices: Vec<&CoreDevice> = self.devices.iter().collect();
        devices.sort_by_key(|device| self.is_cloud(&device.id));
        for device in devices.iter().filter(|device| device.id.as_str() == wanted) {
            push(&device.id);
        }
        for device in devices.iter().filter(|device| device.name == wanted) {
            push(&device.id);
        }
        found
    }

    /// The state of `id` as `list` shows it.
    fn status(&self, id: &DeviceId) -> &'static str {
        match self.online(id) {
            true => "online",
            false if self.is_cloud(id) => "stopped",
            false if self.facts.updating.contains(id) => "updating",
            false => "offline",
        }
    }

    /// The user's devices as `list` and `show` tell them, those the
    /// conversation reaches first, the primary one first, the Cloud first of
    /// the others.
    fn listed(&self) -> Vec<ListedDevice> {
        let mut devices: Vec<&CoreDevice> = self.devices.iter().collect();
        devices.sort_by_key(|device| (self.role(&device.id).map(|(role, _)| role).map_or(2, |role| role as u8), !self.is_cloud(&device.id)));
        devices
            .into_iter()
            .map(|device| {
                let role = self.role(&device.id);
                ListedDevice {
                    name: self.name(&device.id),
                    id: device.id.to_string(),
                    status: self.status(&device.id),
                    role: role.as_ref().map(|(role, _)| role.word()),
                    directory: role.and_then(|(_, directory)| directory).filter(|path| !path.is_empty()),
                    machine: device.machine.clone(),
                    runner: device.runner.clone(),
                    last_seen: device.last_seen_at,
                    ephemeral: self.facts.ephemeral.contains(&device.id),
                    restricted: device.restricted,
                }
            })
            .collect()
    }
}

/// One call of a leaf.
struct Call<'a> {
    store: &'a Store,
    invocation: &'a RpcInvocation,
    conversation: &'a ConversationId,
    port: &'a PluginPort,
}

impl Call<'_> {
    async fn view(&self) -> Result<View, PluginError> {
        View::of(self.store, self.port, self.conversation).await
    }

    /// Whether the main agent made the call; its id is its conversation's.
    fn by_main_agent(&self) -> bool {
        self.invocation
            .caller
            .as_ref()
            .is_some_and(|caller| caller.node.as_str() == self.conversation.as_str())
    }

    async fn print(&self, text: String) -> Result<u8, PluginError> {
        self.port.rpc().stdout(text).await?;
        Ok(0)
    }

    async fn print_json(&self, value: &impl Serialize) -> Result<u8, PluginError> {
        let text = serde_json::to_string(value).map_err(PluginError::failed)?;
        self.print(format!("{text}\n")).await
    }

    /// The device `wanted` names ([`View::resolve`]).
    async fn resolve(&self, view: &mut View, wanted: &str) -> Result<DeviceId, PluginError> {
        view.resolve(self.port, wanted)
            .await?
            .ok_or_else(|| refused(format!("{wanted}: no device of this name or id (see `jush device list`)")))
    }

    /// The device `wanted` names for `revoke` and `pair --replace`: an
    /// exact id wins, and several devices of the name are refused, so the
    /// caller picks the id.
    fn resolve_unique(&self, view: &View, wanted: &str) -> Result<DeviceId, PluginError> {
        let found = view.named(wanted);
        if let Some(exact) = found.iter().find(|id| id.as_str() == wanted) {
            return Ok(exact.clone());
        }
        match found.as_slice() {
            [] => Err(refused(format!("{wanted}: no device of this name or id (see `jush device list`)"))),
            [one] => Ok(one.clone()),
            several => {
                let ids: Vec<&str> = several.iter().map(DeviceId::as_str).collect();
                Err(refused(format!(
                    "{wanted}: multiple devices share this name ({}); pass the device id from `jush device list`",
                    ids.join(", ")
                )))
            }
        }
    }

    /// Attaches `device`, named `name`, unless it is the conversation's
    /// primary device. Answers what the conversation calls it now.
    async fn attach_device(&self, device: &DeviceId, name: &str) -> Result<String, PluginError> {
        let primary = self.view().await?.primary;
        if primary.is_some_and(|(primary, _)| primary == *device) {
            return Err(refused(format!("{name}: this conversation's primary device already")));
        }
        let reach = ToServer::Reach { conversation: self.conversation.clone(), device: device.clone() };
        ask::<()>(self.port, reach).await?;
        self.store.attach(self.port, self.conversation, device.clone(), None).await?;
        Ok(self.view().await?.name(device))
    }

    async fn list(&self) -> Result<u8, PluginError> {
        let NoArgs {} = decode_args(self.invocation)?;
        let view = self.view().await?;
        let listed = view.listed();
        if view.facts.cloud.is_none() {
            let note = "the Cloud is not created yet; it is made when a conversation first runs there";
            self.port.rpc().stderr(warning("jush device list", note)).await?;
        }
        if self.invocation.json {
            return self.print_json(&listed).await;
        }
        let mut table =
            Table::new(["name", "id", "status", "role", "restricted", "ephemeral", "system", "cpu", "memory", "disk", "directory"]);
        for device in &listed {
            table.row::<Cell>([
                device.name.as_str().into(),
                device.id.as_str().into(),
                device.status.into(),
                device.role.into(),
                device.restricted.then_some("yes").into(),
                device.ephemeral.then_some("yes").into(),
                machine::system_cell(&device.machine).into(),
                machine::cpu_cell(&device.machine).into(),
                machine::memory_cell(&device.machine).into(),
                machine::disk_cell(&device.machine).into(),
                device.directory.as_deref().into(),
            ]);
        }
        self.print(table.render()).await
    }

    async fn show(&self) -> Result<u8, PluginError> {
        let DeviceArgs { device: wanted } = decode_args(self.invocation)?;
        let listed = self.view().await?.listed();
        let Some(device) = listed
            .iter()
            .find(|device| device.name == wanted)
            .or_else(|| listed.iter().find(|device| device.id == wanted))
        else {
            return Err(refused(format!("{wanted}: no device of this name or id (see `jush device list`)")));
        };
        if self.invocation.json {
            return self.print_json(device).await;
        }
        let machine = &device.machine;
        let mut fields = Fields::new();
        fields
            .field("Name", device.name.as_str())
            .field("ID", device.id.as_str())
            .field("Status", device.status)
            .field("Role", device.role)
            .field("Directory", device.directory.as_deref())
            .field("System", machine::system_line(machine))
            .field("CPU", machine::cpu_line(machine));
        let gpus = machine::gpu_lines(machine);
        if gpus.is_empty() {
            fields.field("GPU", None::<String>);
        }
        for gpu in gpus {
            fields.field("GPU", gpu);
        }
        fields
            .field("Memory", machine::memory_line(machine))
            .field("Disk", machine::disk_line(machine))
            .field("Up", machine::up_line(machine))
            .field("Runner", device.runner.as_deref())
            .field(
                "Access",
                match device.restricted {
                    true => "restricted (no account commands, credentials, outbound forwards, or synced skills)",
                    false => "full",
                },
            );
        if device.ephemeral {
            fields.field("Lifecycle", "ephemeral (revoked after 10 min offline)");
        }
        if machine.usage.is_none() {
            fields.field("Last seen", device.last_seen);
        }
        self.print(fields.render()).await
    }

    async fn current(&self) -> Result<u8, PluginError> {
        let NoArgs {} = decode_args(self.invocation)?;
        let view = self.view().await?;
        let Some((device, directory)) = &view.primary else {
            return Err(refused("this conversation runs on the Cloud, which is not created yet"));
        };
        let shown = CurrentDevice {
            name: view.name(device),
            id: device.to_string(),
            status: if view.online(device) { "online" } else { "offline" },
            directory: directory.clone(),
        };
        if self.invocation.json {
            return self.print_json(&shown).await;
        }
        let mut fields = Fields::new();
        fields
            .field("Name", shown.name.as_str())
            .field("ID", shown.id.as_str())
            .field("Status", shown.status)
            .field("Directory", shown.directory.as_str());
        self.print(fields.render()).await
    }

    async fn shell(&self) -> Result<u8, PluginError> {
        let ShellArgs { device, script } = decode_args(self.invocation)?;
        // Without a script argument stdin is the script, as `ssh host bash
        // -s` takes it, and the job gets no stdin of its own.
        let (script, streams_stdin) = match script {
            Some(script) => (script, true),
            None => (self.script_from_stdin().await?, false),
        };
        let mut view = self.view().await?;
        let id = self.resolve(&mut view, &device).await?;
        let name = view.name(&id);
        if view.role(&id).is_none() {
            self.attach_device(&id, &name).await?;
            view.attached = self.store.attached(self.port, self.conversation).await?;
        }
        let (_, directory) = view.role(&id).ok_or_else(|| refused(format!("{name}: not reachable from this conversation (see `jush device list`)")))?;
        Ok(self.port.run_on(id, directory, script, streams_stdin).await?)
    }

    /// The whole of the call's stdin, as a script, up to the limit of a stdin
    /// body; reading stops at the limit, so an endless producer is not drained.
    async fn script_from_stdin(&self) -> Result<String, PluginError> {
        let rpc = self.port.rpc();
        let mut bytes = Vec::new();
        while let Some(chunk) = rpc.read_stdin().await? {
            if bytes.len() + chunk.len() > MAX_STDIN_BODY {
                return Err(refused("the script on stdin exceeds 1 MiB: copy a long one to the device as a file and run that"));
            }
            bytes.extend_from_slice(&chunk);
        }
        if bytes.is_empty() {
            return Err(refused("no script: give it as an argument or on stdin, as a quoted heredoc"));
        }
        String::from_utf8(bytes).map_err(|_| refused("the script on stdin is not UTF-8 text"))
    }

    async fn install_command(&self) -> Result<u8, PluginError> {
        let InstallCommandArgs { system } = decode_args(self.invocation)?;
        let installers: Installers = ask(self.port, ToServer::InstallCommands).await?;
        let commands = installers.ok_or_else(|| PluginError::failed("the backend is not listening yet"))?;
        let text = match system {
            Some(System::Linux) => commands.linux,
            Some(System::Macos) => commands.macos,
            Some(System::Windows) => commands.windows,
            None => format!("linux: {}\nmacos: {}\nwindows: {}", commands.linux, commands.macos, commands.windows),
        };
        self.print(format!("{text}\n")).await
    }

    async fn pair(&self) -> Result<u8, PluginError> {
        let PairArgs { code, replace, ephemeral, restricted } = decode_args(self.invocation)?;
        let view = self.view().await?;
        let replace = match replace {
            Some(wanted) => {
                if !self.by_main_agent() {
                    return Err(refused("only the main agent can replace a device"));
                }
                let id = match wanted.as_str() {
                    CLOUD => None,
                    _ => Some(self.resolve_unique(&view, &wanted)?),
                };
                let Some(id) = id.filter(|id| !view.is_cloud(id)) else {
                    return Err(refused("the Cloud cannot be replaced by pairing"));
                };
                if self.invocation.device == id.as_str() {
                    return Err(refused(format!(
                        "{}: cannot replace the device running this command; move the conversation or run from another device first",
                        view.name(&id)
                    )));
                }
                Some(id)
            }
            None => None,
        };
        let ephemeral = ephemeral.unwrap_or(false);
        let replacing = replace.is_some();
        let pair = ToServer::Pair { code, replace, ephemeral, restricted: restricted.unwrap_or(false) };
        let PairedDevice { id, name, restricted } = ask(self.port, pair).await?;
        let note = match (restricted, ephemeral) {
            (true, true) => " (restricted; ephemeral; revoked after 10 min offline)",
            (true, false) => " (restricted)",
            (false, true) => " (ephemeral; revoked after 10 min offline)",
            (false, false) => "",
        };
        if replacing {
            return match view.role(&id) {
                Some((Role::Primary, _)) => {
                    self.print(format!("Replaced {name} (id {id}){note}; it stays this conversation's primary device.\n")).await
                }
                Some((Role::Attached, _)) => {
                    self.print(format!("Replaced {name} (id {id}){note}; still attached as {}.\n", view.name(&id))).await
                }
                None => {
                    let attached = self
                        .attach_device(&id, &name)
                        .await
                        .map_err(|error| refused(format!("Replaced {name} (id {id}), but it could not be attached: {error}")))?;
                    self.print(format!("Replaced {name} (id {id}){note}; attached as {attached}.\n")).await
                }
            };
        }
        let attached = self
            .attach_device(&id, &name)
            .await
            .map_err(|error| refused(format!("Paired as {name}, but it could not be attached: {error}")))?;
        self.print(format!("Paired as {name}{note}; attached as {attached}.\n")).await
    }

    async fn revoke(&self) -> Result<u8, PluginError> {
        let DeviceArgs { device: wanted } = decode_args(self.invocation)?;
        if !self.by_main_agent() {
            return Err(refused("only the main agent can revoke a device"));
        }
        if wanted == CLOUD {
            return Err(refused("the Cloud cannot be revoked"));
        }
        let view = self.view().await?;
        let id = self.resolve_unique(&view, &wanted)?;
        let name = view.name(&id);
        if view.is_cloud(&id) {
            return Err(refused("the Cloud cannot be revoked"));
        }
        if matches!(view.role(&id), Some((Role::Primary, _))) {
            return Err(refused(format!(
                "{name}: this conversation's primary device, which cannot be revoked from itself; move the conversation to another device with `jush device move` first"
            )));
        }
        if self.invocation.device == id.as_str() {
            return Err(refused(format!("{name}: cannot revoke the device running this command; run from another device instead")));
        }
        let Revoked { projects } = ask(self.port, ToServer::Revoke { device: id.clone() }).await?;
        self.store.detach(self.port, self.conversation, &id).await?;
        match projects.len() {
            0 => self.print(format!("Revoked {name} (id {id}).\n")).await,
            count => {
                let noun = if count == 1 { "project" } else { "projects" };
                self.print(format!("Revoked {name} (id {id}); removed {count} {noun} (files and conversations kept).\n")).await
            }
        }
    }

    async fn attach(&self) -> Result<u8, PluginError> {
        let DeviceArgs { device: wanted } = decode_args(self.invocation)?;
        let mut view = self.view().await?;
        let id = self.resolve(&mut view, &wanted).await?;
        let name = view.name(&id);
        let attached = self.attach_device(&id, &name).await?;
        self.print(format!("Attached {name} as {attached}; run commands there with a `shell` call's `device: {attached}`.\n")).await
    }

    async fn detach(&self) -> Result<u8, PluginError> {
        let DeviceArgs { device: wanted } = decode_args(self.invocation)?;
        let view = self.view().await?;
        let Some(id) = view
            .named(&wanted)
            .into_iter()
            .find(|id| view.role(id).is_some())
        else {
            return Err(refused(format!("{wanted}: not attached to this conversation (see `jush device list`)")));
        };
        let name = view.name(&id);
        if matches!(view.role(&id), Some((Role::Primary, _))) {
            return Err(refused(format!("{name}: this conversation's primary device, which cannot be detached")));
        }
        // First, so a leave that fails keeps the device attached.
        self.port.leave_device(id.clone()).await?;
        self.store.detach(self.port, self.conversation, &id).await?;
        self.print(format!("{name} is detached.\n")).await
    }

    async fn move_to(&self) -> Result<u8, PluginError> {
        let MoveArgs { device, directory } = decode_args(self.invocation)?;
        let mut view = self.view().await?;
        let id = self.resolve(&mut view, &device).await?;
        let name = if view.is_cloud(&id) { "the Cloud".to_owned() } else { view.name(&id) };
        if view.device(&id).is_some_and(|device| device.restricted) {
            return Err(refused(format!(
                "{name} is restricted and cannot be a conversation's primary device; attach it and run commands there with shell(device: \"{name}\")"
            )));
        }
        let target = ConversationTarget { device: id, path: Some(directory) };
        if self.by_main_agent() || self.invocation.caller.is_none() {
            return match self.port.move_to(target, None).await? {
                None => self.print("This conversation runs there already.\n".to_owned()).await,
                Some(directory) => self.print(format!("Moved to {name} ({directory}).\n")).await,
            };
        }
        let node = self.invocation.caller.as_ref().map(|caller| caller.node.clone());
        let checked = self.port.move_to(target, node).await?.unwrap_or_default();
        let (stays, path) = match &view.primary {
            Some((primary, path)) if view.is_cloud(primary) => ("the Cloud".to_owned(), path.clone()),
            Some((primary, path)) => (view.name(primary), path.clone()),
            None => ("the Cloud".to_owned(), String::new()),
        };
        self.print(format!("Moved you to {name} ({checked}); this conversation stays on {stays} ({path}).\n")).await
    }

    /// The user's forwards as `forward list` prints them, each device by its
    /// name.
    fn listed_forwards(&self, view: &View, forwards: &[PortForwardDto]) -> Vec<ListedForward> {
        forwards
            .iter()
            .map(|forward| ListedForward {
                id: forward.id.to_string(),
                listen_device: view.name(&forward.listen_device),
                listen_device_id: forward.listen_device.to_string(),
                listen_port: forward.listen_port,
                connect_device: forward.connect_device.as_ref().map(|device| view.name(device)),
                connect_device_id: forward.connect_device.as_ref().map(ToString::to_string),
                connect_address: forward.connect_address.to_string(),
                enabled: forward.enabled,
                state: state_words(view, forward),
            })
            .collect()
    }

    /// Refuses a forward with a device among `ends` the conversation does not
    /// reach, since a forward outlives the conversation and lets any program
    /// on its listening device reach the address it connects to.
    fn ends_reached<'a>(&self, view: &View, ends: impl IntoIterator<Item = &'a DeviceId>) -> Result<(), PluginError> {
        for end in ends {
            if view.role(end).is_none() {
                let name = view.name(end);
                return Err(refused(format!(
                    "{name}: this conversation does not reach it; `jush device attach \"{name}\"` attaches it"
                )));
            }
        }
        Ok(())
    }

    async fn forward_list(&self) -> Result<u8, PluginError> {
        let NoArgs {} = decode_args(self.invocation)?;
        let view = self.view().await?;
        let forwards: Forwards = ask(self.port, ToServer::Forwards).await?;
        let listed = self.listed_forwards(&view, &forwards);
        if self.invocation.json {
            return self.print_json(&listed).await;
        }
        let mut table = Table::new(["id", "listen", "connect", "state"]);
        for forward in &listed {
            table.row::<Cell>([
                forward.id.as_str().into(),
                forward.listen().into(),
                forward.connect().into(),
                forward.state.as_str().into(),
            ]);
        }
        self.print(table.render()).await
    }

    async fn forward_add(&self) -> Result<u8, PluginError> {
        let AddArgs { listen, connect } = decode_args(self.invocation)?;
        let (listen_name, listen_port) = listen
            .rsplit_once(':')
            .ok_or_else(|| refused("--listen takes <device>:<port>, such as Cloud:11434"))?;
        let listen_port: u16 = listen_port
            .parse()
            .ok()
            .filter(|port| *port != 0)
            .ok_or_else(|| refused(format!("{listen_port}: a port is a number from 1 to 65535")))?;
        let (connect_name, address) = connect
            .split_once(':')
            .ok_or_else(|| refused("--connect takes <device>:<address>, such as \"MacBook Pro:localhost:11434\""))?;
        let address = ForwardAddress::try_from(address.to_owned()).map_err(|error| refused(error.to_string()))?;
        let mut view = self.view().await?;
        let listen = self.resolve(&mut view, listen_name).await?;
        let connect = self.resolve(&mut view, connect_name).await?;
        self.ends_reached(&view, [&listen, &connect])?;
        if view.device(&listen).is_some_and(|device| device.restricted) {
            return Err(refused(format!("{} is restricted and cannot listen on port forwards", view.name(&listen))));
        }
        let patch = PortForwardPatch {
            listen_device: Some(listen),
            listen_port: Some(listen_port),
            connect_device: Some(Some(connect)),
            connect_address: Some(address),
            enabled: Some(true),
        };
        let forward: PortForwardDto = ask(self.port, ToServer::AddForward { patch }).await?;
        let added = self.listed_forwards(&view, std::slice::from_ref(&forward)).pop().expect("a forward is listed");
        if self.invocation.json {
            return self.print_json(&added).await;
        }
        let mut fields = Fields::new();
        fields
            .field("ID", added.id.as_str())
            .field("Listen", added.listen())
            .field("Connect", added.connect())
            .field("Enabled", added.enabled)
            .field("State", added.state.as_str());
        self.print(fields.render()).await
    }

    async fn forward_remove(&self) -> Result<u8, PluginError> {
        let RemoveArgs { forward: named } = decode_args(self.invocation)?;
        let mut view = self.view().await?;
        let forwards: Forwards = ask(self.port, ToServer::Forwards).await?;
        let mut found: Vec<&PortForwardDto> = forwards.iter().filter(|forward| forward.id.as_str() == named).collect();
        if found.is_empty()
            && let Some((listen_name, listen_port)) = named.rsplit_once(':')
            && let Ok(listen_port) = listen_port.parse::<u16>()
            // A device the user has none of names no forward, which the
            // answer below says of the whole argument.
            && let Ok(listen) = self.resolve(&mut view, listen_name).await
        {
            found = forwards
                .iter()
                .filter(|forward| forward.listen_device == listen && forward.listen_port == listen_port)
                .collect();
        }
        let forward = match found.as_slice() {
            [] => {
                return Err(refused(format!(
                    "{named}: no port forward has this id or listens there (see `jush device forward list`)"
                )));
            }
            [one] => *one,
            several => {
                let ids: Vec<&str> = several.iter().map(|forward| forward.id.as_str()).collect();
                return Err(refused(format!(
                    "{named}: {} port forwards listen there; remove one by its id: {}",
                    ids.len(),
                    ids.join(", ")
                )));
            }
        };
        self.ends_reached(&view, std::iter::once(&forward.listen_device).chain(forward.connect_device.as_ref()))?;
        let removed = self.listed_forwards(&view, std::slice::from_ref(forward)).pop().expect("a forward is listed");
        let () = ask(self.port, ToServer::RemoveForward { id: forward.id.clone() }).await?;
        self.print(format!("Removed {} → {}.\n", removed.listen(), removed.connect())).await
    }
}

/// What a forward does now, in the words of its row in Settings › Port
/// Forwarding, from what its Listen On runner announced and whether its
/// devices are online.
fn state_words(view: &View, forward: &PortForwardDto) -> String {
    if !forward.enabled {
        return "Off".to_owned();
    }
    let Some(connect) = &forward.connect_device else {
        return "Choose a device to connect to.".to_owned();
    };
    for device in [&forward.listen_device, connect] {
        if !view.online(device) {
            return format!("{} is offline", view.name(device));
        }
    }
    match &forward.state {
        Some(ForwardRunState::PortInUse) => format!("Port {} is in use on {}", forward.listen_port, view.name(&forward.listen_device)),
        Some(ForwardRunState::Listening { direct, relay, .. }) => {
            let paths: Vec<String> = [("Direct", *direct), ("Relay", *relay)]
                .into_iter()
                .filter(|(_, count)| *count > 0)
                .map(|(path, count)| match count {
                    1 => format!("{path} · 1 connection"),
                    count => format!("{path} · {count} connections"),
                })
                .collect();
            if paths.is_empty() { "Idle".to_owned() } else { paths.join(", ") }
        }
        None => "Starting…".to_owned(),
    }
}
