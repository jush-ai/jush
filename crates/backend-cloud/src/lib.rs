//! The Cloud (`crates/machine-manager/src/lib.rs`): each user's one managed
//! device, a device behind a runner like a paired device, which the machine
//! manager runs as a gVisor sandbox.
//!
//! The user's core holds the Cloud's machine:
//!
//! - Its phase, and the capacity permit it holds while it is not stopped.
//! - Its gate, which every operation on it holds and which an idle stop and a
//!   reset reserve.
//! - The transitions that change it: boot and recovery, save, checkpoint and
//!   reset.
//!
//! The capacity across users and the machine manager's client are services
//! every core shares.
//!
//! The Cloud's operations are methods of `dyn CloudCore`, what the Cloud needs
//! of its user's core, which this crate implements for the core
//! (`user_core`).
//!
//! # Lifecycle rules
//!
//! Device identity survives wake, stop, runtime loss and reset. Concurrent
//! first uses join one allocation and wake, and metadata alone never creates a
//! sandbox.
//!
//! A wake that succeeds means only that the runtime started. The Cloud is ready
//! once its runner has authenticated and the command transport is up, so
//! starting `runsc` alone never marks it ready.
//!
//! A failed boot, save or reset keeps the device and the operation's error. A
//! retry waits until recovery has established the authoritative state.
//!
//! - Runtime loss: a loss while the backend is saving or resetting the device
//!   is ignored, since the operation is already ending the sandbox. A loss
//!   while it boots counts toward the crash loop, and the boot fails when its
//!   runner does not connect. Crash-loop protection stops repeated automatic
//!   boots while a reset stays possible, and a reset clears the recorded
//!   losses.
//! - Idle rule: the rule applies across every conversation using the device.
//!   Tabs, residents, attachments and a look at what runs there do not
//!   keep it active, and maintenance does not restart the idle clock. A running
//!   Cloud hears each conversation's release as a paired device does. A stop
//!   needs none, since it ends everything a release would, and cleanup never
//!   wakes a stopped Cloud.
//! - Lifetime cap: the cap stops unattended jobs only after reserving admission
//!   and rechecking active turns and other demand. A turn in flight on a
//!   conversation that uses the Cloud, or a transfer or user stream one of them
//!   has open, postpones the stop. Otherwise new operations wait behind the
//!   reservation, the jobs nothing attends end with the runner's connection,
//!   and the Cloud stops once their leases are released.
//! - Capacity: a Cloud that is not stopped holds one of the capacity permits,
//!   taken before its transition starts so that two users cannot both take the
//!   last one. A running Cloud that resets keeps its permit.
//! - Checkpoints and recovery: while a checkpoint pauses the sandbox, the
//!   backend suspends its liveness check of the Cloud's runner, so the pause
//!   does not count as a lost connection. If a Cloud marked running has no
//!   connected runner, admission asks the manager for its runtime state. A
//!   stopped runtime starts again over saved storage. An existing one gets the
//!   runner connection window to reconnect, without rotating its credential or
//!   killing its work. Concurrent requests join that recovery. A lost client
//!   socket never establishes that an operation failed: the backend asks, or
//!   reconciles, before it retries.
//!
//! # The Subscriptions machine
//!
//! Besides each user's Cloud the manager keeps one more machine, where the
//! processes of a subscription's CLI, such as Claude Code's, run for every
//! user, unless the account has a machine of its own. It holds each account's
//! sign-in in a directory of its own, so the one copy of a sign-in lives where
//! no user has a shell.
//!
//! It is a Cloud in every mechanism here: the same image, a sandbox with its
//! runner, a home kept across stop and wake, the idle rule, checkpoints, the
//! network rules and a capacity permit. It differs in whom it serves: the
//! deployment, not a user.
//!
//! - It is in no user's devices, and no conversation binds it.
//! - Nobody pairs it, opens a shell in it or resets it.
//! - Only the backend's machine access reaches it.
//!
//! It is a device of the master's core, which knows only that it runs accounts
//! alone. So its runner is adopted there, and its phase, admission and idle
//! watch run there; another user's core that needs it asks whose core holds
//! the device (`jush_core::pool::Opener::device_holder`).
//!
//! Its activity is the work in flight on it, not any conversation of the
//! master's:
//!
//! - Each request, login and probe holds a lease for its whole life. An agent's
//!   action that infers with a subscription's CLI holds one from its first request to
//!   its end, so a turn whose CLI waits fifteen minutes on a shell tool keeps
//!   the machine awake although no byte flows.
//! - With no lease and no operation for an idle window, the machine stops. Its
//!   retained processes are not activity.
//!
//! Its memory limit is its own setting, since every user's processes share it.
//!
//! # Accounts' own machines
//!
//! An account may instead run on a machine of its own, a third kind of
//! managed machine, which is a device of the entry owner's core. A sign-in is
//! given its device before it starts, and the machine goes once no account is
//! on it and no sign-in holds it (`accounts.rs`). It differs from the
//! Subscriptions machine in three ways:
//!
//! - It may reach the network only through a proxy, which its wake names.
//! - Its capacity is its own, so accounts never keep a Cloud from starting,
//!   and its idle window is shorter.
//! - One that runs as it may no longer, such as after its proxy changed, takes
//!   no work and stops before its next boot (`machine.rs`, `stop_first`).

