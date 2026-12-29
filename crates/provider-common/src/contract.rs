//! The provider contract (`crates/provider-common/src/lib.rs`): a shared
//! [`Provider`] for each entry and account, and a [`ProviderRuntime`] that runs
//! one session's requests on the user's core.

use std::{num::NonZeroU32, sync::Arc};

use jush_shared_types::{
    AccountSwitchCause, AgentAccount, Labels, AuthState, B64Bytes, MODEL_MEDIA_TYPES, Model, ModelMediaKind, ModelMediaType, ModelSelection, ModelWire, ProviderErrorDiagnostics,
    ProviderFailureFacts, ProviderModelList, QuotaWindow, QuotaWindowName, RuntimeState, ThinkingConfig, ThinkingForm,
    Timestamp,
    TokenUsage,
    model_accepts_media_type, model_media_type_for,
};
use futures_util::{
    future::{BoxFuture, LocalBoxFuture},
    stream::LocalBoxStream,
};
use tokio_util::sync::CancellationToken;

use crate::{
    ErrorCode, ProviderFailure, audio::AudioMaker, credentials::SubscriptionAccounts, images::ImageMaker,
    quota::ProviderQuota, realtime::RealtimeMaker, videos::VideoMaker,
};

/// One provider entry and account, shared by every user and request of the
/// entry. It is used from any thread: the backend's request handlers read its
/// status, models and quota, and each user's core builds runtimes from it.
///
/// It is `Any`, so its family tells its concrete type, as the family of a
/// provider whose CLI runs as a process does to build the runtime over the
/// backend's placement.
pub trait Provider: std::any::Any + Send + Sync {
    /// Whether the credential is present and usable. Never makes an
    /// inference request.
    fn auth_status(&self) -> BoxFuture<'_, AuthState>;

    /// Whether the provider can run requests.
    fn runtime_state(&self) -> RuntimeState;

    /// A fresh read of the provider's model directory.
    ///
    /// The provider keeps no catalog of its own: the backend's catalog cache is
    /// the only one (`crates/provider-registry/src/catalog_cache.rs`). A
    /// provider without a directory, whose entry lists its vendor's models from
    /// models.dev or the ones the user configured
    /// (`crates/provider-registry/src/catalog.rs`), lists none.
    fn list_models(&self) -> BoxFuture<'_, Result<ProviderModelList, CatalogError>> {
        Box::pin(async {
            Ok(ProviderModelList {
                models: Vec::new(),
                default_model_id: None,
                warnings: Vec::new(),
                source_fetched_at: Timestamp::UNIX_EPOCH,
                stale: false,
            })
        })
    }

    /// The models the key may call for a conversation, by the vendor's own
    /// list read through `http`, the entry's client; `None` for a provider
    /// whose vendor keeps no such list Jush trusts.
    ///
    /// The list takes models out of the vendor's models.dev list
    /// (`crates/provider-registry/src/catalog.rs`), and states how a model
    /// takes a reasoning level where the vendor's own list says so; it keeps
    /// no window or price facts.
    fn offered_models<'a>(&'a self, _http: &'a crate::ProviderHttp) -> BoxFuture<'a, Option<Result<Vec<OfferedModel>, String>>> {
        Box::pin(async { None })
    }

    /// What the directory [`list_models`](Self::list_models) would read depends
    /// on besides the entry, such as the client version the Codex catalog asks
    /// with.
    ///
    /// A kept catalog read under another revision is stale
    /// (`crates/provider-codex/src/models.rs`). Read without waiting; none for
    /// a directory that depends on the entry alone.
    fn catalog_revision(&self) -> Option<String> {
        None
    }

    /// Reads a failure record this provider produced. `received_at` is when the
    /// failure was received; a relative wait counts from it.
    fn read_failure(
        &self,
        diagnostics: &ProviderErrorDiagnostics,
        received_at: Timestamp,
    ) -> ProviderFailureFacts;

    /// The vendor quota of the provider's account, for a family that reports
    /// one.
    fn quota(&self) -> Option<&ProviderQuota> {
        None
    }

    /// The account operations of a subscription family.
    fn accounts(&self) -> Option<&dyn SubscriptionAccounts> {
        None
    }

    /// The image role of a provider that makes images.
    fn images(&self) -> Option<&dyn ImageMaker> {
        None
    }

    /// The video role of a provider that makes videos.
    fn videos(&self) -> Option<&dyn VideoMaker> {
        None
    }

    /// The audio role of a provider that makes audio.
    fn audio(&self) -> Option<&dyn AudioMaker> {
        None
    }

    /// The realtime role of a provider that opens live sessions.
    fn realtime(&self) -> Option<&dyn RealtimeMaker> {
        None
    }

    /// Builds a runtime for one session. The backend calls it on the core
    /// that will own the runtime.
    fn runtime(&self, env: RuntimeEnv) -> Result<Box<dyn ProviderRuntime>, RuntimeError>;
}

/// A model a vendor's own list offers to the key ([`Provider::offered_models`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfferedModel {
    pub id: String,
    /// How the model takes a reasoning level, when the vendor's list states
    /// it; models.dev's answer stands otherwise.
    pub thinking_form: Option<ThinkingForm>,
}

impl OfferedModel {
    /// A model the vendor lists with nothing said of its thinking.
    pub fn named(id: String) -> Self {
        Self { id, thinking_form: None }
    }
}

/// What the user's core gives a runtime it builds.
#[derive(Debug, Clone)]
pub struct RuntimeEnv {
    /// The core's HTTP client. A runtime never builds its own: hyper ties a
    /// pooled connection to the Tokio runtime that created it
    /// (`ARCHITECTURE.md`).
    pub http: crate::ProviderHttp,
}

/// Why a provider could not build a runtime.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RuntimeError {
    /// The provider runs its CLI as a process, which only a runtime over the
    /// backend's placement starts.
    #[error("{provider} needs a device that runs processes")]
    PlacementRequired { provider: String },
    /// The provider makes media and no text, so it runs no session.
    #[error("{provider} makes no text")]
    NoText { provider: String },
}

