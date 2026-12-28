//! Jush's copies of the subscriptions' CLIs, such as Claude Code's, on the
//! Subscriptions machine (`crates/command-package-subscription-cli/src/lib.rs`,
//! `crates/provider-subscription-cli/src/placement.rs`;
//! `crates/backend-cloud/src/lib.rs`).
//!
//! The module covers:
//!
//! - the versions of each CLI the machine has and the install of the vendor's
//!   newest, through the `jush.subscription-cli` package;
//! - the placement that starts a provider's process there, in its account's
//!   directory with a directory of its own, or a sign-in's new directory;
//! - the machine as every user's sign-in and usage probe reach it;
//! - the installs no conversation asked for, whose outcome the settings page
//!   shows.
//!
//! # Installed versions
//!
//! What each machine has installed of each CLI is kept per runner connection,
//! and a process start asks the machine nothing: the root's process and three
//! subagents' starting on a laptop ask its runner once in all.
//!
//! - Showing a version is never a reason to wake a machine.
//! - A newer version does not interrupt work: a machine with a usable version
//!   keeps answering with it while the newer one installs beside it.
//! - Installing leaves nothing in the transcript. A failure is that request's
//!   error, or the result of the account action that asked.
//!
//! # The shard that holds the machine
//!
//! An account's processes run on the Subscriptions machine, whose record is the
//! master's, or on a machine of the account's own, whose record is the entry
//! owner's; the shard of the record's user holds the machine. Another user's
//! work crosses there once per process start: that shard starts the process,
//! and a task there relays its standard streams and its end as `Send` pipe
//! ends. The task closes the process, SIGTERM first, once the user's side lets
//! go. Each start reads where the account runs, so no process of an account
//! starts on a machine it moved from.
//!
//! Each run, sign-in and probe holds a lease of its machine for its whole life,
//! which keeps it awake and wakes it.
//!
//! # Machines of accounts' own
//!
//! A sign-in runs on a new machine of the account's own, unless the server
//! shares the Subscriptions machine and the sign-in names no proxy. The sign-in
//! holds the machine until the account it made names it. The owner's shard
//! removes a machine that no account names and no sign-in holds, with its
//! storage: when a hold ends, after a sign-in, after an account or an entry
//! goes, and as the backend starts.
//!
//! # Kept sessions
//!
//! A CLI that keeps its own sessions keeps them beside its account's
//! directory, in the home of the machine the account runs on:
//!
//! ```text
//! <home>/accounts/<account>/     the sign-in and the processes' directories
//! <home>/sessions/<account>/
//!     <what the CLI keeps>/      shared by the account's processes
//!     of/<conversation>/<id>     the ids of the sessions a conversation made
//! ```
//!
//! They stay when a process ends, the machine stops or the account signs in
//! again there. They go with the account, with its own machine, and, once the
//! machine next starts a process, with their conversation.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use jush_backend_cloud::access::MachineAccess;
use jush_backend_cloud::machine::CloudError;
use jush_backend_database::control::ControlService;
use jush_backend_database::devices::ManagedMachine;
use jush_backend_page_sync::Part;
use jush_plugin_host::Lost;
use jush_provider_common::ProviderRuntime;
use jush_provider_registry::entry::ProviderEntry;
use jush_provider_registry::registry::ProviderRegistry;
use jush_web_api_protocol::ids::CredentialId;
use jush_runner_client::{Link, RemoteDevice, ResidentCallError, ResidentRequest, WeakLink};
use jush_backend_runners::command_context::{command_context, provider_context};
use jush_command_package_subscription_cli_protocol::{
    Installed, Operation, PACKAGE, Release, Reply, SqliteQueryRequest, SqliteRows, SqliteValue,
    Status, StatusRequest,
};
use jush_command_protocol::{CommandCaller, CommandContext};
use jush_device_interface::{
    FileContents, Device as _, DeviceError, DeviceErrorKind, MkdirOptions, Process, ProcessControl,
    ProcessEnd, ProcessOutput, RmOptions, Signal, SpawnEnv, SpawnError, SpawnErrorKind,
    SpawnRequest, WhenExists, WriteOptions,
};
use jush_provider_common::credentials::{AccountMachineRef, LoginPlace};
use jush_provider_subscription_cli::{
    AccountMachine, AccountWork, Cli, CliReleases, CliSite, CliStart, CliStarter, CliSystem, CliWork,
    ConfigDir, IdleProcesses, MachineTarget, Placed, Placement, ReleaseError, SESSIONS_OF, StartError, StartStage,
    StartSteps, Tail, WorkLease, close_process,
};
use jush_web_api_protocol::ids::{ConversationId, DeviceId, ProviderId, ProxyId, UserId};
use jush_web_api_protocol::settings::SubscriptionMachines;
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

use crate::services::Services;
use crate::shard::{Shard, Shards};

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

/// The machine the CLI `cli` is wanted on: its device, a handle to it, its
/// home, and the context the package's operations run under.
#[derive(Clone)]
struct CliTarget {
    cli: &'static Cli,
    device: DeviceId,
    remote: RemoteDevice,
    home: String,
    context: CommandContext,
}

impl CliTarget {
    /// What the backend keeps the target's versions by.
    fn key(&self) -> VersionsKey {
        (self.device.clone(), self.cli.name)
    }
}

/// The machine an account's processes run on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MachineOf {
    /// The Subscriptions machine, which the master's shard holds.
    Shared,
    /// A machine of the account's own, which its owner's shard holds.
    Own { owner: UserId, device: DeviceId },
}

/// The machines subscription accounts run on, as every shard reaches them:
/// the Subscriptions machine through the master's shard, and a machine of an
/// account's own through its owner's (`crates/backend-cloud/src/lib.rs`). It
/// serves a sign-in and a usage probe from any thread.
#[derive(Clone)]
pub struct SubscriptionsMachine {
    shards: Shards,
    control: ControlService,
    /// The master, read once: an instance's master never changes.
    master: Arc<tokio::sync::OnceCell<UserId>>,
    /// The Subscriptions machine's idle processes, of every user's runtimes.
    idle: Arc<IdleProcesses>,
    /// The idle processes of each machine of an account's own, by its device.
    own_idle: Arc<Mutex<HashMap<DeviceId, Arc<IdleProcesses>>>>,
    /// The machines sign-ins made, each held until an account names it.
    signing_in: Arc<Mutex<HashSet<DeviceId>>>,
}

