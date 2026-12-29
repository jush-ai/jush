//! Instance settings and the preferences a core acts on. Preferences hold
//! saved overrides only: whatever is absent uses the core's defaults. The web
//! app's own are in `web_preferences.rs`.

use std::collections::BTreeMap;

use jush_command_protocol::{COMMAND_LOCALE_LANGUAGES, ColorScheme};
use jush_shared_types::{IDLE_COMPACTION_CONTEXT_FLOOR, MAX_SAFE_INTEGER, Nullable};
use garde::Validate;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::rust::{double_option, unwrap_or_skip};

use crate::ids::ProviderId;

/// Who configures providers: each user their own, or the master for every
/// user, which the master changes in Settings › Users.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InstanceMode {
    Shared,
    Isolated,
}

serde_plain::derive_display_from_serialize!(InstanceMode);
serde_plain::derive_fromstr_from_deserialize!(InstanceMode);

/// `GET /settings`: the instance's mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Settings {
    pub mode: InstanceMode,
}

/// `PUT /settings/instance-mode`, which only the master sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(deny_unknown_fields)]
pub struct SetInstanceMode {
    #[garde(skip)]
    pub mode: InstanceMode,
}

/// How the server's Clouds are isolated, which the master chooses in
/// Settings › Cloud.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Isolation {
    /// Each Cloud a directory tree of its own, which needs no root and
    /// protects against mistakes only.
    Simple,
    /// Each Cloud a gVisor sandbox.
    Gvisor,
}

serde_plain::derive_display_from_serialize!(Isolation);
serde_plain::derive_fromstr_from_deserialize!(Isolation);

/// Settings › Cloud's isolation, which only the master reads with
/// `GET /settings/cloud-isolation` and follows as `SyncEvent::CloudIsolation`:
/// the one chosen, and what the server can do with each, none while its
/// machine manager has not been reached.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CloudIsolation {
    pub isolation: Isolation,
    pub runtimes: Option<Vec<IsolationRuntime>>,
}

/// What the server can do with one isolation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IsolationRuntime {
    pub isolation: Isolation,
    /// Why the server cannot run it, in its machine manager's words; none
    /// when it can.
    pub unavailable: Option<String>,
    /// Whether the network policy decides what its Clouds reach.
    pub network_policy: bool,
    /// Whether each user's Cloud Storage bounds its Clouds.
    pub storage_limits: bool,
    /// The download of its release, which the server makes when the master
    /// chooses it; none when the server runs it without one.
    pub download: Option<IsolationDownload>,
}

/// Where the server is with the download of an isolation's release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum IsolationDownload {
    /// Not started: the master has not chosen the isolation.
    Waiting,
    /// `received` bytes of `total`, which the source may not say.
    Downloading {
        #[garde(range(max = MAX_SAFE_INTEGER))]
        received: u64,
        #[garde(range(max = MAX_SAFE_INTEGER))]
        total: Option<u64>,
    },
    /// Downloaded; the machine manager restarts to run it.
    Starting,
    /// The last download failed; choosing the isolation again retries it.
    Failed { message: String },
}

/// Where a new sign-in of a subscription account that connects from the
/// server runs, which the master chooses in Settings › Cloud. A sign-in
/// through a proxy always gets a machine of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionMachines {
    /// On the one Subscriptions machine.
    #[default]
    Shared,
    /// On a machine of the account's own.
    PerAccount,
}

serde_plain::derive_display_from_serialize!(SubscriptionMachines);
serde_plain::derive_fromstr_from_deserialize!(SubscriptionMachines);

/// `GET /settings/subscription-machines`, which only the master reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SubscriptionMachinesSetting {
    pub machines: SubscriptionMachines,
}

/// `PUT /settings/subscription-machines`, which only the master sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(deny_unknown_fields)]
pub struct SetSubscriptionMachines {
    #[garde(skip)]
    pub machines: SubscriptionMachines,
}

/// `PUT /settings/cloud-isolation`, which only the master sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(deny_unknown_fields)]
pub struct SetCloudIsolation {
    #[garde(skip)]
    pub isolation: Isolation,
}

