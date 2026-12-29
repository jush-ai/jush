//! Jush's copies of the subscriptions' CLIs, such as Claude Code's, on the
//! devices accounts name (`crates/command-package-subscription-cli/src/lib.rs`,
//! `crates/provider-subscription-cli/src/placement.rs`).
//!
//! The module covers:
//!
//! - the versions of each CLI a device has and the install of the vendor's
//!   newest, through the `jush.subscription-cli` package;
//! - the placement that starts a provider's process on its account's device,
//!   in the account's directory with a directory of its own, or a sign-in's
//!   new directory on the device the sign-in names;
//! - the devices as every user's sign-in and usage probe reach them;
//! - the installs no conversation asked for, whose outcome the settings page
//!   shows.
//!
//! # Installed versions
//!
//! What each device has installed of each CLI is kept per runner connection,
//! and a process start asks the device nothing: the root's process and three
//! subagents' starting on a laptop ask its runner once in all.
//!
//! - Showing a version is never a reason to start a device.
//! - A newer version does not interrupt work: a device with a usable version
//!   keeps answering with it while the newer one installs beside it.
//! - Installing leaves nothing in the transcript. A failure is that request's
//!   error, or the result of the account action that asked.
//!
//! # The core that holds the device
//!
//! An account's record names the device its processes run on. The core that
//! holds the device is the one whoever runs the cores names for it
//! (`Opener::device_holder`), and otherwise the core of the account's entry.
//! Another user's work crosses there once per process start: that core starts
//! the process, and a task there relays its standard streams and its end as
//! `Send` pipe ends. The task closes the process, SIGTERM first, once the
//! user's side lets go. Each start reads where the account runs, so no process
//! of an account starts on a device it moved from.
//!
//! Each run, sign-in and probe holds its device for its whole life: the
//! device's keeper starts it and lets it run, and a device nobody keeps is
//! used while its runner is connected. Routine work, such as a usage reading
//! nobody asked for, starts no device.
//!
//! # Accounts that leave a device
//!
//! When an account is removed, or signed in again on another device, the core
//! deletes its directory on the device it left if a runner serves it, and tells
//! the starter of the core that holds the device (`Starter::account_left`). A
//! directory that stays, as on a device that was away, goes when the device's
//! runner connects anew.
//!
//! # Kept sessions
//!
//! The CLI's sessions live beside its sign-in so that replacing the sign-in
//! on the same device leaves the sessions intact. Removing the account
//! removes both. The first process after a reconnect cleans up sessions
//! made by deleted conversations.
//!
//! ```text
//! <directory>/accounts/<account>/    sign-in and process directories
//! <directory>/sessions/<account>/
//!     <what the CLI keeps>/          shared by the account's processes
//!     of/<conversation>/<id>         the sessions a conversation made
//! ```

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use jush_core_device_access::keeper::Asks;
use jush_core_providers::vault::entries::Vault;
use jush_core_store::StorageError;
use jush_core_sync::Part;
use jush_plugin_host::Lost;
use jush_provider_common::ProviderRuntime;
use jush_provider_common::credentials::AccountDevice;
use jush_provider_registry::entry::ProviderEntry;
use jush_provider_registry::registry::ProviderRegistry;
use jush_web_api_protocol::ids::CredentialId;
use jush_runner_client::{Admission, Link, RemoteDevice, ResidentCallError, ResidentRequest, WeakLink};
use jush_core_devices::command_context::{command_context, provider_context};
use jush_command_package_subscription_cli_protocol::{
    Installed, Operation, PACKAGE, Release, Reply, SqliteQueryRequest, SqliteRows, SqliteValue,
    Status, StatusRequest,
};
use jush_command_protocol::{CommandCaller, CommandContext};
use jush_device_paths::DevicePaths;
use jush_device_interface::{
    FileContents, Device as _, DeviceError, DeviceErrorKind, MkdirOptions, Process, ProcessControl,
    ProcessEnd, ProcessOutput, RmOptions, Signal, SpawnEnv, SpawnError, SpawnErrorKind,
    SpawnRequest, WhenExists, WriteOptions,
};
use jush_provider_subscription_cli::{
    AccountDevices, AccountWork, Cli, CliReleases, CliSite, CliStart, CliStarter, CliSystem, CliWork,
    ConfigDir, DeviceTarget, IdleProcesses, Placed, Placement, ReleaseError, SESSIONS_OF, StartError, StartStage,
    StartSteps, Tail, WorkLease, close_process,
};
use jush_web_api_protocol::ids::{ConversationId, DeviceId, ProviderId, UserId};
use jush_runner_protocol::wire::DeviceDownload;
use jush_shared_types::{DownloadProgress, StreamKind};
use jush_web_api_protocol::providers::CliInstall;
use futures_util::future::{BoxFuture, LocalBoxFuture, Shared};
use futures_util::{FutureExt as _, StreamExt as _};
use serde::de::DeserializeOwned;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::services::CoreServices;
use crate::{Core, ReachedDevice};
use crate::cores::Cores;
use crate::pool::Opener;

/// The most an operation of the package answers: one JSON document.
///
/// Bounded because the answer is read into memory from a package's process.
const MAX_ANSWER_BYTES: usize = 1024 * 1024;

/// The most bytes one `subscription-cli.query-sqlite` answer may carry over
/// its output pipe: enough for a prompt carrying multiple `MAX_MEDIUM_BYTES`
/// (16 MiB) images base64-encoded while bounding backend memory against a
/// runaway query.
const MAX_SQLITE_ANSWER_BYTES: usize = 64 * 1024 * 1024;

/// Why the machine has no usable copy of the CLI `cli`, with the version that
/// was wanted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CliError {
    cli: &'static str,
    version: Option<String>,
    reason: String,
}

impl CliError {
    /// The newest release of `cli` could not be read.
    fn unread(cli: &'static Cli, error: ReleaseError) -> Self {
        Self {
            cli: cli.name,
            version: None,
            reason: error.to_string(),
        }
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cli = self.cli;
        match &self.version {
            Some(version) => write!(f, "{cli} {version} could not be installed: {}", self.reason),
            None => write!(f, "{cli} could not be installed: {}", self.reason),
        }
    }
}

impl std::error::Error for CliError {}

/// Each subscription's CLI the backend follows the releases of, by the CLI's
/// name.
#[derive(Default)]
pub struct CliReleaseReaders(HashMap<&'static str, Arc<dyn CliReleases>>);

impl CliReleaseReaders {
    /// The readers with `cli`'s releases read by `releases`.
    pub fn with(mut self, cli: &'static Cli, releases: Arc<dyn CliReleases>) -> Self {
        self.0.insert(cli.name, releases);
        self
    }

    /// The reader of `cli`'s releases; none for a CLI the backend reads none
    /// of.
    pub fn of(&self, cli: &Cli) -> Option<&Arc<dyn CliReleases>> {
        self.0.get(cli.name)
    }
}

/// What a provider's process is for
/// (`crates/provider-subscription-cli/src/placement.rs`); it names the command
/// context the package's operations run under.
#[derive(Debug, Clone)]
pub(crate) enum ProcessWork {
    /// A request of the conversation.
    Conversation(ConversationId),
    /// Work of the provider entry that belongs to no conversation: an
    /// install, or **Test connection**.
    Account(ProviderId),
}

/// The device the CLI `cli` is wanted on: its id, a handle to it, its home,
/// and the context the package's operations run under.
#[derive(Clone)]
struct CliTarget {
    cli: &'static Cli,
    device: DeviceId,
    remote: RemoteDevice,
    home: String,
    context: CommandContext,
}

impl CliTarget {
    /// What the core keeps the target's versions by.
    fn key(&self) -> VersionsKey {
        (self.device.clone(), self.cli.name)
    }
}

/// The device an account's processes run on, with the user whose core holds
/// it: two cores of a program may each have a device of one id.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct HeldDevice {
    holder: UserId,
    device: DeviceId,
}

/// The devices subscription accounts' CLIs run on, as every core reaches
/// them: each through the core that holds it. It serves a sign-in and a usage
/// probe from any thread.
#[derive(Clone)]
pub struct CliDevices {
    cores: Arc<dyn Cores>,
    /// Whoever runs the cores, which names the core that holds a device.
    opener: Arc<dyn Opener>,
    /// The vault, whose stores hold the accounts and the devices they name.
    vault: Vault,
    /// The idle processes of each device, of every user's runtimes.
    idle: Arc<Mutex<HashMap<HeldDevice, Arc<IdleProcesses>>>>,
}

