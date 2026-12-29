//! The built-in provider families, one per vendor crate
//! (`crates/provider-registry/src/families.rs`).
//!
//! They are the registry the services start with, beside which a test
//! registers scripted families.

use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use jush_provider_registry::registry::MEDIA_FAMILY;
use jush_provider_registry::families::{
    AccountBinding, CompatibleAudioArgs, FamilyArgs, FamilyCredential, FamilyError, FamilyRegistry,
    ProviderFamily,
};
use jush_provider_anthropic_api::{AnthropicConfig, AnthropicProvider};
use crate::conversation::subscription_cli::CliDevicesSlot;
use jush_provider_antigravity::{AntigravityConfig, AntigravityProvider, Sessions};
use jush_provider_claude_code::{ClaudeCodeConfig, ClaudeCodeProvider, FamilyState};
use jush_provider_subscription_cli::{Cli, Placement};
use jush_provider_codex::{CodexConfig, CodexProvider, CodexReleases};
use jush_provider_common::credentials::SubscriptionAccounts;
use jush_provider_common::quota::{MemorySnapshots, QuotaSnapshotStore};
use jush_provider_common::media::MediaVendor;
use jush_provider_common::openai_request::RESPONSES_AUDIO_EXTENSIONS;
use jush_provider_common::{Provider, ProviderRuntime, Searches};
use jush_provider_bytedance::{Ark, ArkConfig, ArkProvider, Speech, SpeechConfig, SpeechProvider};
use jush_provider_elevenlabs::{ElevenLabsConfig, ElevenLabsProvider};
use jush_provider_google::{GoogleConfig, GoogleProvider};
use jush_provider_grok_build::{GrokConfig, GrokProvider, GrokReleases};
use jush_provider_minimax::{MinimaxConfig, MinimaxProvider, Region};
use jush_provider_openai_api::{OpenAiConfig, OpenAiProvider};
use jush_provider_relay::borrow::{Borrowed, server_name};
use jush_provider_relay::key::ShareKey;
use jush_core_devices::public_url::PublicUrl;
use jush_shared_types::{AudioShape, CacheTtl, FileExtension, ImageShape, VideoShape, WireApi};
use jush_web_api_protocol::providers::{CredentialKind, LoginMethod};

/// The built-in families, whose CLI families reach the devices accounts
/// name through `devices`.
pub fn families(devices: CliDevicesSlot) -> FamilyRegistry {
    families_with_claude_code_entrypoint(devices, None)
}

/// [`families`], whose Claude Code family runs `claude_code_entrypoint`
/// when one is given.
pub fn families_with_claude_code_entrypoint(
    devices: CliDevicesSlot,
    claude_code_entrypoint: Option<String>,
) -> FamilyRegistry {
    FamilyRegistry::default()
        .with_compatible_audio(Arc::new(|args: CompatibleAudioArgs| {
            jush_provider_openai_api::compatible_audio(args.name, args.key, &args.base, args.models, args.clock)
        }))
        .with("anthropic", AnthropicFamily)
        .with(
            "antigravity",
            AntigravityFamily {
                devices: devices.clone(),
                sessions: Sessions::Written,
            },
        )
        .with(
            "claude-code",
            ClaudeCodeFamily::new(devices.clone(), claude_code_entrypoint),
        )
        .with("codex", CodexFamily::default())
        .with("google", GoogleFamily)
        .with("grok-build", GrokBuildFamily::new())
        .with(
            "antigravity-compat",
            AntigravityFamily {
                devices,
                sessions: Sessions::Kept,
            },
        )
        .with(MEDIA_FAMILY, MediaFamily)
        .with("openai", OpenAiFamily)
}

/// The `relay` family: an entry another server lends
/// (`crates/provider-relay/src/lib.rs`). Its endpoint is the lender's public
/// URL and its key the share key's token, which the page split from the key
/// the user pasted. Whoever starts the services registers it with the URL
/// they are reached at, which the lender shows beside the key.
pub struct RelayFamily(pub PublicUrl);

impl ProviderFamily for RelayFamily {
    fn credential(&self) -> CredentialKind {
        CredentialKind::ApiKey
    }