/// What the server's Clouds reach, which the master chooses in
/// Settings › Cloud: one of the common policies, or Custom.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum NetworkPolicy {
    /// Nothing.
    NoNetwork,
    /// Git devices, package registries and the downloads of build tools.
    DeveloperServices,
    /// Every public address.
    InternetOnly,
    /// Every public address and every private network.
    InternetAndPrivateNetwork,
    /// What [`CustomNetworkPolicy`] allows.
    Custom,
}

serde_plain::derive_display_from_serialize!(NetworkPolicy);
serde_plain::derive_fromstr_from_deserialize!(NetworkPolicy);

/// What Custom allows: the groups switched on, and the domains and addresses
/// as the master typed them, such as `*.example.com` or `10.20.0.7:22`. It is
/// kept while a common policy is chosen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CustomNetworkPolicy {
    #[garde(skip)]
    pub internet: bool,
    #[garde(skip)]
    pub private_network: bool,
    #[garde(skip)]
    pub developer_services: bool,
    /// Bounded so the setting stays one small row; a network or a domain's
    /// subdomains cover many addresses in one entry. A domain is 253
    /// characters at most, a port and its colon six more.
    #[garde(length(max = 256), inner(length(min = 1, max = 261)))]
    pub allowed: Vec<String>,
}

/// Settings › Cloud's network policy, which only the master reads with
/// `GET /settings/cloud-network`, with the domains of Developer Services,
/// which the server ships.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CloudNetwork {
    pub policy: NetworkPolicy,
    pub custom: CustomNetworkPolicy,
    pub developer_services: Vec<String>,
}

/// `PUT /settings/cloud-network`, which only the master sends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetCloudNetwork {
    #[garde(skip)]
    pub policy: NetworkPolicy,
    #[garde(dive)]
    pub custom: CustomNetworkPolicy,
}

/// The least prompt cache lifetime for which an idle conversation compacts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum IdleLifetime {
    #[serde(rename = "30m")]
    HalfHour,
    #[serde(rename = "1h")]
    #[default]
    Hour,
}

impl IdleLifetime {
    pub fn duration(self) -> std::time::Duration {
        let minutes = match self {
            Self::HalfHour => 30,
            Self::Hour => 60,
        };
        std::time::Duration::from_secs(minutes * 60)
    }
}

/// A language Jush speaks (`localization.md`), by its BCP 47 tag: the
/// page's text and the backend's are written in each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum Language {
    #[serde(rename = "en")]
    English,
    #[serde(rename = "de")]
    German,
    #[serde(rename = "es-419")]
    LatinAmericanSpanish,
    #[serde(rename = "fr")]
    French,
    #[serde(rename = "pt-BR")]
    BrazilianPortuguese,
    #[serde(rename = "zh-Hans")]
    SimplifiedChinese,
    #[serde(rename = "zh-Hant")]
    TraditionalChinese,
    #[serde(rename = "ja")]
    Japanese,
    #[serde(rename = "ko")]
    Korean,
}

impl Language {
    /// Its BCP 47 tag, as the catalogues are named: `zh-Hans`.
    pub fn tag(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::German => "de",
            Self::LatinAmericanSpanish => "es-419",
            Self::French => "fr",
            Self::BrazilianPortuguese => "pt-BR",
            Self::SimplifiedChinese => "zh-Hans",
            Self::TraditionalChinese => "zh-Hant",
            Self::Japanese => "ja",
            Self::Korean => "ko",
        }
    }
}

impl std::fmt::Display for Language {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.tag())
    }
}

/// The time zone and languages a program or the page supplied. Sharing
/// local time is a separate preference, not part of a browser report.
#[derive(
    Debug, Clone, PartialEq, Eq, Serialize, Deserialize, garde::Validate, schemars::JsonSchema,
)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SavedLocale {
    #[garde(length(chars, min = 1, max = 64))]
    pub time_zone: String,
    #[garde(
        length(min = 1, max = COMMAND_LOCALE_LANGUAGES),
        inner(length(chars, min = 1, max = 64))
    )]
    pub languages: Vec<String>,
}