/// Locks state the devices share across threads; a section only reads or
/// replaces entries.
fn locked<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl CliDevices {
    pub fn new(cores: Arc<dyn Cores>, opener: Arc<dyn Opener>, vault: Vault) -> Self {
        Self {
            cores,
            opener,
            vault,
            idle: Arc::default(),
        }
    }

    /// The idle processes of `device`, of every runtime whose processes
    /// start there.
    fn idle_of(&self, device: &HeldDevice) -> Arc<IdleProcesses> {
        locked(&self.idle).entry(device.clone()).or_default().clone()
    }

    /// The idle processes of every device.
    fn every_idle(&self) -> Vec<Arc<IdleProcesses>> {
        locked(&self.idle).values().cloned().collect()
    }

    /// `device` with the core that holds it: the one whoever runs the cores
    /// names, else `owner`'s, the user whose entry's account runs there.
    async fn held(&self, owner: UserId, device: DeviceId) -> Result<HeldDevice, StartError> {
        let holder = self
            .opener
            .device_holder(&device)
            .await
            .map_err(|error| StartError(format!("The device's holder could not be read: {error}")))?
            .unwrap_or(owner);
        Ok(HeldDevice { holder, device })
    }

    /// The device a sign-in or an account names, with the core that holds it.
    async fn held_of(&self, device: AccountDevice) -> Result<HeldDevice, StartError> {
        let owner = UserId::try_from(device.owner).map_err(|error| StartError(error.to_string()))?;
        let id = DeviceId::try_from(device.id).map_err(|error| StartError(error.to_string()))?;
        self.held(owner, id).await
    }

    /// The users whose accounts may run on `device`: everyone for one whoever
    /// runs the cores names the holder of, else the holder alone.
    async fn users_on(&self, device: &HeldDevice) -> Result<Vec<UserId>, StorageError> {
        match self.opener.device_holder(&device.device).await? {
            Some(_) => self.vault.stores().users().await,
            None => Ok(vec![device.holder.clone()]),
        }
    }

    /// The ids of the accounts that name `device`, each once, whose
    /// directories there are theirs; every other account directory there is
    /// left over.
    async fn account_ids_on(&self, device: &HeldDevice) -> Result<HashSet<String>, StorageError> {
        let stores = self.vault.stores();
        let mut ids = HashSet::new();
        for user in self.users_on(device).await? {
            ids.extend(stores.store_of(&user).await?.account_ids_on(device.device.clone()).await?);
        }
        Ok(ids)
    }

    /// Where the account `account` of `entry` runs its processes; none for
    /// an account that no longer exists.
    async fn place(&self, entry: &ProviderId, account: &str) -> Result<Option<HeldDevice>, StartError> {
        let id = CredentialId::try_from(account.to_owned()).map_err(|error| StartError(error.to_string()))?;
        let read = |error: StorageError| StartError(format!("The account's device could not be read: {error}"));
        let place = self
            .vault
            .store_of(entry)
            .await
            .map_err(read)?
            .account_device(entry.clone(), id)
            .await
            .map_err(read)?;
        match place {
            None => Ok(None),
            Some((owner, Some(device))) => Ok(Some(self.held(owner, device).await?)),
            Some((_, None)) => Err(StartError(
                "The account names no device to run on. Sign in to it again.".into(),
            )),
        }
    }

    /// Where the account `account` of `entry` runs its processes; an
    /// account that no longer exists runs none.
    async fn place_of(&self, entry: &ProviderId, account: &str) -> Result<HeldDevice, StartError> {
        self.place(entry, account)
            .await?
            .ok_or_else(|| StartError("The account was removed".into()))
    }

    /// Whether an account of another entry than `entry`, of any user, has
    /// the id `account` on `device`, as the same vendor account in two users'
    /// entries has: on one device both are one directory.
    async fn named_elsewhere(
        &self,
        account: CredentialId,
        entry: ProviderId,
        device: HeldDevice,
    ) -> Result<bool, StartError> {
        let read = |error: StorageError| StartError(format!("The account's records could not be read: {error}"));
        let stores = self.vault.stores();
        for user in self.users_on(&device).await.map_err(read)? {
            let store = stores.store_of(&user).await.map_err(read)?;
            if store
                .credential_named_elsewhere(account.clone(), entry.clone(), device.device.clone())
                .await
                .map_err(read)?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Tells the starter of the core that holds `device` that an account of
    /// `owner`'s left it, as a task: nobody waits for it.
    pub fn left(&self, owner: UserId, device: DeviceId) {
        // Outside a runtime, as when the last task ended, nobody is told.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let devices = self.clone();
        runtime.spawn(async move {
            let told = async {
                let held = devices.held(owner, device.clone()).await?;
                devices
                    .on_device(&held, move |core, _| async move {
                        core.starter().account_left(&device).await;
                    })
                    .await
            };
            if let Err(error) = told.await {
                tracing::warn!(event = "subscription_cli_account.left_untold", %error, "the holder of a device an account left was not told");
            }
        });
    }

    /// Runs `work` on the core that holds `device`, and answers its result.
    /// Dropping the answer cancels the token `work` receives.
    async fn on_device<F, Fut, T>(&self, device: &HeldDevice, work: F) -> Result<T, StartError>
    where
        F: FnOnce(Rc<Core>, CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = T> + 'static,
        T: Send + 'static,
    {
        self.cores
            .call(&device.holder, work)
            .await
            .map_err(|error| StartError(error.to_string()))
    }
}

/// Where the CLI devices are once the cores have started, which every core
/// and every CLI's family read; empty before then. Its clones share it.
#[derive(Clone, Default)]
pub struct CliDevicesSlot(Arc<std::sync::OnceLock<CliDevices>>);

impl CliDevicesSlot {
    /// Puts `devices` there, once: a second is refused and the first kept,
    /// which the answer says.
    pub fn set(&self, devices: CliDevices) -> bool {
        self.0.set(devices).is_ok()
    }

    /// The devices; none before the cores have started.
    pub fn get(&self) -> Option<CliDevices> {
        self.0.get().cloned()
    }

    /// The devices as account work reaches them, which a CLI's family gives
    /// its providers; none before the cores have started.
    pub fn account_devices(&self) -> Option<Arc<dyn AccountDevices>> {
        self.get().map(|devices| Arc::new(devices) as Arc<dyn AccountDevices>)
    }
}

impl AccountDevices for CliDevices {
    fn run(
        &self,
        cli: &'static Cli,
        entry: String,
        target: DeviceTarget,
        work: AccountWork,
    ) -> BoxFuture<'static, Result<(), StartError>> {
        let devices = self.clone();
        Box::pin(async move {
            let entry = ProviderId::try_from(entry).map_err(|error| StartError(error.to_string()))?;
            let (device, routine) = match target {
                DeviceTarget::Account(account) => (devices.place_of(&entry, &account).await?, false),
                DeviceTarget::Routine(account) => (devices.place_of(&entry, &account).await?, true),
                DeviceTarget::SignIn(device) => (devices.held_of(device).await?, false),
            };
            let on = device.device.clone();
            devices
                .on_device(&device, move |core, abandoned| async move {
                    let context = match provider_context(core.store(), &entry).await {
                        Ok(context) => context,
                        Err(error) => {
                            tracing::warn!(event = "subscription_cli.command_context_missing", account = %entry, cli = cli.name, %error, "account work of a CLI found no command context");
                            return;
                        }
                    };
                    let placement =
                        DevicePlacement::placement(Rc::downgrade(&core), context, cli, entry, on, routine);
                    work(placement, abandoned).await;
                })
                .await
        })
    }

    fn remove_account(
        &self,
        entry: String,
        account: String,
        device: Option<AccountDevice>,
    ) -> BoxFuture<'static, Result<(), StartError>> {
        let devices = self.clone();
        Box::pin(async move {
            // An account that names no device has nothing on one.
            let Some(device) = device else {
                return Ok(());
            };
            let invalid = |error: String| StartError(error);
            let entry = ProviderId::try_from(entry).map_err(|error| invalid(error.to_string()))?;
            let account = CredentialId::try_from(account).map_err(|error| invalid(error.to_string()))?;
            // The entry may be gone by now: the device names its owner.
            let held = devices.held_of(device).await?;
            // A directory another entry's account still names stays, and so do
            // that account's processes: nothing of it is asked or closed.
            if devices.named_elsewhere(account.clone(), entry.clone(), held.clone()).await? {
                tracing::info!(event = "subscription_cli_account.directory_kept", account = %account, reason = "named_elsewhere", "a removed account's directory stays for another entry's account of the same id");
                return Ok(());
            }
            let (reading, device) = (devices.clone(), held.clone());
            devices
                .on_device(&held, move |core, _| async move {
                    let gates = core.subscription_cli().gates.clone();
                    // A device that is away keeps the directory, which its
                    // next connection cleans; its processes stop all the same.
                    let Some(access) = core.cli_device_now(&device.device).await? else {
                        gates.retire(&device.device, account.as_str()).await;
                        return Ok(());
                    };
                    // Read again under the account's gate, so that no other
                    // entry's sign-in of the same account adopts the
                    // directory between the reading and the deletion.
                    let named = account.clone();
                    let again = async move { reading.named_elsewhere(named, entry, device).await };
                    gates.remove(&access, account.as_str(), again).await
                })
                .await?
        })
    }

    fn takes_routine_work(&self, entry: String, account: String) -> BoxFuture<'static, Result<bool, StartError>> {
        let devices = self.clone();
        Box::pin(async move {
            let entry = ProviderId::try_from(entry).map_err(|error| StartError(error.to_string()))?;
            let held = devices.place_of(&entry, &account).await?;
            let device = held.device.clone();
            devices
                .on_device(&held, move |core, _| async move { core.devices().link(&device).is_some() })
                .await
        })
    }
}

/// The placement of a provider's process for a user's conversation or
/// entry: every start reads where its account runs and crosses once to the
/// core that holds that device, which starts the process there and relays
/// it back as `Send` pipe ends.
pub(crate) struct CrossPlacement {
    core: Weak<Core>,
    work: ProcessWork,
    cli: &'static Cli,
    devices: CliDevices,
    entry: ProviderId,
    /// The device of the account the last start was for, which the work's
    /// lease and the idle processes are of.
    device: RefCell<HeldDevice>,
}

impl CrossPlacement {
    /// A session's runtime of `entry`'s provider for `account`, whose CLI
    /// processes of `work` start through the placement: a provider of its own,
    /// which its family builds the runtime of
    /// (`ProviderRegistry::process_runtime`).
    pub async fn runtime(
        core: Weak<Core>,
        registry: &ProviderRegistry,
        entry: &ProviderEntry,
        account: Option<&CredentialId>,
        work: ProcessWork,
    ) -> Result<Box<dyn ProviderRuntime>, String> {
        let cli = registry
            .cli(entry)
            .ok_or_else(|| format!("The provider family {} runs no process Jush places", entry.family))?;
        // A core that is gone starts nothing.
        let devices = core.upgrade().and_then(|core| core.cli_devices());
        let placement: Rc<dyn Placement> = match (devices, account) {
            (Some(devices), Some(account)) => {
                let device = devices
                    .place_of(&entry.id, account.as_str())
                    .await
                    .map_err(|error| error.0)?;
                Rc::new(Self {
                    core,
                    work,
                    cli,
                    devices,
                    entry: entry.id.clone(),
                    device: RefCell::new(device),
                })
            }
            // A provider without an account has no device to start on.
            (Some(_), None) => Rc::new(Unplaced(format!("Sign in to an account to use {}", cli.name))),
            (None, _) => Rc::new(Unplaced("The account's device can't be reached here".into())),
        };
        registry
            .process_runtime(entry, account, placement)
            .await
            .map_err(|error| error.to_string())
    }

    /// The command context the package's operations run under for the work.
    async fn context(&self, core: &Core) -> Result<CommandContext, StartError> {
        let context = match &self.work {
            ProcessWork::Conversation(id) => {
                command_context(core.store(), id, CommandCaller::User {}).await
            }
            ProcessWork::Account(provider) => provider_context(core.store(), provider).await,
        };
        context.map_err(|error| StartError(format!("The command context could not be read: {error}")))
    }
}

impl Placement for CrossPlacement {
    fn start<'a>(
        &'a self,
        work: CliWork,
        start: CliStarter,
        stages: &'a dyn Fn(StartStage),
    ) -> LocalBoxFuture<'a, Result<Placed, StartError>> {
        Box::pin(async move {
            let core = self
                .core
                .upgrade()
                .ok_or_else(|| StartError("The backend is shutting down".into()))?;
            let context = self.context(&core).await?;
            drop(core);
            // Where the account runs is read at every start, so a process
            // never starts on a device the account moved from.
            let device = match &work {
                CliWork::Account { account, .. } => {
                    let device = self.devices.place_of(&self.entry, account).await?;
                    self.device.replace(device.clone());
                    device
                }
                CliWork::Login => self.device.borrow().clone(),
            };
            let (staged, mut reached) = mpsc::unbounded_channel();
            let cli = self.cli;
            let entry = self.entry.clone();
            let on = device.device.clone();
            let started = self.devices.on_device(&device, move |core, abandoned| async move {
                let placement = DevicePlacement::new(Rc::downgrade(&core), context, cli, entry, on);
                let stages = move |stage| {
                    // A start nobody waits for reports to nobody.
                    let _ = staged.send(stage);
                };
                let placed = tokio::select! {
                    placed = placement.place(work, start, &stages) => placed,
                    () = abandoned.cancelled() => return Err(StartError("The start was given up".into())),
                };
                placed.map(|(placed, hold)| relay(&core, placed, hold))
            });
            tokio::pin!(started);
            let relayed = loop {
                tokio::select! {
                    started = &mut started => break started,
                    Some(stage) = reached.recv() => stages(stage),
                }
            };
            while let Ok(stage) = reached.try_recv() {
                stages(stage);
            }
            Ok(relayed??.placed())
        })
    }

    fn conversation(&self) -> Option<&str> {
        match &self.work {
            ProcessWork::Conversation(id) => Some(id.as_str()),
            ProcessWork::Account(_) => None,
        }
    }

    fn work(&self) -> WorkLease {
        let (held, released) = oneshot::channel::<()>();
        let devices = self.devices.clone();
        let device = self.device.borrow().clone();
        if let Some(core) = self.core.upgrade() {
            core.tasks().spawn_local(async move {
                let on = device.device.clone();
                let held = devices
                    .on_device(&device, move |core, _| async move {
                        let lease = DevicePlacement::lease(&core, &on, false);
                        // The lease is held until the user's side lets go.
                        core.tasks().spawn_local(async move {
                            let _lease = lease;
                            let _ = released.await;
                        });
                    })
                    .await;
                if let Err(error) = held {
                    tracing::warn!(event = "subscription_cli_device.hold_failed", step = "work", %error, "an account's device was not held for work");
                }
            });
        }
        WorkLease::new(held)
    }

    fn idle(&self) -> Arc<IdleProcesses> {
        self.devices.idle_of(&self.device.borrow())
    }
}

/// The placement of a provider that has no device to start on, as one
/// without an account, or of a core that reaches no CLI devices: every start
/// fails with its sentence.
struct Unplaced(String);

impl Placement for Unplaced {
    fn start<'a>(
        &'a self,
        _: CliWork,
        _: CliStarter,
        _: &'a dyn Fn(StartStage),
    ) -> LocalBoxFuture<'a, Result<Placed, StartError>> {
        Box::pin(async { Err(StartError(self.0.clone())) })
    }

    fn work(&self) -> WorkLease {
        WorkLease::new(())
    }

    fn idle(&self) -> Arc<IdleProcesses> {
        // Nothing starts, so nothing is idle.
        Arc::default()
    }
}

/// A process the holding core started and relays: its standard streams
/// and its end as `Send` pipe ends, its companion's alike, its directory, and
/// how long each step of its start took.
struct Relayed {
    pipes: Pipes,
    companion: Option<Pipes>,
    dir: RelayedDir,
    steps: StartSteps,
    site: CliSite,
}

impl Relayed {
    /// The process as the user's side holds it.
    fn placed(self) -> Placed {
        let Self {
            pipes,
            companion,
            dir,
            steps,
            site,
        } = self;
        Placed {
            process: pipes.process(),
            companion: companion.map(Pipes::process),
            config: Box::new(dir),
            steps,
            site,
        }
    }
}

/// What the relay's other end holds of a process: its output, its control
/// and its end.
struct Pipes {
    output: mpsc::UnboundedReceiver<ProcessOutput>,
    control: mpsc::UnboundedSender<Order>,
    exit: oneshot::Receiver<ProcessEnd>,
}