/// Why a provider's model directory could not be read. The backend shows the
/// message as the entry's warning and keeps its last catalog.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CatalogError {
    /// The account has no usable credential.
    #[error("{0}")]
    Unauthenticated(String),
    /// The directory did not answer, or refused.
    #[error("{0}")]
    Unavailable(String),
    /// The directory answered with a payload that cannot be read.
    #[error("{0}")]
    Invalid(String),
}

/// A session's inference runtime. It runs one request at a time: `run`
/// borrows the runtime until its stream is dropped. It lives on the user's
/// core and has no `Send` bound.
pub trait ProviderRuntime {
    /// Runs one inference attempt; see [`ProviderEvent`] for how a run ends.
    fn run(&mut self, request: InferenceRequest) -> ProviderRun<'_>;

    /// An independent runtime with the same configuration. It shares what the
    /// provider shares and none of this runtime's execution state.
    fn fresh(&self) -> Box<dyn ProviderRuntime>;

    /// A runtime for a compaction pass's summary request, which runs while
    /// this runtime is idle and extends its conversation's prefix.
    ///
    /// Defaults to [`fresh`](Self::fresh). A transport-stateful runtime such
    /// as Codex overrides this to share its kept WebSocket, continuation
    /// baseline and turn sticky-routing state without closing them when the
    /// compaction copy is disposed.
    fn for_compaction(&self) -> Box<dyn ProviderRuntime> {
        self.fresh()
    }

    /// Releases what outlives a run, such as a kept process.
    ///
    /// Releasing a process on another machine takes time, so closing is an
    /// explicit, awaited step. A runtime dropped without closing still has its
    /// process killed, without waiting.
    fn close(&mut self) -> LocalBoxFuture<'_, ()>;

    /// The session's action ended, such as a turn: nothing of it runs until its
    /// next request.
    ///
    /// A runtime that counts what runs, such as an agent's account under
    /// rotation (`crates/provider-registry/src/rotation.rs`), stops
    /// counting it; most runtimes have nothing to do.
    fn idle(&mut self) {}

    /// Takes now the account the session's next request of `model` runs on,
    /// for a runtime that gives each agent an account of its own
    /// (`crates/provider-registry/src/rotation.rs`), so that what shows the
    /// agent's account shows the one that request uses. `account` is the one
    /// the session keeps; the answer is the account to keep instead, or none
    /// when it stays. The request that follows names the account kept, and
    /// runs on it while it can. Most runtimes have no account of their own.
    fn next_account<'a>(
        &'a mut self,
        model: &'a ModelSelection,
        account: Option<&'a AgentAccount>,
    ) -> LocalBoxFuture<'a, Option<Option<AgentAccount>>> {
        let _ = (model, account);
        Box::pin(std::future::ready(None))
    }

    /// Whether [`prepare`](Self::prepare) readies anything, so the session
    /// builds the request it takes, reading the media its history replays,
    /// only for a runtime that uses it.
    fn prepares_ahead(&self) -> bool {
        false
    }

    /// Readies ahead what the session's next request needs, now that the
    /// request is known but for its input.
    ///
    /// `request` is that request without it, and `ahead` says what made it
    /// known (`crates/provider-claude-code/src/prepared.rs`). What it starts
    /// goes on by itself once the future ends, and a failure of it is the
    /// runtime's to log and forget: the request then does what it would have
    /// done. Most runtimes have nothing to ready.
    fn prepare(&mut self, request: InferenceRequest, ahead: Ahead) -> LocalBoxFuture<'_, ()> {
        let _ = (request, ahead);
        Box::pin(std::future::ready(()))
    }

    /// What the vendor accepts in one request of `model`, however few tokens
    /// it holds.
    fn request_limits(&self, model: &Model) -> RequestLimits;

    /// Who keeps what the model reads within its window.
    fn context_keeper(&self) -> ContextKeeper {
        ContextKeeper::Jush
    }

    /// Which recorded reasoning signatures or entries this runtime actually
    /// replays on its wire, shared with transcript estimation and compaction
    /// recovery so both use the runtime's exact replay rule.
    fn reasoning_replay(&self) -> ReasoningReplay {
        ReasoningReplay::ProviderScoped
    }

    /// The vendor-hosted searches this runtime declares for `request` after
    /// applying `request.web_search`. Default: none.
    fn effective_searches(&self, _request: &InferenceRequest) -> Searches {
        Searches::default()
    }

    /// Wire-protocol facts the provider's live catalog advertises for
    /// `model_id` (such as `configuration_update` effort switching and the
    /// persistent turn budget), or `None` when the provider has no live entry
    /// for `model_id`.
    fn model_wire(&self, _model_id: &str) -> Option<ModelWire> {
        None
    }
}

/// Which recorded reasoning signatures or entries a [`ProviderRuntime`] replays
/// on its wire.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ReasoningReplay {
    /// Replays signed `Thinking` blocks whose signature starts with this tag
    /// and reasoning `Opaque` blocks whose entries carry this owner (for
    /// example `"codex:"`, `"openai:"`, `"anthropic:"`, `"google:"`,
    /// `"grok-build:"`, or `"compatible:<entry_id>:"`).
    SignatureTag(String),
    /// Replays reasoning blocks carrying recorded entries owned by this
    /// provider (for example Claude Code's `"claude-code:"`).
    EntryOwner(&'static str),
    /// Never replays recorded reasoning (for example Chat Completions or
    /// Antigravity).
    None,
    /// Runtime does not advertise a wire tag (for example a relay wrapper or an
    /// unconfigured stub); callers scope reasoning to matching `provider_id`.
    #[default]
    ProviderScoped,
}

/// What made a session's next request known but for its input
/// (`crates/provider-claude-code/src/prepared.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ahead {
    /// A page opened the conversation.
    Opened,
    /// The user picked another model or effort in it, or another account of
    /// its provider in Settings, or the account its next request takes may
    /// have changed (`crates/provider-registry/src/rotation.rs`).
    Chosen,
    /// An action of the session ended, such as a turn: its history may have
    /// changed, and the token of a kept process may be about to expire.
    Ended,
}