    fn reads_directory(&self) -> bool {
        true
    }

    /// Its runs go over a socket to the lender, which no device carries.
    fn connects_through(&self) -> bool {
        false
    }

    fn provider(&self, args: FamilyArgs) -> Result<Arc<dyn Provider>, FamilyError> {
        let FamilyCredential::ApiKey(settings) = args.credential else {
            return Err(FamilyError::WrongCredential);
        };
        let (Some(url), Some(token)) = (settings.base_url, settings.api_key) else {
            return Err(FamilyError::Invalid("The share key is missing".into()));
        };
        let key = ShareKey {
            url,
            token: token.expose().to_owned(),
        };
        let server = server_name(self.0.get().map(|url| url.url()));
        Ok(Arc::new(Borrowed::new(key, args.label, server, args.http)))
    }
}

/// The `anthropic` family: the Anthropic Messages API with an API key.
struct AnthropicFamily;

impl ProviderFamily for AnthropicFamily {
    fn credential(&self) -> CredentialKind {
        CredentialKind::ApiKey
    }

    fn default_endpoint(&self) -> Option<&'static str> {
        Some(AnthropicConfig::DEFAULT_BASE_URL)
    }

    fn provider(&self, args: FamilyArgs) -> Result<Arc<dyn Provider>, FamilyError> {
        let FamilyCredential::ApiKey(settings) = args.credential else {
            return Err(FamilyError::WrongCredential);
        };
        // A MiniMax entry's text is its Anthropic-shaped API's, and its
        // media are MiniMax's crate's.
        let minimax = settings.vendor_id.as_deref().and_then(Region::of).map(|region| MinimaxConfig {
            region,
            api_key: settings.api_key.clone(),
            base_url: settings.base_url.clone(),
            makes_images: settings.image_shape == Some(ImageShape::Minimax),
            makes_videos: settings.video_shape == Some(VideoShape::Hailuo),
            makes_audio: settings.audio_shape == Some(AudioShape::Minimax),
        });
        let own = settings.vendor_id.as_deref() == Some("anthropic");
        let config = AnthropicConfig {
            lists_models: own,
            binding_controls: own,
            api_key: settings.api_key,
            base_url: settings.base_url,
            models: settings.models,
            cache_ttl: args.cache_ttl,
        };
        let text: Arc<dyn Provider> = Arc::new(AnthropicProvider::new(config, args.clock.clone()));
        match minimax {
            Some(minimax) => Ok(Arc::new(MinimaxProvider::new(minimax, text, args.clock))),
            None => Ok(text),
        }
    }

    fn cache_ttl_presets(&self, _: Option<WireApi>) -> Option<Vec<CacheTtl>> {
        Some(lifetimes(&AnthropicConfig::CACHE_TTLS))
    }

    /// Anthropic documents what an effort means on the Messages API; no
    /// other vendor on it does.
    fn effort_vendors(&self) -> &'static [&'static str] {
        &["anthropic"]
    }

    /// Anthropic's own keys may need to name a workspace; another vendor on
    /// the Messages API has none.
    fn vendor_headers(&self, vendor_id: Option<&str>) -> &'static [&'static str] {
        match vendor_id {
            Some("anthropic") => &[AnthropicConfig::WORKSPACE_HEADER],
            _ => &[],
        }
    }

    fn default_cache_ttl(&self) -> Option<CacheTtl> {
        Some(lifetime(AnthropicConfig::DEFAULT_CACHE_TTL))
    }

    /// A MiniMax key makes images, Hailuo's videos and speech; its coding
    /// plans make none.
    fn image_shape(&self, vendor_id: Option<&str>) -> Option<ImageShape> {
        vendor_id.and_then(Region::of).map(|_| ImageShape::Minimax)
    }

    fn video_shape(&self, vendor_id: Option<&str>) -> Option<VideoShape> {
        vendor_id.and_then(Region::of).map(|_| VideoShape::Hailuo)
    }

    fn audio_shape(&self, vendor_id: Option<&str>) -> Option<AudioShape> {
        vendor_id.and_then(Region::of).map(|_| AudioShape::Minimax)
    }
}