/// What the user's side asks of a relayed process.
enum Order {
    Write(Bytes, oneshot::Sender<Result<(), DeviceError>>),
    CloseStdin(oneshot::Sender<Result<(), DeviceError>>),
    Kill(Signal, oneshot::Sender<Result<(), DeviceError>>),
}

impl Pipes {
    /// The process as the user's side drives it.
    fn process(self) -> Process {
        let Self {
            output,
            control,
            exit,
        } = self;
        Process {
            output: futures_util::stream::unfold(output, |mut output| async move {
                output.recv().await.map(|chunk| (chunk, output))
            })
            .boxed_local(),
            control: Box::new(RelayedControl(control)),
            exit: async move {
                exit.await.unwrap_or_else(|_| {
                    ProcessEnd::Lost("the holding core's relay of the process ended".into())
                })
            }
            .boxed_local(),
        }
    }
}

/// The user's side of a relayed process's control; dropping it closes the
/// process on the device, SIGTERM first.
struct RelayedControl(mpsc::UnboundedSender<Order>);

impl RelayedControl {
    async fn ask(&self, order: impl FnOnce(oneshot::Sender<Result<(), DeviceError>>) -> Order) -> Result<(), DeviceError> {
        let (answer, answered) = oneshot::channel();
        let gone = || DeviceError::new(DeviceErrorKind::Unavailable, "the process's relay ended");
        self.0.send(order(answer)).map_err(|_| gone())?;
        answered.await.unwrap_or_else(|_| Err(gone()))
    }
}

impl ProcessControl for RelayedControl {
    fn write_stdin(&self, bytes: Bytes) -> LocalBoxFuture<'_, Result<(), DeviceError>> {
        Box::pin(self.ask(|answer| Order::Write(bytes, answer)))
    }

    fn close_stdin(&self) -> LocalBoxFuture<'_, Result<(), DeviceError>> {
        Box::pin(self.ask(Order::CloseStdin))
    }

    fn kill(&self, signal: Signal) -> LocalBoxFuture<'_, Result<(), DeviceError>> {
        Box::pin(self.ask(move |answer| Order::Kill(signal, answer)))
    }
}

/// What the user's side asks of a relayed process's directory.
enum DirOrder {
    Read(String, oneshot::Sender<Result<Bytes, DeviceError>>),
    Output(String, Vec<String>, oneshot::Sender<Result<Bytes, String>>),
    QuerySqlite(
        String,
        String,
        Vec<SqliteValue>,
        oneshot::Sender<Result<Vec<Vec<SqliteValue>>, String>>,
    ),
}

/// The user's side of a relayed process's own directory, which the relay
/// removes once the process and its companion ended and this lets go.
struct RelayedDir(mpsc::UnboundedSender<DirOrder>);

impl ConfigDir for RelayedDir {
    fn read<'a>(&'a self, name: &'a str) -> LocalBoxFuture<'a, Result<Bytes, DeviceError>> {
        Box::pin(async move {
            let (answer, answered) = oneshot::channel();
            let gone = || DeviceError::new(DeviceErrorKind::Unavailable, "the directory's relay ended");
            self.0
                .send(DirOrder::Read(name.to_owned(), answer))
                .map_err(|_| gone())?;
            answered.await.unwrap_or_else(|_| Err(gone()))
        })
    }

    fn output<'a>(
        &'a self,
        command: &'a str,
        args: &'a [&'a str],
    ) -> LocalBoxFuture<'a, Result<Bytes, String>> {
        Box::pin(async move {
            let (answer, answered) = oneshot::channel();
            let gone = || "the directory's relay ended".to_owned();
            let args = args.iter().map(|arg| (*arg).to_owned()).collect();
            self.0
                .send(DirOrder::Output(command.to_owned(), args, answer))
                .map_err(|_| gone())?;
            answered.await.unwrap_or_else(|_| Err(gone()))
        })
    }

    fn query_sqlite<'a>(
        &'a self,
        name: &'a str,
        sql: &'a str,
        params: &'a [SqliteValue],
    ) -> LocalBoxFuture<'a, Result<Vec<Vec<SqliteValue>>, String>> {
        Box::pin(async move {
            let (answer, answered) = oneshot::channel();
            let gone = || "the directory's relay ended".to_owned();
            self.0
                .send(DirOrder::QuerySqlite(
                    name.to_owned(),
                    sql.to_owned(),
                    params.to_vec(),
                    answer,
                ))
                .map_err(|_| gone())?;
            answered.await.unwrap_or_else(|_| Err(gone()))
        })
    }

    /// Lets go of the directory, which the relay then removes.
    fn remove(self: Box<Self>) -> LocalBoxFuture<'static, ()> {
        Box::pin(async {})
    }

    fn adopt<'a>(self: Box<Self>, _: &'a str) -> LocalBoxFuture<'a, Result<(), DeviceError>> {
        Box::pin(async {
            Err(DeviceError::new(
                DeviceErrorKind::Protocol,
                "a relayed process has no sign-in to adopt",
            ))
        })
    }
}

/// Starts relaying `placed`, a process the holding core started, holding its
/// account's gate (`hold`), as a task of that core.
///
/// - Its output goes to the pipe, and the user's side's orders reach its
///   control; the same for its companion.
/// - Its end goes back as soon as it ended.
/// - Its directory answers the user's side until that lets go of it.
///
/// When the user's side lets go of the control, or a change of the account
/// begins, the process is closed, SIGTERM first; its companion is closed once
/// the process ended. Once both ended and the user's side let go of the
/// directory, or a change of the account began, the directory is removed and
/// the gate let go. The task owns every control, so no path drops one raw.
fn relay(core: &Core, placed: Placed, hold: Option<AccountHold>) -> Relayed {
    let Placed {
        process,
        companion,
        config,
        steps,
        site,
    } = placed;
    let closing = hold
        .as_ref()
        .map_or_else(CancellationToken::new, |hold| hold.closing.clone());
    let (pipes, ends) = relay_ends(process);
    let (companion_pipes, companion_ends) = companion.map(relay_ends).unzip();
    let (dir_orders, mut ordered) = mpsc::unbounded_channel::<DirOrder>();
    core.tasks().spawn_local(async move {
        let companion_closing = closing.child_token();
        let processes = async {
            let relayed = async {
                ends.relay(closing.clone()).await;
                companion_closing.cancel();
            };
            let companion = async {
                if let Some(ends) = companion_ends {
                    ends.relay(companion_closing.clone()).await;
                }
            };
            tokio::join!(relayed, companion);
        };
        let answering = async {
            let answers = async {
                while let Some(order) = ordered.recv().await {
                    // An order whose asker gave up wants no answer.
                    match order {
                        DirOrder::Read(name, answer) => {
                            let _ = answer.send(config.read(&name).await);
                        }
                        DirOrder::Output(command, args, answer) => {
                            let args: Vec<&str> = args.iter().map(String::as_str).collect();
                            let _ = answer.send(config.output(&command, &args).await);
                        }
                        DirOrder::QuerySqlite(name, sql, params, answer) => {
                            let _ = answer.send(config.query_sqlite(&name, &sql, &params).await);
                        }
                    }
                }
            };
            tokio::select! {
                () = answers => {}
                () = closing.cancelled() => {}
            }
        };
        tokio::join!(processes, answering);
        config.remove().await;
        drop(hold);
    });
    Relayed {
        pipes,
        companion: companion_pipes,
        dir: RelayedDir(dir_orders),
        steps,
        site,
    }
}

/// The relay's end of one relayed process.
struct RelayEnds {
    output: futures_util::stream::LocalBoxStream<'static, ProcessOutput>,
    control: Box<dyn ProcessControl>,
    exit: Shared<LocalBoxFuture<'static, ProcessEnd>>,
    sent: mpsc::UnboundedSender<ProcessOutput>,
    ordered: mpsc::UnboundedReceiver<Order>,
    ended: oneshot::Sender<ProcessEnd>,
}

/// The two ends of a relay of `process`: the user's side's pipes, and the
/// relay's.
fn relay_ends(process: Process) -> (Pipes, RelayEnds) {
    let Process {
        output,
        control,
        exit,
    } = process;
    let (sent, received) = mpsc::unbounded_channel();
    let (orders, ordered) = mpsc::unbounded_channel::<Order>();
    let (ended, exited) = oneshot::channel();
    let pipes = Pipes {
        output: received,
        control: orders,
        exit: exited,
    };
    let ends = RelayEnds {
        output,
        control,
        exit: exit.shared(),
        sent,
        ordered,
        ended,
    };
    (pipes, ends)
}

impl RelayEnds {
    /// Relays the process until it ended, closing it first, SIGTERM first,
    /// when the user's side lets go of its control or `closing` fires, and
    /// sends its end back.
    async fn relay(self, closing: CancellationToken) {
        let Self {
            mut output,
            control,
            exit,
            sent,
            mut ordered,
            ended,
        } = self;
        let forwarding = async {
            while let Some(chunk) = output.next().await {
                // The user's side reads the output while it holds the
                // process; one that let go reads nothing more.
                let _ = sent.send(chunk);
            }
            exit.clone().await;
        };
        let obeying = async {
            while let Some(order) = ordered.recv().await {
                // An order whose asker gave up wants no answer.
                let _ = match order {
                    Order::Write(bytes, answer) => answer.send(control.write_stdin(bytes).await),
                    Order::CloseStdin(answer) => answer.send(control.close_stdin().await),
                    Order::Kill(signal, answer) => answer.send(control.kill(signal).await),
                };
            }
        };
        // Whether the process is to be closed: the user's side let go, or
        // `closing` fired; otherwise it ended.
        let close = tokio::select! {
            () = forwarding => false,
            () = obeying => true,
            () = closing.cancelled() => true,
        };
        if close {
            close_process(control, exit.clone()).await;
        }
        // A user's side that let go learns nothing more.
        let _ = ended.send(exit.await);
    }
}

/// The accounts whose processes run on its device, of every CLI,
/// each with its gate, which the holding core keeps.
///
/// Every process of an account holds its gate shared, from before its directory
/// is readied until the directory the process made of its own is removed.
///
/// Signing the account in again and removing it take the gate whole, one change
/// at a time:
///
/// 1. The change stops new starts of the account, which wait.
/// 2. It closes every process holding the gate and waits for them.
/// 3. Only then does it change the account's directory.
///
/// An account's gate is of the device its directory is on.
#[derive(Default)]
pub(crate) struct AccountGates(RefCell<HashMap<(DeviceId, String), Rc<AccountGate>>>);

/// One account's gate.
#[derive(Default)]
struct AccountGate {
    /// Held shared by the account's processes, whole by a change. Tokio's
    /// lock queues in order, so once a change waits for it no start takes
    /// it before the change.
    lock: Arc<tokio::sync::RwLock<()>>,
    /// Fires as a change begins: every process holding the gate is closed.
    closing: RefCell<CancellationToken>,
    /// The account was removed: a start that waited fails.
    removed: Cell<bool>,
    /// One handover of an earlier release's sign-in at a time.
    handover: tokio::sync::Mutex<()>,
}

/// A process's hold of its account's gate.
struct AccountHold {
    gate: Rc<AccountGate>,
    _shared: tokio::sync::OwnedRwLockReadGuard<()>,
    /// Fires when a change of the account begins.
    closing: CancellationToken,
}

impl AccountGates {
    fn gate(&self, device: &DeviceId, account: &str) -> Rc<AccountGate> {
        self.0
            .borrow_mut()
            .entry((device.clone(), account.to_owned()))
            .or_default()
            .clone()
    }

    /// Whether `account` was removed on `device` since the backend started;
    /// none for one the core neither started a process of nor changed.
    fn removed(&self, device: &DeviceId, account: &str) -> Option<bool> {
        let key = (device.clone(), account.to_owned());
        self.0.borrow().get(&key).map(|gate| gate.removed.get())
    }

    /// A gate made only for cleanup must let the next connection retry a
    /// failed deletion. A start or adoption waiting for it holds a copy.
    fn forget_cleanup_gate(&self, device: &DeviceId, account: &str) {
        let key = (device.clone(), account.to_owned());
        let mut gates = self.0.borrow_mut();
        if gates.get(&key).is_some_and(|gate| Rc::strong_count(gate) == 1) {
            gates.remove(&key);
        }
    }