/// Audio duration and decoded-size bounds a vendor enforces in one request,
/// separate from the model's token window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct AudioLimits {
    /// The longest single recording the vendor accepts, in seconds.
    pub max_clip_seconds: u64,
    /// The most decoded mono 16-bit PCM bytes across all recordings in one
    /// request, measured at [`Self::sample_rate`].
    pub max_combined_bytes: u64,
    /// The sample rate (Hz) the vendor hydrates recordings to when enforcing
    /// [`Self::max_combined_bytes`].
    pub sample_rate: u64,
}

impl AudioLimits {
    /// OpenAI Responses API's audio limits, shared by Codex: 20 minutes per
    /// recording and 64 MiB combined hydrated 24 kHz mono 16-bit PCM.
    pub const OPENAI_RESPONSES: Self = Self {
        max_clip_seconds: 20 * 60,
        max_combined_bytes: 64 * 1024 * 1024,
        sample_rate: 24_000,
    };

    /// Decoded mono 16-bit PCM bytes for a recording of `seconds` duration.
    pub fn hydrated_bytes(self, seconds: f64) -> u64 {
        if !seconds.is_finite() || seconds <= 0.0 {
            return 0;
        }
        let samples = (seconds * self.sample_rate as f64).ceil();
        if samples >= (u64::MAX / 2) as f64 {
            return u64::MAX;
        }
        (samples as u64).saturating_mul(2)
    }
}

/// What a vendor accepts in one request. A
/// limit the vendor does not document is none: a request it refuses for its
/// size fails with `request_too_large`, and is never compacted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct RequestLimits {
    /// The most bytes of a request body, as the vendor receives it.
    pub body_bytes: Option<u64>,
    /// The most images one request carries.
    pub images: Option<u32>,
    /// Per-recording and combined decoded audio limits, when the vendor
    /// enforces tighter audio bounds than the token window.
    #[serde(default)]
    pub audio: Option<AudioLimits>,
    /// The kinds of media the vendor's wire carries in a user's message.
    pub messages: MediaKinds,
    /// The kinds of media the vendor's wire carries in a tool result.
    pub tool_results: MediaKinds,
    /// Whether the endpoint is known to read WebP, so that a picture enters the
    /// transcript as one (`crates/agent-store/src/images.rs`). It never changes
    /// its form afterwards: a vendor's prompt cache, and Anthropic's signatures
    /// of thinking, hold only while it stays the same.
    #[serde(default)]
    pub webp: bool,
    /// The most bytes of text a tool result reaches the model with whole;
    /// the vendor shows only the start and the end of a longer one.
    pub tool_result_bytes: Option<usize>,
}

/// Which audio formats a wire carries when [`MediaKinds::audio`] is true.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AudioFormats {
    /// Every audio type in `MODEL_MEDIA_TYPES` (MP3, WAV, OGG, FLAC, AIFF, M4A).
    #[default]
    All,
    /// OpenAI Responses inline audio formats (MP3, WAV, OGG, M4A).
    Responses,
}

/// The kinds of media a provider's wire carries in one place of a request,
/// a message or a tool result. A provider names only what it carries, so it
/// never drops a medium silently: a medium of a kind it does not carry
/// reaches the model as its text.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct MediaKinds {
    pub image: bool,
    pub video: bool,
    pub audio: bool,
    pub document: bool,
    /// The audio format subset carried when `audio` is true.
    #[serde(default)]
    pub audio_formats: AudioFormats,
}

impl MediaKinds {
    /// No media at all.
    pub const NONE: Self = Self {
        image: false,
        video: false,
        audio: false,
        document: false,
        audio_formats: AudioFormats::All,
    };
    pub const IMAGES: Self = Self {
        image: true,
        ..Self::NONE
    };
    pub const IMAGES_AND_AUDIO: Self = Self {
        image: true,
        audio: true,
        audio_formats: AudioFormats::Responses,
        ..Self::NONE
    };
    pub const IMAGES_AND_DOCUMENTS: Self = Self {
        image: true,
        document: true,
        ..Self::NONE
    };
    pub const IMAGES_AUDIO_AND_DOCUMENTS: Self = Self {
        image: true,
        audio: true,
        document: true,
        audio_formats: AudioFormats::Responses,
        ..Self::NONE
    };
    /// Every kind.
    pub const ALL: Self = Self {
        image: true,
        video: true,
        audio: true,
        document: true,
        audio_formats: AudioFormats::All,
    };

    pub fn carries(self, kind: ModelMediaKind) -> bool {
        match kind {
            ModelMediaKind::Image => self.image,
            ModelMediaKind::Video => self.video,
            ModelMediaKind::Audio => self.audio,
            ModelMediaKind::Document => self.document,
        }
    }

    /// Whether the wire carries `media_type` here, accounting for wire-level
    /// audio format restrictions such as Responses rejecting FLAC and AIFF.
    pub fn carries_media_type(self, media_type: &str) -> bool {
        model_media_type_for(media_type).is_some_and(|entry| self.carries_entry(entry))
    }

    fn carries_entry(self, entry: &ModelMediaType) -> bool {
        if !self.carries(entry.kind) {
            return false;
        }
        match (entry.kind, self.audio_formats) {
            (ModelMediaKind::Audio, AudioFormats::Responses) => {
                crate::openai_request::RESPONSES_AUDIO_EXTENSIONS.contains(&entry.extension)
            }
            _ => true,
        }
    }

    /// Whether `model` reads `media_type` here: it accepts the type, and the
    /// wire carries it.
    pub fn reads(self, model: &Model, media_type: &str) -> bool {
        self.carries_media_type(media_type) && model_accepts_media_type(model, media_type)
    }