/// The `openai` family: the Responses API, or Chat Completions for an
/// OpenAI-compatible endpoint, with an API key.
struct OpenAiFamily;

impl ProviderFamily for OpenAiFamily {
    fn credential(&self) -> CredentialKind {
        CredentialKind::ApiKey
    }

    fn wires(&self) -> &'static [WireApi] {
        &[WireApi::Responses, WireApi::ChatCompletions]
    }

    fn default_endpoint(&self) -> Option<&'static str> {
        Some(OpenAiConfig::DEFAULT_BASE_URL)
    }

    fn provider(&self, args: FamilyArgs) -> Result<Arc<dyn Provider>, FamilyError> {
        let FamilyCredential::ApiKey(settings) = args.credential else {
            return Err(FamilyError::WrongCredential);
        };
        // Volcengine Ark's text is its OpenAI-compatible API's, and its
        // media are ByteDance's crate's.
        let ark = (settings.vendor_id.as_deref() == Some(MediaVendor::Volcengine.id())).then(|| ArkConfig {
            ark: Ark::Volcengine,
            api_key: settings.api_key.clone(),
            base_url: settings.base_url.clone(),
            makes_images: settings.image_shape == Some(ImageShape::Seedream),
            makes_videos: settings.video_shape == Some(VideoShape::ArkTasks),
            text: None,
        });
        let config = OpenAiConfig {
            lists_models: settings.vendor_id.as_deref() == Some("openai"),
            api_key: settings.api_key,
            base_url: settings.base_url,
            // An entry that names no wire speaks Responses.
            wire: settings.wire_api.unwrap_or_default(),
            models: settings.models,
            vendor_id: settings.vendor_id,
            entry_id: args.entry_id.clone(),
            label: args.label.clone(),
            makes_images: settings.image_shape == Some(ImageShape::OpenaiImages),
            makes_videos: settings.video_shape == Some(VideoShape::XaiVideos),
            makes_audio: settings.audio_shape == Some(AudioShape::OpenaiSpeech),
            cache_ttl: args.cache_ttl,
        };
        let text: Arc<dyn Provider> = Arc::new(OpenAiProvider::new(config, args.clock.clone()));
        match ark {
            Some(ark) => Ok(Arc::new(ArkProvider::new(ArkConfig { text: Some(text), ..ark }, args.clock))),
            None => Ok(text),
        }
    }

    /// An entry that names no wire speaks Responses.
    fn cache_ttl_presets(&self, wire: Option<WireApi>) -> Option<Vec<CacheTtl>> {
        let known = match wire.unwrap_or_default() {
            WireApi::Responses => &OpenAiConfig::RESPONSES_CACHE_TTLS,
            WireApi::ChatCompletions => &OpenAiConfig::CHAT_CACHE_TTLS,
        };
        Some(lifetimes(known))
    }

    /// An OpenAI or xAI key makes images through the OpenAI-shaped image
    /// API, a Volcengine Ark key through Seedream's.
    fn image_shape(&self, vendor_id: Option<&str>) -> Option<ImageShape> {
        match vendor_id {
            Some("openai" | "xai") => Some(ImageShape::OpenaiImages),
            Some(id) if id == MediaVendor::Volcengine.id() => Some(ImageShape::Seedream),
            _ => None,
        }
    }

    /// An xAI key makes videos through xAI's video API, a Volcengine Ark
    /// key through Ark Tasks; OpenAI's was shut down.
    fn video_shape(&self, vendor_id: Option<&str>) -> Option<VideoShape> {
        match vendor_id {
            Some("xai") => Some(VideoShape::XaiVideos),
            Some(id) if id == MediaVendor::Volcengine.id() => Some(VideoShape::ArkTasks),
            _ => None,
        }
    }

    /// An OpenAI key makes speech; xAI's speech comes later.
    fn audio_shape(&self, vendor_id: Option<&str>) -> Option<AudioShape> {
        (vendor_id == Some("openai")).then_some(AudioShape::OpenaiSpeech)
    }

    /// OpenAI's Responses API accepts MP3, WAV, OGG and M4A inline, and
    /// rejects FLAC and AIFF.
    fn vendor_audio_extensions(&self) -> &'static [(&'static str, &'static [FileExtension])] {
        &[("openai", &RESPONSES_AUDIO_EXTENSIONS)]
    }
}

