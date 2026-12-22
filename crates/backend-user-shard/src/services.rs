//! The services every core is given (`crates/backend/src/lib.rs`).
//!
//! They span users, or are needed before the user is known. The edge and every
//! core share them, over the storage they are opened on.

use std::path::Path;
use std::sync::Arc;

use jush_backend_accounts::email_change::{AccountMail, CodeKey, EmailChanges};
use jush_backend_accounts::login_limiter::LoginLimiter;
use jush_backend_accounts::passwords::{HashError, PasswordHasher};
use jush_backend_accounts::push::{PublicPushTransport, PushKey, PushTransport, Pusher};
use jush_backend_accounts::sessions::WebSessions;
use jush_core_blobs::blobs::BlobStores;
use jush_backend_cloud::CloudServices;
use jush_core_store::StorageError;
use jush_backend_database::control::ControlService;
use jush_backend_database::core_stores::CoreStores;
use jush_backend_database::server_log::ServerLog;
use jush_web_api_protocol::ids::{DeviceId, ProxyId, UserId};
use jush_backend_database::schema::ControlSteps;
use jush_core_store::devices::{DeviceRecord, ReplaceDeviceRefusal};
use jush_core_store::tokens::TokenHash;
use jush_runner_protocol::wire::RunnerInfo;
use jush_core_providers::vault::entries::{SeededAccount, VaultReseal, VaultStores};
use jush_core_store::proxies::{ProxyRefusal, ProxyRow};
use jush_core_store::store::CoreStore;
use jush_web_api_protocol::ids::ProviderId;
use jush_web_api_protocol::settings::{InstanceMode, SubscriptionMachines};
use futures_util::future::BoxFuture;
use jush_core_store::seal::VaultKey;
use jush_core_devices::claims::{DeviceTokens, PendingClaims, Replaced};
use jush_backend_runners::native::NativeCatalog;
use jush_backend_runners::install::RunnerReleases;
use jush_backend_runners::prefetch::Prefetches;
use jush_shared_types::Clock;
use object_store::ObjectStore;

use jush_core::services::{CoreServices, CoreServicesError, CoreSettings, MigrationBlobs};

use crate::list::ListStores;

const CONTROL_DATABASE: &str = "control.sqlite";

/// The services that span users, or that are needed before the user is
/// known. The edge and every core share them.
pub struct Services {
    /// What the users' cores share.
    pub core: Arc<CoreServices>,
    pub control: ControlService,
    /// Each user's core store.
    pub stores: CoreStores,
    /// Each user's list of conversations, beside the core store.
    pub lists: ListStores,
    pub hasher: PasswordHasher,
    pub sessions: WebSessions,
    pub limiter: LoginLimiter,
    pub email: EmailChanges,
    /// The users' push subscriptions, and the sending to them.
    pub push: Pusher,
    /// The account the master account's entry of its family holds from each
    /// start and from setup, a development backend's only (`crates/xtask/src/dev/mod.rs`).
    pub master_account: Option<SeededAccount>,
    /// Runners waiting to be paired, which have no user yet; the routes'
    /// (`Api::claims`) as well.
    pub claims: Arc<PendingClaims>,
    /// The log, which the runners' and the pages' lines are stored in
    /// (`crates/backend-database/src/server_log/mod.rs`).
    pub log: ServerLog,
    /// The directory that holds the databases, whose files Settings ›
    /// Storage measures.
    pub data_dir: std::path::PathBuf,
    /// What the server keeps, as last measured (`crates/backend-user-shard/src/server_storage.rs`).
    pub server_storage: crate::server_storage::ServerStorage,
    /// The command packages each core's catalog is built from.
    pub native: NativeCatalog,
    /// The machine manager's client, the Cloud capacity across users and
    /// the Cloud's settings.
    pub cloud: Arc<CloudServices>,
    /// The sessions and media calls other servers borrow this one's entries
    /// in, by share key, which revoking a key ends.
    pub lent: crate::provider_sharing::LentSessions,
    /// The build of the web app the backend serves, if it serves one.
    pub web_build: Option<String>,
    /// The runner releases paired devices follow.
    pub runner_releases: RunnerReleases,
    /// The runner release an upgrade announced as next, which the
    /// connected paired devices download ahead (`crates/runner/src/update.rs`).
    pub prefetches: Prefetches,
    /// The server's updates, Settings › Updates.
    pub upgrades: Arc<crate::upgrades::Upgrades>,
    /// The calls the schedules' URLs took this minute.
    pub hook_limits: crate::hook_limits::HookLimits,
}