    /// The media types `model` reads in a tool result, as a job carries
    /// them (`crates/plugin-file/command/src/files.rs`); none when which
    /// types the model reads is unknown and the wire carries some.
    pub fn viewable(self, model: &Model) -> Option<Vec<String>> {
        if model.accepted_extensions.is_none() && self != Self::NONE {
            return None;
        }
        Some(
            MODEL_MEDIA_TYPES
                .iter()
                .filter(|entry| self.reads(model, entry.media_type))
                .map(|entry| entry.media_type.to_owned())
                .collect(),
        )
    }
}

impl RequestLimits {
    /// The OpenAI API's, which Codex's backend shares: a message carries
    /// images and PDFs (`input_file`). A compatible endpoint may read no WebP.
    pub const OPENAI: Self = Self {
        body_bytes: Some(512_000_000),
        images: Some(1_500),
        audio: None,
        messages: MediaKinds::IMAGES_AND_DOCUMENTS,
        tool_results: MediaKinds::NONE,
        webp: false,
        tool_result_bytes: None,
    };

    /// The Anthropic Messages API's for `model`, which Claude Code's CLI
    /// sends its history to: 32 MB, and 100 images when the model's context
    /// window is at most 200,000 tokens or unknown, 600 otherwise. A message
    /// carries images and PDFs. A compatible endpoint may read no WebP.
    pub fn anthropic_messages(model: &Model) -> Self {
        let images = if model.context_window <= 200_000 {
            100
        } else {
            600
        };
        Self {
            body_bytes: Some(32_000_000),
            images: Some(images),
            audio: None,
            messages: MediaKinds::IMAGES_AND_DOCUMENTS,
            tool_results: MediaKinds::NONE,
            webp: false,
            tool_result_bytes: None,
        }
    }

    /// Whether a picture may enter the transcript of `model` as WebP: its
    /// endpoint and the model read it.
    pub fn reads_webp(&self, model: &Model) -> bool {
        self.webp && model_accepts_media_type(model, "image/webp")
    }
}

/// The events of one run.
pub type ProviderRun<'a> = LocalBoxStream<'a, ProviderEvent>;

/// One inference request of a session.
#[derive(Debug, Clone)]
pub struct InferenceRequest {
    /// The owning session.
    pub session_id: String,
    /// The session a provider keys its prompt cache and its routing by, when it
    /// is not `session_id`.
    ///
    /// A side question sends its conversation's, so its request reads the
    /// conversation's cache. None for every other request. A provider whose
    /// session is state of its own, such as a CLI's resumed session, keeps
    /// `session_id` for that state.
    pub affinity: Option<String>,
    /// The conversation the request serves, whose ID an entry's headers
    /// fill in: the same for its agent, its subagents and its side
    /// questions. None for a request that serves none, such as a connection
    /// test.
    pub conversation: Option<String>,
    /// The turn the request belongs to; continuations inside a turn share it.
    pub turn_id: String,
    /// The labels of its agent's work, as the program gave them
    /// (`Block::labels`): the usage ledger keeps them with the call. Empty
    /// when none were given, and for a request of no session's, such as a
    /// title's. They never reach a vendor.
    pub labels: Labels,
    /// The assignment its agent works in, by the id of the message that opened it
    /// (`Block::assignment_id`): the usage ledger counts the call in that assignment.
    /// None for a request of no session's. It never reaches a vendor.
    pub assignment_id: Option<String>,
    /// This request, unique per attempt.
    pub request_id: String,
    pub model_id: String,
    /// The current model's output limit; null when the model names none.
    pub output_limit: Option<NonZeroU32>,
    /// The most output the request itself asks for, whatever the model's
    /// limit, such as a title request's; null for a turn.
    pub output_cap: Option<NonZeroU32>,
    pub system_prompt: String,
    /// The transcript as the model receives it.
    pub items: Arc<[InferenceItem]>,
    /// The replayed blocks that give `items`, in order: which items each gives
    /// and the entries a vendor kept on it
    /// (`crates/provider-claude-code/src/session.rs`).
    ///
    /// A request that is no session's, such as a title request, names none.
    pub blocks: Arc<[RequestBlock]>,
    pub tools: Arc<[ToolDefinition]>,
    pub thinking: Option<ThinkingConfig>,
    /// The pinned window-baseline thinking setting for providers that switch
    /// effort mid-window via in-band `ReasoningUpdate` items; when `None`,
    /// `thinking` is used as the request's top-level setting.
    pub baseline_thinking: Option<ThinkingConfig>,
    pub service_tier_id: Option<String>,
    /// How the request extends the session's earlier requests, for a vendor
    /// that caches only where a request marks it.
    pub prompt_cache: PromptCache,
    /// Cancels the run: it stops its work at once and ends without a further
    /// event.
    pub cancel: CancellationToken,
    /// The account the session's agent took under its entry's rotation,
    /// as its state keeps it; none before it took one, after a compaction,
    /// and for a request that is no session's (`crates/provider-registry/src/rotation.rs`).
    pub account: Option<AgentAccount>,
    /// What the request is for, which its usage ledger rows say
    /// (`crates/core-store/src/usage.rs`).
    pub purpose: RequestPurpose,
    /// The number of the session's agent in the conversation's tree, 0 for
    /// the root; none for a request that is no session's, such as a title
    /// request.
    pub agent: Option<u64>,
    /// Whether vendor-hosted web search may be offered for this request.
    /// Providers intersect this with their entry's Web Search setting so a
    /// subagent profile can turn vendor web search off without changing the
    /// entry for other agents.
    pub web_search: bool,
}

impl InferenceRequest {
    /// The session the provider keys its prompt cache, its routing and its
    /// conversation headers by: the affinity, else the session itself.
    pub fn cache_session(&self) -> &str {
        self.affinity.as_deref().unwrap_or(&self.session_id)
    }

