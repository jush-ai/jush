//! The OpenAI API provider: an `openai` entry, which sends its API key when it
//! has one.
//!
//! It speaks the Responses API or, for OpenAI-compatible endpoints, Chat
//! Completions, sending thinking back as each model of the entry wants it,
//! with the standard reading of its failure records. A session's Responses
//! requests share a WebSocket where the endpoint has one (`socket.rs`), so
//! each sends only what is new. The key also makes media:
//!
//! - an OpenAI or xAI vendor entry's key makes images;
//! - an xAI vendor entry's key makes videos;
//! - an OpenAI vendor entry's key makes speech.

mod audio;
mod files;
mod images;
mod models;
mod request;
mod run;
mod socket;
mod videos;

pub use audio::compatible_audio;

use std::sync::Arc;

use jush_provider_common::{
    InferenceRequest, OfferedModel, Provider, ProviderHttp, ProviderRun, ProviderRuntime,
    AudioLimits, ModelWires, RequestLimits, MediaKinds, RuntimeEnv, RuntimeError, Secret, endpoint_url, read_http_failure,
    audio::AudioMaker,
    files::Files,
    form::BodyForm,
    images::ImageMaker,
    media::MediaVendor,
    responses_socket::{KeptSocket, SocketPause},
    videos::VideoMaker,
};
use jush_shared_types::{
    AuthState, CacheTtl, Clock, Model, PERSISTENT_EFFORT, ProviderModel, ProviderErrorDiagnostics, ProviderFailureFacts,
    RuntimeState, Timestamp, WireApi,
};
use futures_util::{
    StreamExt,
    future::{BoxFuture, LocalBoxFuture},
};
use reqwest::{Url, header::HeaderValue};

use files::FilesApi;

/// The vendor of an entry that names none, a compatible API, as the
/// prefix of its reasoning items names it.
const COMPATIBLE: &str = "compatible";

/// The configuration of an `openai` entry, as the backend decoded it.
#[derive(Debug, Clone)]
pub struct OpenAiConfig {
    /// Sent when set: a compatible server of the user's own may take none.
    pub api_key: Option<Secret>,
    /// The API's base, such as `https://api.openai.com/v1`; `None` for that
    /// default. The provider appends the request's path unless the URL
    /// already ends with it.
    pub base_url: Option<Url>,
    pub wire: WireApi,
    /// How each of the entry's models wants its thinking sent back.
    pub models: ModelWires,
    /// The models.dev vendor the entry was added from, such as `openai` or
    /// `xai`; none for a compatible API.
    ///
    /// It names the owner of the reasoning items and other records the
    /// provider receives, so that each vendor replays only its own
    /// ciphertext, and an xAI entry's images are xAI's requests. A compatible
    /// API's records are its entry's alone, `entry_id`'s, since two such
    /// endpoints are two vendors.
    pub vendor_id: Option<String>,
    /// The entry's id.
    pub entry_id: String,
    /// The entry's name, which a step its vendor ran shows under.
    pub label: String,
    /// Whether the entry's key makes images, as its vendor's image shape
    /// says: an OpenAI or xAI key's does.
    pub makes_images: bool,
    /// Whether the entry's key makes videos, as its vendor's video shape
    /// says: an xAI key's does.
    pub makes_videos: bool,
    /// Whether the entry's key makes speech, as its vendor's audio shape
    /// says: an OpenAI key's does.
    pub makes_audio: bool,
    /// The prompt cache lifetime a session's requests ask for in
    /// `prompt_cache_options`; none sends no options, and the vendor keeps
    /// its default.
    pub cache_ttl: Option<CacheTtl>,
    /// Whether the endpoint's `…/models` lists every model the key may
    /// call, as OpenAI's own does; another vendor's may list fewer than it
    /// serves.
    pub lists_models: bool,
}

impl OpenAiConfig {
    /// The base URL of an entry that names none (`crates/provider-common/src/endpoint.rs`).
    pub const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";

    /// The lifetimes a Responses request asks for: OpenAI's for GPT-5.6 and
    /// later.
    pub const RESPONSES_CACHE_TTLS: [&str; 2] = ["30m", "12h"];

    /// The lifetimes a Chat Completions request asks for: Kimi's.
    pub const CHAT_CACHE_TTLS: [&str; 2] = ["5m", "1h"];

