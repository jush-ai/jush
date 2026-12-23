//! Models, the selection a conversation infers with, and token usage.
//!
//! # Selection
//!
//! A selection is built from a catalog model by one conversion
//! ([`ProviderModel::selection`](crate::ProviderModel::selection)). The backend
//! applies it before it sends the catalog to the web app and when a
//! conversation switches to the model.
//!
//! The conversation keeps its choices, the model, its thinking and its tier,
//! until the user changes them. The model's facts, its window, output limit,
//! thinking capabilities and file types, are its entry's catalog's as it states
//! them now: a session takes them when it opens and before each request, and
//! the backend applies them again to each request. A catalog that does not list
//! the model leaves its facts as they are, except an entry's configured list,
//! which names every model the entry serves and refuses the request.
//!
//! # File types
//!
//! The file types a model reads natively come from the input modalities its
//! catalog gives it, kind by kind, and not from models.dev's single attachment
//! flag, since most models it marks read images but no PDF. A request gives
//! the model a file natively only where its provider's wire carries the
//! file's kind (`RequestLimits` in `jush_provider_common`), so a model's list
//! never makes a provider drop a file.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{MAX_SAFE_INTEGER, Nullable};

/// A file type a model can read natively. Extensions omit the dot; `jpg` and `jpeg` are one format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum FileExtension {
    Png,
    Jpg,
    Jpeg,
    Gif,
    Webp,
    Pdf,
    Mp4,
    Mov,
    Webm,
    M4v,
    Mp3,
    Wav,
    Ogg,
    Flac,
    Aiff,
    M4a,
}

serde_plain::derive_display_from_serialize!(FileExtension);
serde_plain::derive_fromstr_from_deserialize!(FileExtension);

/// The image and document types a model can read natively.
pub const ATTACHMENT_FILE_EXTENSIONS: [FileExtension; 6] = [
    FileExtension::Png,
    FileExtension::Jpg,
    FileExtension::Jpeg,
    FileExtension::Gif,
    FileExtension::Webp,
    FileExtension::Pdf,
];

/// The image types, which a provider whose wire carries no document lists
/// alone.
pub const IMAGE_FILE_EXTENSIONS: [FileExtension; 5] = [
    FileExtension::Png,
    FileExtension::Jpg,
    FileExtension::Jpeg,
    FileExtension::Gif,
    FileExtension::Webp,
];

/// The types a catalog's input modalities give a model: `image` the image types, `pdf` the PDF,
/// `video` the video types, `audio` the audio types; `text`, and any other, none.
pub fn modality_extensions<'a>(modalities: impl IntoIterator<Item = &'a str>) -> Vec<FileExtension> {
    let mut extensions = Vec::new();
    for modality in modalities {
        match modality {
            "image" => extensions.extend(IMAGE_FILE_EXTENSIONS),
            "pdf" => extensions.push(FileExtension::Pdf),
            "video" => extensions.extend(VIDEO_FILE_EXTENSIONS),
            "audio" => extensions.extend(AUDIO_FILE_EXTENSIONS),
            _ => {}
        }
    }
    extensions
}

/// The video types, which only a model known to read video accepts.
pub const VIDEO_FILE_EXTENSIONS: [FileExtension; 4] = [
    FileExtension::Mp4,
    FileExtension::Mov,
    FileExtension::Webm,
    FileExtension::M4v,
];

/// The audio types, which only a model known to read audio accepts.
pub const AUDIO_FILE_EXTENSIONS: [FileExtension; 6] = [
    FileExtension::Mp3,
    FileExtension::Wav,
    FileExtension::Ogg,
    FileExtension::Flac,
    FileExtension::Aiff,
    FileExtension::M4a,
];

/// Whether a model whose catalog lists `accepted` reads `extension`
/// natively: yes, no, or unknown (`None`) when the catalog does not say.
/// Where Jush decides whether to give a file natively, only a yes counts.
pub fn file_extension_support(
    accepted: Option<&[FileExtension]>,
    extension: FileExtension,
) -> Option<bool> {
    let accepted = accepted?;
    let alias = match extension {
        FileExtension::Jpg => Some(FileExtension::Jpeg),
        FileExtension::Jpeg => Some(FileExtension::Jpg),
        _ => None,
    };
    let listed =
        accepted.contains(&extension) || alias.is_some_and(|alias| accepted.contains(&alias));
    Some(listed)
}

/// Whether `model` is known to read at least one image type.
pub fn model_accepts_images(model: &Model) -> bool {
    IMAGE_FILE_EXTENSIONS.into_iter().any(|extension| {
        file_extension_support(model.accepted_extensions.as_deref(), extension) == Some(true)
    })
}

