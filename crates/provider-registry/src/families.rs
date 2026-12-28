//! The provider families entries are assembled with.
//!
//! Each family says how its entries authenticate and builds the provider of one
//! entry and account from the entry's decoded configuration. The backend starts
//! with its built-in families (`jush_backend::families`). A test registers
//! scripted ones beside them.
//!
//! The terms:
//!
//! - A family identifies the provider implementation and its credential
//!   mechanism.
//! - A vendor is an API service whose protocol a family can speak.
//! - An entry is a configured provider.
//!
//! The kinds of entry:
//!
//! - An API-key entry is a vendor entry, whose catalog is its vendor's and
//!   whose endpoint is its vendor's until its user gives another, such as a
//!   gateway's that serves the vendor's API, or a compatible entry, whose
//!   endpoint the user gives and whose catalog is only the models the user
//!   configures. A compatible entry's protocol, and with it its family, can
//!   change as its endpoint can.
//! - A subscription entry holds accounts. Each owner has at most one per
//!   family, and one account is explicitly the active one.
//!
//! An entry's configuration is decoded strictly, so a misspelled setting is
//! reported instead of silently doing nothing.

use std::rc::Rc;
use std::sync::Arc;

use jush_provider_common::credentials::{CredentialPool, SubscriptionAccounts};
use jush_provider_common::{ModelWires, Searches};
use jush_provider_common::models_dev::{ModelsDevClient, VendorReading};
use jush_provider_common::media::MediaModelInfo;
use jush_provider_common::audio::AudioMaker;
use jush_provider_common::quota::QuotaSnapshotStore;
use jush_provider_common::{Provider, ProviderRuntime, Secret};
use jush_provider_subscription_cli::{Cli, Placement};
use jush_shared_types::{AudioShape, CacheTtl, Clock, FileExtension, ImageShape, VideoShape, WireApi};
use jush_web_api_protocol::providers::{CredentialKind, LoginMethod};
use url::Url;