    /// Holds `account`'s gate on `device` for a process, once no change of
    /// it is under way or waiting; a start that waited for the account's
    /// removal fails.
    async fn hold(&self, device: &DeviceId, account: &str) -> Result<AccountHold, StartError> {
        let gate = self.gate(device, account);
        let shared = match gate.lock.clone().try_read_owned() {
            Ok(shared) => shared,
            Err(_) => {
                tracing::info!(event = "subscription_cli_start.waited", account, reason = "account_change", "a start of an account's process waits for a change of the account");
                let waited = std::time::Instant::now();
                let shared = gate.lock.clone().read_owned().await;
                tracing::info!(
                    event = "subscription_cli_start.released",
                    account,
                    waited_ms = u64::try_from(waited.elapsed().as_millis()).unwrap_or(u64::MAX),
                    "a start of an account's process was released"
                );
                shared
            }
        };
        if gate.removed.get() {
            return Err(StartError("The account was removed".into()));
        }
        let closing = gate.closing.borrow().clone();
        Ok(AccountHold {
            gate,
            _shared: shared,
            closing,
        })
    }

    /// Takes `account`'s gate whole for a change: new starts wait from the
    /// moment this is called, the account's processes are closed, SIGTERM
    /// first, and the gate is held once every one ended and its directory
    /// went. Dropping the future before that gives the change up.
    async fn whole(
        &self,
        device: &DeviceId,
        account: &str,
    ) -> (Rc<AccountGate>, tokio::sync::OwnedRwLockWriteGuard<()>) {
        let gate = self.gate(device, account);
        let whole = gate.lock.clone().write_owned();
        tokio::pin!(whole);
        // The first poll queues the change, and a later one finds it
        // queued: Tokio's waiter keeps its place and takes the new waker.
        if let Some(held) = whole.as_mut().now_or_never() {
            return (gate, held);
        }
        gate.closing.replace(CancellationToken::new()).cancel();
        let held = whole.await;
        (gate, held)
    }

    /// Deletes the directory of the removed account `account` on the
    /// device `access` reaches, once no process of it runs or starts;
    /// the starts that waited then fail. A deletion that fails leaves the
    /// account as it was; a device that takes no work now keeps the directory,
    /// which its next connection cleans.
    async fn remove(
        &self,
        access: &CliDevice,
        account: &str,
        named_elsewhere: impl Future<Output = Result<bool, StartError>>,
    ) -> Result<(), StartError> {
        let paths = access.remote.identity().paths;
        let directory = account_dir(paths, &access.accounts(), account)?;
        let (gate, _whole) = self.whole(&access.device, account).await;
        if named_elsewhere.await? {
            tracing::info!(event = "subscription_cli_account.directory_kept", account, reason = "named_elsewhere", "a removed account's directory stays for another entry's account of the same id");
            return Ok(());
        }
        match access.remove_account(account, &directory).await {
            Ok(()) => {}
            Err(error) if is_away(&error) => {
                tracing::info!(event = "subscription_cli_account.directory_kept", account, reason = "device_away", %error, "a removed account's directory stays until its device connects anew");
            }
            Err(error) => {
                return Err(StartError(format!(
                    "The account's directory could not be deleted on its device: {error}"
                )));
            }
        }
        gate.removed.set(true);
        Ok(())
    }

    /// Stops the processes of the removed account `account` on its own
    /// device `device`, which goes whole once no account names it; the
    /// starts that waited then fail.
    async fn retire(&self, device: &DeviceId, account: &str) {
        let (gate, _whole) = self.whole(device, account).await;
        gate.removed.set(true);
    }
}

/// Whether `error` says that the device takes no work now: its runner went
/// away, or its keeper is changing its state.
fn is_away(error: &DeviceError) -> bool {
    matches!(error.kind, DeviceErrorKind::Offline | DeviceErrorKind::Unavailable)
}

/// A device as the core that holds it reaches it for CLI work: a handle that
/// starts in its home, and the hold that keeps it running while this lives.
pub(crate) struct CliDevice {
    device: DeviceId,
    remote: RemoteDevice,
    /// The home directory the device's runner reported.
    home: String,
    /// The directory the accounts' directories and the processes' working
    /// directory are in ([`Core::cli_directory`]).
    directory: String,
    /// Held while this lives; none for routine work, which holds nothing.
    _reached: Option<ReachedDevice>,
}

impl CliDevice {
    /// The directory of the accounts' directories.
    fn accounts(&self) -> String {
        self.remote.identity().paths.join(&self.directory, "accounts")
    }

    /// The working directory of every CLI process.
    fn sessions(&self) -> String {
        self.remote.identity().paths.join(&self.directory, "sessions")
    }

    /// Delete the sign-in last. If the device goes away, the account
    /// directory still names the cleanup to finish on reconnect.
    async fn remove_account(&self, account: &str, directory: &str) -> Result<(), DeviceError> {
        let options = RmOptions { recursive: true, force: true };
        let sessions = self.remote.identity().paths.join(&self.sessions(), account);
        let fs = self.remote.fs();
        fs.rm(&sessions, options).await?;
        fs.rm(directory, options).await
    }

    fn run_dir(&self) -> String {
        self.remote.identity().paths.join(&self.directory, "run")
    }
}

impl Core {
    /// `device` for CLI work if a runner serves it now, which starts nothing:
    /// each operation takes what its keeper's operations take; none when no
    /// runner serves it.
    pub(crate) async fn cli_device_now(&self, device: &DeviceId) -> Result<Option<CliDevice>, StartError> {
        if self.devices().link(device).is_none() {
            return Ok(None);
        }
        let Some(home) = self.devices().home(device) else {
            return Ok(None);
        };
        let admission = match self.starter().keeper() {
            Some(keeper) if keeper.keeps(device) => match keeper.operation_admission(device).await {
                Ok(admission) => admission,
                Err(_) => return Ok(None),
            },
            _ => Admission::Free,
        };
        let remote = self.devices().machine_device(device, home.clone(), admission);
        let directory = self.cli_directory(device, &home, &remote).await?;
        Ok(Some(CliDevice {
            device: device.clone(),
            remote,
            home,
            directory,
            _reached: None,
        }))
    }

    /// The directory on `device`, which `remote` reaches and whose home is
    /// `home`, that holds what the CLIs keep there: `accounts`, `sessions`, and `run`.
    ///
    /// A device that runs accounts alone has them in its home. The home of any
    /// other device is a person's, whose directories of the same names are
    /// theirs: there they are in `subscription-cli` beside the runner's scratch
    /// directory, which goes with the runner.
    async fn cli_directory(
        &self,
        device: &DeviceId,
        home: &str,
        remote: &RemoteDevice,
    ) -> Result<String, StartError> {
        let record = self
            .store()
            .device(device.clone())
            .await
            .map_err(|error| StartError(error.to_string()))?
            .ok_or_else(|| StartError(format!("The device {device} was removed")))?;
        if record.accounts_only {
            return Ok(home.to_owned());
        }
        let identity = remote.identity();
        identity
            .paths
            .parent(&identity.scratch_root)
            .map(|runner| identity.paths.join(&runner, "subscription-cli"))
            .ok_or_else(|| StartError(format!("The device {device} has not named its runner's directory")))
    }

    /// `device` for CLI work, held while the answer lives, as
    /// [`Core::reach_device`] reaches it. `routine` work starts nothing, and
    /// takes the device only while a runner serves it.
    async fn cli_device(&self, device: &DeviceId, routine: bool) -> Result<CliDevice, StartError> {
        if routine {
            return self
                .cli_device_now(device)
                .await?
                .ok_or_else(|| StartError("The account's device is not running".into()));
        }
        // A conversation's request waits for it, so a program that sets the
        // device up as it starts it is done by then.
        let reached = self
            .reach_device(device, Asks::Conversation)
            .await
            .map_err(|error| StartError(error.message))?;
        let away = || StartError(format!("The device {device} is not connected"));
        let reached = reached.ok_or_else(away)?;
        let home = reached.home.clone().ok_or_else(away)?;
        let directory = self.cli_directory(device, &home, &reached.remote).await?;
        Ok(CliDevice {
            device: device.clone(),
            remote: reached.remote.clone(),
            home,
            directory,
            _reached: Some(reached),
        })
    }
}

/// An account's device as the core that holds it starts a process on it, for
/// a user's start that crossed there or for a sign-in or a usage probe that
/// runs there.
///
/// Each start:
///
/// 1. Starts and holds the device through its keeper, or finds its runner
///    connected.
/// 2. Makes sure the device has the CLI.
/// 3. Makes the account's directory (handing an earlier release's sign-in over
///    into it once) and the process's own directory under it, or a sign-in's
///    new directory.
/// 4. Writes the start's files and starts the process.
///
/// It holds the device only until the process started; a process that is
/// retained holds none afterwards.
pub(crate) struct DevicePlacement {
    core: Weak<Core>,
    /// The context the package's operations run under.
    context: CommandContext,
    /// The CLI whose processes it starts.
    cli: &'static Cli,
    /// The entry whose accounts' processes it starts.
    entry: ProviderId,
    /// The device it starts them on, which the core holds.
    device: DeviceId,
    /// Routine work, which a device takes only while a runner serves it.
    routine: bool,
}

impl DevicePlacement {
    pub(crate) fn new(
        core: Weak<Core>,
        context: CommandContext,
        cli: &'static Cli,
        entry: ProviderId,
        device: DeviceId,
    ) -> Self {
        Self {
            core,
            context,
            cli,
            entry,
            device,
            routine: false,
        }
    }

    pub(crate) fn placement(
        core: Weak<Core>,
        context: CommandContext,
        cli: &'static Cli,
        entry: ProviderId,
        device: DeviceId,
        routine: bool,
    ) -> Rc<dyn Placement> {
        Rc::new(Self {
            routine,
            ..Self::new(core, context, cli, entry, device)
        })
    }

    /// A hold of `device` for work starting now, which starts it unless the
    /// work is `routine`, taken on the core that holds it.
    fn lease(core: &Rc<Core>, device: &DeviceId, routine: bool) -> WorkLease {
        let (held, mut released) = oneshot::channel::<()>();
        let holder = core.clone();
        let device = device.clone();
        core.tasks().spawn_local(async move {
            let admitted = tokio::select! {
                admitted = holder.cli_device(&device, routine) => admitted,
                _ = &mut released => return,
            };
            match admitted {
                // The hold keeps the device running until the work lets go.
                Ok(_access) => {
                    let _ = released.await;
                }
                Err(error) => {
                    tracing::warn!(event = "subscription_cli_device.hold_failed", step = "access", %error, "an account's device could not be held for work")
                }
            }
        });
        WorkLease::new(held)
    }
}

