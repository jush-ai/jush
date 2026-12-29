//! The services every core of a process shares.
//!
//! The server gives one set to all of its users' cores, and a program's
//! process one set to the cores it opens. They span the cores, such as the
//! vault over each core's store, the model catalogs and the accounts'
//! rotation, and both start them with [`CoreServices::start`].

use std::sync::Arc;

use bytes::Bytes;
use jush_core_blobs::blobs::{BlobStores, UserBlobs};
use jush_core_store::conversations::ConversationBlobs;
use jush_core_store::schema::ReadBlob;
use jush_shared_types::BlobRef;
use jush_core_device_access::stream::UserStreams;
use jush_core_store::StorageError;
use jush_core_sync::SyncRegistry;
use jush_plugin_host::{Plugins, RegistryError};
use jush_plugin_interface::PluginFactory;
use jush_provider_registry::catalog_cache::ModelCatalogCache;
use jush_provider_registry::families::FamilyRegistry;
use jush_provider_registry::quotas::AccountQuotas;
use jush_provider_registry::registry::ProviderRegistry;
use jush_provider_registry::shutdowns::ModelShutdowns;
use jush_provider_registry::store::RegistryStore;
use jush_provider_registry::vendors::VendorCatalog;
use jush_core_providers::vault::entries::{Vault, VaultStores};
use jush_core_providers::vault::logins::{LoginFlows, LoginTiming};
use jush_core_providers::vault::operations::ProviderOperations;
use jush_core_devices::devices::Returning;
use jush_core_devices::packages::Packages;
use jush_core_devices::public_url::PublicUrl;
use jush_runner_protocol::direct::StunUrl;
use jush_provider_common::media_catalog::{self, MediaCatalog};
use jush_provider_common::models_dev::ModelsDevClient;
use jush_shared_types::Clock;
use jush_web_api_protocol::settings::InstanceMode;
use jush_provider_antigravity::releases::AgyDistribution;
use jush_provider_claude_code::releases::ClaudeDistribution;
use jush_provider_subscription_cli::FollowedReleases;
use url::Url;

use crate::conversation::subscription_cli::{CliDevicesSlot, CliInstalls, CliReleaseReaders};
use crate::tuning::{ConversationTuning, LifecycleTuning, MediaTuning, RunnerTuning};

/// What the core's services start with, besides where the cores' stores
/// and blobs are.
pub struct CoreSettings {
    /// Where the process is reached from outside, once it is known.
    pub public_url: PublicUrl,
    pub clock: Arc<dyn Clock>,
    pub families: FamilyRegistry,
    /// The plugins every core has from the start, in their order of
    /// registration.
    pub plugins: Vec<Box<dyn PluginFactory>>,
    /// The plugins every core has once a program adds each (`Plugins::add`),
    /// in their order of registration, after `plugins`.
    pub offered_plugins: Vec<Box<dyn PluginFactory>>,
    /// The command packages the cores' runners run.
    pub packages: Arc<dyn Packages>,
    pub models_dev_url: Url,
    /// Where LiteLLM's model table is read.
    pub model_shutdowns_url: Url,
    /// The media catalog of the build's branch; none keeps the release's
    /// copy (`crates/provider-common/src/media_catalog.rs`).
    pub media_catalog_url: Option<Url>,
    /// The media catalog the release carries, or a test's.
    pub media_catalog: Arc<media_catalog::Catalog>,
    /// The Claude Code distribution.
    pub claude_releases: Url,
    /// The Antigravity distribution.
    pub antigravity_releases: Url,
    /// Where the devices accounts' CLIs run on are reached, which the cores
    /// put there as they start and every CLI's family reads too.
    pub cli_devices: CliDevicesSlot,
    pub logins: LoginTiming,
    pub runners: RunnerTuning,
    pub conversations: ConversationTuning,
    pub media: MediaTuning,
    pub lifecycle: LifecycleTuning,
    pub stun: Vec<StunUrl>,
}

/// The blobs a conversation database's migration reads: those of its core's
/// namespace.
pub struct MigrationBlobs {
    blobs: UserBlobs,
    /// The runtime the reads run on.
    runtime: tokio::runtime::Handle,
}

impl MigrationBlobs {
    /// The reads of `blobs`, on `runtime`: a multi-threaded runtime, whose
    /// own threads drive the reads while the migration's thread waits.
    pub fn new(blobs: UserBlobs, runtime: tokio::runtime::Handle) -> Arc<ConversationBlobs> {
        Arc::new(Self { blobs, runtime })
    }
}