/// A provider family: `anthropic`, `codex`, or a test's scripted one.
pub trait ProviderFamily: Send + Sync + 'static {
    /// How the family's entries authenticate.
    fn credential(&self) -> CredentialKind;

    /// The wires an entry of the family may choose; none for a family that
    /// speaks one.
    fn wires(&self) -> &'static [WireApi] {
        &[]
    }

    /// The base URL an entry of the family that names none uses
    /// (`crates/provider-common/src/endpoint.rs`); none for a subscription family.
    fn default_endpoint(&self) -> Option<&'static str> {
        None
    }

    /// The provider of one entry and account.
    fn provider(&self, args: FamilyArgs) -> Result<Arc<dyn Provider>, FamilyError>;

    /// Whether an entry of the family may connect through one of its owner's
    /// devices: every family whose requests the backend makes with the
    /// entry's client (`ProviderRegistry::http_for`), and none whose requests
    /// go another way, such as a process of its own on another machine or a
    /// socket to another server.
    fn connects_through(&self) -> bool {
        true
    }

    /// Whether the vendor's terms forbid using the family's subscription
    /// through third-party software, which Settings says before an account
    /// is added.
    fn forbids_third_party(&self) -> bool {
        false
    }

    /// Whether the vendor's CLI keeps the conversations' sessions, each with
    /// the account that made it. Such an entry's accounts never rotate, since
    /// another one could not go on in a conversation, and it isn't lent, since
    /// a borrower's conversations would depend on this server's machine, which
    /// cannot tell when one is gone.
    fn keeps_sessions(&self) -> bool {
        false
    }

    /// Whether an entry of the family may have its models read its CLI's own
    /// system prompt before Jush's, which otherwise replaces it.
    fn keeps_cli_system_prompt(&self) -> bool {
        false
    }

    /// The ways an account of a subscription family signs in, the first
    /// the one a sign-in starts with: in a web browser, unless the family's
    /// login also takes a refresh token another app of its vendor's holds.
    fn login_methods(&self) -> &'static [LoginMethod] {
        &[LoginMethod::Browser]
    }

    /// The subscription's CLI the family's requests run as a process on the
    /// Subscriptions machine; none for a family whose requests are HTTP.
    fn cli(&self) -> Option<&'static Cli> {
        None
    }

    /// A session's runtime of `provider`, which the family built, whose CLI
    /// processes start through `placement`; none for a family that runs no
    /// CLI.
    fn process_runtime(
        &self,
        _provider: Arc<dyn Provider>,
        _placement: Rc<dyn Placement>,
    ) -> Option<Box<dyn ProviderRuntime>> {
        None
    }

    /// The prompt cache lifetimes an API-key entry of the family knows on
    /// `wire`, which it may ask for beside any other; none for a family whose
    /// requests name no lifetime. A subscription's never do: its vendor's
    /// own client chooses.
    fn cache_ttl_presets(&self, _wire: Option<WireApi>) -> Option<Vec<CacheTtl>> {
        None
    }

    /// The lifetime a new entry of the family asks for; none to send none.
    fn default_cache_ttl(&self) -> Option<CacheTtl> {
        None
    }

    /// Whether an API-key entry of the family lists the models its
    /// provider's directory reads, as an entry another server lends lists
    /// its lender's, rather than a vendor's or its own configured ones.
    fn reads_directory(&self) -> bool {
        false
    }

    /// Whether the family's entries make text: false for the family of the
    /// vendors that make media alone, whose entries have no text models
    /// and are never in the model menu (`crates/backend/src/families.rs`).
    fn makes_text(&self) -> bool {
        true
    }

    /// The vendor's own searches an entry of the family can turn on: none
    /// but a subscription's whose vendor searches.
    fn searches(&self) -> Searches {
        Searches::default()
    }

    /// The models.dev vendors whose models take an effort on the family's
    /// protocol where models.dev lists one; a model of any other vendor on
    /// it takes a budget. None by default.
    fn effort_vendors(&self) -> &'static [&'static str] {
        &[]
    }

    /// The models.dev vendors whose records list a `toggle` reasoning option
    /// for every model that can turn its thinking off, so a model without
    /// one cannot; whether any other vendor's model can is unknown. None by
    /// default: some vendors leave the option out of models that can.
    fn toggle_vendors(&self) -> &'static [&'static str] {
        &[]
    }

    /// The audio extensions a models.dev vendor's wire accepts when a model
    /// lists `audio` in `modalities.input`. Empty by default: every extension
    /// in `AUDIO_FILE_EXTENSIONS` stands.
    fn vendor_audio_extensions(&self) -> &'static [(&'static str, &'static [FileExtension])] {
        &[]
    }

    /// The headers a vendor entry of the family may set, by the models.dev
    /// id of its vendor: the ones its vendor documents for its user to send,
    /// such as the workspace a key names. None by default.
    fn vendor_headers(&self, _vendor_id: Option<&str>) -> &'static [&'static str] {
        &[]
    }

    /// How a vendor entry of the family makes images, by the models.dev id
    /// of its vendor, none for a subscription; none when it makes none. A
    /// compatible entry makes none, whatever its family.
    fn image_shape(&self, _vendor_id: Option<&str>) -> Option<ImageShape> {
        None
    }

    /// How a vendor entry of the family makes videos, as
    /// [`ProviderFamily::image_shape`] says it of images.
    fn video_shape(&self, _vendor_id: Option<&str>) -> Option<VideoShape> {
        None
    }

    /// How a vendor entry of the family makes audio, as
    /// [`ProviderFamily::image_shape`] says it of images; a compatible
    /// entry's is the one its user chose, whatever its family.
    fn audio_shape(&self, _vendor_id: Option<&str>) -> Option<AudioShape> {
        None
    }

    /// The account operations of the provider `args` build, whose sign-in
    /// runs a process of the family's own; none for a family whose login
    /// runs none.
    fn login_accounts(
        &self,
        _args: FamilyArgs,
    ) -> Option<Result<Box<dyn SubscriptionAccounts>, FamilyError>> {
        None
    }
}