    /// The hashes of the system prompt (including any provider-injected
    /// `prefix_addition`) and of the tool definitions (including any active
    /// vendor-hosted `searches`) the request sends, each the first 16 hex
    /// digits of a SHA-256: enough to tell two prompts apart, which the usage
    /// ledger and the log both say.
    pub fn prompt_hashes(&self, searches: Searches) -> (String, String) {
        use sha2::{Digest, Sha256};
        let short = |text: &str| -> String {
            let digest = Sha256::digest(text.as_bytes());
            digest[..8]
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect()
        };
        let system = short(&self.system_prompt);
        let mut tools: Vec<serde_json::Value> = self
            .tools
            .iter()
            .map(|tool| {
                serde_json::json!({
                    "name": tool.name,
                    "description": tool.description,
                    "inputSchema": tool.input_schema,
                })
            })
            .collect();
        if searches != Searches::default() {
            tools.push(serde_json::json!({
                "hostedSearches": {
                    "web": searches.web,
                    "x": searches.x,
                    "images": searches.images,
                    "videos": searches.videos,
                }
            }));
        }
        (system, short(&serde_json::Value::Array(tools).to_string()))
    }
}

/// What a request is for (`crates/core-store/src/usage.rs`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub enum RequestPurpose {
    /// A request of a session's turn: its first, a continuation or a retry.
    Turn,
    /// A compaction pass's summary request.
    Compaction,
    /// A small request beside a conversation, by the name whoever asks gives
    /// what it is for, such as `title`.
    Small(String),
}

impl RequestPurpose {
    /// The purpose as the ledger stores it.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Turn => "turn",
            Self::Compaction => "compaction",
            Self::Small(name) => name,
        }
    }

    /// Whether a request of this purpose is one of its session's turn's:
    /// a small request beside the conversation belongs to none.
    pub fn belongs_to_turn(&self) -> bool {
        matches!(self, Self::Turn | Self::Compaction)
    }
}

/// How a request extends the session's earlier requests.
///
/// A vendor finds what it has cached only when a request begins with exactly
/// what an earlier one sent. So each request of a session begins with the
/// session's previous request, byte for byte, in the provider's own format, and
/// only new content follows. Jush never rewrites what it has sent.
///
/// What changes the prefix:
///
/// - a compaction;
/// - a model switch (a vendor keeps one cache per model);
/// - an edit;
/// - a change of the thinking setting;
/// - an edit of a configured model's accepted file types;
/// - a Jush release that changes the system prompt, the tools or the request
///   format.
///
/// What does not:
///
/// - `retry` and `resume`: they cut the history back to an earlier request.
/// - A change of the output limit or the service tier, which no vendor counts
///   in the cached prefix.
///
/// The prompt and the tools hold no time, id, device or state, and a body holds
/// no request id or time, which would break the prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub enum PromptCache {
    /// A request that is no session's, such as a title request or a
    /// connection test: no later request extends it, and it extends none, so
    /// nothing is cached for it.
    Off,
    /// A request of a session, a summary request included. Its first
    /// `answered_items` items are what the session's latest answered request
    /// carried; none when no request was answered since the last compaction
    /// or clear. Its first `shared_context_items` items are leading static
    /// context blocks placed ahead of the opening user message so sibling
    /// sessions can share a prefix cache breakpoint before diverging.
    Session {
        answered_items: usize,
        #[serde(default)]
        shared_context_items: usize,
    },
}

impl InferenceRequest {
    /// The output limit a provider sends: the model's limit, lowered to the
    /// request's cap, or the cap alone when the model has no limit; null
    /// when neither is set.
    pub fn max_output_tokens(&self) -> Option<NonZeroU32> {
        match (self.output_limit, self.output_cap) {
            (Some(limit), Some(cap)) => Some(limit.min(cap)),
            (limit, cap) => limit.or(cap),
        }
    }
}

/// One replayed block of a request: the range of the request's items it gives,
/// and the entries of the vendor's own record of the session that a provider
/// kept on it, as the provider gave them ([`ProviderEvent::Entries`]).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct RequestBlock {
    pub items: std::ops::Range<usize>,
    pub entries: Vec<jush_shared_types::Entry>,
    /// Compaction kept the block after a summary, which replaced the history
    /// its entries were written after: what an entry recorded of that history,
    /// such as the reasoning the vendor checks against it or the size of the
    /// call that wrote it, no longer holds.
    pub kept_past_summary: bool,
    /// Whose words the block's one item is, when Jush added the block to the
    /// conversation as context; none for every other block.
    #[serde(default)]
    pub context: Option<ContextAuthor>,
}

/// Whose words a context block holds, for a provider whose vendor gives the
/// harness a voice of its own beside the user's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ContextAuthor {
    /// The user's or their project's: instructions, pinned documents and what
    /// they asked aside.
    User,
    /// Jush's own: the machine, the capabilities, the skills and the time.
    Harness,
}

/// One entry of the transcript as a provider replays it. Its media hold
/// their bytes, or an image's or a video's URL, and never a reference.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub enum InferenceItem {
    UserMessage {
        content: Vec<UserPart>,
    },
    /// A steer or an agent message that joined the running turn.
    UserSteer {
        content: Vec<UserPart>,
    },
    /// Harness-authored developer instructions appended mid-transcript (such
    /// as persistent-mode guidance and turn deadlines). Responses providers
    /// encode this with `role: "developer"`; providers without mid-transcript
    /// developer messages send it as user text.
    DeveloperContext {
        text: String,
    },
    /// An in-band reasoning-effort transition recorded mid-window so models
    /// that support `configuration_update` keep their top-level baseline
    /// pinned. Providers that do not support in-band updates ignore it.
    ReasoningUpdate {
        effort: String,
    },
    AssistantText {
        model_id: String,
        text: String,
    },
    /// Reasoning with the vendor's signature when it signed it.
    ///
    /// A provider replays only signatures it recognizes as its vendor's, since
    /// a vendor refuses one it did not sign. The `openai` family tags by its
    /// entry's vendor, because OpenAI and xAI speak one API but sign apart.
    AssistantThinking {
        model_id: String,
        text: String,
        signature: Option<String>,
        /// Compaction kept it after a summary, which replaced the history it
        /// followed.
        ///
        /// A provider whose vendor checks reasoning against that history leaves
        /// it out (`crates/provider-anthropic-api/src/request.rs`).
        kept_past_summary: bool,
    },
    /// A step the vendor ran on its side
    /// (`jush_shared_types::OpaqueBlock`), with every entry of its record.
    /// A provider sends only the entries it owns, as they came, and nothing
    /// of the step when it owns none.
    Opaque {
        model_id: String,
        entries: Vec<jush_shared_types::Entry>,
        /// As for [`Self::AssistantThinking`].
        kept_past_summary: bool,
    },
    ToolUse {
        model_id: String,
        tool_use_id: String,
        tool_name: String,
        /// The JSON value the provider supplied, or a string when it was not
        /// valid JSON.
        input: serde_json::Value,
    },
    ToolResult {
        tool_use_id: String,
        output: Vec<ResultPart>,
        is_error: bool,
    },
}