    /// Persistent is a separate mode, not among the fixed efforts models.dev
    /// lists. Offer it last so it never replaces the default fixed effort.
    pub fn complete_openai_catalog(model: &mut ProviderModel) {
        const ASTRA: &str = "gpt-6.3-astra";
        if model.id != ASTRA && !jush_provider_common::is_snapshot(&model.id, ASTRA) {
            return;
        }
        model.supports_reasoning = Some(true);
        let efforts = model.supported_thinking_efforts.get_or_insert_default();
        efforts.retain(|effort| effort != PERSISTENT_EFFORT);
        if efforts.is_empty() {
            efforts.extend(["low", "medium", "high", "xhigh", "max"].map(String::from));
        }
        efforts.push(PERSISTENT_EFFORT.to_owned());
    }
}

/// An `openai` entry, shared by every user and request of the entry.
pub struct OpenAiProvider {
    shared: Arc<Shared>,
    /// The key's image role, for an OpenAI or xAI entry with its key.
    images: Option<images::KeyImages>,
    /// The key's video role, for an xAI entry with its key.
    videos: Option<videos::KeyVideos>,
    /// The key's audio role, for an OpenAI entry with its key.
    audio: Option<audio::KeyAudio>,
}

/// What the provider and all its runtimes share.
struct Shared {
    authorization: Option<HeaderValue>,
    /// `…/models`, for an endpoint that lists the key's models.
    models_url: Option<Url>,
    /// Only nonstandard Responses endpoints can use Codex routing and
    /// advertise its persistent wire. A configuration change replaces this.
    gateway: Option<models::Gateway>,
    /// `<vendor>:`, the prefix of the reasoning items it receives.
    signature_tag: Arc<str>,
    /// The entry's name, which a step its vendor ran shows under.
    label: Arc<str>,
    url: Url,
    wire: WireApi,
    models: ModelWires,
    cache_ttl: Option<CacheTtl>,
    /// The images the entry's vendor holds as files, where it has files that
    /// a request can name.
    files: Option<Arc<Files>>,
    form: BodyForm,
    /// Whether the entry's requests are offered to a WebSocket.
    over_socket: bool,
    socket_pause: SocketPause,
    clock: Arc<dyn Clock>,
}

impl OpenAiProvider {
    pub fn new(config: OpenAiConfig, clock: Arc<dyn Clock>) -> Self {
        let base = config.base_url.unwrap_or_else(|| {
            Url::parse(OpenAiConfig::DEFAULT_BASE_URL).expect("the default base URL parses")
        });
        let gateway = (config.wire == WireApi::Responses && base.host_str() != Some("api.openai.com"))
            .then(models::Gateway::default);
        let path = match config.wire {
            WireApi::Responses => "/responses",
            WireApi::ChatCompletions => "/chat/completions",
        };
        let vendor = config.vendor_id.as_deref();
        let image_vendor = match vendor {
            Some("xai") => MediaVendor::Xai,
            _ => MediaVendor::OpenAi,
        };
        let images = config
            .api_key
            .clone()
            .filter(|_| config.makes_images)
            .map(|key| images::KeyImages::new(image_vendor, key, &base, clock.clone()));
        let videos = config
            .api_key
            .clone()
            .filter(|_| config.makes_videos)
            .map(|key| videos::KeyVideos::xai(key, &base, clock.clone()));
        let audio = config
            .api_key
            .clone()
            .filter(|_| config.makes_audio)
            .map(|key| audio::KeyAudio::openai(key, &base, clock.clone()));
        let signature_tag = Arc::from(match vendor {
            Some(vendor) => format!("{vendor}:"),
            None => format!("{COMPATIBLE}:{}:", config.entry_id),
        });
        let label = Arc::from(config.label.as_str());
        let authorization = config.api_key.as_ref().map(Secret::bearer);
        let files = authorization
            .clone()
            .and_then(|authorization| FilesApi::at(&base, authorization))
            .map(|api| Files::new(api, clock.clone()));
        Self {
            shared: Arc::new(Shared {
                authorization,
                models_url: config.lists_models.then(|| models::url(&base)),
                gateway,
                signature_tag,
                label,
                form: BodyForm::at(&endpoint_url(&base, path)),
                url: endpoint_url(&base, path),
                wire: config.wire,
                models: config.models,
                cache_ttl: config.cache_ttl,
                // Only the Responses API has one, and not at a vendor whose
                // files the entry names: Ark has none, and xAI's forgets each
                // response it gives with `store: false`, whatever its
                // documentation says, so a request on it could never go on.
                over_socket: config.wire == WireApi::Responses && files.is_none(),
                files,
                socket_pause: SocketPause::default(),
                clock,
            }),
            images,
            videos,
            audio,
        }
    }
}