pub mod access;
pub mod accounts;
pub mod capacity;
pub mod client;
pub mod isolation;
pub mod machine;
mod maintenance;
pub mod network;
pub mod proxies;
pub mod reset;
pub mod status;
pub mod tuning;
pub mod user_core;
mod uses;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use jush_backend_database::account_machines::AccountMachine;
use jush_backend_database::control::ControlService;
use jush_backend_database::core_stores::CoreStores;
use jush_backend_product_store::ProductStore;
use jush_core_store::StorageError;
use jush_core_store::devices::{DeviceChange, DeviceRecord, NewDevice};
use jush_core_store::store::CoreStore;
use jush_core_idle_watch::Activity;
use jush_core_sync::UserMarks;
use jush_core_devices::devices::Devices;
use jush_core_devices::public_url::PublicUrl;
use jush_web_api_protocol::ids::{ConversationId, DeviceId, UserId};
use futures_util::future::LocalBoxFuture;
use tokio_util::sync::WaitForCancellationFuture;
use tokio_util::task::TaskTracker;

use self::capacity::CloudCapacity;
use self::client::MachinesClient;
use self::machine::Cloud;
use self::tuning::CloudTuning;

/// What every core's Cloud shares: the machine manager's client, the
/// capacity across users, the Cloud's settings, and the machines of accounts
/// with the proxies they connect through.
pub struct CloudServices {
    pub machines: MachinesClient,
    pub capacity: CloudCapacity,
    /// The capacity of the subscription accounts' own machines, apart from
    /// the Clouds'.
    pub account_capacity: CloudCapacity,
    pub tuning: CloudTuning,
    control: ControlService,
    stores: CoreStores,
    /// Every machine of accounts, as the control database has them, so that a
    /// core knows without a read which devices it starts and stops.
    account_machines: RwLock<HashMap<DeviceId, AccountMachine>>,
    /// The machines sign-ins made, each held until its sign-in ended.
    signing_in: Mutex<HashSet<DeviceId>>,
}

impl CloudServices {
    pub async fn start(
        machines: MachinesClient,
        tuning: CloudTuning,
        control: ControlService,
        stores: CoreStores,
    ) -> Result<Self, StorageError> {
        let account_machines = control.account_machines().await?;
        Ok(Self {
            capacity: CloudCapacity::new(tuning.capacity),
            account_capacity: CloudCapacity::new(tuning.account_capacity),
            machines,
            tuning,
            control,
            stores,
            account_machines: RwLock::new(
                account_machines.into_iter().map(|machine| (machine.device.clone(), machine)).collect(),
            ),
            signing_in: Mutex::default(),
        })
    }

    /// The target the Cloud's executables are built for: the machine
    /// manager runs the image of this machine's architecture, none on an
    /// architecture no image is made for.
    pub fn target(&self) -> Option<&'static str> {
        jush_machine_manager_protocol::image::Architecture::host().map(|architecture| architecture.target())
    }
}