impl std::ops::Deref for Services {
    type Target = CoreServices;

    fn deref(&self) -> &CoreServices {
        &self.core
    }
}

/// The keys the services seal and hash under, which the executable derives
/// from its instance secret.
pub struct ServiceKeys {
    /// The key email-change codes are hashed under.
    pub email_codes: CodeKey,
    /// The VAPID key push messages are signed with.
    pub push: PushKey,
}

/// What the server's own services are configured with besides storage and
/// the keys.
pub struct ServiceSettings {
    pub shared_subscriptions: bool,
    /// The account the master account's entry of its family holds.
    pub master_account: Option<SeededAccount>,
    pub log: ServerLog,
    /// The directory that holds the databases.
    pub data_dir: std::path::PathBuf,
    /// The build of the web app the backend serves, if it serves one.
    pub web_build: Option<String>,
    pub runner_releases: RunnerReleases,
    pub mail: Option<Arc<dyn AccountMail>>,
    /// The command packages the server's release published.
    pub native: NativeCatalog,
    pub cloud: CloudServices,
    /// The file an administrator's update is requested in; none on a
    /// server that offers no updates.
    pub upgrade_request: Option<std::path::PathBuf>,
    /// The channel Settings › Updates starts on until an administrator
    /// chooses another.
    pub upgrade_channel: jush_web_api_protocol::server_upgrade::UpgradeChannel,
    /// The backend's update state, which says when it stops for an update.
    pub update: Arc<jush_backend_database::update::Update>,
}

/// Why the services did not start.
#[derive(Debug, thiserror::Error)]
pub enum ServicesError {
    #[error("password hashing cannot start: {0}")]
    Hashing(#[from] HashError),
    #[error("the HTTP client cannot start: {0}")]
    Http(reqwest::Error),
    #[error(transparent)]
    Core(#[from] CoreServicesError),
    #[error("the server's records cannot be read: {0}")]
    Storage(#[from] StorageError),
}

/// The databases and the object store the services run on.
#[derive(Clone)]
pub struct Storage {
    pub control: ControlService,
    pub stores: CoreStores,
    pub lists: ListStores,
    pub blobs: BlobStores,
}

/// What the control database's migrations ask: the data directory, the
/// vault's key that seals a value again, and the object store that keeps a
/// blob, on the runtime its writes run on.
struct ServerReseal {
    vault: VaultReseal,
    data_directory: std::path::PathBuf,
    blobs: BlobStores,
    runtime: tokio::runtime::Handle,
}

impl ControlSteps for ServerReseal {
    fn data_directory(&self) -> &Path {
        &self.data_directory
    }

    fn provider_config(&self, id: &ProviderId, family: &str, sealed: &[u8]) -> Result<Vec<u8>, String> {
        self.vault.provider_config(id, family, sealed)
    }

    fn schedule_secret(&self, id: &str, sealed: &[u8]) -> Result<Vec<u8>, String> {
        self.vault.schedule_secret(id, sealed)
    }

    fn provider_endpoint_on_device(
        &self,
        id: &ProviderId,
        sealed: &[u8],
        owned: &dyn Fn(&str) -> bool,
    ) -> Result<Option<(String, Vec<u8>)>, String> {
        self.vault.provider_endpoint_on_device(id, sealed, owned)
    }

    fn provider_config_format_3(&self, id: &ProviderId, sealed: &[u8]) -> Result<Option<Vec<u8>>, String> {
        self.vault.provider_config_format_3(id, sealed)
    }

    fn credential_values(&self, user: &str, name: &str, id: &str, sealed: &[u8]) -> Result<Vec<u8>, String> {
        self.vault.credential_values(user, name, id, sealed)
    }

    fn schedule_plugin_secret(&self, user: &str, id: &str, name: &str, sealed: &[u8]) -> Result<Vec<u8>, String> {
        self.vault.schedule_plugin_secret(user, id, name, sealed)
    }

    fn put_blob(&self, user: &str, bytes: Vec<u8>) -> Result<String, String> {
        let user = UserId::try_from(user).map_err(|error| error.to_string())?;
        // A migration runs on its database's thread, outside the runtime,
        // and its transaction waits for the write: it blocks on it there.
        self.runtime
            .block_on(self.blobs.for_user(&user).put(bytes.into()))
            .map(|blob| blob.as_str().to_owned())
            .map_err(|error| error.to_string())
    }
}

/// The users' cores, whose entries the vault keeps, with the control
/// database that names the users, the master and the mode.
struct ServerVaultStores {
    control: ControlService,
    stores: CoreStores,
}

impl VaultStores for ServerVaultStores {
    fn store_of<'a>(&'a self, user: &'a UserId) -> BoxFuture<'a, Result<CoreStore, StorageError>> {
        Box::pin(self.stores.of(user))
    }

    fn users(&self) -> BoxFuture<'_, Result<Vec<UserId>, StorageError>> {
        Box::pin(self.control.user_ids())
    }

    fn master(&self) -> BoxFuture<'_, Result<Option<UserId>, StorageError>> {
        Box::pin(self.control.master())
    }

    fn keep_mode(&self, mode: InstanceMode) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(self.control.set_instance_mode(mode))
    }