impl Provider for OpenAiProvider {
    /// Whether the vendor accepts the entry's key, or its lack of one,
    /// shows on the first request.
    fn auth_status(&self) -> BoxFuture<'_, AuthState> {
        Box::pin(async {
            AuthState::Authenticated {
                account_label: None,
            }
        })
    }

    fn runtime_state(&self) -> RuntimeState {
        let message = match self.shared.wire {
            WireApi::Responses => "Uses the OpenAI Responses API",
            WireApi::ChatCompletions => "Uses the OpenAI Chat Completions API",
        };
        RuntimeState::Ready {
            message: Some(message.into()),
        }
    }

    fn offered_models<'a>(&'a self, http: &'a ProviderHttp) -> BoxFuture<'a, Option<Result<Vec<OfferedModel>, String>>> {
        Box::pin(async move {
            let url = self.shared.models_url.as_ref()?;
            let listed = models::list(http, url, self.shared.authorization.as_ref()).await;
            Some(listed.map(|ids| ids.into_iter().map(OfferedModel::named).collect()))
        })
    }

    fn images(&self) -> Option<&dyn ImageMaker> {
        self.images.as_ref().map(|images| images as &dyn ImageMaker)
    }

    fn videos(&self) -> Option<&dyn VideoMaker> {
        self.videos.as_ref().map(|videos| videos as &dyn VideoMaker)
    }

    fn audio(&self) -> Option<&dyn AudioMaker> {
        self.audio.as_ref().map(|audio| audio as &dyn AudioMaker)
    }

    fn read_failure(
        &self,
        diagnostics: &ProviderErrorDiagnostics,
        received_at: Timestamp,
    ) -> ProviderFailureFacts {
        read_http_failure(diagnostics, received_at)
    }

    fn runtime(&self, env: RuntimeEnv) -> Result<Box<dyn ProviderRuntime>, RuntimeError> {
        Ok(Box::new(OpenAiRuntime {
            shared: self.shared.clone(),
            http: env.http,
            socket: KeptSocket::default(),
            owns_socket: true,
        }))
    }
}

/// A session's runtime, which keeps its WebSocket between runs.
struct OpenAiRuntime {
    shared: Arc<Shared>,
    http: jush_provider_common::ProviderHttp,
    socket: KeptSocket,
    /// Whether closing the runtime closes `socket`: not in the copy a
    /// compaction pass borrows the session's with.
    owns_socket: bool,
}

impl ProviderRuntime for OpenAiRuntime {
    fn run(&mut self, request: InferenceRequest) -> ProviderRun<'_> {
        run::run(self.shared.clone(), self.http.clone(), self.socket.clone(), request).boxed_local()
    }

    fn fresh(&self) -> Box<dyn ProviderRuntime> {
        Box::new(OpenAiRuntime {
            shared: self.shared.clone(),
            http: self.http.clone(),
            socket: KeptSocket::default(),
            owns_socket: true,
        })
    }

    fn for_compaction(&self) -> Box<dyn ProviderRuntime> {
        Box::new(OpenAiRuntime {
            shared: self.shared.clone(),
            http: self.http.clone(),
            socket: self.socket.clone(),
            owns_socket: false,
        })
    }

    fn close(&mut self) -> LocalBoxFuture<'_, ()> {
        if self.owns_socket {
            self.socket.close();
        }
        Box::pin(async {})
    }

    /// The OpenAI API's, on either wire; a compatible vendor that takes less
    /// refuses a request as too large, which compaction answers.
    fn request_limits(&self, _model: &Model) -> RequestLimits {
        // Responses carries inline audio beside images and PDFs, and delivers
        // tool-result media in a follow-up user message; Chat Completions
        // carries images and PDFs only (`crates/provider-common/src/contract.rs`).
        let kinds = match self.shared.wire {
            WireApi::Responses => MediaKinds::IMAGES_AUDIO_AND_DOCUMENTS,
            WireApi::ChatCompletions => MediaKinds::IMAGES_AND_DOCUMENTS,
        };
        RequestLimits {
            audio: (self.shared.wire == WireApi::Responses)
                .then_some(AudioLimits::OPENAI_RESPONSES),
            messages: kinds,
            tool_results: kinds,
            webp: self.shared.form.webp(),
            ..RequestLimits::OPENAI
        }
    }

    fn reasoning_replay(&self) -> jush_provider_common::ReasoningReplay {
        match self.shared.wire {
            WireApi::Responses => jush_provider_common::ReasoningReplay::SignatureTag(
                self.shared.signature_tag.to_string(),
            ),
            WireApi::ChatCompletions => jush_provider_common::ReasoningReplay::None,
        }
    }
}
