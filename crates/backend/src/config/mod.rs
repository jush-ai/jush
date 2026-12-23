//! The backend's configuration, and the instance secret with the keys derived
//! from it.
//!
//! # One configuration for two programs
//!
//! The backend and the machine manager of a deployment read one
//! configuration: the environment file `/opt/jush/config/jush.env` that both
//! services load, or the same settings as flags. Each parses its settings
//! into one typed configuration and validates all of it before anything
//! starts.
//!
//! `--check-config` validates as a start would and exits. An upgrade runs it
//! with the next release before it stops anything.
//!
//! # Names the backend refuses
//!
//! - The prefix `JUSH_MANAGED_` belongs to the machine manager, which refuses
//!   a `JUSH_MANAGED_*` variable it does not read. The backend leaves those
//!   names to it.
//! - The backend refuses every other `JUSH_*` variable that none of its
//!   settings reads, such as a misspelt `JUSH_BACKEND_LISTENN`, rather than
//!   leave the setting at its default.
//! - The settings the manager shares with the backend (`JUSH_RELEASE`,
//!   `JUSH_BACKEND_PUBLIC_URL`, `JUSH_MACHINE_MANAGER_SOCKET`,
//!   `JUSH_BACKEND_RUNNER_SOCKET`) are the backend's names, so the backend's
//!   check covers them and one file serves both programs without either
//!   ignoring a misspelling.
//!
//! # Defaults
//!
//! `JUSH_BACKEND_PUBLIC_URL` has no default: whoever deploys decides it, and
//! nothing chooses for them.
//!
//! A server leaves `JUSH_RELEASE` out, so that the backend and the machine
//! manager run the release of their own executables: the directory above the
//! one that holds the running executable, as `current_exe` reports it.
//!
//! # The public URL and TLS
//!
//! Jush does not terminate TLS: the public URL names a domain, and something
//! in front of the backend holds the certificate.
//!
//! The URL names a domain, not an IP address, for two reasons:
//!
//! - The web app needs a secure context. Browsers give a page
//!   `crypto.randomUUID()` and the clipboard only over HTTPS or on
//!   `localhost`.
//! - Neither proxy issues a certificate for a public IP address.
//!
//! Development is the exception, with the page on `localhost`.
//!
//! A Cloud does not reach the backend at that URL: its runner connects through
//! the runner socket, and the URL only names the origin its requests carry.
//! Either proxy must pass each request's `Origin` and `Device` unchanged (see
//! `backend-http`'s `gate`).

pub(crate) mod secret;

use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jush_backend_database::server_log::ServerLog;
use jush_web_api_protocol::devices::{NotAStunUrl, StunUrl};
use jush_shared_types::{Clock, SystemClock};
use jush_web_api_protocol::server_upgrade::UpgradeChannel;
use tracing_subscriber::filter::Targets;
use url::Url;

use jush_backend_accounts::email_change::AccountMail;
use jush_core_blobs::store::{S3Config, Storage};
use jush_backend_cloud::tuning::CloudTuning;
use jush_core::conversation::subscription_cli::CliDevicesSlot;
use jush_provider_antigravity::releases::DEFAULT_RELEASES_URL as DEFAULT_ANTIGRAVITY_RELEASES_URL;
use jush_provider_claude_code::releases::DEFAULT_RELEASES_URL;
use jush_provider_registry::families::FamilyRegistry;
use jush_core_providers::vault::entries::SeededAccount;
use jush_core_providers::vault::logins::LoginTiming;
use jush_backend_runners::native::NativeCatalog;
use jush_plugin_interface::PluginFactory;
use jush_provider_common::media_catalog;
use jush_provider_common::models_dev::ModelsDevClient;

use jush_built_in_plugins::Skills;
use jush_core::pool::ShardPlacement;
use jush_core_api::connection::PageTuning;
use jush_backend_user_shard::devices::PairingTuning;
use jush_core::tuning::{ConversationTuning, LifecycleTuning, MediaTuning, RunnerTuning};