/// The `google` family: Gemini's `generateContent` API with an API key.
struct GoogleFamily;

impl ProviderFamily for GoogleFamily {
    fn credential(&self) -> CredentialKind {
        CredentialKind::ApiKey
    }

    fn default_endpoint(&self) -> Option<&'static str> {
        Some(GoogleConfig::DEFAULT_BASE_URL)
    }

    fn provider(&self, args: FamilyArgs) -> Result<Arc<dyn Provider>, FamilyError> {
        let FamilyCredential::ApiKey(settings) = args.credential else {
            return Err(FamilyError::WrongCredential);
        };
        let config = GoogleConfig {
            api_key: settings.api_key,
            base_url: settings.base_url,
            makes_images: settings.image_shape == Some(ImageShape::Gemini),
            makes_videos: settings.video_shape == Some(VideoShape::GeminiInteractions),
            makes_audio: settings.audio_shape == Some(AudioShape::Gemini),
            models: settings.models,
        };
        Ok(Arc::new(GoogleProvider::new(config, args.clock)))
    }

    /// models.dev lists a Gemini model's thinking levels as its efforts, and
    /// only for the models that take them.
    fn effort_vendors(&self) -> &'static [&'static str] {
        &["google"]
    }

    /// Google's records list the toggle on each Gemini model that turns its
    /// thinking off, such as Gemini 2.5 Flash; Gemini 3 and later have none.
    fn toggle_vendors(&self) -> &'static [&'static str] {
        &["google"]
    }

    /// A Gemini API key makes images with `generateContent`.
    fn image_shape(&self, vendor_id: Option<&str>) -> Option<ImageShape> {
        (vendor_id == Some("google")).then_some(ImageShape::Gemini)
    }

    /// A Gemini API key makes videos with Gemini Omni.
    fn video_shape(&self, vendor_id: Option<&str>) -> Option<VideoShape> {
        (vendor_id == Some("google")).then_some(VideoShape::GeminiInteractions)
    }

    /// A Gemini API key makes speech and, with Lyria, music.
    fn audio_shape(&self, vendor_id: Option<&str>) -> Option<AudioShape> {
        (vendor_id == Some("google")).then_some(AudioShape::Gemini)
    }
}

/// The `media` family: an API-key entry of a vendor that makes media and no
/// text, such as ElevenLabs or BytePlus ModelArk, built by its vendor's crate.
///
/// A vendor whose shapes are not built yet, Stability AI, has none here, so it
/// is not offered.
///
/// These vendors sell media without a text model and models.dev lists none of
/// them, so the backend offers them beside models.dev's vendors, from the
/// media catalog. The family makes no text request, so its entry is never in
/// the model menu.
///
/// Its key is checked by its vendor's media model list, not a chat message. A
/// vendor whose API lists no model to its key (ByteDance's) has its key checked
/// by a request the vendor refuses for its body before making anything, such
/// as an image request with an empty prompt: a refusal of the body passes the
/// key, a refusal of the key fails it.
struct MediaFamily;

impl ProviderFamily for MediaFamily {
    fn credential(&self) -> CredentialKind {
        CredentialKind::ApiKey
    }

    fn provider(&self, args: FamilyArgs) -> Result<Arc<dyn Provider>, FamilyError> {
        let FamilyCredential::ApiKey(settings) = args.credential else {
            return Err(FamilyError::WrongCredential);
        };
        match settings.vendor_id.as_deref().and_then(MediaVendor::from_id) {
            Some(MediaVendor::Elevenlabs) => {
                let config = ElevenLabsConfig { api_key: settings.api_key, base_url: settings.base_url };
                Ok(Arc::new(ElevenLabsProvider::new(config, args.clock)))
            }
            Some(MediaVendor::Byteplus) => {
                let config = ArkConfig {
                    ark: Ark::Byteplus,
                    api_key: settings.api_key,
                    base_url: settings.base_url,
                    makes_images: settings.image_shape == Some(ImageShape::Seedream),
                    makes_videos: settings.video_shape == Some(VideoShape::ArkTasks),
                    text: None,
                };
                Ok(Arc::new(ArkProvider::new(config, args.clock)))
            }
            Some(vendor @ (MediaVendor::ByteplusSpeech | MediaVendor::DoubaoSpeech)) => {
                let speech = if vendor == MediaVendor::ByteplusSpeech { Speech::Byteplus } else { Speech::Doubao };
                let config = SpeechConfig { speech, api_key: settings.api_key, base_url: settings.base_url };
                Ok(Arc::new(SpeechProvider::new(config, args.clock)))
            }
            _ => Err(FamilyError::Invalid(format!(
                "the media family makes nothing for vendor {}",
                settings.vendor_id.as_deref().unwrap_or("none")
            ))),
        }
    }