impl DevicePlacement {
    /// Starts a process for `work` on the device, as [`Placement::start`]
    /// says, and answers it raw, with its hold of its account's gate for an
    /// account's process, which is held from before the account's directory
    /// is readied: whoever takes the process relays it with the hold.
    async fn place(
        &self,
        work: CliWork,
        start: CliStarter,
        stages: &dyn Fn(StartStage),
    ) -> Result<(Placed, Option<AccountHold>), StartError> {
        {
            let core = self
                .core
                .upgrade()
                .ok_or_else(|| StartError("The backend is shutting down".into()))?;
            stages(StartStage::Device);
            let cli = self.cli.name;
            // Each step's time, which the run's span carries.
            let mut steps = StartSteps::default();
            let mut step = Instant::now();
            let mut lap = |into: &mut Duration| {
                let now = Instant::now();
                *into = now - step;
                step = now;
            };
            let access = core.cli_device(&self.device, self.routine).await?;
            lap(&mut steps.admit);
            let executable = core
                .cli_executable_at(&access, &self.context, self.cli, stages)
                .await
                .map_err(StartError)?;
            lap(&mut steps.executable);
            stages(StartStage::Process);
            let fs = access.remote.fs();
            let made = |what: &str, error: DeviceError| {
                StartError(format!("{cli}'s {what} could not be made on its device: {error}"))
            };
            let paths = access.remote.identity().paths;
            let run_dir = access.run_dir();
            fs.mkdir(&run_dir, MkdirOptions { recursive: true })
                .await
                .map_err(|error| made("run directory", error))?;
            let accounts = access.accounts();
            fs.mkdir(&accounts, MkdirOptions { recursive: true })
                .await
                .map_err(|error| made("directory of accounts", error))?;
            // Dropping the directory's handle before the process started,
            // as when the start is given up, removes what it made.
            let mut sessions_dir = None;
            let (config_dir, process_dir, mut dir, hold) = match work {
                CliWork::Account { account, handover } => {
                    let account_dir = account_dir(paths, &accounts, &account)?;
                    sessions_dir = Some(paths.join(&access.sessions(), &account));
                    // A change of the account under way or waiting goes
                    // first; this start then finds its directory as the
                    // change left it.
                    let gates = core.subscription_cli().gates.clone();
                    let hold = gates.hold(&access.device, &account).await?;
                    // A sign-in may have moved the account to another device
                    // while this start waited: it fails rather than run the
                    // account where it no longer is.
                    let devices = core
                        .cli_devices()
                        .ok_or_else(|| StartError("The backend is shutting down".into()))?;
                    let place = devices.place(&self.entry, &account).await?;
                    if place.is_none_or(|place| place.device != self.device) {
                        return Err(StartError("The account moved to another device. Try again.".into()));
                    }
                    fs.mkdir(&account_dir, MkdirOptions { recursive: true })
                        .await
                        .map_err(|error| made("account's directory", error))?;
                    fs.chmod(&account_dir, 0o700)
                        .await
                        .map_err(|error| made("account's directory", error))?;
                    if let Some(handover) = handover {
                        hand_over(&access.remote, &account_dir, handover.files, &hold.gate)
                            .await
                            .map_err(|error| made("handed-over sign-in", error))?;
                    }
                    let name = uuid::Uuid::new_v4().simple().to_string();
                    let path = paths.join(&account_dir, &format!("{}/{name}", self.cli.process_parent));
                    fs.mkdir(&path, MkdirOptions { recursive: true })
                        .await
                        .map_err(|error| made("process's directory", error))?;
                    let dir = DeviceDir::new(
                        &self.core,
                        &access.remote,
                        &access.device,
                        self.context.clone(),
                        path,
                        None,
                    );
                    (account_dir, name, dir, Some(hold))
                }
                CliWork::Login => {
                    let path = paths.join(&accounts, &format!(".login-{}", uuid::Uuid::new_v4().simple()));
                    fs.mkdir(&path, MkdirOptions { recursive: false })
                        .await
                        .map_err(|error| made("sign-in's directory", error))?;
                    fs.chmod(&path, 0o700)
                        .await
                        .map_err(|error| made("sign-in's directory", error))?;
                    let dir = DeviceDir::new(
                        &self.core,
                        &access.remote,
                        &access.device,
                        self.context.clone(),
                        path.clone(),
                        Some(accounts),
                    );
                    (path, "jush".to_owned(), dir, None)
                }
            };
            lap(&mut steps.directories);
            let system = core.cli_system(&access, &run_dir).await.map_err(|error| {
                StartError(format!(
                    "{cli}'s device could not be asked what it tells {cli} of itself: {error}"
                ))
            })?;
            lap(&mut steps.system);
            let signed_in_at = match (system.kernel.as_str(), &hold) {
                ("Darwin", None) => {
                    let path = Bytes::from(config_dir.clone());
                    dir.write(vec![(SIGNED_IN_AT.to_owned(), path)])
                        .await
                        .map_err(|error| made("sign-in's directory", error))?;
                    config_dir.clone()
                }
                ("Darwin", Some(_)) => match fs.read_file(&paths.join(&config_dir, SIGNED_IN_AT)).await {
                    Ok(path) => String::from_utf8_lossy(&path).into_owned(),
                    Err(error) if error.code() == Some("ENOENT") => config_dir.clone(),
                    Err(error) => {
                        return Err(StartError(format!(
                            "The account's directory could not be read on its device: {error}"
                        )));
                    }
                },
                _ => config_dir.clone(),
            };
            // The device's idle processes close as its memory runs short.
            if let (Some(devices), Some(link)) = (core.cli_devices(), core.devices().link(&access.device)) {
                let held = HeldDevice {
                    holder: core.user().clone(),
                    device: self.device.clone(),
                };
                core.follow_memory(&access.device, &link, devices.idle_of(&held));
            }
            let site = CliSite {
                executable,
                run_dir,
                config_dir,
                signed_in_at,
                process_dir,
                system,
            };
            // The session's bytes are made here, for the device's system,
            // and written next: one step.
            let CliStart {
                spawn,
                companion,
                files,
                mut links,
                kept,
            } = start(&site);
            for (link, name) in kept {
                let sessions = sessions_dir
                    .as_ref()
                    .ok_or_else(|| StartError(format!("{cli}'s sign-in keeps no sessions")))?;
                let kept_dir = paths.join(sessions, &name);
                fs.mkdir(&kept_dir, MkdirOptions { recursive: true })
                    .await
                    .map_err(|error| made("directory of sessions", error))?;
                links.push((link, kept_dir));
            }
            steps.file_bytes = files.iter().map(|(_, bytes)| bytes.len() as u64).sum();
            dir.write(files).await.map_err(|error| {
                StartError(format!(
                    "{cli}'s files could not be written on its device: {error}"
                ))
            })?;
            dir.link(links).await.map_err(|error| {
                StartError(format!(
                    "{cli}'s links could not be made on its device: {error}"
                ))
            })?;
            lap(&mut steps.files);
            let started = |error: DeviceError| {
                StartError(format!("{cli} could not be started on its device: {error}"))
            };
            // The companion starts first, so a CLI that started always has
            // it; one whose CLI then fails to start is dropped, which kills
            // it.
            let companion = match companion {
                Some(companion) => Some(
                    access
                        .remote
                        .process()
                        .spawn(companion)
                        .await
                        .map_err(started)?,
                ),
                None => None,
            };
            let process = access
                .remote
                .process()
                .spawn(spawn)
                .await
                .map_err(started)?;
            lap(&mut steps.spawn);
            // A start that finds the executable it was given gone, as after
            // another runner sharing the cache removed it, drops what is
            // kept of the device's versions.
            let kept_by = self.core.clone();
            let device = access.device.clone();
            let exit = process
                .exit
                .map(move |end| {
                    let gone = matches!(
                        &end,
                        ProcessEnd::NotStarted(SpawnError {
                            kind: SpawnErrorKind::ExecutableNotFound,
                            ..
                        })
                    );
                    // A core that is gone keeps nothing to drop.
                    if let (true, Some(core)) = (gone, kept_by.upgrade()) {
                        core.subscription_cli().forget_versions(&device);
                        tracing::info!(event = "subscription_cli_versions.dropped", device_id = %device, cli, reason = "executable_gone", "the CLI versions kept for the device were dropped");
                    }
                    end
                })
                .boxed_local()
                .shared();
            dir.exit = Some(exit.clone());
            let placed = Placed {
                process: Process {
                    exit: exit.boxed_local(),
                    ..process
                },
                companion,
                config: Box::new(dir),
                steps,
                site,
            };
            Ok((placed, hold))
        }
    }
}

impl Placement for DevicePlacement {
    /// An account's process, a usage probe's, is relayed by a task of the
    /// core, which owns its control and closes it, SIGTERM first, when the
    /// work lets go or a change of the account begins; a sign-in's is the
    /// sign-in's own.
    fn start<'a>(
        &'a self,
        work: CliWork,
        start: CliStarter,
        stages: &'a dyn Fn(StartStage),
    ) -> LocalBoxFuture<'a, Result<Placed, StartError>> {
        Box::pin(async move {
            let (placed, hold) = self.place(work, start, stages).await?;
            let Some(hold) = hold else {
                return Ok(placed);
            };
            let core = self
                .core
                .upgrade()
                .ok_or_else(|| StartError("The backend is shutting down".into()))?;
            Ok(relay(&core, placed, Some(hold)).placed())
        })
    }

    fn work(&self) -> WorkLease {
        match self.core.upgrade() {
            Some(core) => Self::lease(&core, &self.device, self.routine),
            None => WorkLease::new(()),
        }
    }

    fn idle(&self) -> Arc<IdleProcesses> {
        // A sign-in or a probe is never kept, nor prepared ahead.
        Arc::default()
    }
}

/// The file in an account's directory on a Mac that holds the path the
/// directory had as its sign-in was made ([`CliSite::signed_in_at`]).
const SIGNED_IN_AT: &str = ".signed-in-at";

/// The directory of the account `account` among `accounts`: its id names
/// it, and an id that is not a plain name names none.
fn account_dir(paths: DevicePaths, accounts: &str, account: &str) -> Result<String, StartError> {
    let plain = !account.is_empty()
        && !account.starts_with('.')
        && account
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'));
    if !plain {
        return Err(StartError(format!("The account id {account} names no directory")));
    }
    Ok(paths.join(accounts, account))
}

/// Writes the sign-in an earlier release kept, as the CLI's `files`, into the
/// account's directory `dir`, private to the device's user, unless the
/// directory holds a sign-in already.
///
/// The directory holds a sign-in when its last file, the CLI's credentials, is
/// there, and nothing is written over it
/// (`crates/provider-claude-code/src/account.rs`). One handover of the account
/// runs at a time (`gate`).
///
/// Each file is written whole beside its place, then all are renamed into place
/// in order, so the directory holds a sign-in only once every file is there. A
/// handover that fails leaves no sign-in, and the record keeps it.
async fn hand_over(
    device: &RemoteDevice,
    dir: &str,
    files: Vec<(String, Bytes)>,
    gate: &AccountGate,
) -> Result<(), DeviceError> {
    let _one = gate.handover.lock().await;
    let fs = device.fs();
    let Some((sign_in, _)) = files.last() else {
        return Ok(());
    };
    if fs.exists(&format!("{dir}/{sign_in}")).await? {
        return Ok(());
    }
    let stamp = uuid::Uuid::new_v4().simple().to_string();
    let placed: Vec<(String, String)> = files
        .iter()
        .map(|(name, _)| (format!("{dir}/{name}.handover-{stamp}"), format!("{dir}/{name}")))
        .collect();
    let written = async {
        for ((temporary, _), (_, bytes)) in placed.iter().zip(files) {
            let options = WriteOptions {
                exists: WhenExists::Replace,
            };
            fs.write_file(temporary, FileContents::Bytes(bytes), options).await?;
            fs.chmod(temporary, 0o600).await?;
        }
        for (temporary, path) in &placed {
            fs.mv(temporary, path).await?;
        }
        Ok(())
    }
    .await;
    if written.is_err() {
        let options = RmOptions {
            recursive: false,
            force: true,
        };
        for (temporary, _) in &placed {
            // What was renamed into place is gone from here; what is left
            // is a temporary, which the next handover writes anew.
            let _ = fs.rm(temporary, options).await;
        }
    }
    written
}

/// What a process made of its own on an account's device: an account's
/// process, its directory under the account's, removed once the process
/// ended; a sign-in, its new directory, removed the same way unless it
/// becomes an account's.
struct DeviceDir {
    core: Weak<Core>,
    remote: RemoteDevice,
    /// The device, whose account gates a sign-in's adoption takes.
    device: DeviceId,
    context: CommandContext,
    path: String,
    /// For a sign-in, the directory of accounts its directory joins when
    /// it succeeds.
    accounts: Option<String>,
    /// The process's end; none until it started.
    exit: Option<Shared<LocalBoxFuture<'static, ProcessEnd>>>,
    removed: bool,
}

impl DeviceDir {
    fn new(
        core: &Weak<Core>,
        remote: &RemoteDevice,
        device: &DeviceId,
        context: CommandContext,
        path: String,
        accounts: Option<String>,
    ) -> Self {
        Self {
            core: core.clone(),
            remote: remote.clone(),
            device: device.clone(),
            context,
            path,
            accounts,
            exit: None,
            removed: false,
        }
    }

    /// Writes `files` into the directory, each at its path there.
    async fn write(&self, files: Vec<(String, Bytes)>) -> Result<(), DeviceError> {
        let fs = self.remote.fs();
        let paths = self.remote.identity().paths;
        for (name, bytes) in files {
            // `name` is a path in the directory, written with `/`.
            let path = paths.join(&self.path, &name);
            if let Some((parent, _)) = name.rsplit_once('/') {
                fs.mkdir(&paths.join(&self.path, parent), MkdirOptions { recursive: true })
                    .await?;
            }
            fs.write_file(&path, FileContents::Bytes(bytes), WriteOptions::default())
                .await?;
        }
        Ok(())
    }

    /// Makes `links` in the directory, each a symbolic link at its path
    /// there, written with `/`, to its target.
    async fn link(&self, links: Vec<(String, String)>) -> Result<(), DeviceError> {
        let fs = self.remote.fs();
        let paths = self.remote.identity().paths;
        for (name, target) in links {
            if let Some((parent, _)) = name.rsplit_once('/') {
                fs.mkdir(&paths.join(&self.path, parent), MkdirOptions { recursive: true })
                    .await?;
            }
            fs.symlink(&target, &paths.join(&self.path, &name)).await?;
        }
        Ok(())
    }

    /// Removes the directory once its process ended.
    fn removal(&mut self) -> LocalBoxFuture<'static, ()> {
        self.removed = true;
        let device = self.remote.clone();
        let path = self.path.clone();
        let exit = self.exit.take();
        Box::pin(async move {
            if let Some(exit) = exit {
                exit.await;
            }
            let options = RmOptions {
                recursive: true,
                force: true,
            };
            // A directory left behind is said here; the next sign-in or
            // process makes its own all the same.
            if let Err(error) = device.fs().rm(&path, options).await {
                tracing::warn!(event = "subscription_cli_dir.remove_failed", path, %error, "a CLI process's directory was not removed");
            }
        })
    }
}