impl ReadBlob for MigrationBlobs {
    fn read(&self, blob: &BlobRef) -> Result<Option<Bytes>, String> {
        // A migration runs on its database's thread, outside the runtime,
        // and its transaction waits for the read: it blocks on it there.
        self.runtime
            .block_on(self.blobs.get(blob))
            .map_err(|error| error.to_string())
    }
}

/// Why the core's services did not start.
#[derive(Debug, thiserror::Error)]
pub enum CoreServicesError {
    #[error("the HTTP client cannot start: {0}")]
    Http(reqwest::Error),
    #[error("the plugins cannot start: {0}")]
    Plugins(#[from] RegistryError),
    #[error("the provider entries cannot be read: {0}")]
    Storage(#[from] StorageError),
}

/// The services every core of this process shares: one set for all of a
/// server's users' cores, one set for the cores a program's process opens.
pub struct CoreServices {
    /// Where runners reach this backend, and where a
    /// borrowing server reaches an entry this one lends.
    pub public_url: PublicUrl,
    /// The wall clock the backend reads times from.
    pub clock: Arc<dyn Clock>,
    pub blobs: BlobStores,
    pub vault: Vault,
    pub provider_registry: Arc<ProviderRegistry>,
    /// The catalog of image and video models (`crates/provider-common/src/media_catalog.rs`).
    pub media: MediaCatalog,
    /// The media models each entry listed last, which the product state shows.
    pub media_listings: crate::media_listings::MediaListings,
    /// The vendors' releases of each CLI, which every device that runs one
    /// follows.
    pub cli_releases: CliReleaseReaders,
    /// The outcome of the CLI installs no conversation asked for.
    pub cli_installs: CliInstalls,
    /// The devices accounts' CLIs run on, set as the cores start.
    pub cli_devices: CliDevicesSlot,
    pub operations: Arc<ProviderOperations>,
    pub logins: Arc<LoginFlows>,
    pub runners: RunnerTuning,
    pub conversation_tuning: ConversationTuning,
    /// How a video's job is waited for.
    pub media_tuning: MediaTuning,
    /// The same packages as the cores run them, at this backend's address.
    pub packages: Arc<dyn Packages>,
    /// The program's plugins (`crates/plugin-host/src/lib.rs`): those linked
    /// into it, checked at startup, and those it adds and declares while it
    /// runs.
    pub plugins: Arc<Plugins>,
    /// The STUN servers pages and runners ask for their public address
    /// (`crates/runner-direct/src/lib.rs`).
    pub stun: Vec<StunUrl>,
    /// This run of the backend, chosen when the services start: the
    /// revisions counted in memory compare only within one run.
    pub run: String,
    /// When a conversation's device resources are reclaimed.
    pub lifecycle: LifecycleTuning,
    /// Each user's open synchronization channels, which every change a
    /// page shows marks.
    pub sync: SyncRegistry,
    /// The devices the backend's last shutdown disconnected, which device
    /// operations wait for in the grace after the start
    /// (`crates/runner-client/src/device_jobs.rs`).
    pub returning: Arc<Returning>,
    /// Limit concurrent restores when one provider starts accepting
    /// requests for many conversations at once.
    pub(crate) failure_openings: Arc<tokio::sync::Semaphore>,
}

impl CoreServices {
    /// Starts the services on the calling runtime, which the ones that spawn
    /// work of their own run it on, over the cores' stores `stores` and
    /// their blobs `blobs`, in the instance mode `mode`.
    /// `shared_subscriptions` says whether a shared instance's users infer
    /// with the master's subscriptions.
    pub async fn start(
        settings: CoreSettings,
        stores: Arc<dyn VaultStores>,
        mode: InstanceMode,
        shared_subscriptions: bool,
        blobs: BlobStores,
    ) -> Result<Self, CoreServicesError> {
        let CoreSettings {
            public_url,
            clock,
            families,
            plugins,
            offered_plugins,
            packages,
            models_dev_url,
            model_shutdowns_url,
            media_catalog_url,
            media_catalog,
            claude_releases,
            antigravity_releases,
            cli_devices,
            logins,
            runners,
            conversations,
            media: media_tuning,
            lifecycle,
            stun,
        } = settings;
        jush_core_store::shares::register_block_tags(
            plugins
                .iter()
                .chain(&offered_plugins)
                .flat_map(|factory| factory.manifest().page.iter().flat_map(|page| &page.blocks))
                .map(|block| block.tag.clone()),
        );
        let served = packages.clone();
        let plugins = Arc::new(Plugins::new(plugins, offered_plugins, move |operation| {
            served.serves(&operation.package, &[operation.operation.as_str()])
        })?);
        let edge = tokio::runtime::Handle::current();
        // The shared services' own client; each core's thread builds its own.
        let http = reqwest::Client::builder()
            .build()
            .map_err(CoreServicesError::Http)?;
        let sync = SyncRegistry::default();
        let vault = Vault::new(stores, mode, shared_subscriptions, sync.clone()).await?;
        let models_dev = ModelsDevClient::new(
            http.clone(),
            models_dev_url,
            clock.clone(),
            families.vendor_reading(),
        );
        let shutdowns = ModelShutdowns::new(http.clone(), model_shutdowns_url, clock.clone());
        shutdowns.start(&edge);
        let media = MediaCatalog::new(http.clone(), media_catalog_url, media_catalog);
        media.start(&edge);
        // A new catalog describes every core's media models anew: their
        // pages read them again. The task ends with the catalog, whose last
        // owner drops the sender.
        let mut catalogs = media.subscribe();
        let announced = sync.clone();
        edge.spawn(async move {
            while catalogs.changed().await.is_ok() {
                announced.mark_everyone(&jush_core_sync::Part::Providers);
            }
        });
        let claude_releases = FollowedReleases::new(
            &jush_provider_claude_code::CLI,
            ClaudeDistribution::new(&claude_releases),
            edge.clone(),
            clock.clone(),
        )
        .map_err(CoreServicesError::Http)?;
        let antigravity_releases = FollowedReleases::new(
            &jush_provider_antigravity::CLI,
            AgyDistribution::new(&antigravity_releases),
            edge.clone(),
            clock.clone(),
        )
        .map_err(CoreServicesError::Http)?;
        let cli_releases = CliReleaseReaders::default()
            .with(&jush_provider_claude_code::CLI, Arc::new(claude_releases))
            .with(&jush_provider_antigravity::CLI, Arc::new(antigravity_releases));
        let store: Arc<dyn RegistryStore> = Arc::new(vault.clone());
        let provider_registry = ProviderRegistry::new(
            store.clone(),
            families,
            AccountQuotas::new(store.clone(), edge.clone(), clock.clone()),
            ModelCatalogCache::new(store, clock.clone(), edge),
            VendorCatalog::new(models_dev, shutdowns),
            http,
            clock.clone(),
            media.clone(),
        );
        // A source's new model list changes the catalog of every core that
        // infers with its entry: their pages hear of it. The task ends with
        // the cache, whose last owner drops the sender.
        let mut models = provider_registry.catalogs().subscribe();
        let announced = sync.clone();
        tokio::spawn(async move {
            while models.changed().await.is_ok() {
                announced.mark_everyone(&jush_core_sync::Part::Models);
            }
        });
        let operations = Arc::new(ProviderOperations::default());
        let devices = cli_devices.clone();
        let logins = LoginFlows::new(
            vault.clone(),
            provider_registry.clone(),
            operations.clone(),
            logins,
            clock.clone(),
            sync.clone(),
            Arc::new(move |owner: &jush_web_api_protocol::ids::UserId, left| {
                if let Some(devices) = devices.get() {
                    devices.left(owner.clone(), left);
                }
            }),
        );
        Ok(Self {
            public_url,
            clock,
            blobs,
            vault,
            provider_registry,
            media,
            media_listings: crate::media_listings::MediaListings::default(),
            cli_releases,
            cli_installs: CliInstalls::default(),
            cli_devices,
            operations,
            logins,
            runners,
            conversation_tuning: conversations,
            media_tuning,
            packages,
            plugins,
            stun,
            run: uuid::Uuid::new_v4().to_string(),
            lifecycle,
            sync,
            returning: Arc::new(Returning::default()),
            failure_openings: crate::start_passes::restore_budget(),
        })
    }

    /// The user streams a page may open: those the program's plugins
    /// declare now that its packages serve.
    pub fn user_streams(&self) -> UserStreams {
        let registry = self.plugins.current();
        UserStreams::new(
            registry.streams().map(|stream| (stream.name.as_str(), &stream.operation)),
            self.packages.as_ref(),
        )
    }

    /// Cancels the logins, drains the catalog refreshes and quota
    /// writes, before storage closes.
    pub async fn close_providers(&self) {
        self.logins.close().await;
        self.provider_registry.close().await;
        self.media.close();
    }
}