/// What the server keeps in each of its users' cores for the user's Cloud:
/// its machines, and the handles every Cloud shares.
pub struct CloudSide {
    pub cloud: Cloud,
    pub control: ControlService,
    /// What the server keeps of the user's devices, which names the Cloud.
    pub product: ProductStore,
    pub services: Arc<CloudServices>,
}

impl CloudSide {
    pub fn new(control: ControlService, product: ProductStore, services: Arc<CloudServices>) -> Self {
        Self {
            cloud: Cloud::default(),
            control,
            product,
            services,
        }
    }
}

/// What the Cloud needs of its user's core: the handles its operations
/// use, and the user's conversations, which keep the Cloud awake while they
/// work and which an idle stop and a reset hold (`crates/backend-cloud/src/uses.rs`).
pub trait CloudCore {
    fn user(&self) -> &UserId;
    /// The user's Cloud machine.
    fn cloud(&self) -> &Cloud;
    /// The user's devices, the Cloud among them.
    fn devices(&self) -> &Devices;
    fn control(&self) -> &ControlService;
    /// The user's core store, which holds the records of the devices.
    fn store(&self) -> &CoreStore;
    /// What the server keeps of the user's devices beside those records.
    fn product(&self) -> &ProductStore;
    fn cloud_services(&self) -> &Arc<CloudServices>;
    /// Where a booting Cloud's runner reaches this backend.
    fn public_url(&self) -> &PublicUrl;
    /// How long a Cloud no conversation uses stays awake
    /// (`crates/core/src/lifecycle/mod.rs`).
    fn idle_window(&self) -> Duration;
    /// The user's pages, which show the Cloud and the devices.
    fn marks(&self) -> UserMarks;
    /// Every task the core spawns, which its close waits for.
    fn tasks(&self) -> &TaskTracker;
    /// Resolves once the core starts closing.
    fn closed(&self) -> WaitForCancellationFuture<'_>;
    /// The core, for a task that outlives the call that starts it.
    fn this(&self) -> Rc<dyn CloudCore>;

    /// The core's record of the device `id`, made as `new` when it has none.
    fn ensure_device(&self, id: DeviceId, new: NewDevice) -> LocalBoxFuture<'_, Result<DeviceRecord, StorageError>>;
    /// Changes what the agents and the pages read of `device`.
    fn change_device(&self, device: DeviceId, change: DeviceChange) -> LocalBoxFuture<'_, Result<(), StorageError>>;
    /// Tells the agents of each conversation that reaches `device` `text`
    /// before their next request; the notice `id` is told once.
    fn announce_device(&self, device: DeviceId, id: String, text: &'static str) -> LocalBoxFuture<'_, Result<(), StorageError>>;

    /// What the conversation is doing: a turn of its tree, an operation
    /// holding its file gate, or a user stream someone has open.
    fn activity(&self, conversation: &ConversationId) -> Activity;
    /// Whether someone attends the conversation: a turn of it is in
    /// flight, or a file transfer or user stream of it is open.
    fn attended(&self, conversation: &ConversationId) -> bool;
    /// Holds the conversation for an idle stop, if it does not work: its
    /// tree and its file gate reserved now; none when either is held.
    fn hold_for_idle(&self, conversation: &ConversationId) -> Option<Box<dyn ConversationHold>>;
    /// Holds the conversation for a reset.
    ///
    /// - Its turn is interrupted and its tree held.
    /// - Its file transfers and user streams end when its files are on the
    ///   Cloud.
    /// - Its file gate is reserved once the operations holding it ended.
    ///
    /// Each wait has `hold`. The result is none when the conversation did not
    /// let go within it.
    fn hold_for_reset<'a>(
        &'a self,
        conversation: &'a ConversationId,
        files_on_cloud: bool,
        hold: Duration,
    ) -> LocalBoxFuture<'a, Option<Box<dyn ConversationHold>>>;
    /// The Cloud `device` stopped, and with it whatever its command
    /// packages kept for its conversations (`crates/command-protocol/src/messages.rs`).
    fn packages_lost(&self, device: &DeviceId);
}

/// What the core holds of one conversation for an idle stop or a reset of
/// the Cloud; dropping it lets the conversation go.
pub trait ConversationHold {}