/// Whether `model` is known to read at least one video type.
pub fn model_accepts_video(model: &Model) -> bool {
    VIDEO_FILE_EXTENSIONS.into_iter().any(|extension| {
        file_extension_support(model.accepted_extensions.as_deref(), extension) == Some(true)
    })
}

/// A model with its catalog facts, as a selection records it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Model {
    #[garde(length(chars, min = 1))]
    pub id: String,
    #[garde(skip)]
    pub name: String,
    /// Tokens; zero when the catalog does not know it.
    #[garde(skip)]
    pub context_window: u32,
    /// The most tokens one request may generate: a positive whole number, or
    /// null when no model-specific limit is known.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<u32>")]
    #[garde(range(min = 1))]
    pub output_limit: Option<u32>,
    #[garde(dive)]
    pub thinking: Vec<ThinkingCapability>,
    /// The types the model reads natively: `[]` for none, null when unknown.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<Vec<FileExtension>>")]
    #[garde(skip)]
    pub accepted_extensions: Option<Vec<FileExtension>>,
}

/// The model a conversation infers with and how: the provider entry, the
/// model with its facts, the thinking setting and the service tier. Every
/// block records the selection that was current when it was written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelSelection {
    #[garde(length(chars, min = 1))]
    pub provider_id: String,
    #[garde(dive)]
    pub model: Model,
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<ThinkingConfig>")]
    #[garde(dive)]
    pub thinking: Option<ThinkingConfig>,
    /// The service tier, such as the one the catalog marks Fast; null for the
    /// vendor's default.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    #[garde(length(chars, min = 1))]
    pub service_tier_id: Option<String>,
}

/// The thinking effort of a conversation's model settings that turns thinking
/// off (`crates/shared-types/src/catalog.rs`).
pub const THINKING_OFF: &str = "disabled";

/// The word an agent's commands say and take for [`THINKING_OFF`].
pub const EFFORT_OFF: &str = "off";

/// The catalog effort name for persistent reasoning, which is root-only and
/// never inherited or configured on subagents or small models.
pub const PERSISTENT_EFFORT: &str = "persistent";

/// Preferred fixed effort when clamping a persistent selection for a subagent
/// or small model; falls back to the highest non-persistent effort in the
/// model's capabilities when not offered.
const NON_PERSISTENT_FALLBACK: &str = "xhigh";

/// Preferred fixed effort when clamping a persistent selection for a
/// compaction summary request; falls back to the lowest non-persistent effort
/// in the model's capabilities when not offered.
const COMPACTION_PERSISTENT_EFFORT: &str = "low";

impl ModelSelection {
    /// The thinking effort the selection's thinking setting names, as a
    /// conversation's model settings show it: its effort, [`THINKING_OFF`]
    /// when thinking is off, and none without a setting. A token budget names
    /// no effort; no selection built from model settings has one.
    pub fn thinking_effort(&self) -> Option<&str> {
        match self.thinking.as_ref()? {
            ThinkingConfig::Adaptive { effort } | ThinkingConfig::Effort { effort, .. } => {
                Some(effort)
            }
            ThinkingConfig::Disabled {} => Some(THINKING_OFF),
            ThinkingConfig::Budget { .. } => None,
        }
    }

    /// Returns this selection unchanged unless it selects [`PERSISTENT_EFFORT`],
    /// in which case it clamps to `"xhigh"` when offered, else the highest
    /// non-persistent effort the model lists, else no thinking setting.
    pub fn without_persistent(self) -> Self {
        self.clamp_persistent(NON_PERSISTENT_FALLBACK, false)
    }

    /// Returns this selection unchanged unless it selects [`PERSISTENT_EFFORT`],
    /// in which case it clamps to `"low"` when offered, else the lowest
    /// non-persistent effort the model lists, else no thinking setting.
    pub fn without_persistent_low(self) -> Self {
        self.clamp_persistent(COMPACTION_PERSISTENT_EFFORT, true)
    }