/// One part of a message or a steer as a request carries it. A reference
/// and an attachment record reach the model as the text that names them, and
/// so does a medium the request's model does not take or its wire does not
/// carry ([`RequestLimits::messages`]).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub enum UserPart {
    Text(String),
    Image(Medium),
    /// Only a model whose catalog marks video support receives one with
    /// its bytes.
    Video(Medium),
    /// A recording, always by its bytes.
    Audio(MediaBytes),
    /// A PDF, with the name the file came with.
    Document {
        bytes: MediaBytes,
        file_name: String,
    },
}

impl InferenceItem {
    /// The media the item holds the bytes of.
    pub fn media(&self) -> Vec<&MediaBytes> {
        match self {
            Self::UserMessage { content } | Self::UserSteer { content } => {
                content.iter().filter_map(UserPart::bytes).collect()
            }
            Self::ToolResult { output, .. } => output.iter().filter_map(ResultPart::bytes).collect(),
            _ => Vec::new(),
        }
    }
}

impl UserPart {
    fn bytes(&self) -> Option<&MediaBytes> {
        match self {
            Self::Image(Medium::Bytes(bytes))
            | Self::Video(Medium::Bytes(bytes))
            | Self::Audio(bytes)
            | Self::Document { bytes, .. } => Some(bytes),
            Self::Text(_) | Self::Image(Medium::Url(_)) | Self::Video(Medium::Url(_)) => None,
        }
    }
}

impl ResultPart {
    fn bytes(&self) -> Option<&MediaBytes> {
        match self {
            Self::Image(bytes) | Self::Video(bytes) | Self::Audio(bytes) | Self::Document { bytes, .. } => Some(bytes),
            Self::Text(_) => None,
        }
    }
}

/// A message's image or video as a request carries it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub enum Medium {
    Bytes(MediaBytes),
    /// A URL the vendor fetches.
    Url(String),
}

impl Medium {
    /// The medium, a message's `kind` of one, named in text where a wire
    /// does not give it to the model: as [`MediaBytes::unsent_text`] names its
    /// bytes, or `[video:https://example.com/demo.mp4]`.
    pub fn unsent_text(&self, kind: ModelMediaKind) -> String {
        match self {
            Self::Bytes(bytes) => bytes.unsent_text(),
            Self::Url(url) => format!("[{}:{url}]", kind.name()),
        }
    }
}

/// A medium's bytes and their media type.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct MediaBytes {
    pub data: B64Bytes,
    pub media_type: String,
}

impl MediaBytes {
    /// The medium named in text, where a wire does not give it to the model:
    /// `[video:video/mp4]`. Replay already turns a medium of a kind the wire
    /// does not carry into its text ([`RequestLimits`]), so a wire names one
    /// only where its vendor's format has no place for it, such as a video
    /// in MCP content.
    pub fn unsent_text(&self) -> String {
        let kind = ["image", "video", "audio"]
            .into_iter()
            .find(|kind| self.media_type.starts_with(&format!("{kind}/")))
            .unwrap_or("document");
        format!("[{kind}:{}]", self.media_type)
    }
}

/// One part of a tool's result as the tool returns it and as a request
/// carries it: text, or an image, a video, a recording or a document with
/// its bytes.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub enum ResultPart {
    Text(String),
    Image(MediaBytes),
    Video(MediaBytes),
    Audio(MediaBytes),
    Document {
        bytes: MediaBytes,
        file_name: String,
    },
}

/// A tool the model may call.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    /// The JSON Schema of the tool's input.
    pub input_schema: serde_json::Map<String, serde_json::Value>,
}

/// Whether `tools` offer the tool `name`; a call of any other names a tool
/// that is not there.
pub fn offers(tools: &[ToolDefinition], name: &str) -> bool {
    tools.iter().any(|tool| tool.name == name)
}

