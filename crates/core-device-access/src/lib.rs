//! The conversation's device access: the one way to a conversation's primary or
//! attached device.
//!
//! The crate holds:
//!
//! - Target resolution, and the transitions that end what a conversation holds
//!   on a device (a switch, a release, a detach).
//! - File transfers, uploads, remote files, user streams and the file watch.
//! - The shell environments of the agent's nodes over the access.
//! - The owner's scripts on a device, which no transcript holds.
//! - The conversation's attachments: a file copied from a device, and one
//!   written on a device.
//! - The product's `jush device` group.
//!
//! The operations are methods of `dyn DeviceCore`, what device access needs of its
//! user's core (`crates/core/src/lib.rs`), which the core
//! implements.
//!
//! Everything that reaches a conversation's device on the conversation's behalf
//! goes through device access, whether the agent resolves its device for a tool
//! call or the backend writes an attachment, lists the working tree or reads a
//! file for the web app. For every kind of target, device access:
//!
//! - Resolves the target.
//! - Has a released conversation hold its devices again.
//! - Wakes a stopped Cloud and holds it for the operation, unless the user
//!   only reads (`with_unheld_device`, `with_reading_device`) or the operation is a
//!   restore's, which wakes none.
//! - Takes the conversation's file gate, so the operation excludes a release
//!   or a target switch; `with_unheld_device` lets it go before it calls the
//!   device, so a device slow to answer a read holds nothing behind it.
//!
//! A plugin writes to a device only as an agent's command does: it asks for an
//! attachment there ([`attachments`]), and the operation takes the conversation
//! access. Its reads of a conversation's files never wake the device, and the
//! device directories its user needs are installed by a job's own admission. Any
//! other change to wake or gate behavior is decided here, not introduced as a
//! bypass.
//!
//! These are every way to a device; the last three touch no conversation's files:
//!
//! ```text
//! way                    takes                       a stopped Cloud
//! ---------------------  --------------------------  -------------------
//! conversation access    file gate, Cloud admission  woken; reset waited
//! stream admission       file gate while admitting   not woken
//! lifecycle access       nothing (a runner message)  not woken
//! device access          nothing; caller owns it     not woken
//! machine access         the machine's admission     woken; reset waited
//! ```
//!
//! The ways differ as follows:
//!
//! - Stream admission serves user streams, one-shot user calls that must not
//!   wake the device and a plugin's reads of a conversation's files.
//! - Lifecycle access is the conversation release, told to each connected
//!   runner at once, and the release of a package's residents for every
//!   conversation, which a plugin turned off asks of each connected device. It
//!   stores nothing: a device that is away, or loses the message, holds what the
//!   records say after its next `hello`.
//! - Device access is the owner's work on a device whose runner is connected,
//!   once a returning device's runner is back (`crates/core-devices/src/devices.rs`):
//!   a direct channel, the device log, browsing directories to choose a target,
//!   a port forward's listener. It takes no file gate and checks no
//!   conversation's binding, so a transition does not wait for it. It never
//!   wakes a Cloud, since a log is read when its device runs again and showing a
//!   version is no reason to wake one.
//! - Machine access is for work that needs the machine itself, such as creating
//!   a Cloud project's directory or a provider's process on the Subscriptions
//!   machine.
//!
//! The state this protects lives in the user's core because one core holds
//! all of a user's conversations, devices and Cloud: the file gates, the
//! admission of transfers and streams, and the transitions that end them. The
//! edge moves the bytes of transfers and user streams. Admitting them is the
//! core's. A runner connection makes a conversation's device handle only against
//! a lease of that conversation's file gate, which only device access takes, so
//! no other code can make one.
//!
//! Other work holds the conversation through the gate itself (`file_gate`),
//! whose leases make no device. Device access never sees `Core`, and no second way
//! to a conversation's device exists.

pub mod access;
pub mod account_machines;
pub mod attachments;
pub mod device_git;
pub mod directories;
pub mod file_watch;
pub mod forward_commands;
pub mod device_commands;
pub mod keeper;
pub mod kept;
pub mod lease;
mod machine;
pub mod plugin_files;
pub mod remote_files;
pub mod scripts;
pub mod shells;
pub mod stream;
pub mod target;
pub mod transfer;
pub mod transition;
pub mod uploads;

use std::rc::Rc;
use std::sync::Arc;