    fn subscription_machines(&self) -> BoxFuture<'_, Result<SubscriptionMachines, StorageError>> {
        Box::pin(self.control.subscription_machines())
    }

    fn proxies(&self) -> BoxFuture<'_, Result<Vec<ProxyRow>, StorageError>> {
        Box::pin(self.control.proxies())
    }

    fn proxy(&self, id: ProxyId) -> BoxFuture<'_, Result<Option<ProxyRow>, StorageError>> {
        Box::pin(self.control.proxy(id))
    }

    fn insert_proxy(&self, id: ProxyId, name: String, config: Vec<u8>) -> BoxFuture<'_, Result<ProxyRow, StorageError>> {
        Box::pin(self.control.insert_proxy(id, name, config))
    }

    fn update_proxy(
        &self,
        id: ProxyId,
        name: Option<String>,
        config: Option<(Vec<u8>, Vec<u8>)>,
    ) -> BoxFuture<'_, Result<Result<ProxyRow, ProxyRefusal>, StorageError>> {
        Box::pin(self.control.update_proxy(id, name, config))
    }

    fn proxy_key(&self) -> Option<&VaultKey> {
        Some(self.stores.key())
    }

    fn delete_proxy(&self, id: ProxyId) -> BoxFuture<'_, Result<bool, StorageError>> {
        Box::pin(self.control.delete_proxy(id))
    }
}

/// A database that did not close.
#[derive(Debug, thiserror::Error)]
pub enum CloseError {
    #[error("a user's list of conversations did not close: {0}")]
    List(StorageError),
    #[error("a user's database did not close: {0}")]
    Conversation(StorageError),
    #[error("the control database did not close: {0}")]
    Control(StorageError),
}

impl Storage {
    /// The bytes of the databases in `data_dir` that the next start
    /// migrates or converts; none when all have the current form.
    pub fn due(data_dir: &Path) -> Result<Option<jush_backend_database::update::Due>, StorageError> {
        jush_backend_database::update::due(&data_dir.join(CONTROL_DATABASE), data_dir)
    }