/// An event of a run.
///
/// A run ends after `Response`, after `Error`, after the last `ToolCall` of a
/// batch when the vendor needs the results before it can finish, or when its
/// request's token is cancelled. Cancellation ends it without a further event,
/// and dropping the stream is cancellation. Every failure is its `Error`;
/// nothing fails outside the stream.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub enum ProviderEvent {
    /// The model opened a reasoning block.
    ThinkingStart,
    ThinkingDelta(String),
    /// The vendor's signature over the reasoning, sent back with it later.
    ThinkingSignature(String),
    /// A step the vendor runs on its side, such as reasoning it sends only
    /// encrypted or a search at the vendor. An event that names the call id
    /// of a step of this run updates it; any other starts one.
    Opaque(OpaqueStep),
    TextDelta(String),
    /// The model opened a tool call. With its input pieces it is for
    /// display only: the agent runs a call only from its `ToolCall`, which
    /// follows with the whole input.
    ToolCallStart {
        tool_use_id: String,
        tool_name: String,
    },
    /// A piece of an opened call's input JSON, as the model writes it.
    ToolCallInput {
        tool_use_id: String,
        partial_json: String,
    },
    ToolCall(ToolCall),
    /// The run's end, with the usage of its final API call: the context the
    /// next request carries, never a total over the turn.
    ///
    /// None when the vendor reported no call's own usage; nothing stands in for
    /// it. An HTTP provider makes it with [`ProviderEvent::response`].
    Response(Option<TokenUsage>),
    /// How long the vendor keeps the prompt cache this run wrote and read,
    /// sent before the run's `Response` when the provider knows it: the
    /// lifetime its request asked for, the vendor's documented one when it
    /// asked for none, or the one the vendor reported writing. A run whose
    /// provider does not know it sends none.
    CacheLifetime(std::time::Duration),
    /// The run's failure; it is the run's last event.
    Error(ProviderFailure),
    /// The account the agent uses from this run on, sent before anything else
    /// of the run when it is not the one the request named.
    ///
    /// None when the entry's rotation gives the agent no account of its own.
    /// The session keeps it with its state
    /// (`crates/provider-registry/src/rotation.rs`).
    ///
    /// It never crosses a relay: the account stays with the lender.
    #[serde(skip)]
    Account(Option<AgentAccount>),
    /// The agent's account reached its limit and the request goes on with
    /// another account, which an `Account` event names next. It never
    /// crosses a relay.
    #[serde(skip)]
    AccountSwitch(AccountSwitch),
    /// Entries of the vendor's own record of the session that belong to one
    /// block.
    ///
    /// The agent keeps them on that block, after those it holds, and gives them
    /// back in the request's [`RequestBlock`]s
    /// (`crates/provider-claude-code/src/session.rs`). They change nothing the
    /// model sees in this run.
    Entries {
        of: EntriesOf,
        entries: Vec<jush_shared_types::Entry>,
    },
    /// One call to the vendor of a run that makes several, such as a Claude
    /// Code run in which the CLI calls the vendor more than once.
    ///
    /// It is for the usage ledger, which keeps a row per call; the agent reads
    /// nothing of it. A run's first call starts with the run, and a call no
    /// `Ended` reports is ended by the run's end
    /// (`crates/core-store/src/usage.rs`).
    Call(CallEvent),
}

/// What a run tells the usage ledger of one of its calls.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub enum CallEvent {
    /// A call starts; the run's first call already started with the run.
    Started,
    /// The call that started last ended.
    Ended(VendorCall),
    /// How many bytes of a request's body left for the vendor, for the call
    /// open now: its whole context, or only what is new. A provider whose
    /// requests a CLI makes does not know. It never crosses a relay.
    #[serde(skip)]
    Sent(u64),
    /// The windows of the account's quota the vendor reported with the call
    /// open now.
    ///
    /// Between a call's end and the next one's start, they are those reported
    /// with the call that ended last, as Claude Code's `rate_limit_event`
    /// follows its `message_stop`. They never cross a relay.
    #[serde(skip)]
    Observed(Vec<QuotaWindow>),
}

/// One call to the vendor as it ended: its own counts, never a sum over the
/// run's calls.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct VendorCall {
    /// The vendor's id of the call, such as a Messages API message id.
    pub vendor_id: Option<String>,
    /// The counts the vendor reported for the call; none when it reported
    /// none.
    pub usage: Option<TokenUsage>,
    /// The part of the cache write kept for an hour, 0 where the vendor has
    /// no such tier.
    pub cache_write_1h_tokens: u64,
    pub outcome: CallOutcome,
    /// The model that answered instead of the one asked, which the vendor
    /// routes the one asked to; none for an answer of the model asked, or
    /// of a snapshot or an alias's model, which is the model asked.
    pub rerouted_to: Option<String>,
}

impl VendorCall {
    /// The end of a run's one call by `last`, the run's last event.
    ///
    /// It is the response, with its usage, or the failure, with `usage`, what
    /// the vendor counted before it failed, if anything. None for an event that
    /// ends no run.
    pub fn ended_by(
        vendor_id: Option<String>,
        usage: Option<TokenUsage>,
        last: &ProviderEvent,
    ) -> Option<ProviderEvent> {
        let (usage, outcome) = match last {
            ProviderEvent::Response(usage) => (*usage, CallOutcome::Answered),
            ProviderEvent::Error(failure) => (usage, CallOutcome::Refused(failure.code.clone())),
            _ => return None,
        };
        Some(ProviderEvent::Call(CallEvent::Ended(Self {
            vendor_id,
            usage,
            cache_write_1h_tokens: 0,
            outcome,
            rerouted_to: None,
        })))
    }

    /// A call the vendor refused with `code` before it answered, counting
    /// nothing, such as one refused for its token and sent again.
    pub fn refused(code: Option<ErrorCode>) -> ProviderEvent {
        ProviderEvent::Call(CallEvent::Ended(Self {
            vendor_id: None,
            usage: None,
            cache_write_1h_tokens: 0,
            outcome: CallOutcome::Refused(code),
            rerouted_to: None,
        }))
    }
}

/// How a call to the vendor ended.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub enum CallOutcome {
    Answered,
    /// The vendor refused it, or its filter stopped the reply it was
    /// writing, with the failure's code when it has one.
    Refused(Option<ErrorCode>),
}

impl ProviderEvent {
    /// The run's end with the usage the vendor sent for it, if any.
    ///
    /// A response without usage logs an error naming the provider and the
    /// model: the vendor left out what it is asked for, and the context
    /// estimate and the usage ledger go without this response's counts.
    pub fn response(usage: Option<TokenUsage>, provider: &str, model: &str) -> Self {
        if usage.is_none() {
            tracing::error!(
                event = "usage.missing",
                provider,
                model,
                "the vendor sent no usage for a response; the response reports none"
            );
        }
        Self::Response(usage)
    }