    fn clamp_persistent(mut self, preferred: &str, prefer_lowest_fallback: bool) -> Self {
        if self.thinking_effort() != Some(PERSISTENT_EFFORT) {
            return self;
        }
        let replacement = self.model.thinking.iter().find_map(|capability| {
            let efforts = match capability {
                ThinkingCapability::Adaptive { efforts }
                | ThinkingCapability::Effort { efforts, .. } => efforts,
                ThinkingCapability::Budget { .. } | ThinkingCapability::Disabled {} => return None,
            };
            let chosen = efforts
                .iter()
                .find(|effort| effort.as_str() == preferred)
                .or_else(|| {
                    if prefer_lowest_fallback {
                        efforts
                            .iter()
                            .find(|effort| effort.as_str() != PERSISTENT_EFFORT)
                    } else {
                        efforts
                            .iter()
                            .rev()
                            .find(|effort| effort.as_str() != PERSISTENT_EFFORT)
                    }
                })?;
            Some(chosen.clone())
        });
        self.thinking = match (self.thinking, replacement) {
            (Some(ThinkingConfig::Adaptive { .. }), Some(effort)) => {
                Some(ThinkingConfig::Adaptive { effort })
            }
            (Some(ThinkingConfig::Effort { summary, .. }), Some(effort)) => {
                Some(ThinkingConfig::Effort { effort, summary })
            }
            _ => None,
        };
        self
    }
}

/// Whether a reasoning summary is asked for, and how detailed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingSummary {
    Auto,
    Concise,
    Detailed,
    Off,
    On,
}

serde_plain::derive_display_from_serialize!(ThinkingSummary);
serde_plain::derive_fromstr_from_deserialize!(ThinkingSummary);

/// How a model takes a reasoning level on the Messages API and on Gemini's
/// `generateContent`: `effort`, as the level itself (Anthropic's adaptive
/// thinking at the level, Gemini's thinking level of its name), or
/// `budget`, as the level's number of tokens. The variants carry no doc
/// comments of their own, which would make the schema a union that
/// `jush providers models` cannot take as an option.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingForm {
    #[default]
    Effort,
    Budget,
}

/// What a provider reads of the model a request names, beside the facts of
/// its selection: how its API wants thinking sent and sent back. models.dev
/// states both per model; a compatible entry's model holds them as the user
/// set them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModelWire {
    /// Messages and Gemini: how a reasoning level goes.
    pub thinking_form: ThinkingForm,
    /// Chat Completions: the model's earlier thinking goes back as
    /// `reasoning_content`, and an empty one on each tool-call message without
    /// thinking, as DeepSeek's thinking mode requires. A model that does not
    /// know the field may refuse it.
    pub interleaved_thinking: bool,
    /// Responses: whether the model accepts in-band `configuration_update`
    /// items to switch reasoning effort mid-window without invalidating the
    /// cached prefix.
    pub reasoning_effort_updates: bool,
    /// Persistent mode: turn time budget advertised by the catalog, in seconds.
    pub persistent_budget_seconds: Option<u32>,
}

/// One way a model can think, as its catalog offers it. Effort levels are the
/// vendor's words, such as `low` or `xhigh`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ThinkingCapability {
    Adaptive {
        #[garde(skip)]
        efforts: Vec<String>,
    },
    Budget {
        #[serde(deserialize_with = "Option::deserialize")]
        #[schemars(with = "Nullable<u32>")]
        #[garde(skip)]
        min_budget_tokens: Option<u32>,
        #[serde(deserialize_with = "Option::deserialize")]
        #[schemars(with = "Nullable<u32>")]
        #[garde(skip)]
        max_budget_tokens: Option<u32>,
        #[serde(deserialize_with = "Option::deserialize")]
        #[schemars(with = "Nullable<u32>")]
        #[garde(skip)]
        default_budget_tokens: Option<u32>,
    },
    Effort {
        #[garde(skip)]
        efforts: Vec<String>,
        #[garde(skip)]
        summaries: Vec<ThinkingSummary>,
        #[serde(deserialize_with = "Option::deserialize")]
        #[schemars(with = "Nullable<ThinkingSummary>")]
        #[garde(skip)]
        default_summary: Option<ThinkingSummary>,
    },
    /// Thinking can be turned off.
    Disabled {},
}

/// The thinking setting a selection makes, which each provider maps onto its
/// vendor's option.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ThinkingConfig {
    Adaptive {
        #[garde(skip)]
        effort: String,
    },
    Budget {
        #[garde(skip)]
        budget_tokens: u32,
    },
    Effort {
        #[garde(skip)]
        effort: String,
        #[serde(deserialize_with = "Option::deserialize")]
        #[schemars(with = "Nullable<ThinkingSummary>")]
        #[garde(skip)]
        summary: Option<ThinkingSummary>,
    },
    Disabled {},
}

/// The tokens one completed request used, as the provider reported them.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate,
)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TokenUsage {
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub input_tokens: u64,
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub output_tokens: u64,
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub cache_read_tokens: u64,
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub cache_write_tokens: u64,
}