/// What a family builds a provider from.
pub struct FamilyArgs {
    /// The entry's id, which a provider that logs its runs names them by.
    pub entry_id: String,
    /// The entry's label.
    pub label: String,
    pub credential: FamilyCredential,
    /// The entry's client on the backend's shared services, for the
    /// provider's own requests such as its directory and quota probes
    /// (`crates/provider-common/src/client.rs`). A runtime gets the entry's
    /// client on the shard it runs on instead.
    pub http: jush_provider_common::ProviderHttp,
    /// The shared services' client itself, for what a family reads that is
    /// no entry's, such as the newest Codex release.
    pub services_http: reqwest::Client,
    pub clock: Arc<dyn Clock>,
    /// The backend's one models.dev copy, for a family whose directory it
    /// is.
    pub models_dev: ModelsDevClient,
    /// The prompt cache lifetime the entry asks for; none to send none.
    pub cache_ttl: Option<CacheTtl>,
    /// The vendor's searches the entry turned on.
    pub searches: Searches,
    /// Whether the entry keeps its CLI's own system prompt.
    pub cli_system_prompt: bool,
}

/// The credential a provider stands for.
pub enum FamilyCredential {
    ApiKey(ApiKeyArgs),
    Subscription(SubscriptionArgs),
}

/// An API-key entry's settings, read only from the entry.
pub struct ApiKeyArgs {
    /// None for a compatible entry without one, whose requests carry none.
    pub api_key: Option<Secret>,
    /// The vendor's API base; the family's default without it.
    pub base_url: Option<Url>,
    pub wire_api: Option<WireApi>,
    /// How each of the entry's models wants thinking sent and sent back,
    /// which each protocol's provider reads for the model a request names.
    pub models: ModelWires,
    /// The models.dev id of that vendor; none for a compatible entry.
    pub vendor_id: Option<String>,
    /// How the vendor entry makes images, as its family says; none for a
    /// compatible entry, which makes none.
    pub image_shape: Option<ImageShape>,
    /// How the vendor entry makes videos, as its family says; none for a
    /// compatible entry, which makes none.
    pub video_shape: Option<VideoShape>,
    /// How the vendor entry makes audio, as its family says; none for a
    /// compatible entry, whose audio is the registry's [`CompatibleAudio`].
    pub audio_shape: Option<AudioShape>,
}

/// What a compatible entry whose audio shape is OpenAI Speech makes its
/// speech with.
pub struct CompatibleAudioArgs {
    /// The entry's name, which its failures name.
    pub name: String,
    pub key: Option<Secret>,
    pub base: Url,
    /// The audio models its user added.
    pub models: Vec<MediaModelInfo>,
    pub clock: Arc<dyn Clock>,
}

/// Builds a compatible entry's audio role, one implementation for every
/// endpoint that speaks OpenAI Speech.
pub type CompatibleAudio = Arc<dyn Fn(CompatibleAudioArgs) -> Arc<dyn AudioMaker> + Send + Sync>;

/// A subscription entry's accounts: the pool bound to the entry, and the
/// account the provider stands for, when the entry has one.
pub struct SubscriptionArgs {
    pub pool: Arc<dyn CredentialPool>,
    pub account: Option<AccountBinding>,
}

/// The account a subscription provider stands for, with its quota snapshot.
pub struct AccountBinding {
    pub credential_id: String,
    pub quota: Arc<dyn QuotaSnapshotStore>,
}

/// Why a family could not build a provider.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FamilyError {
    /// The entry's credential is not the family's kind.
    #[error("the entry's credential is not one its family takes")]
    WrongCredential,
    #[error("{0}")]
    Invalid(String),
}

/// The name a family's entry takes when the user gives none, such as
/// `OpenAI` for the `openai` family's own vendor entry; a family without
/// one of its own is named by its id.
pub fn family_name(family: &str) -> &str {
    match family {
        "openai" => "OpenAI",
        "anthropic" => "Anthropic",
        "google" => "Google",
        "codex" => "Codex",
        "claude-code" => "Claude Code",
        "grok-build" => "Grok Build",
        "antigravity" => "Antigravity",
        "antigravity-compat" => "Antigravity Compat",
        other => other,
    }
}

/// The models.dev vendor whose API sells the models subscription family
/// `family` runs, whose prices are its calls'
/// (`crates/backend-database/src/usage.rs`).
///
/// The result is none for a family of API keys, whose catalog has its own
/// prices.
pub fn api_vendor(family: &str) -> Option<&'static str> {
    match family {
        "claude-code" => Some("anthropic"),
        "codex" => Some("openai"),
        "grok-build" => Some("xai"),
        _ => None,
    }
}