    /// Whether the event is output the model wrote in this run: reasoning, text
    /// or a tool call, whole or in pieces.
    ///
    /// The run's usage, cache lifetime and failure, the agent's account and the
    /// vendor's record of the session are bookkeeping, which writes nothing of the answer. A
    /// usage limit after only those still sends the request again on another
    /// account (`crates/provider-registry/src/rotation.rs`).
    pub fn is_output(&self) -> bool {
        match self {
            Self::ThinkingStart
            | Self::ThinkingDelta(_)
            | Self::ThinkingSignature(_)
            | Self::Opaque(_)
            | Self::TextDelta(_)
            | Self::ToolCallStart { .. }
            | Self::ToolCallInput { .. }
            | Self::ToolCall(_) => true,
            Self::Response(_)
            | Self::CacheLifetime(_)
            | Self::Error(_)
            | Self::Account(_)
            | Self::AccountSwitch(_)
            | Self::Entries { .. }
            | Self::Call(_) => false,
        }
    }
}

/// An agent's move to another account: why, the accounts by their labels, and
/// for a used-up account the window that was used up and when it can be used
/// again, when known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountSwitch {
    pub cause: AccountSwitchCause,
    pub from: String,
    pub to: String,
    pub window: Option<QuotaWindowName>,
    pub resets_at: Option<Timestamp>,
}

/// Who keeps what the model reads within the model's window.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ContextKeeper {
    /// Jush sends the history, and compacts it.
    #[default]
    Jush,
    /// The vendor's harness holds the history, and compacts it: Jush never
    /// does, but to leave for a model of a smaller window.
    Vendor,
}

/// The block entries belong to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub enum EntriesOf {
    /// The block that gives the item at this index of the run's request.
    Item(usize),
    /// The block the run's events wrote at this position, counting from 0.
    ///
    /// - A thinking start writes a block, and so does a vendor's step that
    ///   starts.
    /// - A text piece writes one unless text was the last block written.
    /// - A reasoning piece writes one unless open reasoning was.
    /// - A tool call writes one.
    Output(usize),
}

/// The last output block kind a run wrote, for [`OutputBlocks`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LastOutputBlock {
    Thinking { signed: bool },
    Text { open: bool },
    Other,
}

/// Counts the [`EntriesOf::Output`] positions a run's [`ProviderEvent`]s write,
/// mirroring the agent's transcript block creation and tail-text completion
/// rules so every CLI provider shares one implementation.
#[derive(Debug, Default)]
pub struct OutputBlocks {
    written: usize,
    last: Option<LastOutputBlock>,
    turn_id: Option<String>,
    opaque_calls: std::collections::HashSet<String>,
}

impl OutputBlocks {
    /// Starts a new run in `turn_id`, resetting per-run counts and clearing
    /// seen opaque `call_id`s when the turn changes.
    pub fn begin_run(&mut self, turn_id: &str) {
        if self.turn_id.as_deref() != Some(turn_id) {
            self.turn_id = Some(turn_id.to_owned());
            self.opaque_calls.clear();
        }
        self.written = 0;
        self.last = None;
    }

    /// Notes `event` as the run yields it, returning the [`EntriesOf::Output`]
    /// index if `event` opened a new block.
    pub fn observe(&mut self, event: &ProviderEvent) -> Option<usize> {
        if matches!(event, ProviderEvent::Entries { .. }) {
            return None;
        }
        // Any event except more text or a thinking signature completes open
        // text (`agent-session`'s `completes_text`).
        if !matches!(
            event,
            ProviderEvent::TextDelta(_) | ProviderEvent::ThinkingSignature(_)
        ) && let Some(LastOutputBlock::Text { open }) = &mut self.last
        {
            *open = false;
        }
        match event {
            ProviderEvent::ThinkingStart => {
                Some(self.push(LastOutputBlock::Thinking { signed: false }))
            }
            ProviderEvent::ThinkingDelta(_) => {
                if self.last != Some(LastOutputBlock::Thinking { signed: false }) {
                    Some(self.push(LastOutputBlock::Thinking { signed: false }))
                } else {
                    None
                }
            }
            ProviderEvent::ThinkingSignature(_) => {
                if let Some(LastOutputBlock::Thinking { signed }) = &mut self.last {
                    *signed = true;
                }
                None
            }
            ProviderEvent::Opaque(step) => match &step.call_id {
                Some(id) if !self.opaque_calls.insert(id.clone()) => None,
                _ => Some(self.push(LastOutputBlock::Other)),
            },
            ProviderEvent::TextDelta(_) => {
                if self.last != Some(LastOutputBlock::Text { open: true }) {
                    Some(self.push(LastOutputBlock::Text { open: true }))
                } else {
                    None
                }
            }
            ProviderEvent::ToolCall(_) => Some(self.push(LastOutputBlock::Other)),
            _ => None,
        }
    }

    /// The position of the latest block written in this run, if any.
    pub fn last(&self) -> Option<usize> {
        self.written.checked_sub(1)
    }

    fn push(&mut self, kind: LastOutputBlock) -> usize {
        self.last = Some(kind);
        let index = self.written;
        self.written += 1;
        index
    }
}

/// The vendor's own searches an entry's models use: those its vendor has
/// and the user turned on (`crates/provider-registry/src/entry.rs`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Searches {
    pub web: bool,
    pub x: bool,
    /// The searches look at the images they find.
    pub images: bool,
    /// The X search watches the videos it finds.
    pub videos: bool,
}

impl Searches {
    /// Applies a per-request `web_search` override, turning image
    /// understanding off as well when neither web nor X search remains on.
    pub fn with_web(mut self, web_search: bool) -> Self {
        self.web &= web_search;
        if !self.web && !self.x {
            self.images = false;
        }
        self
    }
}

/// A vendor's step as a run reports it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct OpaqueStep {
    /// The vendor's id of the step, which its later events name; none for a
    /// step the vendor gives whole.
    pub call_id: Option<String>,
    pub status: jush_shared_types::OpaqueStatus,
    pub view: jush_shared_types::OpaqueView,
    /// Entries of the vendor's record of the step, owned by the provider;
    /// an update adds its own after those the step holds.
    pub entries: Vec<jush_shared_types::Entry>,
}

/// A tool call the model requested.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct ToolCall {
    pub tool_use_id: String,
    pub tool_name: String,
    /// The JSON value the vendor supplied, or a string when it was not valid
    /// JSON.
    pub input: serde_json::Value,
}