use self::secret::InstanceSecret;

/// The plugins the server registers, whose data is under `data_dir`: every
/// built-in one, then the server's own, which a program's process leaves to
/// its program, such as the Files window, the user's instructions and
/// credentials.
/// The context sources among them are asked in this order, the devices first,
/// so their block follows the core's about the agent's device.
pub fn server_plugins(data_dir: &Path) -> Vec<Box<dyn PluginFactory>> {
    let skills = Skills::new(data_dir.join("tmp/skill-fetches")).with_workspaces();
    let mut plugins: Vec<Box<dyn PluginFactory>> = vec![Box::new(jush_plugin_devices::Devices::new())];
    plugins.extend(jush_built_in_plugins::plugins(skills));
    plugins.push(Box::new(jush_plugin_file_browser::FileBrowser::new()));
    plugins.push(Box::new(jush_plugin_conversations::Conversations::new()));
    plugins.push(Box::new(jush_plugin_providers::Providers::new()));
    plugins.push(Box::new(jush_plugin_instructions::Instructions::new()));
    plugins.push(Box::new(jush_plugin_pins::Pins::new()));
    plugins.push(Box::new(jush_plugin_workflows::Workflows::new()));
    plugins.push(Box::new(jush_plugin_persistent_mode::PersistentMode::new()));
    plugins.push(Box::new(jush_plugin_credentials::Credentials::new()));
    plugins.push(Box::new(jush_plugin_schedules::Schedules::new()));
    plugins.push(Box::new(jush_plugin_notifications::Notifications::new()));
    plugins
}

/// The STUN server a backend names when its configuration names none:
/// Cloudflare's public one.
const DEFAULT_STUN_URLS: &str = "stun:stun.cloudflare.com:3478";

/// `JUSH_STUN_URLS`: comma-separated `stun:` URLs, or nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StunUrls(pub Vec<StunUrl>);

impl std::str::FromStr for StunUrls {
    type Err = NotAStunUrl;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        text.split(',')
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(str::parse)
            .collect::<Result<_, _>>()
            .map(Self)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ClaudeCodeEntrypoint(pub Option<String>);

impl std::str::FromStr for ClaudeCodeEntrypoint {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let value = text.trim();
        if value.is_empty() {
            return Ok(Self(None));
        }
        if !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        {
            return Err(format!(
                "{value:?} may contain only ASCII letters, digits, `-`, `_` and `.`"
            ));
        }
        Ok(Self(Some(value.to_owned())))
    }
}