/// A user's saved preferences.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Preferences {
    /// The time zone and languages commands run in: a zone the core knows, in
    /// its IANA spelling, and each language once as its canonical tag. A
    /// program names its own; Jush's server writes the user's browser's. None
    /// is UTC and English.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "SavedLocale")]
    #[garde(dive)]
    pub command_locale: Option<SavedLocale>,
    /// The color scheme the user's page last reported showing, which the
    /// conversation browser starts with.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "ColorScheme")]
    #[garde(skip)]
    pub color_scheme: Option<ColorScheme>,
    /// Whether the model is told the user's date, time and time zone, and the
    /// conversation's browser runs in that zone. Absent means yes.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "bool")]
    #[garde(skip)]
    pub share_local_time: Option<bool>,
    /// Whether a turn that failed with a known time to try again, such as a
    /// usage limit that resets at 09:00, resumes by itself at that time.
    /// Absent means no.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "bool")]
    #[garde(skip)]
    pub resume_at_retry: Option<bool>,
    /// Whether a turn a graceful shutdown of the backend interrupted, for a
    /// deployment, an upgrade or a restart, goes on by itself once the
    /// backend is back. Absent means yes.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "bool")]
    #[garde(skip)]
    pub resume_after_restart: Option<bool>,
    /// Whether an idle conversation compacts shortly before its prompt
    /// cache expires, when its window is large enough and its cache lives at
    /// least `idle_compaction_lifetime`. Absent means no.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "bool")]
    #[garde(skip)]
    pub compact_idle: Option<bool>,
    /// The least prompt cache lifetime an idle conversation compacts for.
    /// Absent means an hour.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "IdleLifetime")]
    #[garde(skip)]
    pub idle_compaction_lifetime: Option<IdleLifetime>,
    /// The least context, in tokens, of a conversation that compacts while
    /// idle, at least `IDLE_COMPACTION_CONTEXT_FLOOR`. Absent means
    /// `IDLE_COMPACTION_CONTEXT`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "u64")]
    #[garde(range(min = IDLE_COMPACTION_CONTEXT_FLOOR, max = MAX_SAFE_INTEGER))]
    pub idle_compaction_context: Option<u64>,
    /// The limit the user set on the context window of each model, in
    /// tokens, by provider entry id and then model id
    /// (`crates/shared-types/src/context_limit.rs`); a model it does not name
    /// uses its full window.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[garde(custom(stored_limits))]
    pub context_limits: ContextLimits,
    /// The provider entries the user turned off in Settings › Providers,
    /// which every model menu leaves out, and an agent chooses no model of
    /// for a subagent profile, without the entry being deleted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[garde(skip)]
    pub hidden_providers: Vec<ProviderId>,
    /// The models the user turned off in Settings › Providers, each of one
    /// entry, which the menus leave out as they do a hidden entry.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[garde(dive)]
    pub hidden_models: Vec<HiddenModel>,
    /// The model Settings › Agent chose for small jobs, such as a
    /// conversation's title (`crates/provider-registry/src/small_model.rs`). Absent means
    /// Automatic.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "SmallModelSettings")]
    #[garde(dive)]
    pub small_model: Option<SmallModelSettings>,
    /// Whether every small request stays on the provider entry the
    /// conversation itself uses. Absent means no.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "bool")]
    #[garde(skip)]
    pub small_model_same_provider: Option<bool>,
}

/// The small model the user chose: model settings without a service tier,
/// since a small request uses the vendor's default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SmallModelSettings {
    #[garde(skip)]
    pub provider_id: ProviderId,
    #[garde(length(chars, min = 1))]
    pub model_id: String,
    /// An effort the model lists, or `disabled` for thinking off; null only
    /// for a model that lists no efforts.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    #[garde(length(chars, min = 1))]
    pub thinking_effort: Option<String>,
}

impl Preferences {
    /// Whether the model and the pages of the conversation's browser learn
    /// the user's local time, Settings › Agent's switch, on unless the user
    /// turned it off.
    pub fn shares_local_time(&self) -> bool {
        self.share_local_time.unwrap_or(true)
    }

    /// Whether the user turned the entry `provider` off.
    pub fn hides_provider(&self, provider: &ProviderId) -> bool {
        self.hidden_providers.contains(provider)
    }

    /// Whether the user turned the model `model` of the entry `provider`
    /// off.
    pub fn hides_model(&self, provider: &ProviderId, model: &str) -> bool {
        self.hidden_models
            .iter()
            .any(|hidden| hidden.provider_id == *provider && hidden.model_id == model)
    }
}