use jush_core_blobs::blobs::UserBlobs;
use jush_core_store::store::CoreStore;
use jush_core_store::StorageError;
use jush_core_store::conversations::ConversationDb;
use jush_runner_client::Pipes;
use jush_core_devices::devices::Devices;
use jush_core_devices::packages::Packages;
use jush_web_api_protocol::devices::{DeviceDto, InstallCommands};
use jush_core_devices::router::CommandRouter;
use jush_core_store::conversation_index::ConversationChange;
use jush_web_api_protocol::conversations::ConversationTarget;
use jush_agent_store::Placement;
use jush_shared_types::{Clock, NodeId};
use jush_web_api_protocol::ids::{ConversationId, DeviceId, UserId};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use futures_util::future::LocalBoxFuture;

use self::access::Conversations;
use self::device_commands::{DeviceFacts, PairOptions};
use self::plugin_files::{DirectorySets, PluginInstalls};
use self::transition::{ChangeRefusal, Switched};

/// What device access needs of its user's core: the handles its operations
/// use, and the conversation's idle watch, which every device admission starts.
pub trait DeviceCore {
    fn user(&self) -> &UserId;
    fn store(&self) -> &CoreStore;
    /// The wall clock the backend reads times from.
    fn clock(&self) -> &Arc<dyn Clock>;
    /// The user's devices, each with its runner connection.
    fn devices(&self) -> &Devices;
    /// The pipes of the user's devices.
    fn pipes(&self) -> &Pipes;
    /// Each agent node's commands, for the rpc calls of its jobs.
    fn commands(&self) -> &CommandRouter;
    /// Each conversation's slot, with its file gate and transfers.
    fn conversations(&self) -> &Conversations;
    /// The user's blob namespace.
    fn blobs(&self) -> UserBlobs;
    /// The database of the user's conversation `conversation`.
    fn conversation_db(&self, conversation: &ConversationId) -> ConversationDb;
    /// The command packages the conversations' commands bind to.
    fn packages(&self) -> &dyn Packages;