    /// The databases in `data_dir`, beside the object store `objects`, whose
    /// cores seal under `vault`, which an earlier control database's sealed
    /// values are migrated under too.
    pub async fn open(
        data_dir: &Path,
        clock: Arc<dyn Clock>,
        objects: Arc<dyn ObjectStore>,
        vault: VaultKey,
    ) -> Result<Self, StorageError> {
        let blobs = BlobStores::new(objects, clock.clone());
        // The reads and writes of a migration run on the backend's runtime.
        let runtime = tokio::runtime::Handle::current();
        let control = ControlService::open(
            &data_dir.join(CONTROL_DATABASE),
            clock.clone(),
            Arc::new(ServerReseal {
                vault: VaultReseal::new(vault.clone()),
                data_directory: data_dir.to_owned(),
                blobs: blobs.clone(),
                runtime: runtime.clone(),
            }),
        )
        .await?;
        let read = blobs.clone();
        let stores = CoreStores::new(
            data_dir.to_owned(),
            vault,
            clock.clone(),
            Arc::new(move |user: &UserId| MigrationBlobs::new(read.for_user(user), runtime.clone())),
        );
        let lists = ListStores::new(stores.clone());
        Ok(Self { control, stores, lists, blobs })
    }

    /// Closes the users' lists, then their core stores, then the control
    /// database, and answers every step that failed.
    pub async fn close(&self) -> Vec<CloseError> {
        let mut failures: Vec<CloseError> = self.lists.close().await.into_iter().map(CloseError::List).collect();
        failures.extend(self.stores.close().await.into_iter().map(CloseError::Conversation));
        if let Err(error) = self.control.close().await {
            failures.push(CloseError::Control(error));
        }
        failures
    }
}

impl Services {
    /// Starts the services on the edge's runtime, which the ones that spawn
    /// work of their own run it on: the cores' over the users' stores, then
    /// the server's own.
    pub async fn start(
        storage: Storage,
        keys: ServiceKeys,
        core: CoreSettings,
        settings: ServiceSettings,
    ) -> Result<Self, ServicesError> {
        let Storage {
            control,
            stores,
            lists,
            blobs,
        } = storage;
        let hasher = PasswordHasher::new().await?;
        // The log opened before the database, and trims from now on.
        settings.log.set_limits(control.log_retention().await?.into());
        let clock = core.clock.clone();
        let mode = control.instance_mode().await?;
        let core = CoreServices::start(
            core,
            Arc::new(ServerVaultStores {
                control: control.clone(),
                stores: stores.clone(),
            }),
            mode,
            settings.shared_subscriptions,
            blobs,
        )
        .await?;
        let cores: Vec<CoreStore> = stores.all(&control).await?.into_iter().map(|(_, store)| store).collect();
        core.returning.take(&cores).await?;
        // A data directory that predates the development sign-in, or holds
        // an earlier one, is brought to the current one before anything
        // infers with it.
        if let Some(account) = &settings.master_account
            && let Some(master) = control.master().await?
        {
            core.vault.seed(master, account, clock.now()).await?;
        }
        let upgrades = crate::upgrades::Upgrades::start(
            settings.upgrade_request.clone(),
            settings.upgrade_channel,
            control.clone(),
            core.sync.clone(),
            settings.update.clone(),
            clock,
        )
        .await?;
        let push_transport: Arc<dyn PushTransport> =
            Arc::new(PublicPushTransport::new().map_err(ServicesError::Http)?);
        let push = Pusher::new(control.clone(), keys.push, push_transport);
        let claims_per_minute = core.runners.claims_per_minute;
        Ok(Self {
            core: Arc::new(core),
            sessions: WebSessions::new(control.clone()),
            limiter: LoginLimiter::new(),
            email: EmailChanges::new(
                control.clone(),
                stores.clone(),
                hasher.clone(),
                settings.mail,
                keys.email_codes,
            ),
            push,
            hasher,
            claims: Arc::new(PendingClaims::new(ControlTokens(control.clone()), claims_per_minute)),
            control,
            stores,
            lists,
            master_account: settings.master_account,
            log: settings.log,
            data_dir: settings.data_dir,
            server_storage: crate::server_storage::ServerStorage::default(),
            native: settings.native,
            cloud: Arc::new(settings.cloud),
            lent: Default::default(),
            web_build: settings.web_build,
            runner_releases: settings.runner_releases,
            prefetches: Prefetches::default(),
            upgrades,
            hook_limits: crate::hook_limits::HookLimits::default(),
        })
    }