/// The families of a backend by name, in the order they were registered, in
/// which Settings lists the subscriptions nobody signed in to.
#[derive(Clone, Default)]
pub struct FamilyRegistry {
    families: Vec<(String, Arc<dyn ProviderFamily>)>,
    compatible_audio: Option<CompatibleAudio>,
}

impl FamilyRegistry {
    /// The registry with `family` under `name`, in place of any family of
    /// that name.
    pub fn with(mut self, name: impl Into<String>, family: impl ProviderFamily) -> Self {
        let name = name.into();
        let family: Arc<dyn ProviderFamily> = Arc::new(family);
        match self.families.iter_mut().find(|(registered, _)| *registered == name) {
            Some((_, replaced)) => *replaced = family,
            None => self.families.push((name, family)),
        }
        self
    }

    pub fn get(&self, name: &str) -> Option<&Arc<dyn ProviderFamily>> {
        self.families
            .iter()
            .find_map(|(registered, family)| (registered == name).then_some(family))
    }

    /// Whether an entry of the family `name` may connect through a device
    /// ([`ProviderFamily::connects_through`]); false for a family not
    /// registered.
    pub fn connects_through(&self, name: &str) -> bool {
        self.get(name).is_some_and(|family| family.connects_through())
    }

    /// Whether the vendor of the family `name` forbids its subscription
    /// through third-party software ([`ProviderFamily::forbids_third_party`]);
    /// false for a family not registered.
    pub fn forbids_third_party(&self, name: &str) -> bool {
        self.get(name).is_some_and(|family| family.forbids_third_party())
    }

    /// Whether the CLI of the family `name` keeps the conversations' sessions
    /// ([`ProviderFamily::keeps_sessions`]); false for a family not
    /// registered.
    pub fn keeps_sessions(&self, name: &str) -> bool {
        self.get(name).is_some_and(|family| family.keeps_sessions())
    }

    /// Whether an entry of the family `name` may keep its CLI's own system
    /// prompt ([`ProviderFamily::keeps_cli_system_prompt`]); false for a
    /// family not registered.
    pub fn keeps_cli_system_prompt(&self, name: &str) -> bool {
        self.get(name).is_some_and(|family| family.keeps_cli_system_prompt())
    }

    /// The ways an account of the family `name` signs in
    /// ([`ProviderFamily::login_methods`]); none for a family not registered.
    pub fn login_methods(&self, name: &str) -> &'static [LoginMethod] {
        self.get(name).map_or(&[], |family| family.login_methods())
    }

    /// The registry with `audio` making a compatible entry's speech.
    pub fn with_compatible_audio(mut self, audio: CompatibleAudio) -> Self {
        self.compatible_audio = Some(audio);
        self
    }

    /// What makes a compatible entry's speech; none in a registry that has
    /// no family speaking OpenAI Speech.
    pub fn compatible_audio(&self) -> Option<&CompatibleAudio> {
        self.compatible_audio.as_ref()
    }

    /// The names of the subscription families, in the order they were
    /// registered.
    pub fn subscriptions(&self) -> impl Iterator<Item = &str> {
        self.families
            .iter()
            .filter(|(_, family)| family.credential() == CredentialKind::Subscription)
            .map(|(name, _)| name.as_str())
    }

    /// How models.dev's vendors read, as every family says
    /// ([`ProviderFamily::effort_vendors`],
    /// [`ProviderFamily::toggle_vendors`]).
    pub fn vendor_reading(&self) -> VendorReading {
        let named = |vendors: fn(&dyn ProviderFamily) -> &'static [&'static str]| {
            self.families
                .iter()
                .flat_map(|(_, family)| vendors(family.as_ref()).iter().map(|vendor| (*vendor).to_owned()))
                .collect()
        };
        let audio_extensions = self
            .families
            .iter()
            .flat_map(|(_, family)| {
                family
                    .vendor_audio_extensions()
                    .iter()
                    .map(|(vendor, extensions)| ((*vendor).to_owned(), *extensions))
            })
            .collect();
        VendorReading {
            effort_vendors: named(|family| family.effort_vendors()),
            toggle_vendors: named(|family| family.toggle_vendors()),
            audio_extensions,
        }
    }
}