impl ConfigDir for DeviceDir {
    fn read<'a>(&'a self, name: &'a str) -> LocalBoxFuture<'a, Result<Bytes, DeviceError>> {
        Box::pin(async move { self.remote.fs().read_file(&format!("{}/{name}", self.path)).await })
    }

    fn output<'a>(
        &'a self,
        command: &'a str,
        args: &'a [&'a str],
    ) -> LocalBoxFuture<'a, Result<Bytes, String>> {
        Box::pin(async move {
            let request = SpawnRequest {
                command: command.to_owned(),
                args: args.iter().map(|arg| (*arg).to_owned()).collect(),
                cwd: Some(self.path.clone()),
                env: SpawnEnv::Overlay(Default::default()),
                descriptors: Vec::new(),
                retained: false,
                process_group: false,
            };
            // Dropping a process's control kills it, so it is held until the
            // process ends; the command reads no input.
            let Process {
                mut output,
                exit,
                control,
            } = self
                .remote
                .process()
                .spawn(request)
                .await
                .map_err(|error| format!("{command} could not be started: {error}"))?;
            let _ = control.close_stdin().await;
            let mut stdout = Vec::new();
            let mut stderr = Tail::default();
            while let Some(chunk) = output.next().await {
                match chunk.stream {
                    StreamKind::Stdout => stdout.extend_from_slice(&chunk.bytes),
                    StreamKind::Stderr => stderr.push(&chunk.bytes),
                }
            }
            let end = exit.await;
            drop(control);
            match end {
                ProcessEnd::Exited(0) => Ok(Bytes::from(stdout)),
                _ if stderr.len() > 0 => Err(stderr.text()),
                ProcessEnd::Exited(code) => Err(format!("{command} exited with code {code}")),
                ProcessEnd::Signalled(signal) => Err(format!("{command} was ended by {signal}")),
                ProcessEnd::NotStarted(error) => Err(format!("{command} did not start ({})", error.kind)),
                ProcessEnd::Lost(reason) => Err(format!("The device went away: {reason}")),
            }
        })
    }

    fn query_sqlite<'a>(
        &'a self,
        name: &'a str,
        sql: &'a str,
        params: &'a [SqliteValue],
    ) -> LocalBoxFuture<'a, Result<Vec<Vec<SqliteValue>>, String>> {
        Box::pin(async move {
            let relative = std::path::Path::new(name);
            if relative.as_os_str().is_empty()
                || !relative
                    .components()
                    .all(|component| matches!(component, std::path::Component::Normal(_)))
            {
                return Err(format!("invalid database path inside process directory: {name}"));
            }
            let core = self
                .core
                .upgrade()
                .ok_or_else(|| "the backend is shutting down".to_owned())?;
            let path = std::path::PathBuf::from(&self.path).join(relative);
            let request = SqliteQueryRequest {
                path,
                sql: sql.to_owned(),
                params: params.to_vec(),
            };
            let input = serde_json::to_vec(&request).map_err(|error| error.to_string())?;
            let rows: SqliteRows = call_resident_op(
                core.services(),
                &self.remote,
                &self.context,
                &self.path,
                Operation::QuerySqlite,
                Bytes::from(input),
                MAX_SQLITE_ANSWER_BYTES,
                PACKAGE,
                "this deployment does not carry the jush.subscription-cli package serving subscription-cli.query-sqlite",
            )
            .await?;
            Ok(rows.rows)
        })
    }

    fn remove(mut self: Box<Self>) -> LocalBoxFuture<'static, ()> {
        self.removal()
    }

    fn adopt<'a>(mut self: Box<Self>, account: &'a str) -> LocalBoxFuture<'a, Result<(), DeviceError>> {
        Box::pin(async move {
            let Some(accounts) = self.accounts.clone() else {
                return Err(DeviceError::new(
                    DeviceErrorKind::Protocol,
                    "only a sign-in's directory becomes an account's",
                ));
            };
            let target = account_dir(self.remote.identity().paths, &accounts, account)
                .map_err(|error| DeviceError::new(DeviceErrorKind::Protocol, error.0))?;
            if let Some(exit) = self.exit.take() {
                exit.await;
            }
            let shutting_down = || DeviceError::new(DeviceErrorKind::Unavailable, "the backend is shutting down");
            let gates = match self.core.upgrade() {
                Some(core) => core.subscription_cli().gates.clone(),
                None => return Err(shutting_down()),
            };
            // Waiting here for the account's processes gives up with the
            // adoption, and the sign-in's directory then goes.
            let (gate, whole) = gates.whole(&self.device, account).await;
            let Some(core) = self.core.upgrade() else {
                return Err(shutting_down());
            };
            // From here the change runs to its end as a task of the core,
            // even when the adoption is dropped: one cut between its steps
            // would leave the account without its directory.
            self.removed = true;
            let device = self.remote.clone();
            let path = self.path.clone();
            let (done, changed) = oneshot::channel();
            core.tasks().spawn_local(async move {
                let fs = device.fs();
                let options = RmOptions {
                    recursive: true,
                    force: true,
                };
                let replaced = async {
                    fs.rm(&target, options).await?;
                    fs.mv(&path, &target).await
                }
                .await;
                match &replaced {
                    // An account signed in anew after its removal, under
                    // the same id, starts processes again.
                    Ok(()) => gate.removed.set(false),
                    // A sign-in that did not become the account's goes.
                    Err(_) => {
                        let _ = fs.rm(&path, options).await;
                    }
                }
                drop(whole);
                // An adoption given up wants no answer.
                let _ = done.send(replaced);
            });
            changed.await.unwrap_or_else(|_| Err(shutting_down()))
        })
    }
}

impl Drop for DeviceDir {
    /// A directory nobody removed or adopted goes once its process ended,
    /// as a task of the core, which shutdown waits for.
    fn drop(&mut self) {
        if self.removed {
            return;
        }
        let removal = self.removal();
        if let Some(core) = self.core.upgrade() {
            core.tasks().spawn_local(removal);
        }
    }
}

/// The CLI work of one user's core.
///
/// It keeps:
///
/// - the versions of each CLI each device has;
/// - the versions being installed beside the one in use, of each CLI on each
///   device;
/// - what it keeps of the accounts' devices it holds: each run directory's
///   real path there, the runner connection whose memory reports it hands to
///   the device's idle processes, and the gates of the accounts whose
///   processes it starts.
#[derive(Default)]
pub(crate) struct SubscriptionCli {
    versions: RefCell<HashMap<VersionsKey, KeptVersions>>,
    upgrading: RefCell<HashSet<(DeviceId, &'static str, String)>>,
    /// The accounts whose processes the core starts, each with its gate.
    gates: Rc<AccountGates>,
    /// Each device's run directory with its links resolved, and the runner
    /// connection it was resolved over: a new connection resolves it again.
    run_dir: RefCell<HashMap<DeviceId, (WeakLink, String)>>,
    /// Each device's runner connection whose memory reports reach the
    /// device's idle processes: a new connection is followed anew.
    memory_followed: RefCell<HashMap<DeviceId, WeakLink>>,
}

/// The versions a device has of a CLI, newest install first, as one answer
/// that every start waiting for it shares.
type Versions = Shared<LocalBoxFuture<'static, Result<Vec<Installed>, CliError>>>;

/// A device and a CLI, by its name, whose versions the backend keeps.
type VersionsKey = (DeviceId, &'static str);

/// What the backend keeps of the versions of a CLI a device has, of which the
/// backend follows the vendor's newest
/// (`crates/provider-subscription-cli/src/lib.rs`).
///
/// It is the answer of the runner connection `link`, asked once on it, or what
/// the backend's own install over it left. A new connection asks again.
/// `waiting` counts the starts that wait for an ask still under way.
struct KeptVersions {
    link: WeakLink,
    versions: Versions,
    waiting: Rc<Cell<usize>>,
}

impl KeptVersions {
    fn new(link: WeakLink, versions: Versions) -> Self {
        Self {
            link,
            versions,
            waiting: Rc::default(),
        }
    }
}

/// A start waiting for an ask of a device's versions. The last one to
/// give up before the answer drops the ask, so the next start asks again
/// rather than wait for an ask nobody waits for.
struct WaitingForVersions<'a> {
    cli: &'a SubscriptionCli,
    key: VersionsKey,
    versions: Versions,
    waiting: Rc<Cell<usize>>,
}

impl<'a> WaitingForVersions<'a> {
    fn new(cli: &'a SubscriptionCli, key: VersionsKey, versions: Versions, waiting: Rc<Cell<usize>>) -> Self {
        waiting.set(waiting.get() + 1);
        Self {
            cli,
            key,
            versions,
            waiting,
        }
    }
}

impl Drop for WaitingForVersions<'_> {
    fn drop(&mut self) {
        self.waiting.set(self.waiting.get() - 1);
        if self.waiting.get() > 0 || self.versions.peek().is_some() {
            return;
        }
        let mut kept = self.cli.versions.borrow_mut();
        if kept
            .get(&self.key)
            .is_some_and(|kept| kept.versions.ptr_eq(&self.versions))
        {
            // Dropping the ask cancels its call to the device.
            kept.remove(&self.key);
            let (device, cli) = &self.key;
            tracing::info!(event = "subscription_cli_versions.ask_abandoned", device_id = %device, cli, "the ask of the device's CLI versions was given up by every start that waited for it");
        }
    }
}

impl SubscriptionCli {
    /// Drops what is kept of `device`'s versions of every CLI, for its next
    /// start of each to ask again.
    fn forget_versions(&self, device: &DeviceId) {
        self.versions.borrow_mut().retain(|(kept, _), _| kept != device);
    }
}

impl Core {
    /// Hands each memory report of `link`, the runner connection of the
    /// device `device`, to the device's `idle` processes until the
    /// connection ends; a connection already followed is left as it is.
    fn follow_memory(&self, device: &DeviceId, link: &Link, idle: Arc<IdleProcesses>) {
        {
            let mut followed = self.subscription_cli().memory_followed.borrow_mut();
            if followed.get(device).is_some_and(|over| over.is(link)) {
                return;
            }
            followed.insert(device.clone(), link.downgrade());
        }
        let total = link.memory();
        let mut usage = link.watch_usage();
        let link = link.clone();
        self.tasks().spawn_local(async move {
            loop {
                let used = usage.borrow_and_update().as_ref().map(|usage| usage.memory_used);
                if let Some(used) = used {
                    idle.hold_memory(total, total.saturating_sub(used));
                }
                tokio::select! {
                    changed = usage.changed() => if changed.is_err() {
                        return;
                    },
                    () = link.ended() => return,
                }
            }
        });
    }

    /// What the device `access` holds tells a process in `run_dir` of itself, as
    /// a CLI reads it to describe its environment.
    ///
    /// It gives the kernel its runner reported in its hello, and the directory
    /// with its links resolved, once per runner connection. No process starts
    /// for them.
    async fn cli_system(&self, access: &CliDevice, run_dir: &str) -> Result<CliSystem, String> {
        let link = self
            .devices()
            .link(&access.device)
            .ok_or("the device's runner is not connected")?;
        let kernel = link
            .kernel()
            .ok_or("the device's runner reported no kernel")?
            .clone();
        let kept = self
            .subscription_cli()
            .run_dir
            .borrow()
            .get(&access.device)
            .filter(|(over, _)| over.is(&link))
            .map(|(_, path)| path.clone());
        let working_directory = match kept {
            Some(path) => path,
            None => {
                let path = access
                    .remote
                    .fs()
                    .realpath(run_dir)
                    .await
                    .map_err(|error| error.to_string())?;
                self.subscription_cli()
                    .run_dir
                    .borrow_mut()
                    .insert(access.device.clone(), (link.downgrade(), path.clone()));
                self.tasks().spawn_local(self.this().clean_sessions(
                    access.device.clone(), access.remote.clone(), access.sessions(),
                ));
                path
            }
        };
        Ok(CliSystem {
            kernel: kernel.name,
            release: kernel.release,
            working_directory,
        })
    }

    /// The executable of `cli` on the device `access` holds, installed first
    /// when the device has none, which it reports to `stages`.
    async fn cli_executable_at(
        &self,
        access: &CliDevice,
        context: &CommandContext,
        cli: &'static Cli,
        stages: &dyn Fn(StartStage),
    ) -> Result<String, String> {
        let target = CliTarget {
            cli,
            device: access.device.clone(),
            remote: access.remote.clone(),
            home: access.home.clone(),
            context: context.clone(),
        };
        self.cli_executable(&target, stages)
            .await
            .map_err(|error| error.to_string())
    }