    /// Pairs the runner waiting under the pairing code `code` with the user,
    /// on a new device or in the place of the one `options` names, as `jush
    /// device pair` asks; a refusal says why in the words the agent reads.
    fn pair<'a>(&'a self, code: &'a str, options: PairOptions) -> LocalBoxFuture<'a, Result<DeviceDto, String>>;
    /// Revokes the paired device `device`, as `jush device revoke` asks: its
    /// runner removes itself. Answers the names of the projects that went
    /// with it.
    fn revoke_device(&self, device: DeviceId) -> LocalBoxFuture<'_, Result<Vec<String>, String>>;
    /// The commands that install a runner that connects here, which
    /// `jush device install-command` prints; none while nothing serves the
    /// installers.
    fn install_commands(&self) -> Option<InstallCommands>;
    /// Every task the core spawns, which its close waits for.
    fn tasks(&self) -> &TaskTracker;
    /// Resolves once the core starts closing.
    fn closed(&self) -> tokio_util::sync::WaitForCancellationFuture<'_>;
    /// Whoever starts and stops devices of the core; none when nobody does.
    fn keeper(&self) -> Option<Rc<dyn keeper::DeviceKeeper>>;
    /// The machines subscription accounts run on; none where no machine runs.
    fn account_machines(&self) -> Option<Rc<dyn account_machines::AccountMachines>>;
    /// What whoever runs the core keeps of the user's devices that `jush
    /// device` tells the agent.
    fn device_facts(&self) -> LocalBoxFuture<'_, Result<DeviceFacts, StorageError>>;
    /// The user's Cloud, made on its first use; a refusal where none runs.
    fn cloud_device(&self) -> LocalBoxFuture<'_, Result<DeviceId, String>>;
    /// The core, for a task that outlives the call that starts it.
    fn this(&self) -> Rc<dyn DeviceCore>;
    /// The placements of the conversation's live subagents, each a device and
    /// a directory there; none while its tree is not open
    /// (`crates/agent-server/src/node/mod.rs`).
    fn agent_placements(&self, conversation: &ConversationId) -> Vec<Placement>;
    /// Whether the conversation's subagent `node` is live and works on
    /// `device`.
    fn agent_works_on(&self, conversation: &ConversationId, node: &NodeId, device: &DeviceId) -> bool;
    /// Changes whenever a subagent of the conversation starts or ends, and
    /// is closed once its tree closes; none while its tree is not open.
    fn agent_changes(&self, conversation: &ConversationId) -> Option<tokio::sync::watch::Receiver<u64>>;
    /// Starts the conversation's idle watch unless one runs, as each device
    /// admission does (`crates/core/src/lifecycle/mod.rs`).
    fn track_idle(&self, conversation: &ConversationId);
    /// The device directories of the user's plugins, which each device
    /// receives in the background (`plugin_files.rs`).
    fn directory_sets(&self) -> LocalBoxFuture<'_, Result<DirectorySets, String>>;
    /// What the core remembers of its devices' directories.
    fn plugin_installs(&self) -> &PluginInstalls;
    /// The scopes of plugins' directories the commands on `device` read
    /// (`DeviceDirectory::scope`), beside every conversation's: whoever runs
    /// the core groups its conversations, and names each group's.
    fn device_scopes<'a>(&'a self, device: &'a DeviceId) -> LocalBoxFuture<'a, Result<Vec<String>, StorageError>>;
    /// Applies `change` to the conversation through the core's one entry
    /// for its changes, and shows it on the user's pages, as a change the
    /// user makes.
    fn transition<'a>(
        &'a self,
        conversation: &'a ConversationId,
        change: ConversationChange,
    ) -> LocalBoxFuture<'a, Result<(), ChangeRefusal>>;
    /// Sends the conversation's summary to the user's pages again, after a
    /// change of a fact it carries that no `transition` makes, such as a new
    /// attachment.
    fn summary_changed(&self, conversation: &ConversationId);
    /// Moves the conversation to `to` at once, through the one operation a
    /// page's move takes too; answers the move made, none when it runs there
    /// already (`crates/core-device-access/src/transition.rs`). `cancel`
    /// ends it until its commit starts.
    fn move_conversation<'a>(
        &'a self,
        conversation: &'a ConversationId,
        to: ConversationTarget,
        cancel: &'a CancellationToken,
    ) -> LocalBoxFuture<'a, Result<Option<Switched>, ChangeRefusal>>;
    /// Whether the conversation's agent `node` may move with `jush device
    /// move`, which refuses a side question before it reaches any device
    /// (`AgentServer::may_move_agent`).
    fn agent_may_move(&self, conversation: &ConversationId, node: &NodeId) -> Result<(), String>;
    /// Moves the conversation's subagent `node` alone to `placement`, a
    /// directory checked on that device, from its next `shell` call on
    /// (`AgentServer::move_agent`).
    fn move_agent<'a>(
        &'a self,
        conversation: &'a ConversationId,
        node: &'a NodeId,
        placement: Placement,
    ) -> LocalBoxFuture<'a, Result<(), String>>;
    /// Tells whoever runs the core that `device` names the directory `from`,
    /// as it was typed, `to`, before the conversations there take the name
    /// (`CoreStore::name_directory`).
    fn directory_renamed<'a>(
        &'a self,
        device: &'a DeviceId,
        from: &'a str,
        to: &'a str,
    ) -> LocalBoxFuture<'a, Result<(), StorageError>>;
    /// Tells the user's pages and the agents that a directory a device named
    /// at its first use replaced the one typed, for each of `conversations`
    /// (`CoreStore::name_directory`). Never waits: the operation that named
    /// it holds a conversation's file gate.
    fn directory_named(&self, conversations: Vec<ConversationId>);
    /// The user's port forwards, as `jush device forward list` names them.
    fn port_forwards(&self) -> LocalBoxFuture<'_, Result<Vec<jush_web_api_protocol::port_forwards::PortForwardDto>, String>>;
    /// Adds a port forward from its defaults with `patch` over them.
    fn add_port_forward(
        &self,
        patch: jush_web_api_protocol::port_forwards::PortForwardPatch,
    ) -> LocalBoxFuture<'_, Result<jush_web_api_protocol::port_forwards::PortForwardDto, String>>;
    /// Removes the port forward `id`.
    fn remove_port_forward(
        &self,
        id: jush_web_api_protocol::ids::PortForwardId,
    ) -> LocalBoxFuture<'_, Result<(), String>>;
}

/// The root node of a conversation's tree, whose id is the conversation's in
/// the spelling the index keeps.
pub fn root_of(conversation: &ConversationId) -> NodeId {
    NodeId::try_from(conversation.as_str()).expect("a conversation id is never empty")
}

/// The conversation a tree's root belongs to. The core opens trees only
/// under the roots `root_of` names, so every root is a conversation id.
pub fn conversation_of(root: &NodeId) -> ConversationId {
    ConversationId::try_from(root.as_str()).expect("the core opens trees only for conversations")
}