    fn makes_text(&self) -> bool {
        false
    }

    /// A BytePlus ModelArk key makes Seedream's images.
    fn image_shape(&self, vendor_id: Option<&str>) -> Option<ImageShape> {
        (vendor_id == Some(MediaVendor::Byteplus.id())).then_some(ImageShape::Seedream)
    }

    /// A BytePlus ModelArk key makes Seedance's videos through Ark Tasks.
    fn video_shape(&self, vendor_id: Option<&str>) -> Option<VideoShape> {
        (vendor_id == Some(MediaVendor::Byteplus.id())).then_some(VideoShape::ArkTasks)
    }

    /// An ElevenLabs key makes speech, music and sound effects; a BytePlus
    /// Speech or Doubao Speech key Seed speech and Seed Audio's effects.
    fn audio_shape(&self, vendor_id: Option<&str>) -> Option<AudioShape> {
        match vendor_id.and_then(MediaVendor::from_id) {
            Some(MediaVendor::Elevenlabs) => Some(AudioShape::Elevenlabs),
            Some(MediaVendor::ByteplusSpeech | MediaVendor::DoubaoSpeech) => Some(AudioShape::Seed),
            _ => None,
        }
    }
}

/// The `codex` family: ChatGPT accounts on the Codex backend, signed in by
/// Codex's device login.
pub struct CodexFamily {
    /// The npm registry's record of the newest Codex CLI release.
    releases_url: url::Url,
    /// That release, one for the whole backend, made with the client and
    /// clock of the first provider's arguments: the backend's shared
    /// services', the same for every provider.
    releases: OnceLock<CodexReleases>,
}

impl CodexFamily {
    /// The family reading the newest release from `releases_url`, the
    /// product's unless a test serves its own.
    pub fn new(releases_url: url::Url) -> Self {
        Self {
            releases_url,
            releases: OnceLock::new(),
        }
    }
}

impl Default for CodexFamily {
    fn default() -> Self {
        Self::new(CodexReleases::URL.parse().expect("the registry URL parses"))
    }
}

impl ProviderFamily for CodexFamily {
    fn searches(&self) -> Searches {
        Searches { web: true, ..Searches::default() }
    }

    fn credential(&self) -> CredentialKind {
        CredentialKind::Subscription
    }

    fn provider(&self, args: FamilyArgs) -> Result<Arc<dyn Provider>, FamilyError> {
        let FamilyCredential::Subscription(subscription) = args.credential else {
            return Err(FamilyError::WrongCredential);
        };
        let (account, quota) = bound(subscription.account);
        let releases = self.releases.get_or_init(|| {
            CodexReleases::new(self.releases_url.clone(), args.services_http.clone(), args.clock.clone())
        });
        let mut config = CodexConfig::new(account, releases.clone());
        config.searches = args.searches;
        let provider = CodexProvider::new(config, subscription.pool, quota, args.http, args.clock);
        Ok(Arc::new(provider))
    }

    fn image_shape(&self, _: Option<&str>) -> Option<ImageShape> {
        Some(ImageShape::Chatgpt)
    }
}

/// The `grok-build` family: Grok accounts on the chat proxy of Grok's own
/// CLI, signed in by device authorization at `auth.x.ai`.
struct GrokBuildFamily {
    /// The newest stable Grok CLI release, one for the whole backend, made
    /// with the client and clock of the first provider's arguments: the
    /// backend's shared services', the same for every provider.
    releases: OnceLock<GrokReleases>,
}