/// Locks state the machines share across threads; a section only reads or
/// replaces entries.
fn locked<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl SubscriptionsMachine {
    pub fn new(shards: Shards, control: ControlService) -> Self {
        Self {
            shards,
            control,
            master: Arc::default(),
            idle: Arc::default(),
            own_idle: Arc::default(),
            signing_in: Arc::default(),
        }
    }

    /// The idle processes of `machine`, of every runtime whose processes
    /// start there.
    fn idle_of(&self, machine: &MachineOf) -> Arc<IdleProcesses> {
        match machine {
            MachineOf::Shared => self.idle.clone(),
            MachineOf::Own { device, .. } => locked(&self.own_idle)
                .entry(device.clone())
                .or_default()
                .clone(),
        }
    }

    /// The idle processes of every machine.
    fn every_idle(&self) -> Vec<Arc<IdleProcesses>> {
        let own = locked(&self.own_idle);
        std::iter::once(self.idle.clone())
            .chain(own.values().cloned())
            .collect()
    }

    /// Where the account `account` of `entry` runs its processes; none for
    /// an account that no longer exists.
    async fn place(&self, entry: &ProviderId, account: &str) -> Result<Option<MachineOf>, StartError> {
        let id = CredentialId::try_from(account.to_owned()).map_err(|error| StartError(error.to_string()))?;
        let place = self
            .control
            .account_place(entry.clone(), id)
            .await
            .map_err(|error| StartError(format!("The account's machine could not be read: {error}")))?;
        Ok(place.map(|(owner, device)| match device {
            Some(device) => MachineOf::Own { owner, device },
            None => MachineOf::Shared,
        }))
    }

    /// Where the account `account` of `entry` runs its processes; an
    /// account that no longer exists runs none.
    async fn place_of(&self, entry: &ProviderId, account: &str) -> Result<MachineOf, StartError> {
        self.place(entry, account)
            .await?
            .ok_or_else(|| StartError("The account was removed".into()))
    }

    /// The machine a sign-in at `place` runs on: the Subscriptions machine
    /// when the server shares it and the sign-in names no proxy, else a new
    /// machine of the account's own, with the hold that keeps it until the
    /// account names it.
    async fn sign_in_machine(
        &self,
        place: LoginPlace,
    ) -> Result<(MachineOf, Option<AccountMachineRef>), StartError> {
        let machines = self
            .control
            .subscription_machines()
            .await
            .map_err(|error| StartError(format!("The server's settings could not be read: {error}")))?;
        if machines == SubscriptionMachines::Shared && place.proxy.is_none() {
            return Ok((MachineOf::Shared, None));
        }
        let invalid = |error: String| StartError(error);
        let owner = UserId::try_from(place.owner).map_err(|error| invalid(error.to_string()))?;
        let proxy = place
            .proxy
            .map(ProxyId::try_from)
            .transpose()
            .map_err(|error| invalid(error.to_string()))?;
        let device = DeviceId::try_from(uuid::Uuid::new_v4().to_string()).expect("a UUID is not empty");
        // The machine is held before its record exists, so no removal of
        // the machines nobody names takes it meanwhile.
        locked(&self.signing_in).insert(device.clone());
        let hold = Arc::new(SignInHold {
            machines: self.clone(),
            owner: owner.clone(),
            device: device.clone(),
        });
        self.control
            .create_account_machine(device.clone(), owner.clone(), proxy)
            .await
            .map_err(|error| StartError(format!("The account's machine could not be made: {error}")))?;
        tracing::info!(event = "account_machine.created", device_id = %device, user = %owner, "a sign-in made a machine of the account's own");
        let machine = AccountMachineRef {
            id: device.as_str().to_owned(),
            hold: Some(hold),
        };
        Ok((MachineOf::Own { owner, device }, Some(machine)))
    }

    /// Whether a sign-in holds the machine `device`.
    fn signing_in(&self, device: &DeviceId) -> bool {
        locked(&self.signing_in).contains(device)
    }

    /// Forgets what is kept of the removed machine `device`.
    fn forget_machine(&self, device: &DeviceId) {
        locked(&self.own_idle).remove(device);
    }

    /// Removes `owner`'s machines of accounts' own that no account names and
    /// no sign-in holds, as a task of the owner's shard; nobody waits for it.
    pub fn sweep(&self, owner: UserId) {
        // Outside a runtime, as when the backend's last task ended, nothing
        // is removed; the next start removes it.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let shards = self.shards.clone();
        runtime.spawn(async move {
            // A shard that is closing removes nothing; the next start does.
            let _ = shards
                .of(&owner)
                .call(|shard, _| async move { shard.sweep_account_machines().await })
                .await;
        });
    }

    /// Sweeps the machines of every user who has one that no account names,
    /// as the backend starts.
    pub async fn sweep_every_owner(&self) {
        match self.control.owners_of_unnamed_account_machines().await {
            Ok(owners) => {
                for owner in owners {
                    self.sweep(owner);
                }
            }
            Err(error) => {
                tracing::warn!(event = "account_machine.sweep_failed", %error, "the account machines nobody names could not be read");
            }
        }
    }

    async fn master(&self) -> Result<UserId, StartError> {
        self.master
            .get_or_try_init(|| async {
                self.control
                    .master()
                    .await
                    .map_err(|error| StartError(format!("The instance's master could not be read: {error}")))?
                    .ok_or_else(|| StartError("The instance has no master yet".into()))
            })
            .await
            .cloned()
    }

    /// Runs `work` on the shard that holds `machine`, and answers its result.
    /// Dropping the answer cancels the token `work` receives.
    async fn on_machine<F, Fut, T>(&self, machine: &MachineOf, work: F) -> Result<T, StartError>
    where
        F: FnOnce(Rc<Shard>, CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = T> + 'static,
        T: Send + 'static,
    {
        let holder = match machine {
            MachineOf::Shared => self.master().await?,
            MachineOf::Own { owner, .. } => owner.clone(),
        };
        self.shards
            .of(&holder)
            .call(work)
            .await
            .map_err(|error| StartError(error.to_string()))
    }
}

/// A sign-in's hold of the machine it made, which keeps the machine from
/// being removed as one no account names. Dropping its last copy lets the
/// machine go unless an account names it by then.
struct SignInHold {
    machines: SubscriptionsMachine,
    owner: UserId,
    device: DeviceId,
}

impl Drop for SignInHold {
    fn drop(&mut self) {
        locked(&self.machines.signing_in).remove(&self.device);
        self.machines.sweep(self.owner.clone());
    }
}

/// Where the Subscriptions machine is once the master's shard has started,
/// which every shard and every CLI's family read; empty before then,
/// and in a backend without shards. Its clones share it.
#[derive(Clone, Default)]
pub struct MachineSlot(Arc<std::sync::OnceLock<SubscriptionsMachine>>);

impl MachineSlot {
    /// Puts `machine` there, once: a second is refused and the first kept,
    /// which the answer says.
    pub(crate) fn set(&self, machine: SubscriptionsMachine) -> bool {
        self.0.set(machine).is_ok()
    }

    /// The machine; none before the master's shard has started.
    pub fn get(&self) -> Option<SubscriptionsMachine> {
        self.0.get().cloned()
    }

    /// The machine as account work reaches it, which a CLI's family gives
    /// its providers; none before the master's shard has started.
    pub fn account_machine(&self) -> Option<Arc<dyn AccountMachine>> {
        self.get().map(|machine| Arc::new(machine) as Arc<dyn AccountMachine>)
    }
}

impl AccountMachine for SubscriptionsMachine {
    fn run(
        &self,
        cli: &'static Cli,
        entry: String,
        target: MachineTarget,
        work: AccountWork,
    ) -> BoxFuture<'static, Result<(), StartError>> {
        let machines = self.clone();
        Box::pin(async move {
            let entry = ProviderId::try_from(entry).map_err(|error| StartError(error.to_string()))?;
            let (machine, sign_in, routine) = match target {
                MachineTarget::Account(account) => (machines.place_of(&entry, &account).await?, None, false),
                MachineTarget::Routine(account) => (machines.place_of(&entry, &account).await?, None, true),
                MachineTarget::SignIn(place) => {
                    let (machine, sign_in) = machines.sign_in_machine(place).await?;
                    (machine, sign_in, false)
                }
            };
            let on = machine.clone();
            machines
                .on_machine(&machine, move |shard, abandoned| async move {
                    let control = &shard.services().control;
                    let context = match provider_context(control, shard.user(), &entry).await {
                        Ok(context) => context,
                        Err(error) => {
                            tracing::warn!(event = "subscription_cli.command_context_missing", account = %entry, cli = cli.name, %error, "account work of a CLI found no command context");
                            return;
                        }
                    };
                    let placement =
                        MachinePlacement::placement(Rc::downgrade(&shard), context, cli, entry, on, sign_in, routine);
                    work(placement, abandoned).await;
                })
                .await
        })
    }

    fn remove_account(&self, entry: String, account: String) -> BoxFuture<'static, Result<(), StartError>> {
        let machines = self.clone();
        Box::pin(async move {
            let entry = ProviderId::try_from(entry).map_err(|error| StartError(error.to_string()))?;
            // An account on a machine of its own stops its processes now, and
            // its machine goes with its storage once no account names it.
            if let Some(MachineOf::Own { owner, device }) = machines.place(&entry, &account).await? {
                let machine = MachineOf::Own { owner, device: device.clone() };
                return machines
                    .on_machine(&machine, move |shard, _| async move {
                        let gates = shard.subscription_cli().gates.clone();
                        gates.retire(&device, &account).await;
                    })
                    .await;
            }
            let account = CredentialId::try_from(account).map_err(|error| StartError(error.to_string()))?;
            let control = machines.control.clone();
            let named_elsewhere = |control: ControlService, account: CredentialId, entry: ProviderId| async move {
                control
                    .credential_named_elsewhere(account, entry)
                    .await
                    .map_err(|error| StartError(format!("The account's records could not be read: {error}")))
            };
            // A directory another entry's account still names stays, and so
            // do that account's processes: no machine is woken and no gate
            // taken for it.
            if named_elsewhere(control.clone(), account.clone(), entry.clone()).await? {
                tracing::info!(event = "subscription_cli_account.directory_kept", account = %account, reason = "named_elsewhere", "a removed account's directory stays for another entry's account of the same id");
                return Ok(());
            }
            machines
                .on_machine(&MachineOf::Shared, move |shard, _| async move {
                    let access = shard
                        .cloud_shard()
                        .subscriptions_access()
                        .await
                        .map_err(|error| StartError(error.to_string()))?;
                    let gates = shard.subscription_cli().gates.clone();
                    // Read again under the account's gate, so that no other
                    // entry's sign-in of the same account adopts the
                    // directory between the reading and the deletion.
                    let again = named_elsewhere(control, account.clone(), entry);
                    gates.remove(&access, account.as_str(), again).await
                })
                .await?
        })
    }

    fn takes_routine_work(&self, entry: String, account: String) -> BoxFuture<'static, Result<bool, StartError>> {
        let machines = self.clone();
        Box::pin(async move {
            let entry = ProviderId::try_from(entry).map_err(|error| StartError(error.to_string()))?;
            let machine = machines.place_of(&entry, &account).await?;
            let MachineOf::Own { device, .. } = &machine else {
                return Ok(true);
            };
            let device = device.clone();
            machines
                .on_machine(&machine, move |shard, _| async move {
                    shard.cloud_shard().account_machine_runs(&device)
                })
                .await
        })
    }
}