    /// The executable to start on `target`: the wanted version when the
    /// device has it, else the newest it has while the wanted one installs
    /// beside it.
    ///
    /// A device with a version never waits for the release pointer: without a
    /// believed answer it starts its newest, and the pointer is read in the
    /// background for a later start. Only a device with none waits for the read
    /// and the install, which it reports to `stages`.
    async fn cli_executable(
        &self,
        target: &CliTarget,
        stages: &dyn Fn(StartStage),
    ) -> Result<String, CliError> {
        let releases = self.services().cli_releases.of(target.cli).ok_or_else(|| CliError {
            cli: target.cli.name,
            version: None,
            reason: "this backend reads none of its releases".into(),
        })?;
        let installed = self.cli_versions(target).await?;
        let Some(newest) = installed.first() else {
            stages(StartStage::Install);
            let wanted = match releases.latest(false).await {
                Ok(wanted) => wanted,
                Err(error) => {
                    // The install failed before the device was asked to
                    // do anything; what it has is asked again all the same.
                    self.subscription_cli().forget_versions(&target.device);
                    return Err(CliError::unread(target.cli, error));
                }
            };
            let installing = self.ensure_cli(target, &wanted);
            let installed = match self.devices().link(&target.device) {
                Some(link) => {
                    reporting_download(installing, target.cli, link.watch_downloading(), stages).await
                }
                None => installing.await,
            }?;
            return Ok(installed.path.to_string_lossy().into_owned());
        };
        let Some(wanted) = releases.believed() else {
            return Ok(newest.path.to_string_lossy().into_owned());
        };
        let usable = installed
            .iter()
            .find(|installed| installed.version == wanted.version)
            .unwrap_or(newest);
        if usable.version != wanted.version {
            self.upgrade_cli(target.clone(), wanted);
        }
        Ok(usable.path.to_string_lossy().into_owned())
    }

    /// The versions `target`'s device has, newest install first, as the backend
    /// keeps them for its runner connection.
    ///
    /// The versions are asked once on the connection, by whichever start comes
    /// first, while the others wait for the same answer. A failed ask, or one
    /// every start waiting for it gave up on, is kept by nobody, so the next
    /// start asks again. A device whose runner is not connected is asked and
    /// nothing is kept.
    async fn cli_versions(&self, target: &CliTarget) -> Result<Vec<Installed>, CliError> {
        let Some(link) = self.devices().link(&target.device) else {
            return installed(self.services(), target).await;
        };
        let (versions, waiting) = self.kept_or_asked(target, &link);
        let _waiting =
            WaitingForVersions::new(self.subscription_cli(), target.key(), versions.clone(), waiting);
        let answer = versions.clone().await;
        if answer.is_err() {
            let mut kept = self.subscription_cli().versions.borrow_mut();
            if kept
                .get(&target.key())
                .is_some_and(|kept| kept.versions.ptr_eq(&versions))
            {
                kept.remove(&target.key());
            }
        }
        answer
    }

    /// What is kept of `target`'s versions for the connection `link`, else
    /// an ask of the device, which is kept from now on, with the count of
    /// the starts waiting for it. The ask runs while a start waits for it:
    /// the starts that wait poll it in turn.
    fn kept_or_asked(&self, target: &CliTarget, link: &Link) -> (Versions, Rc<Cell<usize>>) {
        let mut kept = self.subscription_cli().versions.borrow_mut();
        if let Some(kept) = kept.get(&target.key()).filter(|kept| kept.link.is(link)) {
            if kept.versions.peek().is_none() {
                tracing::info!(event = "subscription_cli_versions.ask_shared", device_id = %target.device, cli = target.cli.name, "a start shares the ask of the device's CLI versions under way");
            }
            return (kept.versions.clone(), kept.waiting.clone());
        }
        // The ask holds the core weakly: the core keeps the ask.
        let core = Rc::downgrade(&self.this());
        let asked = target.clone();
        let versions = async move {
            let Some(core) = core.upgrade() else {
                return Err(CliError {
                    cli: asked.cli.name,
                    version: None,
                    reason: "the backend is shutting down".into(),
                });
            };
            installed(core.services(), &asked).await
        }
        .boxed_local()
        .shared();
        let entry = KeptVersions::new(link.downgrade(), versions.clone());
        let waiting = entry.waiting.clone();
        kept.insert(target.key(), entry);
        (versions, waiting)
    }

    /// Installs `release` on `target` and keeps what the install left for
    /// the runner connection it ran over: that version alone, since the
    /// runner removes the others it does not hold (`crates/runner-command-packages/src/cache.rs`). A failed install drops what is kept, for the next start
    /// to ask the device again.
    async fn ensure_cli(&self, target: &CliTarget, release: &Release) -> Result<Installed, CliError> {
        let link = self.devices().link(&target.device).map(|link| link.downgrade());
        let ensured = ensure(self.services(), target, release).await;
        let installed = match ensured {
            Ok(installed) => installed,
            Err(error) => {
                self.subscription_cli().forget_versions(&target.device);
                return Err(error);
            }
        };
        let current = self.devices().link(&target.device);
        match (link, current) {
            (Some(link), Some(current)) if link.is(&current) => {
                let left: Result<_, CliError> = Ok(vec![installed.clone()]);
                let versions = futures_util::future::ready(left).boxed_local().shared();
                self.subscription_cli()
                    .versions
                    .borrow_mut()
                    .insert(target.key(), KeptVersions::new(link, versions));
            }
            // The connection ended meanwhile: the next one asks.
            _ => self.subscription_cli().forget_versions(&target.device),
        }
        Ok(installed)
    }

    /// Drops what is kept of `device`'s CLI versions when `lost` names the
    /// package's state there, which went without the runner saying so.
    pub(crate) fn cli_package_lost(&self, device: &DeviceId, lost: &Lost<'_>) {
        if matches!(lost, Lost::Every | Lost::Package(PACKAGE)) {
            self.subscription_cli().forget_versions(device);
            tracing::info!(event = "subscription_cli_versions.dropped", device_id = %device, reason = "package_lost", "the CLI versions kept for the device were dropped");
        }
    }

    /// Installs `release` on `target` beside the version in use, once per version
    /// whoever noticed it first.
    ///
    /// Nothing waits for it: a failed update leaves the version in use, and the
    /// next start notices the newer one again. Its device admits each operation
    /// without waking the device, and shutdown cancels it.
    fn upgrade_cli(&self, target: CliTarget, release: Release) {
        let upgrade = (target.device.clone(), target.cli.name, release.version.clone());
        if !self.subscription_cli().upgrading.borrow_mut().insert(upgrade.clone()) {
            return;
        }
        let core = self.this();
        self.tasks().spawn_local(async move {
            let upgraded = tokio::select! {
                upgraded = core.ensure_cli(&target, &release) => Some(upgraded),
                () = core.closed() => None,
            };
            if let Some(Err(error)) = upgraded {
                tracing::warn!(event = "subscription_cli.update_failed", user = %core.user(), device_id = %target.device, cli = target.cli.name, %error, "a CLI on an account's device was not updated");
            }
            core.subscription_cli().upgrading.borrow_mut().remove(&upgrade);
        });
    }

    /// Follows the vault's announcements of active-account changes until the
    /// core closes (`crates/provider-claude-code/src/prepared.rs`).
    ///
    /// For each change, the processes prepared for the entry in the previous
    /// account's directory close, and the conversations on the entry that a page
    /// has open prepare again. `changes` was subscribed when the core was made,
    /// so no change since is missed; a follower that fell behind treats every
    /// entry as changed, and closes every process prepared on the device.
    pub(crate) async fn follow_account_changes(
        self: Rc<Self>,
        mut changes: tokio::sync::broadcast::Receiver<ProviderId>,
    ) {
        loop {
            let changed = tokio::select! {
                changed = changes.recv() => changed,
                () = self.closed() => return,
            };
            match changed {
                Ok(entry) => {
                    // An entry that cannot be read has no active account
                    // whose processes would stay.
                    let active = match self.services().vault.entry(entry.clone()).await {
                        Ok(Some(stored)) => stored.active().map(|account| account.as_str().to_owned()),
                        Ok(None) | Err(_) => None,
                    };
                    if let Some(devices) = self.cli_devices() {
                        for idle in devices.every_idle() {
                            idle.close_prepared_of(entry.as_str(), active.as_deref());
                        }
                    }
                    self.agent().prepare_open(Some(entry.as_str()));
                }
                Err(RecvError::Lagged(missed)) => {
                    tracing::warn!(
                        event = "subscription_cli_accounts.changes_missed",
                        user = %self.user(),
                        missed,
                        outcome = "prepared_processes_closed",
                        "account changes were missed"
                    );
                    if let Some(devices) = self.cli_devices() {
                        for idle in devices.every_idle() {
                            idle.close_prepared();
                        }
                    }
                    self.agent().prepare_open(None);
                }
                // The vault lives as long as the backend.
                Err(RecvError::Closed) => return,
            }
        }
    }

    /// Installs `cli` for account work of `entry` on `device`, or where the
    /// entry's active account runs, as a task of the core, and records the
    /// outcome for the settings page. Shutdown cancels it.
    pub(crate) fn install_cli(&self, entry: ProviderId, cli: &'static Cli, device: Option<DeviceId>) {
        let core = self.this();
        self.tasks().spawn_local(async move {
            let installed = tokio::select! {
                installed = core.install_cli_now(&entry, cli, device) => installed,
                () = core.closed() => return,
            };
            let outcome = match installed {
                Ok(path) => CliInstall::Installed { path },
                Err(message) => CliInstall::Failed { message },
            };
            core
                .services()
                .cli_installs
                .finish(core.user(), &entry, outcome);
            core.mark(Part::Providers);
        });
    }

    /// Installs `cli` on `device`, or where the entry's active account runs,
    /// on the core that holds that device. An entry with no account names no
    /// device.
    async fn install_cli_now(
        &self,
        entry: &ProviderId,
        cli: &'static Cli,
        device: Option<DeviceId>,
    ) -> Result<String, String> {
        let devices = self
            .cli_devices()
            .ok_or("The account's device can't be reached here")?;
        let context = provider_context(self.store(), entry)
            .await
            .map_err(|error| format!("The command context could not be read: {error}"))?;
        let held = match device {
            Some(device) => devices.held(self.user().clone(), device).await,
            None => {
                let active = self
                    .services()
                    .vault
                    .entry(entry.clone())
                    .await
                    .map_err(|error| format!("The provider could not be read: {error}"))?
                    .and_then(|stored| stored.active().map(|account| account.as_str().to_owned()))
                    .ok_or_else(|| format!("Sign in to an account to install {}", cli.name))?;
                devices.place_of(entry, &active).await
            }
        }
        .map_err(|error| error.0)?;
        let user = self.user().clone();
        let entry = entry.clone();
        let on = held.device.clone();
        devices
            .on_device(&held, move |core, _| async move {
                let access = core.cli_device(&on, false).await.map_err(|error| error.0)?;
                let services = core.services();
                let download = |stage| {
                    if let StartStage::Download(progress) = stage
                        && services.cli_installs.download(&user, &entry, progress)
                    {
                        services.sync.mark(&user, Part::Providers);
                    }
                };
                core.cli_executable_at(&access, &context, cli, &download).await
            })
            .await
            .map_err(|error| error.0)?
    }