impl GrokBuildFamily {
    fn new() -> Self {
        Self {
            releases: OnceLock::new(),
        }
    }
}

impl ProviderFamily for GrokBuildFamily {
    fn searches(&self) -> Searches {
        Searches { web: true, x: true, images: true, videos: true }
    }

    fn credential(&self) -> CredentialKind {
        CredentialKind::Subscription
    }

    fn provider(&self, args: FamilyArgs) -> Result<Arc<dyn Provider>, FamilyError> {
        let FamilyCredential::Subscription(subscription) = args.credential else {
            return Err(FamilyError::WrongCredential);
        };
        let (account, quota) = bound(subscription.account);
        let releases = self.releases.get_or_init(|| {
            let url = GrokReleases::URL.parse().expect("the pointer URL parses");
            GrokReleases::new(url, args.services_http.clone(), args.clock.clone())
        });
        let mut config = GrokConfig::new(account, releases.clone());
        config.searches = args.searches;
        let provider = GrokProvider::new(config, subscription.pool, quota, args.http, args.clock);
        Ok(Arc::new(provider))
    }

    fn image_shape(&self, _: Option<&str>) -> Option<ImageShape> {
        Some(ImageShape::Grok)
    }

    fn video_shape(&self, _: Option<&str>) -> Option<VideoShape> {
        Some(VideoShape::Grok)
    }
}

/// The `claude-code` family: Claude accounts signed in by the Claude Code
/// CLI's own login, whose requests run the CLI on the device each account names.
pub struct ClaudeCodeFamily {
    /// The devices a sign-in and a usage probe run on, once the backend's
    /// shards started; a session's processes reach them through their core.
    devices: CliDevicesSlot,
    /// What the family keeps, which every provider it builds shares.
    state: Arc<FamilyState>,
    entrypoint: Option<String>,
}

impl ClaudeCodeFamily {
    fn new(devices: CliDevicesSlot, entrypoint: Option<String>) -> Self {
        Self {
            devices,
            state: Arc::default(),
            entrypoint,
        }
    }

    fn build(&self, args: FamilyArgs) -> Result<ClaudeCodeProvider, FamilyError> {
        let FamilyCredential::Subscription(subscription) = args.credential else {
            return Err(FamilyError::WrongCredential);
        };
        let (account, quota) = bound(subscription.account);
        let mut config = ClaudeCodeConfig::new(
            args.entry_id,
            args.label,
            account,
            self.devices.account_devices(),
            self.state.clone(),
        );
        config.searches = args.searches;
        config.cli_system_prompt = args.cli_system_prompt;
        config.entrypoint = self.entrypoint.clone();
        Ok(ClaudeCodeProvider::new(
            config,
            subscription.pool,
            quota,
            args.models_dev,
            args.clock,
        ))
    }
}

impl ProviderFamily for ClaudeCodeFamily {
    fn searches(&self) -> Searches {
        Searches { web: true, ..Searches::default() }
    }

    fn credential(&self) -> CredentialKind {
        CredentialKind::Subscription
    }

    fn provider(&self, args: FamilyArgs) -> Result<Arc<dyn Provider>, FamilyError> {
        Ok(Arc::new(self.build(args)?))
    }

    /// The CLI makes the requests, on the account's device.
    fn connects_through(&self) -> bool {
        false
    }

    fn keeps_cli_system_prompt(&self) -> bool {
        true
    }

    fn cli(&self) -> Option<&'static Cli> {
        Some(&jush_provider_claude_code::CLI)
    }

    fn process_runtime(
        &self,
        provider: Arc<dyn Provider>,
        placement: Rc<dyn Placement>,
    ) -> Option<Box<dyn ProviderRuntime>> {
        let provider: Arc<dyn std::any::Any + Send + Sync> = provider;
        let provider = provider.downcast::<ClaudeCodeProvider>().ok()?;
        Some(provider.process_runtime(placement))
    }

    fn login_accounts(
        &self,
        args: FamilyArgs,
    ) -> Option<Result<Box<dyn SubscriptionAccounts>, FamilyError>> {
        let devices = self.devices.account_devices()?;
        Some(
            self.build(args)
                .map(|provider| provider.login_accounts(devices)),
        )
    }
}