/// The configuration as flags or `JUSH_*` variables. Each value's name in
/// `--help` and in every error is its variable, so an unusable value stops
/// startup naming the variable.
#[derive(clap::Parser)]
#[command(
    name = "jush-backend",
    version = jush_shared_artifacts::BUILD_VERSION,
    about = "The Jush product server"
)]
pub struct Config {
    /// Validate the configuration as a start would, then exit
    #[arg(long)]
    pub check_config: bool,
    /// Serve only the update screen of the server update whose steps `FILE`
    /// holds, as `jush-server` runs it while no backend runs
    #[arg(long, hide = true, value_name = "FILE")]
    pub update_screen: Option<PathBuf>,
    /// Development only: the Codex sign-in the master account's Codex entry
    /// holds from each start, which `xtask dev` writes
    /// (`crates/xtask/src/dev/mod.rs`)
    #[arg(long, hide = true, value_name = "FILE")]
    pub dev_codex_account: Option<PathBuf>,
    /// The server release root [default: the directory above the one that
    /// holds this executable]
    #[arg(long, env = "JUSH_RELEASE", value_name = "JUSH_RELEASE")]
    pub release: Option<PathBuf>,
    /// The data directory [default: ~/.jush/backend]
    #[arg(long, env = "JUSH_BACKEND_DATA", value_name = "JUSH_BACKEND_DATA")]
    pub data: Option<PathBuf>,
    /// The address and port the backend listens on
    #[arg(
        long,
        env = "JUSH_BACKEND_LISTEN",
        value_name = "JUSH_BACKEND_LISTEN",
        default_value = "0.0.0.0:3271"
    )]
    pub listen: SocketAddr,
    #[arg(
        long,
        env = "JUSH_SHARED_SUBSCRIPTIONS",
        hide = true,
        value_name = "JUSH_SHARED_SUBSCRIPTIONS",
        value_parser = clap::builder::BoolishValueParser::new(),
        default_value = "off"
    )]
    pub shared_subscriptions: bool,
    /// The URL browsers, runners and Cloud guests reach the backend at
    #[arg(
        long,
        env = "JUSH_BACKEND_PUBLIC_URL",
        value_name = "JUSH_BACKEND_PUBLIC_URL"
    )]
    pub public_url: Url,
    /// The machine manager's Unix socket
    #[arg(
        long,
        env = "JUSH_MACHINE_MANAGER_SOCKET",
        value_name = "JUSH_MACHINE_MANAGER_SOCKET",
        default_value = "/run/jush-cloud/machines.sock"
    )]
    pub machines_socket: PathBuf,
    /// The Unix socket the backend serves its Clouds' runners on, which the
    /// machine manager mounts into each Cloud
    #[arg(
        long,
        env = "JUSH_BACKEND_RUNNER_SOCKET",
        value_name = "JUSH_BACKEND_RUNNER_SOCKET",
        default_value = "/run/jush-backend/runners.sock"
    )]
    pub runner_socket: PathBuf,
    /// The Unix socket only root may open, on which an upgrade names the
    /// runner release that comes next
    #[arg(
        long,
        env = jush_runner_protocol::release::MANAGE_SOCKET_ENV,
        value_name = "JUSH_BACKEND_MANAGE_SOCKET",
        default_value = jush_runner_protocol::release::MANAGE_SOCKET
    )]
    pub manage_socket: PathBuf,
    /// The file an administrator's Update Now writes the version to, which
    /// `jush-upgrade.path` watches; without it the server offers no updates
    #[arg(
        long,
        env = jush_runner_protocol::release::UPGRADE_REQUEST_ENV,
        value_name = "JUSH_UPGRADE_REQUEST"
    )]
    pub upgrade_request: Option<PathBuf>,
    /// The channel the installation came from, which Settings › Updates
    /// starts on until an administrator chooses another: `beta` or `canary`
    #[arg(
        long,
        env = "JUSH_UPGRADE_CHANNEL",
        value_name = "JUSH_UPGRADE_CHANNEL",
        default_value = "beta",
        value_parser = upgrade_channel
    )]
    pub upgrade_channel: UpgradeChannel,
    /// Where the one object store lives: `local`, the data directory, or `s3`
    #[arg(
        long,
        env = "JUSH_STORAGE",
        value_name = "JUSH_STORAGE",
        default_value = "local"
    )]
    pub storage: StorageKind,
    /// The S3 store's bucket
    #[arg(long, env = "JUSH_S3_BUCKET", value_name = "JUSH_S3_BUCKET")]
    pub s3_bucket: Option<String>,
    /// The S3 store's region
    #[arg(long, env = "JUSH_S3_REGION", value_name = "JUSH_S3_REGION")]
    pub s3_region: Option<String>,
    /// An HTTPS endpoint of an S3-compatible service [default: the region's AWS endpoint]
    #[arg(long, env = "JUSH_S3_ENDPOINT", value_name = "JUSH_S3_ENDPOINT")]
    pub s3_endpoint: Option<Url>,
    /// `true` names the bucket in the request path instead of the host name [default: false]
    #[arg(
        long,
        env = "JUSH_S3_FORCE_PATH_STYLE",
        value_name = "JUSH_S3_FORCE_PATH_STYLE",
        action = clap::ArgAction::Set
    )]
    pub s3_force_path_style: Option<bool>,
    /// The instance secret as 64 hexadecimal digits [default: generated into the data directory]
    #[arg(
        long,
        env = "JUSH_INSTANCE_SECRET",
        value_name = "JUSH_INSTANCE_SECRET",
        hide_env_values = true
    )]
    pub instance_secret: Option<String>,
    /// The Claude Code distribution whose newest release the CLI on the Subscriptions machine follows
    #[arg(
        long,
        env = "JUSH_CLAUDE_RELEASES_URL",
        value_name = "JUSH_CLAUDE_RELEASES_URL",
        default_value = DEFAULT_RELEASES_URL
    )]
    pub claude_releases_url: Url,
    #[arg(
        long,
        env = "JUSH_CLAUDE_CODE_ENTRYPOINT",
        hide = true,
        value_name = "JUSH_CLAUDE_CODE_ENTRYPOINT",
        default_value = ""
    )]
    pub claude_code_entrypoint: ClaudeCodeEntrypoint,
    /// The Antigravity distribution whose newest release the CLI on the
    /// Subscriptions machine follows
    #[arg(
        long,
        env = "JUSH_ANTIGRAVITY_RELEASES_URL",
        value_name = "JUSH_ANTIGRAVITY_RELEASES_URL",
        default_value = DEFAULT_ANTIGRAVITY_RELEASES_URL
    )]
    pub antigravity_releases_url: Url,
    /// The STUN servers pages and runners ask for their public address, so
    /// that a direct channel crosses networks, comma-separated `stun:` URLs;
    /// empty keeps direct channels to one network
    #[arg(
        long,
        env = "JUSH_STUN_URLS",
        value_name = "JUSH_STUN_URLS",
        default_value = DEFAULT_STUN_URLS
    )]
    pub stun_urls: StunUrls,
    /// What the backend logs: a level, and a level per target, comma-separated,
    /// such as `info,jush::provider::claude_code::wire=trace`
    #[arg(
        long,
        env = "JUSH_LOG",
        value_name = "JUSH_LOG",
        default_value = "info"
    )]
    pub log: Targets,
}