    /// Tells the pages that show how Clouds are isolated: Settings › Cloud's,
    /// and Settings › Users', whose Cloud Storage applies as the isolation
    /// enforces it. The master's choice changes them, and so does what the
    /// machine manager enforces with each isolation.
    pub fn isolation_changed(&self) {
        self.sync.mark_everyone(&jush_core_sync::Part::CloudIsolation);
        self.sync.mark_everyone(&jush_core_sync::Part::Users);
    }

    /// Tells Settings › Cloud that a runtime's download moved on, which
    /// changes nothing Settings › Users shows.
    pub fn download_changed(&self) {
        self.sync.mark_everyone(&jush_core_sync::Part::CloudIsolation);
    }
}

/// The tokens a server keeps: in its control database, whose
/// `device_owners` finds the device and the core of a runner's token among
/// every user's (`crates/backend-http/src/runner_socket.rs`).
struct ControlTokens(ControlService);

impl DeviceTokens for ControlTokens {
    fn create<'a>(
        &'a self,
        store: &'a CoreStore,
        owner: &'a UserId,
        id: DeviceId,
        runner: &'a RunnerInfo,
        token: TokenHash,
        ephemeral: bool,
    ) -> BoxFuture<'a, Result<DeviceRecord, StorageError>> {
        Box::pin(async move {
            // The routing row comes first: a device is never one no request
            // reaches.
            self.0.record_device_owner(id.clone(), owner.clone(), Some(token)).await?;
            match store.create_device(id.clone(), runner.name.clone(), runner.platform, None, ephemeral).await {
                Ok(device) => Ok(device),
                Err(error) => {
                    self.0.forget_device_owner(id).await?;
                    Err(error)
                }
            }
        })
    }

    fn replace<'a>(
        &'a self,
        store: &'a CoreStore,
        owner: &'a UserId,
        id: DeviceId,
        runner: &'a RunnerInfo,
        token: TokenHash,
        ephemeral: bool,
    ) -> BoxFuture<'a, Result<Result<Replaced, ReplaceDeviceRefusal>, StorageError>> {
        Box::pin(async move {
            let earlier_token = self.0.device_token(id.clone()).await?;
            let (device, rollback) = match store.replace_device(id.clone(), runner.platform, None, ephemeral).await? {
                Ok(replaced) => replaced,
                Err(refusal) => return Ok(Err(refusal)),
            };
            // The earlier runner's token opens nothing once the new one's
            // routes; a failure puts the record back.
            if let Err(error) = self.0.rotate_device_token(id, owner.clone(), token.clone()).await {
                store.restore_replaced_device(rollback, None).await?;
                return Err(error);
            }
            Ok(Ok(Replaced {
                device,
                rollback,
                earlier_token,
                token,
            }))
        })
    }

    fn restore<'a>(
        &'a self,
        store: &'a CoreStore,
        owner: &'a UserId,
        replaced: Replaced,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            let id = replaced.device.id.clone();
            if let Some(earlier) = replaced.earlier_token {
                self.0.rotate_device_token(id, owner.clone(), earlier).await?;
            }
            store.restore_replaced_device(replaced.rollback, None).await.map(|_| ())
        })
    }

    fn delete<'a>(&'a self, store: &'a CoreStore, id: DeviceId) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            store.delete_device(id.clone()).await?;
            self.0.forget_device_owner(id).await
        })
    }

    fn finds<'a>(&'a self, _: &'a CoreStore, id: &'a DeviceId, token: TokenHash) -> BoxFuture<'a, Result<bool, StorageError>> {
        Box::pin(async move { Ok(self.0.device_by_token(token).await?.is_some_and(|(found, _)| found == *id)) })
    }
}