/// The placement of a provider's process for a user's conversation or
/// entry: every start reads where its account runs and crosses once to the
/// shard that holds that machine, which starts the process there and relays
/// it back as `Send` pipe ends.
pub(crate) struct CrossPlacement {
    shard: Weak<Shard>,
    work: ProcessWork,
    cli: &'static Cli,
    machines: SubscriptionsMachine,
    entry: ProviderId,
    /// The machine of the account the last start was for, which the work's
    /// lease and the idle processes are of.
    machine: RefCell<MachineOf>,
}

impl CrossPlacement {
    /// A session's runtime of `entry`'s provider for `account`, whose CLI
    /// processes of `work` start through the placement: a provider of its own,
    /// which its family builds the runtime of
    /// (`ProviderRegistry::process_runtime`).
    pub async fn runtime(
        shard: Weak<Shard>,
        registry: &ProviderRegistry,
        entry: &ProviderEntry,
        account: Option<&CredentialId>,
        work: ProcessWork,
    ) -> Result<Box<dyn ProviderRuntime>, String> {
        let cli = registry
            .cli(entry)
            .ok_or_else(|| format!("The provider family {} runs no process Jush places", entry.family))?;
        // A shard that is gone starts nothing.
        let machines = shard.upgrade().and_then(|shard| shard.subscriptions_machine());
        let placement: Rc<dyn Placement> = match machines {
            Some(machines) => {
                // A provider built without an account starts its processes
                // on the Subscriptions machine.
                let machine = match account {
                    Some(account) => machines
                        .place_of(&entry.id, account.as_str())
                        .await
                        .map_err(|error| error.0)?,
                    None => MachineOf::Shared,
                };
                Rc::new(Self {
                    shard,
                    work,
                    cli,
                    machines,
                    entry: entry.id.clone(),
                    machine: RefCell::new(machine),
                })
            }
            None => Rc::new(Unplaced),
        };
        registry
            .process_runtime(entry, account, placement)
            .await
            .map_err(|error| error.to_string())
    }

    /// The command context the package's operations run under for the work.
    async fn context(&self, shard: &Shard) -> Result<CommandContext, StartError> {
        let control = &shard.services().control;
        let context = match &self.work {
            ProcessWork::Conversation(id) => {
                command_context(control, shard.user(), id, CommandCaller::User {}).await
            }
            ProcessWork::Account(provider) => provider_context(control, shard.user(), provider).await,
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
            let shard = self
                .shard
                .upgrade()
                .ok_or_else(|| StartError("The backend is shutting down".into()))?;
            let context = self.context(&shard).await?;
            drop(shard);
            // Where the account runs is read at every start, so a process
            // never starts on a machine the account moved from.
            let machine = match &work {
                CliWork::Account { account, .. } => {
                    let machine = self.machines.place_of(&self.entry, account).await?;
                    self.machine.replace(machine.clone());
                    machine
                }
                CliWork::Login => self.machine.borrow().clone(),
            };
            let (staged, mut reached) = mpsc::unbounded_channel();
            let cli = self.cli;
            let entry = self.entry.clone();
            let on = machine.clone();
            let started = self.machines.on_machine(&machine, move |shard, abandoned| async move {
                let placement = MachinePlacement::new(Rc::downgrade(&shard), context, cli, entry, on, None);
                let stages = move |stage| {
                    // A start nobody waits for reports to nobody.
                    let _ = staged.send(stage);
                };
                let placed = tokio::select! {
                    placed = placement.place(work, start, &stages) => placed,
                    () = abandoned.cancelled() => return Err(StartError("The start was given up".into())),
                };
                placed.map(|(placed, hold)| relay(&shard, placed, hold))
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
        let machines = self.machines.clone();
        let machine = self.machine.borrow().clone();
        if let Some(shard) = self.shard.upgrade() {
            shard.tasks().spawn_local(async move {
                let on = machine.clone();
                let held = machines
                    .on_machine(&machine, move |shard, _| async move {
                        let lease = MachinePlacement::lease(&shard, &on, false);
                        // The lease is held until the user's side lets go.
                        shard.tasks().spawn_local(async move {
                            let _lease = lease;
                            let _ = released.await;
                        });
                    })
                    .await;
                if let Err(error) = held {
                    tracing::warn!(event = "subscriptions_machine.hold_failed", step = "work", %error, "an account's machine was not held for work");
                }
            });
        }
        WorkLease::new(held)
    }

    fn idle(&self) -> Arc<IdleProcesses> {
        self.machines.idle_of(&self.machine.borrow())
    }
}

/// The placement of a shard that has no Subscriptions machine to reach, as in
/// a backend that has no shards: every start fails.
struct Unplaced;

impl Placement for Unplaced {
    fn start<'a>(
        &'a self,
        _: CliWork,
        _: CliStarter,
        _: &'a dyn Fn(StartStage),
    ) -> LocalBoxFuture<'a, Result<Placed, StartError>> {
        Box::pin(async { Err(StartError("The Subscriptions machine is not available".into())) })
    }

    fn work(&self) -> WorkLease {
        WorkLease::new(())
    }

    fn idle(&self) -> Arc<IdleProcesses> {
        // Nothing starts, so nothing is idle.
        Arc::default()
    }
}

/// A process the master's shard started and relays: its standard streams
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
                    ProcessEnd::Lost("the Subscriptions machine's relay of the process ended".into())
                })
            }
            .boxed_local(),
        }
    }
}