/// Where the one object store lives (`crates/core-blobs/src/store.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum StorageKind {
    Local,
    S3,
}

/// A configuration value clap cannot check by itself.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("JUSH_BACKEND_DATA is not set and the home directory is unknown")]
    NoDataDirectory,
    #[error("JUSH_RELEASE is not set and the executable's directory is unknown: {0}")]
    NoRelease(std::io::Error),
    #[error("JUSH_BACKEND_LISTEN must name a port, not 0")]
    ListenPort,
    /// The value itself is secret, so the error leaves it out.
    #[error("JUSH_INSTANCE_SECRET must be 64 hexadecimal digits")]
    InstanceSecret,
    #[error(
        "JUSH_BACKEND_PUBLIC_URL must be an HTTP or HTTPS URL without a user, a password, a query or a fragment"
    )]
    PublicUrl,
    #[error("JUSH_STORAGE=s3 needs {0}")]
    S3Missing(&'static str),
    #[error("{0} names an S3 bucket, and JUSH_STORAGE is local")]
    S3Unused(&'static str),
    #[error("{0}")]
    S3(#[from] jush_core_blobs::store::S3ConfigError),
    /// The reason never quotes the file, which holds tokens.
    #[error("--dev-codex-account {}: {reason}", path.display())]
    DevCodexAccount { path: PathBuf, reason: String },
}

impl Config {
    /// The server release root (`crates/xtask/src/server_release.rs`):
    /// `JUSH_RELEASE`, or the directory above the one that holds this
    /// executable.
    pub fn release(&self) -> Result<PathBuf, ConfigError> {
        if let Some(release) = &self.release {
            return Ok(release.clone());
        }
        let executable = std::env::current_exe().map_err(ConfigError::NoRelease)?;
        executable
            .parent()
            .and_then(Path::parent)
            .map(Path::to_owned)
            .ok_or_else(|| {
                ConfigError::NoRelease(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "the executable lies in no directory of a release",
                ))
            })
    }

    /// The object store the `JUSH_STORAGE` and `JUSH_S3_*` settings name.
    fn storage(&self) -> Result<Storage, ConfigError> {
        let named = [
            ("JUSH_S3_BUCKET", self.s3_bucket.is_some()),
            ("JUSH_S3_REGION", self.s3_region.is_some()),
            ("JUSH_S3_ENDPOINT", self.s3_endpoint.is_some()),
            ("JUSH_S3_FORCE_PATH_STYLE", self.s3_force_path_style.is_some()),
        ];
        match self.storage {
            StorageKind::Local => match named.iter().find(|(_, set)| *set) {
                Some((name, _)) => Err(ConfigError::S3Unused(name)),
                None => Ok(Storage::Local),
            },
            StorageKind::S3 => {
                let config = S3Config {
                    bucket: self
                        .s3_bucket
                        .clone()
                        .ok_or(ConfigError::S3Missing("JUSH_S3_BUCKET"))?,
                    region: self
                        .s3_region
                        .clone()
                        .ok_or(ConfigError::S3Missing("JUSH_S3_REGION"))?,
                    endpoint: self.s3_endpoint.clone(),
                    force_path_style: self.s3_force_path_style.unwrap_or(false),
                };
                config.check()?;
                Ok(Storage::S3(config))
            }
        }
    }

    /// What `Backend::start` takes, for this configuration and its server
    /// release root `release`, on the system clock and one shard thread.
    pub fn backend(&self, release: &Path) -> Result<BackendConfig, ConfigError> {
        let data_dir = match &self.data {
            Some(data) => data.clone(),
            None => std::env::home_dir()
                .ok_or(ConfigError::NoDataDirectory)?
                .join(".jush")
                .join("backend"),
        };
        if self.listen.port() == 0 {
            return Err(ConfigError::ListenPort);
        }
        let instance_secret = self
            .instance_secret
            .as_deref()
            .map(|text| {
                text.parse::<InstanceSecret>()
                    .map_err(|_| ConfigError::InstanceSecret)
            })
            .transpose()?;
        let mut config = BackendConfig::build(
            data_dir,
            self.listen,
            self.machines_socket.clone(),
            self.claude_code_entrypoint.0.clone(),
        );
        config.shared_subscriptions = self.shared_subscriptions;
        config.instance_secret = instance_secret;
        config.master_account = self
            .dev_codex_account
            .as_deref()
            .map(|path| dev_codex_account(path, config.clock.now()))
            .transpose()?;
        config.runner_socket = Some(self.runner_socket.clone());
        config.manage_socket = Some(self.manage_socket.clone());
        config.upgrade_request = self.upgrade_request.clone();
        config.upgrade_channel = self.upgrade_channel;
        config.storage = self.storage()?;
        // A root serves the parts it holds: a developer's has no web app,
        // which Vite serves instead.
        let web = release.join("web");
        config.web_directory = web.is_dir().then_some(web);
        let runners = release.join("runners");
        config.runner_releases = runners.is_dir().then_some(runners);
        let public_url = jush_backend_runners::install::backend_url(&self.public_url)
            .map_err(|_| ConfigError::PublicUrl)?;
        config.public_url = Some(public_url);
        config.claude_releases = self.claude_releases_url.clone();
        config.antigravity_releases = self.antigravity_releases_url.clone();
        config.stun = self.stun_urls.0.clone();
        Ok(config)
    }
}

/// The Codex account the file at `path` signs in, which the master account's
/// Codex entry holds.
fn dev_codex_account(path: &Path, now: jush_shared_types::Timestamp) -> Result<SeededAccount, ConfigError> {
    let failed = |reason: String| ConfigError::DevCodexAccount {
        path: path.to_owned(),
        reason,
    };
    let text = std::fs::read_to_string(path).map_err(|error| failed(error.to_string()))?;
    let account = jush_provider_codex::development_account(&text, now)
        .map_err(|error| failed(error.to_string()))?;
    Ok(SeededAccount {
        family: "codex".into(),
        label: "Codex".into(),
        account,
        source: "development".into(),
    })
}

/// Everything `Backend::start` needs: the configured values, and the parts a
/// test replaces.
pub struct BackendConfig {
    /// The data directory (`crates/backend-database/src/lib.rs`).
    pub data_dir: PathBuf,
    /// The log the runners' and the pages' lines are stored in; one with no
    /// writer stores nothing (`crates/backend-database/src/server_log/mod.rs`).
    pub log: ServerLog,
    /// The machine manager's Unix socket
    /// (`crates/machine-manager-protocol/src/lib.rs`): every deployment
    /// has Cloud.
    pub machines_socket: PathBuf,
    /// The Unix socket the backend serves its Clouds' runners on
    /// (`crates/backend-http/src/lib.rs`); none serves them only on the
    /// network, as a test's backend does.
    pub runner_socket: Option<PathBuf>,
    /// The management socket an upgrade names the next runner release on
    /// (`crates/server/src/main.rs`); none, as for a test's backend,
    /// takes no such request.
    pub manage_socket: Option<PathBuf>,
    /// The file an administrator's update is requested in
    /// (`crates/backend-user-shard/src/upgrades.rs`); none offers no
    /// updates, as on a developer's machine.
    pub upgrade_request: Option<PathBuf>,
    /// The channel Settings › Updates starts on.
    pub upgrade_channel: UpgradeChannel,
    /// Where the listener binds; port 0 picks a free port.
    pub address: SocketAddr,
    pub shared_subscriptions: bool,
    /// The web app build's directory, served beside the API.
    pub web_directory: Option<PathBuf>,
    /// The URL runners connect to, which the installers name; without it,
    /// the origin an installer was requested from.
    pub public_url: Option<Url>,
    /// The runner releases the installer routes serve; without them, the
    /// installers answer 503.
    pub runner_releases: Option<PathBuf>,
    /// Where the one object store lives.
    pub storage: Storage,
    /// The instance secret; without it, the one in the data directory, which
    /// the first start creates.
    pub instance_secret: Option<InstanceSecret>,
    /// The account the master account's entry of its family holds from each
    /// start and from setup; a development backend's only.
    pub master_account: Option<SeededAccount>,
    /// Delivers email verification codes; without it, an email change answers
    /// `mail_unavailable`.
    pub account_mail: Option<Arc<dyn AccountMail>>,
    pub clock: Arc<dyn Clock>,
    pub shards: ShardPlacement,
    /// The provider families entries are assembled with.
    pub families: FamilyRegistry,
    /// The plugins, in their order of registration.
    pub plugins: Vec<Box<dyn PluginFactory>>,
    /// Where the models.dev document is read.
    pub models_dev_url: Url,
    /// Where LiteLLM's model table, which dates the models vendors shut
    /// down, is read.
    pub model_shutdowns_url: Url,
    /// Where the catalog of image and video models is downloaded: the
    /// file of the branch the backend was built from, none for a build
    /// from no branch, which keeps the release's copy
    /// (`crates/provider-common/src/media_catalog.rs`).
    pub media_catalog_url: Option<Url>,
    /// The media catalog the release carries, until a newer one is
    /// downloaded.
    pub media_catalog: Arc<media_catalog::Catalog>,
    /// The Claude Code distribution whose newest release the CLI on accounts'
    /// machines follows (`crates/provider-claude-code/src/releases.rs`).
    pub claude_releases: Url,
    /// The Antigravity distribution whose newest release the CLI on accounts'
    /// machines follows (`crates/provider-antigravity/src/releases.rs`).
    pub antigravity_releases: Url,
    /// Where accounts' machines are reached, which the backend's shards put
    /// there as they start and the CLI families of `families` read.
    pub cli_devices: CliDevicesSlot,
    /// How long a device login waits for its user, and how long its result
    /// is kept.
    pub logins: LoginTiming,
    /// How runner connections are timed.
    pub runners: RunnerTuning,
    /// How runners are paired and their updates shown.
    pub pairing: PairingTuning,
    /// How conversations are served and their inference limited.
    pub conversations: ConversationTuning,
    /// How the sockets to a page are timed.
    pub pages: PageTuning,
    /// How a video's job is waited for.
    pub media: MediaTuning,
    /// The command packages the conversations' commands bind to.
    pub native: NativeCatalog,
    /// When a conversation's device resources are reclaimed.
    pub lifecycle: LifecycleTuning,
    /// How the Cloud is run.
    pub cloud: CloudTuning,
    /// The STUN servers pages and runners ask for their public address;
    /// none keeps direct channels to one network, as a test's are.
    pub stun: Vec<StunUrl>,
}

impl BackendConfig {
    /// A configuration on the system clock with one shard thread, whose Clouds the
    /// machine manager at `machines_socket` runs.
    ///
    /// It has:
    ///
    /// - the built-in families;
    /// - the published models.dev document;
    /// - the media catalog of the branch the backend was built from;
    /// - no web directory and no mail sender.
    pub fn new(
        data_dir: PathBuf,
        address: SocketAddr,
        machines_socket: PathBuf,
    ) -> Self {
        Self::build(data_dir, address, machines_socket, None)
    }

    fn build(
        data_dir: PathBuf,
        address: SocketAddr,
        machines_socket: PathBuf,
        claude_code_entrypoint: Option<String>,
    ) -> Self {
        let cli_devices = CliDevicesSlot::default();
        let plugins = server_plugins(&data_dir);
        Self {
            log: ServerLog::detached(&data_dir),
            data_dir,
            machines_socket,
            runner_socket: None,
            manage_socket: None,
            upgrade_request: None,
            upgrade_channel: UpgradeChannel::Beta,
            address,
            shared_subscriptions: false,
            web_directory: None,
            public_url: None,
            runner_releases: None,
            storage: Storage::Local,
            instance_secret: None,
            master_account: None,
            account_mail: None,
            clock: Arc::new(SystemClock),
            shards: ShardPlacement::Threads(NonZeroUsize::MIN),
            families: jush_core::builtins::families_with_claude_code_entrypoint(
                cli_devices.clone(),
                claude_code_entrypoint,
            ),
            cli_devices,
            plugins,
            models_dev_url: ModelsDevClient::DEFAULT_URL
                .parse()
                .expect("the models.dev address parses"),
            model_shutdowns_url: jush_provider_registry::shutdowns::DEFAULT_URL
                .parse()
                .expect("LiteLLM's address parses"),
            media_catalog_url: media_catalog::branch_url(option_env!("JUSH_BUILD_BRANCH")),
            media_catalog: media_catalog::Catalog::carried(),
            claude_releases: DEFAULT_RELEASES_URL
                .parse()
                .expect("the Claude Code distribution's address parses"),
            antigravity_releases: DEFAULT_ANTIGRAVITY_RELEASES_URL
                .parse()
                .expect("the Antigravity distribution's address parses"),
            logins: LoginTiming::default(),
            runners: RunnerTuning::default(),
            pairing: PairingTuning::default(),
            conversations: ConversationTuning::default(),
            pages: PageTuning::default(),
            media: MediaTuning::default(),
            // The product's start publishes its server release's
            // `commands/` and sets the catalog of them.
            native: NativeCatalog::unpublished(),
            lifecycle: LifecycleTuning::default(),
            cloud: CloudTuning::default(),
            stun: Vec::new(),
        }
    }
}

/// `JUSH_UPGRADE_CHANNEL`'s value.
fn upgrade_channel(value: &str) -> Result<UpgradeChannel, String> {
    value.parse().map_err(|_| format!("{value} is no channel: beta or canary"))
}