    /// Deletes the directories on `device`, whose runner connected, of
    /// accounts that no longer run there: one removed while the device was
    /// away, a removal that raced another entry's, or an account a sign-in
    /// moved to another device. An account the core started or changed since
    /// the backend started, and did not remove, keeps its directory, since one
    /// adopted a moment ago may not be recorded yet; the next start of the
    /// backend cleans it.
    pub(crate) async fn clean_accounts(self: Rc<Self>, device: DeviceId) {
        let access = match self.cli_device_now(&device).await {
            Ok(Some(access)) => access,
            // It went away again: its next connection cleans it.
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(event = "subscription_cli_accounts.clean_failed", device_id = %device, error = error.0, "the device's account directories could not be reached");
                return;
            }
        };
        let (remote, accounts) = (&access.remote, access.accounts());
        let fs = remote.fs();
        let listed = match fs.read_dir(&accounts).await {
            Ok(listed) => listed,
            // No account ever ran there, as on most devices.
            Err(error) if error.code() == Some("ENOENT") || is_away(&error) => return,
            Err(error) => {
                tracing::warn!(event = "subscription_cli_accounts.clean_failed", device_id = %device, %error, "the device's account directories could not be listed");
                return;
            }
        };
        // Before the cores have started, no device connects.
        let Some(devices) = self.cli_devices() else {
            return;
        };
        let held = HeldDevice {
            holder: self.user().clone(),
            device: device.clone(),
        };
        let recorded = match devices.account_ids_on(&held).await {
            Ok(recorded) => recorded,
            Err(error) => {
                tracing::warn!(event = "subscription_cli_accounts.clean_failed", device_id = %device, %error, "the accounts on the device could not be read");
                return;
            }
        };
        let gates = self.subscription_cli().gates.clone();
        for listed in listed {
            let account = listed.name;
            let removed = gates.removed(&device, &account);
            if recorded.contains(&account) || removed == Some(false) {
                continue;
            }
            // A sign-in's directory, or a name no account has, is not an
            // account's.
            let Ok(directory) = account_dir(remote.identity().paths, &accounts, &account) else {
                continue;
            };
            // Take the gate in the same step that found none. A sign-in
            // adopting this id must wait until the runner finishes deleting
            // the old directory before it puts the new one in its place.
            let (gate, whole) = gates.whole(&device, &account).await;
            // A sign-in that held a removed account's gate made it an account
            // again.
            if removed == Some(true) && !gate.removed.get() {
                continue;
            }
            match access.remove_account(&account, &directory).await {
                Ok(()) => tracing::info!(event = "subscription_cli_account.directory_cleaned", device_id = %device, account, "an account directory no account names was deleted from the device"),
                Err(error) => tracing::warn!(event = "subscription_cli_accounts.clean_failed", device_id = %device, account, %error, "an account directory no account names was not deleted"),
            }
            drop((gate, whole));
            gates.forget_cleanup_gate(&device, &account);
        }
    }

    /// Each file in `of/<conversation>` names a session. Each kind of
    /// kept data uses the session id as its file or directory name, with
    /// or without an extension. A deletion wakes no device just to clean it.
    async fn clean_sessions(self: Rc<Self>, device: DeviceId, remote: RemoteDevice, root: String) {
        let cleaned = async {
            let fs = remote.fs();
            let paths = remote.identity().paths;
            if !fs.exists(&root).await? {
                return Ok(());
            }
            let options = RmOptions {
                recursive: true,
                force: true,
            };
            for account in fs.read_dir(&root).await? {
                let account = paths.join(&root, &account.name);
                let of = paths.join(&account, SESSIONS_OF);
                if !fs.exists(&of).await? {
                    continue;
                }
                let named = fs.read_dir(&of).await?.into_iter().filter_map(|of| ConversationId::try_from(of.name).ok());
                let gone = match self.absent_conversations(named.collect()).await {
                    Ok(gone) => gone,
                    Err(error) => {
                        tracing::warn!(event = "subscription_cli_sessions.clean_failed", device_id = %device, %error, "the conversations of the kept sessions could not be read");
                        return Ok(());
                    }
                };
                for conversation in gone {
                    let made = paths.join(&of, conversation.as_str());
                    let sessions: HashSet<String> = fs.read_dir(&made).await?.into_iter().map(|session| session.name).collect();
                    for kind in fs.read_dir(&account).await? {
                        if kind.name == SESSIONS_OF {
                            continue;
                        }
                        let kind = paths.join(&account, &kind.name);
                        for kept in fs.read_dir(&kind).await? {
                            let session = kept.name.split_once('.').map_or(kept.name.as_str(), |(session, _)| session);
                            if sessions.contains(session) {
                                fs.rm(&paths.join(&kind, &kept.name), options).await?;
                            }
                        }
                    }
                    // Last, so a deletion cut short is taken up again.
                    fs.rm(&made, options).await?;
                    tracing::info!(event = "subscription_cli_sessions.cleaned", device_id = %device, conversation = %conversation, sessions = sessions.len(), "a deleted conversation's kept sessions were deleted");
                }
            }
            Ok::<_, DeviceError>(())
        };
        if let Err(error) = cleaned.await {
            tracing::warn!(event = "subscription_cli_sessions.clean_failed", device_id = %device, %error, "the kept sessions of deleted conversations were not deleted");
        }
    }

    /// The device can run a subscription for several users. The absence
    /// of a conversation from the device holder's index proves nothing
    /// about another user's work, even after sharing is turned off.
    async fn absent_conversations(&self, mut ids: Vec<ConversationId>) -> Result<Vec<ConversationId>, StorageError> {
        let stores = self.services().vault.stores();
        if stores.master().await?.is_none() {
            // A program's cores never share subscriptions or devices.
            return self.store().absent_conversations(ids).await;
        }
        for user in stores.users().await? {
            if ids.is_empty() { break }
            ids = stores.store_of(&user).await?.absent_conversations(ids).await?;
        }
        Ok(ids)
    }
}

/// Runs `installing` and reports to `stages` how far the download of `cli` on
/// the device came, as its runner says in `downloads`.
async fn reporting_download<T>(
    installing: impl Future<Output = T>,
    cli: &Cli,
    mut downloads: tokio::sync::watch::Receiver<Vec<DeviceDownload>>,
    stages: &dyn Fn(StartStage),
) -> T {
    // A download under way, as one another start began, is reported first.
    downloads.mark_changed();
    tokio::pin!(installing);
    loop {
        tokio::select! {
            biased;
            done = &mut installing => return done,
            changed = downloads.changed() => {
                // A connection that ended reports nothing more.
                if changed.is_err() {
                    return installing.await;
                }
                let progress = downloads
                    .borrow_and_update()
                    .iter()
                    .filter(|download| download.package == PACKAGE && download.name == cli.name)
                    .fold(None, |sum: Option<DownloadProgress>, download| {
                        let sum = sum.unwrap_or(DownloadProgress { received: 0, size: 0 });
                        Some(DownloadProgress {
                            received: sum.received + download.received,
                            size: sum.size + download.size,
                        })
                    });
                if let Some(progress) = progress {
                    stages(StartStage::Download(progress));
                }
            }
        }
    }
}

/// The versions `target` has, newest first.
async fn installed(services: &CoreServices, target: &CliTarget) -> Result<Vec<Installed>, CliError> {
    let request = StatusRequest {
        cli: target.cli.name.to_owned(),
    };
    let input = serde_json::to_vec(&request).map_err(|error| CliError {
        cli: target.cli.name,
        version: None,
        reason: error.to_string(),
    })?;
    let status: Status = call(
        services,
        target,
        Operation::Status,
        Bytes::from(input),
        None,
    )
    .await?;
    Ok(status.installed)
}

/// Installs `release` on `target` and answers the installed executable.
async fn ensure(
    services: &CoreServices,
    target: &CliTarget,
    release: &Release,
) -> Result<Installed, CliError> {
    let failed = |reason: String| CliError {
        cli: target.cli.name,
        version: Some(release.version.clone()),
        reason,
    };
    let record = serde_json::to_vec(release).map_err(|error| failed(error.to_string()))?;
    call(
        services,
        target,
        Operation::Ensure,
        Bytes::from(record),
        Some(&release.version),
    )
    .await
}

/// Runs `operation` of the package on `target` with `input` as its whole
/// input, and decodes the one document it answers. A nonzero exit keeps a failure document; an output
/// with no document is a resident that failed.
async fn call<T: DeserializeOwned>(
    services: &CoreServices,
    target: &CliTarget,
    operation: Operation,
    input: Bytes,
    version: Option<&str>,
) -> Result<T, CliError> {
    call_resident_op(
        services,
        &target.remote,
        &target.context,
        &target.home,
        operation,
        input,
        MAX_ANSWER_BYTES,
        "the installer",
        "this deployment does not carry the jush.subscription-cli package, which installs it",
    )
    .await
    .map_err(|reason| CliError {
        cli: target.cli.name,
        version: version.map(str::to_owned),
        reason,
    })
}

/// Runs `operation` of `jush.subscription-cli` on `remote` with `input` and
/// decodes the one JSON reply document it answers.
async fn call_resident_op<T: DeserializeOwned>(
    services: &CoreServices,
    remote: &RemoteDevice,
    context: &CommandContext,
    cwd: &str,
    operation: Operation,
    input: Bytes,
    max_bytes: usize,
    subject: &str,
    missing: &str,
) -> Result<T, String> {
    let served = [operation.name()];
    let Some(package) = services
        .packages
        .package(PACKAGE)
        .filter(|_| services.packages.serves(PACKAGE, &served))
    else {
        return Err(missing.to_owned());
    };
    let request = ResidentRequest {
        context: context.clone(),
        package: package.clone(),
        operation: operation.name().to_owned(),
        args: None,
        json: None,
        cwd: cwd.to_owned(),
        resolver: services.packages.resolver(),
    };
    let (output, exit) = match remote.call_resident(request, input, max_bytes).await {
        Ok(output) => (output, None),
        Err(ResidentCallError::Exited {
            exit_code,
            stderr,
            stdout,
        }) => (stdout, Some((exit_code, stderr))),
        Err(error) => return Err(format!("{subject} failed: {error}")),
    };
    if output.iter().all(u8::is_ascii_whitespace) {
        let reason = match exit {
            Some((code, stderr)) => format!("{subject} exited with {code}: {}", stderr.trim()),
            None => format!("{subject} gave no answer"),
        };
        return Err(reason);
    }
    match (serde_json::from_slice::<Reply<T>>(&output), exit) {
        (Ok(Reply::Failed(failure)), _) => Err(failure.message),
        (Ok(Reply::Done(answer)), None) => Ok(answer),
        (Ok(Reply::Done(_)), Some((code, _))) => {
            Err(format!("{subject} answered and exited with {code}"))
        }
        (Err(error), _) => Err(format!("{subject}'s answer cannot be read: {error}")),
    }
}

/// The outcome of each install that no conversation asked for, by user and
/// entry, kept while the backend runs; the providers' part of the product
/// state carries it, so each change marks that part. A `std` mutex: no
/// section awaits.
#[derive(Default)]
pub struct CliInstalls {
    states: Mutex<HashMap<(UserId, ProviderId), CliInstall>>,
}

impl CliInstalls {
    fn lock(&self) -> MutexGuard<'_, HashMap<(UserId, ProviderId), CliInstall>> {
        // A section only reads or replaces states.
        self.states.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The last install `user` started of `entry`'s CLI.
    pub fn state(&self, user: &UserId, entry: &ProviderId) -> Option<CliInstall> {
        self.lock().get(&(user.clone(), entry.clone())).cloned()
    }

    /// Records an install as started; false when one is under way.
    fn begin(&self, user: &UserId, entry: &ProviderId) -> bool {
        let mut states = self.lock();
        let key = (user.clone(), entry.clone());
        if matches!(states.get(&key), Some(CliInstall::Installing { .. })) {
            return false;
        }
        states.insert(key, CliInstall::Installing { download: None });
        true
    }

    /// Records how far a running install's download came; `false` when it
    /// is not running or nothing changed.
    fn download(&self, user: &UserId, entry: &ProviderId, progress: DownloadProgress) -> bool {
        let mut states = self.lock();
        let Some(CliInstall::Installing { download }) = states.get_mut(&(user.clone(), entry.clone())) else {
            return false;
        };
        if *download == Some(progress) {
            return false;
        }
        *download = Some(progress);
        true
    }

    /// Records how an install ended, unless its entry was deleted meanwhile.
    fn finish(&self, user: &UserId, entry: &ProviderId, outcome: CliInstall) {
        if let Some(state) = self.lock().get_mut(&(user.clone(), entry.clone())) {
            *state = outcome;
        }
    }

    /// Forgets the installs of a deleted entry.
    pub fn forget(&self, entry: &ProviderId) {
        self.lock().retain(|(_, installed), _| installed != entry);
    }
}

/// Starts the install of `entry`'s CLI, `cli`, for `user` on `device`, or on
/// the device of the entry's active account, unless one is under way. Nobody
/// waits for it: the user's pages learn of its start and its end with the
/// providers' part.
pub async fn start_install(
    services: &CoreServices,
    cores: &dyn Cores,
    user: &UserId,
    entry: &ProviderId,
    cli: &'static Cli,
    device: Option<DeviceId>,
) {
    if !services.cli_installs.begin(user, entry) {
        return;
    }
    services.sync.mark(user, Part::Providers);
    let id = entry.clone();
    let queued = cores
        .call(user, move |core, _| async move { core.install_cli(id, cli, device) })
        .await;
    if let Err(error) = queued {
        let failed = CliInstall::Failed {
            message: error.to_string(),
        };
        services.cli_installs.finish(user, entry, failed);
        services.sync.mark(user, Part::Providers);
    }
}