/// The user's side of a relayed process's control; dropping it closes the
/// process on the machine, SIGTERM first.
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

/// Starts relaying `placed`, a process the master's shard started, holding its
/// account's gate (`hold`), as a task of that shard.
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
fn relay(shard: &Shard, placed: Placed, hold: Option<AccountHold>) -> Relayed {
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
    shard.tasks().spawn_local(async move {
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

/// The accounts whose processes run on the Subscriptions machine, of every CLI,
/// each with its gate, which the master's shard keeps.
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
/// An account's gate is of the machine its directory is on.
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
    fn gate(&self, machine: &DeviceId, account: &str) -> Rc<AccountGate> {
        self.0
            .borrow_mut()
            .entry((machine.clone(), account.to_owned()))
            .or_default()
            .clone()
    }

    /// Whether `account` on `machine` has a gate: the shard started a
    /// process of it or changed it since the backend started.
    fn has(&self, machine: &DeviceId, account: &str) -> bool {
        self.0.borrow().contains_key(&(machine.clone(), account.to_owned()))
    }

    /// A gate made only for cleanup must let the next connection retry a
    /// failed deletion. A start or adoption waiting for it holds a copy.
    fn forget_cleanup_gate(&self, machine: &DeviceId, account: &str) {
        let key = (machine.clone(), account.to_owned());
        let mut gates = self.0.borrow_mut();
        if gates.get(&key).is_some_and(|gate| Rc::strong_count(gate) == 1) {
            gates.remove(&key);
        }
    }

    /// Drops the gates of the removed machine `machine`.
    fn forget_machine(&self, machine: &DeviceId) {
        self.0.borrow_mut().retain(|(of, _), _| of != machine);
    }

    /// Holds `account`'s gate on `machine` for a process, once no change of
    /// it is under way or waiting; a start that waited for the account's
    /// removal fails.
    async fn hold(&self, machine: &DeviceId, account: &str) -> Result<AccountHold, StartError> {
        let gate = self.gate(machine, account);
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
        machine: &DeviceId,
        account: &str,
    ) -> (Rc<AccountGate>, tokio::sync::OwnedRwLockWriteGuard<()>) {
        let gate = self.gate(machine, account);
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
    /// machine `access` reaches, once no process of it runs or starts;
    /// the starts that waited then fail. A deletion that fails leaves the
    /// account as it was.
    async fn remove(
        &self,
        access: &MachineAccess,
        account: &str,
        named_elsewhere: impl Future<Output = Result<bool, StartError>>,
    ) -> Result<(), StartError> {
        let directory = account_dir(&format!("{}/accounts", access.home), account)?;
        let (gate, _whole) = self.whole(&access.device.id, account).await;
        if named_elsewhere.await? {
            tracing::info!(event = "subscription_cli_account.directory_kept", account, reason = "named_elsewhere", "a removed account's directory stays for another entry's account of the same id");
            return Ok(());
        }
        let options = RmOptions {
            recursive: true,
            force: true,
        };
        let sessions = format!("{}/{account}", sessions_root(&access.home));
        for directory in [&sessions, &directory] {
            access.remote.fs().rm(directory, options).await.map_err(|error| {
                StartError(format!("The account's directory could not be deleted on the Subscriptions machine: {error}"))
            })?;
        }
        gate.removed.set(true);
        Ok(())
    }

    /// Stops the processes of the removed account `account` on its own
    /// machine `machine`, which goes whole once no account names it; the
    /// starts that waited then fail.
    async fn retire(&self, machine: &DeviceId, account: &str) {
        let (gate, _whole) = self.whole(machine, account).await;
        gate.removed.set(true);
    }
}

/// An account's machine as the shard that holds it starts a process on it, for
/// a user's start that crossed there or for a sign-in or a usage probe that
/// runs there.
///
/// Each start:
///
/// 1. Wakes or admits the machine through its machine access.
/// 2. Makes sure the machine has the CLI.
/// 3. Makes the account's directory (handing an earlier release's sign-in over
///    into it once) and the process's own directory under it, or a sign-in's
///    new directory.
/// 4. Writes the start's files and starts the process.
///
/// It holds the machine's admission only until the process started; a process
/// that is retained holds none afterwards.
pub(crate) struct MachinePlacement {
    shard: Weak<Shard>,
    /// The context the package's operations run under.
    context: CommandContext,
    /// The CLI whose processes it starts.
    cli: &'static Cli,
    /// The entry whose accounts' processes it starts.
    entry: ProviderId,
    /// The machine it starts them on, which the shard holds.
    machine: MachineOf,
    /// The machine of the account's own a sign-in made, with its hold.
    sign_in: Option<AccountMachineRef>,
    /// Routine work, which a machine of the account's own takes only while
    /// it runs.
    routine: bool,
}

impl MachinePlacement {
    pub(crate) fn new(
        shard: Weak<Shard>,
        context: CommandContext,
        cli: &'static Cli,
        entry: ProviderId,
        machine: MachineOf,
        sign_in: Option<AccountMachineRef>,
    ) -> Self {
        Self {
            shard,
            context,
            cli,
            entry,
            machine,
            sign_in,
            routine: false,
        }
    }

    pub(crate) fn placement(
        shard: Weak<Shard>,
        context: CommandContext,
        cli: &'static Cli,
        entry: ProviderId,
        machine: MachineOf,
        sign_in: Option<AccountMachineRef>,
        routine: bool,
    ) -> Rc<dyn Placement> {
        Rc::new(Self {
            routine,
            ..Self::new(shard, context, cli, entry, machine, sign_in)
        })
    }

    /// `machine`, admitted by the shard that holds it and woken when it is
    /// stopped; for `routine` work, a machine of the account's own only while
    /// it runs, checked and held in one step, so that no stop between them
    /// lets the work start it again.
    async fn access(shard: &Shard, machine: &MachineOf, routine: bool) -> Result<MachineAccess, StartError> {
        let admitted = match machine {
            MachineOf::Shared => shard.cloud_shard().subscriptions_access().await,
            MachineOf::Own { device, .. } if routine => {
                return shard
                    .cloud_shard()
                    .running_account_access(device)
                    .ok_or_else(|| StartError("The account's machine is stopped".into()));
            }
            MachineOf::Own { device, .. } => shard.cloud_shard().account_access(device).await,
        };
        admitted.map_err(|error| match (machine, error) {
            // A full capacity stops no other account's machine.
            (MachineOf::Own { .. }, CloudError::Capacity) => StartError(
                "The server runs as many account machines as it may at once. Try again when one stops.".into(),
            ),
            (_, error) => StartError(error.to_string()),
        })
    }

    /// A hold of `machine` for work starting now, which wakes it when it is
    /// stopped unless the work is `routine`, taken on the shard that holds it.
    fn lease(shard: &Rc<Shard>, machine: &MachineOf, routine: bool) -> WorkLease {
        let (held, mut released) = oneshot::channel::<()>();
        let holder = shard.clone();
        let machine = machine.clone();
        shard.tasks().spawn_local(async move {
            let admitted = tokio::select! {
                admitted = Self::access(&holder, &machine, routine) => admitted,
                _ = &mut released => return,
            };
            match admitted {
                // The admission keeps the machine running until the work
                // lets go.
                Ok(_access) => {
                    let _ = released.await;
                }
                Err(error) => {
                    tracing::warn!(event = "subscriptions_machine.hold_failed", step = "access", %error, "an account's machine could not be held for work")
                }
            }
        });
        WorkLease::new(held)
    }
}

impl MachinePlacement {
    /// Starts a process for `work` on the machine, as [`Placement::start`]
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
            let shard = self
                .shard
                .upgrade()
                .ok_or_else(|| StartError("The backend is shutting down".into()))?;
            stages(StartStage::Machine);
            let cli = self.cli.name;
            // Each step's time, which the run's span carries.
            let mut steps = StartSteps::default();
            let mut step = Instant::now();
            let mut lap = |into: &mut Duration| {
                let now = Instant::now();
                *into = now - step;
                step = now;
            };
            let access = Self::access(&shard, &self.machine, self.routine).await?;
            lap(&mut steps.admit);
            let executable = shard
                .cli_executable_at(&access, &self.context, self.cli, stages)
                .await
                .map_err(StartError)?;
            lap(&mut steps.executable);
            stages(StartStage::Process);
            let fs = access.remote.fs();
            let made = |what: &str, error: DeviceError| {
                StartError(format!("{cli}'s {what} could not be made on its machine: {error}"))
            };
            let run_dir = format!("{}/run", access.home);
            fs.mkdir(&run_dir, MkdirOptions { recursive: true })
                .await
                .map_err(|error| made("run directory", error))?;
            let accounts = format!("{}/accounts", access.home);
            fs.mkdir(&accounts, MkdirOptions { recursive: true })
                .await
                .map_err(|error| made("directory of accounts", error))?;
            // Dropping the directory's handle before the process started,
            // as when the start is given up, removes what it made.
            let mut sessions_dir = None;
            let (config_dir, process_dir, mut dir, hold) = match work {
                CliWork::Account { account, handover } => {
                    let account_dir = account_dir(&accounts, &account)?;
                    sessions_dir = Some(format!("{}/{account}", sessions_root(&access.home)));
                    // A change of the account under way or waiting goes
                    // first; this start then finds its directory as the
                    // change left it.
                    let gates = shard.subscription_cli().gates.clone();
                    let hold = gates.hold(&access.device.id, &account).await?;
                    // A sign-in may have moved the account to another machine
                    // while this start waited: it fails rather than run the
                    // account where it no longer is.
                    let machines = shard
                        .subscriptions_machine()
                        .ok_or_else(|| StartError("The backend is shutting down".into()))?;
                    if machines.place(&self.entry, &account).await? != Some(self.machine.clone()) {
                        return Err(StartError("The account moved to another machine. Try again.".into()));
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
                    let path = format!("{account_dir}/{}/{name}", self.cli.process_parent);
                    fs.mkdir(&path, MkdirOptions { recursive: true })
                        .await
                        .map_err(|error| made("process's directory", error))?;
                    let dir = MachineDir::new(
                        &self.shard,
                        &access.remote,
                        &access.device.id,
                        self.context.clone(),
                        path,
                        None,
                    );
                    (account_dir, name, dir, Some(hold))
                }
                CliWork::Login => {
                    let path = format!("{accounts}/.login-{}", uuid::Uuid::new_v4().simple());
                    fs.mkdir(&path, MkdirOptions { recursive: false })
                        .await
                        .map_err(|error| made("sign-in's directory", error))?;
                    fs.chmod(&path, 0o700)
                        .await
                        .map_err(|error| made("sign-in's directory", error))?;
                    let dir = MachineDir::new(
                        &self.shard,
                        &access.remote,
                        &access.device.id,
                        self.context.clone(),
                        path.clone(),
                        Some(accounts),
                    );
                    (path, "jush".to_owned(), dir, None)
                }
            };
            lap(&mut steps.directories);
            let system = shard.cli_system(&access, &run_dir).await.map_err(|error| {
                StartError(format!(
                    "{cli}'s machine could not be asked what it tells {cli} of itself: {error}"
                ))
            })?;
            lap(&mut steps.system);
            // The machine's idle processes close as its memory runs short.
            if let (Some(machines), Some(link)) = (shard.subscriptions_machine(), shard.devices().link(&access.device.id)) {
                shard.follow_memory(&access.device.id, &link, machines.idle_of(&self.machine));
            }
            let site = CliSite {
                executable,
                run_dir,
                config_dir,
                process_dir,
                system,
            };
            // The session's bytes are made here, for the machine's system,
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
                let kept_dir = format!("{sessions}/{name}");
                fs.mkdir(&kept_dir, MkdirOptions { recursive: true })
                    .await
                    .map_err(|error| made("directory of sessions", error))?;
                links.push((link, kept_dir));
            }
            steps.file_bytes = files.iter().map(|(_, bytes)| bytes.len() as u64).sum();
            dir.write(files).await.map_err(|error| {
                StartError(format!(
                    "{cli}'s files could not be written on its machine: {error}"
                ))
            })?;
            dir.link(links).await.map_err(|error| {
                StartError(format!(
                    "{cli}'s links could not be made on its machine: {error}"
                ))
            })?;
            lap(&mut steps.files);
            let started = |error: DeviceError| {
                StartError(format!("{cli} could not be started on its machine: {error}"))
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
            // kept of the machine's versions.
            let kept_by = self.shard.clone();
            let device = access.device.id.clone();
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
                    // A shard that is gone keeps nothing to drop.
                    if let (true, Some(shard)) = (gone, kept_by.upgrade()) {
                        shard.subscription_cli().forget_versions(&device);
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

impl Placement for MachinePlacement {
    /// An account's process, a usage probe's, is relayed by a task of the
    /// shard, which owns its control and closes it, SIGTERM first, when the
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
            let shard = self
                .shard
                .upgrade()
                .ok_or_else(|| StartError("The backend is shutting down".into()))?;
            Ok(relay(&shard, placed, Some(hold)).placed())
        })
    }

    fn work(&self) -> WorkLease {
        match self.shard.upgrade() {
            Some(shard) => Self::lease(&shard, &self.machine, self.routine),
            None => WorkLease::new(()),
        }
    }

    fn idle(&self) -> Arc<IdleProcesses> {
        // A sign-in or a probe is never kept, nor prepared ahead.
        Arc::default()
    }

    fn sign_in_machine(&self) -> Option<AccountMachineRef> {
        self.sign_in.clone()
    }
}

/// The directory of the account `account` among `accounts`: its id names
/// it, and an id that is not a plain name names none.
fn account_dir(accounts: &str, account: &str) -> Result<String, StartError> {
    let plain = !account.is_empty()
        && !account.starts_with('.')
        && account
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'));
    if !plain {
        return Err(StartError(format!("The account id {account} names no directory")));
    }
    Ok(format!("{accounts}/{account}"))
}

/// The directory, in the home `home`, that holds each account's kept
/// sessions by the account's id: what the starts of its processes keep
/// (`CliStart::kept`), with the sessions each conversation made
/// ([`SESSIONS_OF`]).
fn sessions_root(home: &str) -> String {
    format!("{home}/sessions")
}

/// Writes the sign-in an earlier release kept, as the CLI's `files`, into the
/// account's directory `dir`, private to the machine's user, unless the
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

/// What a process made of its own on an account's machine: an account's
/// process, its directory under the account's, removed once the process
/// ended; a sign-in, its new directory, removed the same way unless it
/// becomes an account's.
struct MachineDir {
    shard: Weak<Shard>,
    device: RemoteDevice,
    /// The machine's device, whose account gates a sign-in's adoption takes.
    machine: DeviceId,
    context: CommandContext,
    path: String,
    /// For a sign-in, the directory of accounts its directory joins when
    /// it succeeds.
    accounts: Option<String>,
    /// The process's end; none until it started.
    exit: Option<Shared<LocalBoxFuture<'static, ProcessEnd>>>,
    removed: bool,
}

impl MachineDir {
    fn new(
        shard: &Weak<Shard>,
        device: &RemoteDevice,
        machine: &DeviceId,
        context: CommandContext,
        path: String,
        accounts: Option<String>,
    ) -> Self {
        Self {
            shard: shard.clone(),
            device: device.clone(),
            machine: machine.clone(),
            context,
            path,
            accounts,
            exit: None,
            removed: false,
        }
    }

    /// Writes `files` into the directory, each at its path there.
    async fn write(&self, files: Vec<(String, Bytes)>) -> Result<(), DeviceError> {
        let fs = self.device.fs();
        let paths = self.device.identity().paths;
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
        let fs = self.device.fs();
        let paths = self.device.identity().paths;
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
        let device = self.device.clone();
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

impl ConfigDir for MachineDir {
    fn read<'a>(&'a self, name: &'a str) -> LocalBoxFuture<'a, Result<Bytes, DeviceError>> {
        Box::pin(async move { self.device.fs().read_file(&format!("{}/{name}", self.path)).await })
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
                .device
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
                ProcessEnd::Lost(reason) => Err(format!("The machine went away: {reason}")),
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
            let shard = self
                .shard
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
                shard.services(),
                &self.device,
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
            let target = account_dir(&accounts, account)
                .map_err(|error| DeviceError::new(DeviceErrorKind::Protocol, error.0))?;
            if let Some(exit) = self.exit.take() {
                exit.await;
            }
            let shutting_down = || DeviceError::new(DeviceErrorKind::Unavailable, "the backend is shutting down");
            let gates = match self.shard.upgrade() {
                Some(shard) => shard.subscription_cli().gates.clone(),
                None => return Err(shutting_down()),
            };
            // Waiting here for the account's processes gives up with the
            // adoption, and the sign-in's directory then goes.
            let (gate, whole) = gates.whole(&self.machine, account).await;
            let Some(shard) = self.shard.upgrade() else {
                return Err(shutting_down());
            };
            // From here the change runs to its end as a task of the shard,
            // even when the adoption is dropped: one cut between its steps
            // would leave the account without its directory.
            self.removed = true;
            let device = self.device.clone();
            let path = self.path.clone();
            let (done, changed) = oneshot::channel();
            shard.tasks().spawn_local(async move {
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

impl Drop for MachineDir {
    /// A directory nobody removed or adopted goes once its process ended,
    /// as a task of the shard, which shutdown waits for.
    fn drop(&mut self) {
        if self.removed {
            return;
        }
        let removal = self.removal();
        if let Some(shard) = self.shard.upgrade() {
            shard.tasks().spawn_local(removal);
        }
    }
}

/// The CLI work of one user's shard.
///
/// It keeps:
///
/// - the versions of each CLI each machine has;
/// - the versions being installed beside the one in use, of each CLI on each
///   machine;
/// - what it keeps of the accounts' machines it holds: each run directory's
///   real path there, the runner connection whose memory reports it hands to
///   the machine's idle processes, and the gates of the accounts whose
///   processes it starts.
#[derive(Default)]
pub(crate) struct SubscriptionCli {
    versions: RefCell<HashMap<VersionsKey, KeptVersions>>,
    upgrading: RefCell<HashSet<(DeviceId, &'static str, String)>>,
    /// The accounts whose processes the shard starts, each with its gate.
    gates: Rc<AccountGates>,
    /// Each machine's run directory with its links resolved, and the runner
    /// connection it was resolved over: a new connection resolves it again.
    run_dir: RefCell<HashMap<DeviceId, (WeakLink, String)>>,
    /// Each machine's runner connection whose memory reports reach the
    /// machine's idle processes: a new connection is followed anew.
    memory_followed: RefCell<HashMap<DeviceId, WeakLink>>,
    /// One removal of the machines nobody names at a time.
    sweeping: jush_shared_gates::SerialGate,
}

/// The versions a machine has of a CLI, newest install first, as one answer
/// that every start waiting for it shares.
type Versions = Shared<LocalBoxFuture<'static, Result<Vec<Installed>, CliError>>>;

/// A machine and a CLI, by its name, whose versions the backend keeps.
type VersionsKey = (DeviceId, &'static str);

/// What the backend keeps of the versions of a CLI a machine has, of which the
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

/// A start waiting for an ask of a machine's versions. The last one to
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
            // Dropping the ask cancels its call to the machine.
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

    /// Forgets what is kept of the removed machine `device`.
    fn forget_machine(&self, device: &DeviceId) {
        self.forget_versions(device);
        self.run_dir.borrow_mut().remove(device);
        self.memory_followed.borrow_mut().remove(device);
        self.gates.forget_machine(device);
    }
}

impl Shard {
    /// Hands each memory report of `link`, the runner connection of the
    /// machine `device`, to the machine's `idle` processes until the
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

    /// What the machine `access` holds tells a process in `run_dir` of itself, as
    /// a CLI reads it to describe its environment.
    ///
    /// It gives the kernel its runner reported in its hello, and the directory
    /// with its links resolved, once per runner connection. No process starts
    /// for them.
    async fn cli_system(&self, access: &MachineAccess, run_dir: &str) -> Result<CliSystem, String> {
        let link = self
            .devices()
            .link(&access.device.id)
            .ok_or("the machine's runner is not connected")?;
        let kernel = link
            .kernel()
            .ok_or("the machine's runner reported no kernel")?
            .clone();
        let kept = self
            .subscription_cli()
            .run_dir
            .borrow()
            .get(&access.device.id)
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
                    .insert(access.device.id.clone(), (link.downgrade(), path.clone()));
                // A machine that connected anew is cleaned of what earlier
                // runs of the backend left.
                if access.device.machine == Some(ManagedMachine::Subscriptions) {
                    let cleaning = self.this().clean_shared_accounts(access.device.id.clone(), access.remote.clone(), access.home.clone());
                    self.tasks().spawn_local(cleaning);
                }
                let cleaning = self.this().clean_sessions(access.device.id.clone(), access.remote.clone(), access.home.clone());
                self.tasks().spawn_local(cleaning);
                path
            }
        };
        Ok(CliSystem {
            kernel: kernel.name,
            release: kernel.release,
            working_directory,
        })
    }

    /// The executable of `cli` on the machine `access` holds, installed first
    /// when the machine has none, which it reports to `stages`.
    async fn cli_executable_at(
        &self,
        access: &MachineAccess,
        context: &CommandContext,
        cli: &'static Cli,
        stages: &dyn Fn(StartStage),
    ) -> Result<String, String> {
        let target = CliTarget {
            cli,
            device: access.device.id.clone(),
            remote: access.remote.clone(),
            home: access.home.clone(),
            context: context.clone(),
        };
        self.cli_executable(&target, stages)
            .await
            .map_err(|error| error.to_string())
    }

    /// The executable to start on `target`: the wanted version when the
    /// machine has it, else the newest it has while the wanted one installs
    /// beside it.
    ///
    /// A machine with a version never waits for the release pointer: without a
    /// believed answer it starts its newest, and the pointer is read in the
    /// background for a later start. Only a machine with none waits for the read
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
                    // The install failed before the machine was asked to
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

    /// The versions `target`'s machine has, newest install first, as the backend
    /// keeps them for its runner connection.
    ///
    /// The versions are asked once on the connection, by whichever start comes
    /// first, while the others wait for the same answer. A failed ask, or one
    /// every start waiting for it gave up on, is kept by nobody, so the next
    /// start asks again. A machine whose runner is not connected is asked and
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
    /// an ask of the machine, which is kept from now on, with the count of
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
        // The ask holds the shard weakly: the shard keeps the ask.
        let shard = Rc::downgrade(&self.this());
        let asked = target.clone();
        let versions = async move {
            let Some(shard) = shard.upgrade() else {
                return Err(CliError {
                    cli: asked.cli.name,
                    version: None,
                    reason: "the backend is shutting down".into(),
                });
            };
            installed(shard.services(), &asked).await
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
    /// to ask the machine again.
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
    /// without waking the machine, and shutdown cancels it.
    fn upgrade_cli(&self, target: CliTarget, release: Release) {
        let upgrade = (target.device.clone(), target.cli.name, release.version.clone());
        if !self.subscription_cli().upgrading.borrow_mut().insert(upgrade.clone()) {
            return;
        }
        let shard = self.this();
        self.tasks().spawn_local(async move {
            let upgraded = tokio::select! {
                upgraded = shard.ensure_cli(&target, &release) => Some(upgraded),
                () = shard.closed() => None,
            };
            if let Some(Err(error)) = upgraded {
                tracing::warn!(event = "subscription_cli.update_failed", user = %shard.user(), device_id = %target.device, cli = target.cli.name, %error, "a CLI on an account's machine was not updated");
            }
            shard.subscription_cli().upgrading.borrow_mut().remove(&upgrade);
        });
    }

    /// Follows the vault's announcements of active-account changes until the
    /// shard closes (`crates/provider-claude-code/src/prepared.rs`).
    ///
    /// For each change, the processes prepared for the entry in the previous
    /// account's directory close, and the conversations on the entry that a page
    /// has open prepare again. `changes` was subscribed when the shard was made,
    /// so no change since is missed; a follower that fell behind treats every
    /// entry as changed, and closes every process prepared on the machine.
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
                    if let Some(machines) = self.subscriptions_machine() {
                        for idle in machines.every_idle() {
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
                    if let Some(machines) = self.subscriptions_machine() {
                        for idle in machines.every_idle() {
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

    /// Installs `cli` on the Subscriptions machine for account work of
    /// `entry`, as a task of the shard, and records the outcome for the
    /// settings page. Shutdown cancels it.
    pub(crate) fn install_cli(&self, entry: ProviderId, cli: &'static Cli) {
        let shard = self.this();
        self.tasks().spawn_local(async move {
            let installed = tokio::select! {
                installed = shard.install_cli_now(&entry, cli) => installed,
                () = shard.closed() => return,
            };
            let outcome = match installed {
                Ok(path) => CliInstall::Installed { path },
                Err(message) => CliInstall::Failed { message },
            };
            shard
                .services()
                .cli_installs
                .finish(shard.user(), &entry, outcome);
            shard.mark(Part::Providers);
        });
    }

    /// Installs `cli` where the entry's active account runs, the Subscriptions
    /// machine for an entry with none, on the shard that holds the machine.
    async fn install_cli_now(&self, entry: &ProviderId, cli: &'static Cli) -> Result<String, String> {
        let machines = self
            .subscriptions_machine()
            .ok_or("The Subscriptions machine is not available")?;
        let context = provider_context(&self.services().control, self.user(), entry)
            .await
            .map_err(|error| format!("The command context could not be read: {error}"))?;
        let active = self
            .services()
            .vault
            .entry(entry.clone())
            .await
            .map_err(|error| format!("The provider could not be read: {error}"))?
            .and_then(|stored| stored.active().map(|account| account.as_str().to_owned()));
        let machine = match active {
            Some(account) => machines.place_of(entry, &account).await.map_err(|error| error.0)?,
            None => MachineOf::Shared,
        };
        let user = self.user().clone();
        let entry = entry.clone();
        let on = machine.clone();
        machines
            .on_machine(&machine, move |shard, _| async move {
                let access = MachinePlacement::access(&shard, &on, false)
                    .await
                    .map_err(|error| error.0)?;
                let services = shard.services();
                let download = |stage| {
                    if let StartStage::Download(progress) = stage
                        && services.cli_installs.download(&user, &entry, progress)
                    {
                        services.sync.mark(&user, Part::Providers);
                    }
                };
                shard.cli_executable_at(&access, &context, cli, &download).await
            })
            .await
            .map_err(|error| error.0)?
    }

    /// Deletes the directories in `home` on the Subscriptions machine
    /// `machine`, the sign-in's and the sessions', of accounts that no longer run there: a removal that raced
    /// another entry's, or an account a sign-in moved to a machine of its
    /// own. An account the shard started or changed since the backend started
    /// keeps its directory, since one adopted a moment ago may not be recorded
    /// yet; the next start of the backend cleans it.
    async fn clean_shared_accounts(self: Rc<Self>, machine: DeviceId, remote: RemoteDevice, home: String) {
        let accounts = format!("{home}/accounts");
        let fs = remote.fs();
        let listed = match fs.read_dir(&accounts).await {
            Ok(listed) => listed,
            Err(error) => {
                tracing::warn!(event = "subscription_cli_accounts.clean_failed", device_id = %machine, %error, "the Subscriptions machine's account directories could not be listed");
                return;
            }
        };
        let recorded = match self.services().control.shared_account_ids().await {
            Ok(recorded) => recorded,
            Err(error) => {
                tracing::warn!(event = "subscription_cli_accounts.clean_failed", device_id = %machine, %error, "the accounts on the Subscriptions machine could not be read");
                return;
            }
        };
        let gates = self.subscription_cli().gates.clone();
        let options = RmOptions {
            recursive: true,
            force: true,
        };
        for listed in listed {
            let account = listed.name;
            if recorded.contains(&account) || gates.has(&machine, &account) {
                continue;
            }
            // A sign-in's directory, or a name no account has, is not an
            // account's.
            let Ok(directory) = account_dir(&accounts, &account) else {
                continue;
            };
            // Take the gate in the same step that found none. A sign-in
            // adopting this id must wait until the runner finishes deleting
            // the old directory before it puts the new one in its place.
            let (_, _whole) = gates.whole(&machine, &account).await;
            let sessions = format!("{}/{account}", sessions_root(&home));
            let deleted = async {
                fs.rm(&sessions, options).await?;
                fs.rm(&directory, options).await
            };
            match deleted.await {
                Ok(()) => tracing::info!(event = "subscription_cli_account.directory_cleaned", device_id = %machine, account, "an account directory no account names was deleted from the Subscriptions machine"),
                Err(error) => tracing::warn!(event = "subscription_cli_accounts.clean_failed", device_id = %machine, account, %error, "an account directory no account names was not deleted"),
            }
            gates.forget_cleanup_gate(&machine, &account);
        }
    }

    /// Deletes the kept sessions of deleted conversations on `machine`, whose
    /// home is `home`: a deletion wakes no machine, so they go when the
    /// machine next starts a process.
    ///
    /// The sessions a conversation made are the names in its directory
    /// ([`SESSIONS_OF`]), and what a CLI keeps of one is named by it: a file
    /// or a directory of that name, whatever its extension. A conversation of
    /// another server has no directory of its own, so its sessions go with
    /// the account.
    async fn clean_sessions(self: Rc<Self>, machine: DeviceId, remote: RemoteDevice, home: String) {
        let cleaned = async {
            let fs = remote.fs();
            let root = sessions_root(&home);
            if !fs.exists(&root).await? {
                return Ok(());
            }
            let options = RmOptions {
                recursive: true,
                force: true,
            };
            for account in fs.read_dir(&root).await? {
                let account = format!("{root}/{}", account.name);
                let of = format!("{account}/{SESSIONS_OF}");
                if !fs.exists(&of).await? {
                    continue;
                }
                let named = fs.read_dir(&of).await?.into_iter().filter_map(|of| ConversationId::try_from(of.name).ok());
                let gone = match self.services().control.absent_conversations(named.collect()).await {
                    Ok(gone) => gone,
                    Err(error) => {
                        tracing::warn!(event = "subscription_cli_sessions.clean_failed", device_id = %machine, %error, "the conversations of the kept sessions could not be read");
                        return Ok(());
                    }
                };
                for conversation in gone {
                    let made = format!("{of}/{conversation}");
                    let sessions: HashSet<String> = fs.read_dir(&made).await?.into_iter().map(|session| session.name).collect();
                    for kind in fs.read_dir(&account).await? {
                        if kind.name == SESSIONS_OF {
                            continue;
                        }
                        let kind = format!("{account}/{}", kind.name);
                        for kept in fs.read_dir(&kind).await? {
                            let session = kept.name.split_once('.').map_or(kept.name.as_str(), |(session, _)| session);
                            if sessions.contains(session) {
                                fs.rm(&format!("{kind}/{}", kept.name), options).await?;
                            }
                        }
                    }
                    // Last, so a deletion cut short is taken up again.
                    fs.rm(&made, options).await?;
                    tracing::info!(event = "subscription_cli_sessions.cleaned", device_id = %machine, conversation = %conversation, sessions = sessions.len(), "a deleted conversation's kept sessions were deleted");
                }
            }
            Ok::<_, DeviceError>(())
        };
        if let Err(error) = cleaned.await {
            tracing::warn!(event = "subscription_cli_sessions.clean_failed", device_id = %machine, %error, "the kept sessions of deleted conversations were not deleted");
        }
    }

    /// Removes the user's machines of accounts' own that no account names and
    /// no sign-in holds, with their storage; one removal at a time.
    pub(crate) async fn sweep_account_machines(&self) {
        let Some(machines) = self.subscriptions_machine() else {
            return;
        };
        let sweeping = self.subscription_cli().sweeping.clone();
        let _one = sweeping.acquire().await;
        let control = &self.services().control;
        let unnamed = match control.unnamed_account_machines(self.user().clone()).await {
            Ok(unnamed) => unnamed,
            Err(error) => {
                tracing::warn!(event = "account_machine.sweep_failed", user = %self.user(), %error, "the account machines nobody names could not be read");
                return;
            }
        };
        for device in unnamed {
            if machines.signing_in(&device) {
                continue;
            }
            // A sign-in lets its machine go only once its account is
            // recorded, so one that ended since the list was read shows here.
            match control.machine_named(device.clone()).await {
                Ok(false) => {}
                Ok(true) => continue,
                Err(error) => {
                    tracing::warn!(event = "account_machine.sweep_failed", device_id = %device, %error, "whether an account names the machine could not be read");
                    continue;
                }
            }
            match self.cloud_shard().remove_account_machine(&device).await {
                Ok(()) => {
                    machines.forget_machine(&device);
                    self.subscription_cli().forget_machine(&device);
                }
                Err(error) => {
                    tracing::warn!(event = "account_machine.remove_failed", device_id = %device, %error, "a machine no account names was not removed; the next sweep tries again");
                }
            }
        }
    }
}

/// Runs `installing` and reports to `stages` how far the download of `cli` on
/// the machine came, as its runner says in `downloads`.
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
async fn installed(services: &Services, target: &CliTarget) -> Result<Vec<Installed>, CliError> {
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
    services: &Services,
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
    services: &Services,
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
    services: &Services,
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
        .native
        .package(PACKAGE)
        .filter(|_| services.native.serves(PACKAGE, &served))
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
        resolver: services.native.resolver(&services.public_url),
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

/// Starts the install of `entry`'s CLI, `cli`, on the Subscriptions machine for
/// `user` unless one is under way. Nobody waits for it: the user's pages
/// learn of its start and its end with the providers' part.
pub async fn start_install(
    services: &Services,
    shards: &Shards,
    user: &UserId,
    entry: &ProviderId,
    cli: &'static Cli,
) {
    if !services.cli_installs.begin(user, entry) {
        return;
    }
    services.sync.mark(user, Part::Providers);
    let id = entry.clone();
    let queued = shards
        .of(user)
        .call(move |shard, _| async move { shard.install_cli(id, cli) })
        .await;
    if let Err(error) = queued {
        let failed = CliInstall::Failed {
            message: error.to_string(),
        };
        services.cli_installs.finish(user, entry, failed);
        services.sync.mark(user, Part::Providers);
    }
}