/// A model the user turned off, of one provider entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HiddenModel {
    #[garde(skip)]
    pub provider_id: ProviderId,
    #[garde(length(chars, min = 1))]
    pub model_id: String,
}

/// The context limits of a user, by provider entry id and then model id.
pub type ContextLimits = BTreeMap<ProviderId, BTreeMap<String, u32>>;

/// Every stored limit is a size of at least one token.
fn stored_limits(limits: &ContextLimits, (): &()) -> garde::Result {
    if limits.values().flat_map(BTreeMap::values).all(|tokens| *tokens >= 1) {
        Ok(())
    } else {
        Err(garde::Error::new("a context limit of 0 tokens"))
    }
}

/// One model's context limit, as a preferences patch changes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ContextLimitChange {
    #[garde(skip)]
    pub provider_id: ProviderId,
    #[garde(length(chars, min = 1))]
    pub model_id: String,
    /// Any size in tokens, which applies while it is below the model's
    /// window; null removes the limit, so the model uses its full window.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<u32>", range(min = 1))]
    #[garde(inner(range(min = 1)))]
    pub tokens: Option<u32>,
}

/// `PATCH /settings/preferences`: the overrides to change; everything absent
/// stays as saved.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreferencesPatch {
    /// The time zone and languages commands run in; null goes back to UTC and
    /// English. A time zone the core does not know or a malformed language tag
    /// is refused.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    #[schemars(with = "Option<SavedLocale>")]
    #[garde(dive)]
    pub command_locale: Option<Option<SavedLocale>>,
    /// The color scheme the user's page shows.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "ColorScheme")]
    #[garde(skip)]
    pub color_scheme: Option<ColorScheme>,
    /// Whether the model is told the user's date, time and time zone, and the
    /// conversation's browser runs in that zone. Absent means yes.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "bool")]
    #[garde(skip)]
    pub share_local_time: Option<bool>,
    /// Whether a turn that failed with a known time to try again, such as a
    /// usage limit that resets at 09:00, resumes by itself at that time.
    /// Absent means no.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "bool")]
    #[garde(skip)]
    pub resume_at_retry: Option<bool>,
    /// Whether a turn a graceful shutdown of the backend interrupted, for a
    /// deployment, an upgrade or a restart, goes on by itself once the
    /// backend is back. Absent means yes.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "bool")]
    #[garde(skip)]
    pub resume_after_restart: Option<bool>,
    /// Whether an idle conversation compacts shortly before its prompt
    /// cache expires, when its window is large enough and its cache lives at
    /// least `idle_compaction_lifetime`. Absent means no.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "bool")]
    #[garde(skip)]
    pub compact_idle: Option<bool>,
    /// The least prompt cache lifetime an idle conversation compacts for.
    /// Absent means an hour.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "IdleLifetime")]
    #[garde(skip)]
    pub idle_compaction_lifetime: Option<IdleLifetime>,
    /// The least context, in tokens, of a conversation that compacts while
    /// idle, at least `IDLE_COMPACTION_CONTEXT_FLOOR`. Absent means
    /// `IDLE_COMPACTION_CONTEXT`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "u64")]
    #[garde(range(min = IDLE_COMPACTION_CONTEXT_FLOOR, max = MAX_SAFE_INTEGER))]
    pub idle_compaction_context: Option<u64>,
    /// One model's context limit; the other models keep theirs.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "ContextLimitChange")]
    #[garde(dive)]
    pub context_limit: Option<ContextLimitChange>,
    /// Replaces the list of the entries the user turned off.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "Vec<ProviderId>")]
    #[garde(skip)]
    pub hidden_providers: Option<Vec<ProviderId>>,
    /// Replaces the list of the models the user turned off.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "Vec<HiddenModel>")]
    #[garde(dive)]
    pub hidden_models: Option<Vec<HiddenModel>>,
    /// The small model to choose; null goes back to Automatic.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    #[schemars(with = "Option<SmallModelSettings>")]
    #[garde(dive)]
    pub small_model: Option<Option<SmallModelSettings>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[schemars(with = "bool")]
    #[garde(skip)]
    pub small_model_same_provider: Option<bool>,
}

/// `{ preferences }`: the answer of `GET` and `PATCH /settings/preferences` of
/// a core.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UserPreferences {
    pub preferences: Preferences,
}