/// The `antigravity` family: Google accounts signed in by `agy`'s own login,
/// whose requests run `agy` on each account's device.
///
/// `antigravity-compat` is the same with sessions `agy` keeps, a use of `agy`
/// its terms name as permitted, so Settings warns of nothing before an account
/// is added.
pub struct AntigravityFamily {
    devices: CliDevicesSlot,
    sessions: Sessions,
}

impl AntigravityFamily {
    fn build(&self, args: FamilyArgs) -> Result<AntigravityProvider, FamilyError> {
        let FamilyCredential::Subscription(subscription) = args.credential else {
            return Err(FamilyError::WrongCredential);
        };
        let (account, quota) = bound(subscription.account);
        let config = AntigravityConfig {
            id: args.entry_id,
            display_name: args.label,
            account,
            devices: self.devices.account_devices(),
            searches: args.searches,
            sessions: self.sessions,
        };
        Ok(AntigravityProvider::new(
            config,
            subscription.pool,
            quota,
            args.models_dev,
            args.clock,
        ))
    }
}

impl ProviderFamily for AntigravityFamily {
    fn searches(&self) -> Searches {
        Searches { web: true, ..Searches::default() }
    }

    fn credential(&self) -> CredentialKind {
        CredentialKind::Subscription
    }

    fn provider(&self, args: FamilyArgs) -> Result<Arc<dyn Provider>, FamilyError> {
        Ok(Arc::new(self.build(args)?))
    }

    /// `agy` makes the requests, on the account's device.
    fn connects_through(&self) -> bool {
        false
    }

    /// Antigravity's terms call using it through third-party software a
    /// breach that may suspend the account.
    fn forbids_third_party(&self) -> bool {
        self.sessions == Sessions::Written
    }

    fn keeps_sessions(&self) -> bool {
        self.sessions == Sessions::Kept
    }

    /// `agy` also signs in with a refresh token another Antigravity app
    /// holds (`crates/provider-antigravity/src/login.rs`), which is no way of
    /// its own.
    fn login_methods(&self) -> &'static [LoginMethod] {
        match self.sessions {
            Sessions::Written => &[LoginMethod::Browser, LoginMethod::RefreshToken],
            Sessions::Kept => &[LoginMethod::Browser],
        }
    }

    fn cli(&self) -> Option<&'static Cli> {
        Some(&jush_provider_antigravity::CLI)
    }

    fn process_runtime(
        &self,
        provider: Arc<dyn Provider>,
        placement: Rc<dyn Placement>,
    ) -> Option<Box<dyn ProviderRuntime>> {
        let provider: Arc<dyn std::any::Any + Send + Sync> = provider;
        let provider = provider.downcast::<AntigravityProvider>().ok()?;
        Some(provider.process_runtime(placement))
    }

    fn login_accounts(
        &self,
        args: FamilyArgs,
    ) -> Option<Result<Box<dyn SubscriptionAccounts>, FamilyError>> {
        let devices = self.devices.account_devices()?;
        Some(
            self.build(args)
                .map(|provider| provider.login_accounts(devices)),
        )
    }
}

/// The lifetimes a provider crate declares.
fn lifetimes(known: &[&str]) -> Vec<CacheTtl> {
    known.iter().map(|ttl| lifetime(ttl)).collect()
}

/// A provider crate's lifetime constant.
fn lifetime(text: &str) -> CacheTtl {
    CacheTtl::try_from(text.to_owned()).expect("a provider's lifetime constant is a lifetime")
}

/// The account a subscription provider stands for and the store of its
/// quota. A provider without an account, such as one built to log in, can
/// neither infer nor probe, so its quota store is one held in memory that
/// nothing writes.
fn bound(account: Option<AccountBinding>) -> (Option<String>, Arc<dyn QuotaSnapshotStore>) {
    match account {
        Some(binding) => (Some(binding.credential_id), binding.quota),
        None => (None, Arc::new(MemorySnapshots::new())),
    }
}
