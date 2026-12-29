//! The request side of the OpenAI-shaped formats, shared by the providers that
//! build them.
//!
//! The formats are:
//!
//! - the Responses input, as the OpenAI API and the Codex backend each want a
//!   transcript replayed;
//! - the Chat Completions messages of OpenAI-compatible endpoints;
//! - the fields both formats spell alike.
//!
//! Each vendor's differences are a dialect, stated where the vendor's provider
//! builds its body.

use std::borrow::Cow;

use base64::{Engine, engine::general_purpose::STANDARD};
use jush_shared_types::{
    FileExtension, ModelMediaKind, ThinkingConfig, ThinkingSummary, model_media_type_for,
};
use serde::Serialize;

use crate::{
    InferenceItem, InferenceRequest, MediaBytes, Medium, ResultPart, Searches, ToolDefinition, UserPart,
    files::Named,
    wire::responses::{ReasoningItem, persistent::{self, Record}, split_tool_use_id},
};

/// The audio extensions accepted inline by OpenAI's Responses API and the
/// Codex backend (`input_audio` data URLs); FLAC and AIFF are rejected with
/// HTTP 400.
pub const RESPONSES_AUDIO_EXTENSIONS: [FileExtension; 4] = [
    FileExtension::Mp3,
    FileExtension::Wav,
    FileExtension::Ogg,
    FileExtension::M4a,
];

/// Whether `media_type` is accepted inline by Responses `input_audio`.
pub fn supports_responses_audio(media_type: &str) -> bool {
    model_media_type_for(media_type)
        .is_some_and(|entry| RESPONSES_AUDIO_EXTENSIONS.contains(&entry.extension))
}

/// The effort a Chat Completions request asks for as `reasoning_effort`.
/// These endpoints level thinking by effort only, so a token budget or
/// thinking turned off names none, and the field is left out.
pub fn reasoning_effort(thinking: Option<&ThinkingConfig>) -> Option<&str> {
    match thinking? {
        ThinkingConfig::Adaptive { effort } | ThinkingConfig::Effort { effort, .. } => Some(effort),
        ThinkingConfig::Budget { .. } | ThinkingConfig::Disabled {} => None,
    }
}

/// A session id as a Responses `prompt_cache_key`, which the API limits to
/// 64 characters (UTF-16 code units): a longer id becomes `session_` and its
/// [`short_hash`].
pub fn prompt_cache_key(session_id: &str) -> Cow<'_, str> {
    if session_id.encode_utf16().count() <= 64 {
        Cow::Borrowed(session_id)
    } else {
        Cow::Owned(format!("session_{}", short_hash(session_id)))
    }
}

/// On the Codex wire, Persistent lifts the fixed effort cap. A user turning
/// thinking off is a different choice and sends no reasoning field.
pub const CODEX_PERSISTENT_EFFORT: &str = "disabled";

/// An id that isn't header text can still name the session in the body.
pub fn session_header(cache_session: &str) -> Option<http::HeaderValue> {
    http::HeaderValue::from_str(&prompt_cache_key(cache_session)).ok()
}

/// The `prompt_cache_options` of a session's request that asks for a cache
/// lifetime, as OpenAI's Responses API (GPT-5.6 and later) and Kimi's Chat
/// Completions spell it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PromptCacheOptions<'a> {
    pub ttl: &'a str,
}

impl<'a> PromptCacheOptions<'a> {
    /// The options of `request` that asks for `ttl`: a session's request
    /// only, since no later request reads what another caches.
    pub fn of(request: &InferenceRequest, ttl: Option<&'a str>) -> Option<Self> {
        let session = matches!(request.prompt_cache, crate::PromptCache::Session { .. });
        ttl.filter(|_| session).map(|ttl| Self { ttl })
    }
}

/// FNV-1a over the UTF-16 code units of `text`, as lowercase hexadecimal
/// without leading zeros: the short hash of the ids Jush derives for a
/// vendor, such as a long session's cache key.
pub fn short_hash(text: &str) -> String {
    let mut hash: u32 = 2_166_136_261;
    for unit in text.encode_utf16() {
        hash ^= u32::from(unit);
        hash = hash.wrapping_mul(16_777_619);
    }
    format!("{hash:x}")
}

/// The `reasoning` of a Responses request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Reasoning<'a> {
    pub effort: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<ThinkingSummary>,
}

/// What a vendor's Responses endpoint makes of a summary turned off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SummaryOff {
    /// The field is left out; strict gateways refuse `reasoning.summary`
    /// whatever its value.
    Omitted,
    /// The summary is `auto`, as the Codex backend takes it.
    Auto,
}

/// The `reasoning` a Responses request asks for.
///
/// - None for a token budget or thinking turned off.
/// - Adaptive thinking at an effort, with an `auto` summary.
/// - The effort `none` alone.
/// - Otherwise the effort with the summary asked for, `auto` when unset.
pub fn responses_reasoning(
    thinking: Option<&ThinkingConfig>,
    off: SummaryOff,
) -> Option<Reasoning<'_>> {
    match thinking? {
        ThinkingConfig::Budget { .. } | ThinkingConfig::Disabled {} => None,
        ThinkingConfig::Adaptive { effort } => Some(Reasoning {
            effort,
            summary: Some(ThinkingSummary::Auto),
        }),
        ThinkingConfig::Effort { effort, summary } => {
            if effort == "none" {
                return Some(Reasoning {
                    effort,
                    summary: None,
                });
            }
            let summary = match (summary, off) {
                (Some(ThinkingSummary::Off), SummaryOff::Omitted) => None,
                (Some(ThinkingSummary::Off), SummaryOff::Auto) | (None, _) => {
                    Some(ThinkingSummary::Auto)
                }
                (Some(summary), _) => Some(*summary),
            };
            Some(Reasoning { effort, summary })
        }
    }
}

/// A tool definition in a Responses request.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ResponsesTool<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    name: &'a str,
    description: &'a str,
    parameters: &'a serde_json::Map<String, serde_json::Value>,
    /// `Some(None)` writes `strict: null`, as the Codex backend receives it.
    #[serde(skip_serializing_if = "Option::is_none")]
    strict: Option<Option<bool>>,
}

impl<'a> ResponsesTool<'a> {
    /// The tool, with `strict: null` when `strict_null`.
    pub fn new(tool: &'a ToolDefinition, strict_null: bool) -> Self {
        Self {
            kind: "function",
            name: &tool.name,
            description: &tool.description,
            parameters: &tool.input_schema,
            strict: strict_null.then_some(None),
        }
    }
}

/// How a vendor's Responses endpoint wants a transcript replayed.
#[derive(Clone, Copy)]
pub struct ResponsesDialect<'a> {
    /// The prefix the provider puts on the reasoning items it receives,
    /// which names its vendor; a thinking block signed by another vendor is
    /// not replayed.
    pub signature_tag: &'a str,
    pub assistant: AssistantReplay,
    pub reasoning: ReasoningReplay,
    pub tool_media: ToolMedia,
    /// The vendor's searches the request declares, whose recorded steps it
    /// sends back: a vendor may refuse a search's record without its tool.
    /// None for a provider that declares none and sends back every record.
    pub searches: Option<Searches>,
    /// When `Some`, maps each in-band `InferenceItem::ReasoningUpdate` catalog
    /// effort onto a Responses `configuration_update` wire effort.
    pub reasoning_updates: Option<fn(&str) -> &str>,
    /// Where the images the vendor holds as files are named.
    pub files: Option<&'a Named>,
}

/// How a replayed assistant message is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssistantReplay {
    /// Type, role and content only: relay gateways refuse anything else.
    Minimal,
    /// The hosted clock's timing items and assistant message phases are
    /// part of the input, including after a lost WebSocket continuation.
    Hosted,
    /// With `status: completed` and an id derived from the item's position,
    /// model and text, as the Codex backend receives it.
    Identified,
}

/// How a replayed reasoning item is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReasoningReplay {
    /// Its type, id, summary, content and encrypted content only: strict
    /// gateways refuse the fields a response adds, such as `status`.
    Replayable,
    /// Whole, with every field the vendor sent.
    Whole,
}

/// Where the images, videos and documents a tool returned go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolMedia {
    /// The tool's output is text, with a placeholder for each medium, and
    /// a user message after it carries the media: gateways drop or refuse
    /// media inside a tool's output.
    FollowUp,
    /// Images ride inside the tool's output; videos and documents are left
    /// out.
    Inline,
}

/// One item of a Responses request's `input`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum InputItem<'a> {
    Developer(DeveloperInput<'a>),
    ConfigurationUpdate(ConfigurationUpdateInput<'a>),
    User(UserInput<'a>),
    Assistant(AssistantInput<'a>),
    Reasoning(ReasoningItem),
    FunctionCall(FunctionCallInput<'a>),
    FunctionCallOutput(FunctionCallOutputInput<'a>),
    /// An item the vendor sent that Jush keeps whole, sent back as it came.
    Recorded(Recorded<'a>),
}

impl<'a> InputItem<'a> {
    /// A developer message carrying `text` as `input_text`, with a stable id
    /// derived from its content (used for the leading system prompt).
    pub fn developer(text: &'a str) -> Self {
        Self::Developer(DeveloperInput {
            kind: "message",
            role: "developer",
            id: Some(format!("msg_{}", short_hash(text))),
            content: [InputPart::InputText {
                text: Cow::Borrowed(text),
            }],
        })
    }

    /// A mid-transcript developer message carrying `text` as `input_text`,
    /// without an id so repeated retirement or renewal notices never collide.
    pub fn developer_context(text: &'a str) -> Self {
        Self::Developer(DeveloperInput {
            kind: "message",
            role: "developer",
            id: None,
            content: [InputPart::InputText {
                text: Cow::Borrowed(text),
            }],
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DeveloperInput<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    role: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    content: [InputPart<'a>; 1],
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConfigurationUpdateInput<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    reasoning: ConfigurationReasoning<'a>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
struct ConfigurationReasoning<'a> {
    effort: &'a str,
}

/// An item kept whole, written as its JSON text; two are one when their texts
/// are.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(transparent)]
pub struct Recorded<'a>(&'a serde_json::value::RawValue);

impl PartialEq for Recorded<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.0.get() == other.0.get()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UserInput<'a> {
    role: &'static str,
    content: Vec<InputPart<'a>>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AssistantInput<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    role: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    phase: Option<&'a str>,
    content: [OutputText<'a>; 1],
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OutputText<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    text: &'a str,
    annotations: [(); 0],
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FunctionCallInput<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<&'a str>,
    call_id: &'a str,
    name: &'a str,
    arguments: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FunctionCallOutputInput<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    call_id: &'a str,
    output: ToolOutput<'a>,
}

/// A tool's output: text, or parts when images ride inside it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum ToolOutput<'a> {
    Text(String),
    Parts(Vec<InputPart<'a>>),
}

/// One part of a user message or a tool's output.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InputPart<'a> {
    InputText {
        text: Cow<'a, str>,
    },
    InputImage {
        #[serde(flatten)]
        image: ImageSource<'a>,
        detail: &'static str,
    },
    InputAudio {
        audio_url: String,
    },
    InputFile {
        filename: &'a str,
        file_data: String,
    },
}

/// Where the vendor finds an image: a URL, its bytes as a data URL, or a file
/// it holds.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum ImageSource<'a> {
    #[serde(rename = "image_url")]
    Url(Cow<'a, str>),
    #[serde(rename = "file_id")]
    File(String),
}

/// The transcript as a Responses request's `input`, in `dialect`.
pub fn responses_input<'a>(
    request: &'a InferenceRequest,
    dialect: &ResponsesDialect<'_>,
) -> Vec<InputItem<'a>> {
    let hosted = dialect.assistant == AssistantReplay::Hosted;
    let clock = hosted.then(|| persistent::owner(dialect.signature_tag, &request.model_id));
    let mut blocks = request.blocks.iter().filter(|block| !block.entries.is_empty()).peekable();
    let mut input = Vec::with_capacity(request.items.len());
    // Jush pairs each call with its result. Stateless hosted replay instead
    // appends the model's complete output before answering any of its calls.
    let mut held: Option<Vec<InputItem<'a>>> = None;
    for (index, item) in request.items.iter().enumerate() {
        // A transcript edit may have removed the end of a response.
        if held.is_some() && matches!(item, InferenceItem::UserMessage { .. } | InferenceItem::UserSteer { .. } | InferenceItem::DeveloperContext { .. }) {
            input.extend(held.take().into_iter().flatten());
        }
        let mut release = false;
        let mut text = match item {
            InferenceItem::AssistantText { text, .. } => text.as_str(),
            _ => "",
        };
        let mut after = Vec::new();
        if let Some(owner) = &clock
            && let Some(block) = blocks.peek().filter(|block| block.items.start == index)
        {
            for entry in block.entries.iter().filter(|entry| entry.owner() == owner) {
                match entry.decode::<Record>() {
                    Ok(Record::HoldResults) => { held.get_or_insert_with(Vec::new); }
                    Ok(Record::ReleaseResults) => release = true,
                    Ok(Record::Before(raw)) => input.push(InputItem::Recorded(Recorded(raw))),
                    Ok(Record::After(raw)) => after.push(InputItem::Recorded(Recorded(raw))),
                    Ok(Record::Message { bytes, phase }) => {
                        // Adjacent assistant messages share a text block. A
                        // clipped block can end before a recorded boundary.
                        if !text.is_empty() {
                            let (part, rest) = text.split_at_checked(bytes).unwrap_or((text, ""));
                            input.push(assistant(part, None, None, phase));
                            text = rest;
                        }
                    }
                    Err(_) => {}
                }
            }
        }
        match item {
            InferenceItem::UserMessage { content } | InferenceItem::UserSteer { content } => {
                input.push(InputItem::User(UserInput {
                    role: "user",
                    content: responses_user_parts(content, dialect.files),
                }));
            }
            InferenceItem::DeveloperContext { text } => {
                input.push(InputItem::developer_context(text));
            }
            InferenceItem::ReasoningUpdate { effort } => {
                if let Some(map_effort) = dialect.reasoning_updates {
                    input.push(InputItem::ConfigurationUpdate(ConfigurationUpdateInput {
                        kind: "configuration_update",
                        reasoning: ConfigurationReasoning {
                            effort: map_effort(effort),
                        },
                    }));
                }
            }
            InferenceItem::AssistantText { model_id, .. } => {
                if !text.is_empty() || !hosted {
                    let (id, status) = match dialect.assistant {
                        AssistantReplay::Minimal | AssistantReplay::Hosted => (None, None),
                        AssistantReplay::Identified => {
                            let hash = short_hash(&format!("{index}:{model_id}:{text}"));
                            (Some(format!("msg_{hash}")), Some("completed"))
                        }
                    };
                    input.push(assistant(text, id, status, None));
                }
            }
            InferenceItem::AssistantThinking { signature, .. } => {
                let reasoning = signature
                    .as_deref()
                    .and_then(|signature| own_reasoning(signature, dialect.signature_tag));
                if let Some(item) = reasoning {
                    input.push(InputItem::Reasoning(match dialect.reasoning {
                        ReasoningReplay::Whole => item,
                        ReasoningReplay::Replayable => ReasoningItem {
                            extra: serde_json::Map::new(),
                            ..item
                        },
                    }));
                }
            }
            InferenceItem::Opaque { entries, .. } => {
                let own = || entries.iter().filter(|entry| entry.owner() == dialect.signature_tag);
                if dialect.searches.is_none_or(|searches| own().all(|entry| declared(entry, searches))) {
                    input.extend(own().map(|entry| InputItem::Recorded(Recorded(entry.value()))));
                }
            }
            InferenceItem::ToolUse {
                tool_use_id,
                tool_name,
                input: arguments,
                ..
            } => {
                let (call_id, item_id) = split_tool_use_id(tool_use_id);
                input.push(InputItem::FunctionCall(FunctionCallInput {
                    kind: "function_call",
                    id: item_id,
                    call_id,
                    name: tool_name,
                    arguments: tool_arguments(arguments),
                }));
            }
            InferenceItem::ToolResult {
                tool_use_id,
                output,
                ..
            } => {
                let (call_id, _) = split_tool_use_id(tool_use_id);
                push_tool_result(held.as_mut().unwrap_or(&mut input), call_id, output, dialect);
            }
        }
        input.append(&mut after);
        if release && let Some(mut results) = held.take() {
            input.append(&mut results);
        }
        // A deadline follows the whole input, including a call's result or
        // the last message of a summary.
        if let Some(owner) = &clock
            && let Some(block) = blocks.next_if(|block| block.items.end == index + 1)
        {
            for state in block.entries.iter().filter_map(jush_shared_types::Entry::turn) {
                if state.owner == *owner
                    && let Ok(persistent::State::Deadline(raw)) = serde_json::from_str(state.value.get())
                {
                    input.push(InputItem::Recorded(Recorded(raw)));
                }
            }
        }
    }
    if let Some(mut results) = held {
        input.append(&mut results);
    }
    input
}

fn assistant<'a>(text: &'a str, id: Option<String>, status: Option<&'static str>, phase: Option<&'a str>) -> InputItem<'a> {
    InputItem::Assistant(AssistantInput {
        kind: "message",
        role: "assistant",
        id,
        status,
        phase,
        content: [OutputText { kind: "output_text", text, annotations: [] }],
    })
}

/// Whether a recorded item is no search, or one of `searches`: OpenAI's and
/// xAI's web search call, xAI's X search calls, and its looks at an image or
/// a video.
fn declared(entry: &jush_shared_types::Entry, searches: Searches) -> bool {
    #[derive(serde::Deserialize)]
    struct Item<'a> {
        #[serde(rename = "type", borrow)]
        kind: Option<Cow<'a, str>>,
        #[serde(borrow)]
        name: Option<Cow<'a, str>>,
    }
    let Ok(item) = entry.decode::<Item>() else {
        return true;
    };
    match (item.kind.as_deref(), item.name.as_deref()) {
        (Some("web_search_call"), _) => searches.web,
        (Some("custom_tool_call"), Some(name)) if name.starts_with("x_") => searches.x,
        (Some("custom_tool_call"), Some("view_x_video")) => searches.videos,
        (Some("custom_tool_call"), Some("view_image")) => searches.images,
        _ => true,
    }
}

fn push_tool_result<'a>(
    input: &mut Vec<InputItem<'a>>,
    call_id: &'a str,
    output: &'a [ResultPart],
    dialect: &ResponsesDialect<'_>,
) {
    match dialect.tool_media {
        ToolMedia::FollowUp => {
            input.push(InputItem::FunctionCallOutput(FunctionCallOutputInput {
                kind: "function_call_output",
                call_id,
                output: ToolOutput::Text(tool_output_text(output)),
            }));
            let mut parts: Vec<InputPart<'_>> = output
                .iter()
                .filter_map(|part| match part {
                    ResultPart::Image(bytes) => Some(InputPart::InputImage {
                        image: image_bytes(bytes, dialect.files),
                        detail: "auto",
                    }),
                    ResultPart::Audio(bytes) => Some(responses_audio_part(bytes)),
                    ResultPart::Video(bytes) => Some(InputPart::InputText {
                        text: Cow::Owned(bytes.unsent_text()),
                    }),
                    ResultPart::Document { bytes, file_name } => Some(InputPart::InputFile {
                        filename: file_name,
                        file_data: data_url(bytes),
                    }),
                    ResultPart::Text(_) => None,
                })
                .collect();
            if !parts.is_empty() {
                let note = format!("[media returned by tool call {call_id}]");
                parts.insert(
                    0,
                    InputPart::InputText {
                        text: Cow::Owned(note),
                    },
                );
                input.push(InputItem::User(UserInput {
                    role: "user",
                    content: parts,
                }));
            }
        }
        ToolMedia::Inline => {
            let mut text_parts: Vec<Cow<'_, str>> = Vec::new();
            let mut media: Vec<InputPart<'_>> = Vec::new();
            for part in output {
                match part {
                    ResultPart::Text(text) => text_parts.push(Cow::Borrowed(text.as_str())),
                    ResultPart::Image(bytes) => media.push(InputPart::InputImage {
                        image: image_bytes(bytes, dialect.files),
                        detail: "auto",
                    }),
                    ResultPart::Audio(bytes) if supports_responses_audio(&bytes.media_type) => {
                        media.push(InputPart::InputAudio {
                            audio_url: data_url(bytes),
                        });
                    }
                    ResultPart::Audio(bytes)
                    | ResultPart::Video(bytes)
                    | ResultPart::Document { bytes, .. } => {
                        text_parts.push(Cow::Owned(bytes.unsent_text()));
                    }
                }
            }
            let text = text_parts.join("\n");
            let output = if media.is_empty() {
                ToolOutput::Text(text)
            } else {
                let mut parts = Vec::with_capacity(media.len() + 1);
                if !text.is_empty() {
                    parts.push(InputPart::InputText {
                        text: Cow::Owned(text),
                    });
                }
                parts.extend(media);
                ToolOutput::Parts(parts)
            };
            input.push(InputItem::FunctionCallOutput(FunctionCallOutputInput {
                kind: "function_call_output",
                call_id,
                output,
            }));
        }
    }
}

/// The reasoning item a thinking block's signature carries, when this
/// provider's vendor signed it: a signature without the tag, or one that is
/// not a reasoning item, belongs to another provider's transcript.
fn own_reasoning(signature: &str, tag: &str) -> Option<ReasoningItem> {
    crate::wire::responses::parse_reasoning_signature(signature, tag)
}

fn responses_audio_part(bytes: &MediaBytes) -> InputPart<'static> {
    if supports_responses_audio(&bytes.media_type) {
        InputPart::InputAudio {
            audio_url: data_url(bytes),
        }
    } else {
        InputPart::InputText {
            text: Cow::Owned(bytes.unsent_text()),
        }
    }
}

/// A user message's content as Responses parts: text as text, PDFs as
/// files, images as images, and supported recordings as audio.
fn responses_user_parts<'a>(content: &'a [UserPart], files: Option<&Named>) -> Vec<InputPart<'a>> {
    content
        .iter()
        .map(|part| match part {
            UserPart::Text(text) => InputPart::InputText {
                text: Cow::Borrowed(text),
            },
            UserPart::Document { bytes, file_name } => InputPart::InputFile {
                filename: file_name,
                file_data: data_url(bytes),
            },
            UserPart::Image(medium) => InputPart::InputImage {
                image: image_source(medium, files),
                detail: "auto",
            },
            UserPart::Video(medium) => InputPart::InputText {
                text: Cow::Owned(medium.unsent_text(ModelMediaKind::Video)),
            },
            UserPart::Audio(bytes) => responses_audio_part(bytes),
        })
        .collect()
}

/// One message of a Chat Completions request.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "role", rename_all = "lowercase")]
pub enum ChatMessage<'a> {
    System {
        content: &'a str,
    },
    User {
        content: ChatContent<'a>,
    },
    Assistant {
        /// `null` when the message is only tool calls.
        content: Option<String>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        tool_calls: Vec<ChatToolCall<'a>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reasoning_content: Option<String>,
    },
    Tool {
        tool_call_id: &'a str,
        content: String,
    },
}

/// A user message's content: plain text when it is only text, else parts.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum ChatContent<'a> {
    Text(String),
    Parts(Vec<ChatPart<'a>>),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChatPart<'a> {
    Text { text: Cow<'a, str> },
    ImageUrl { image_url: ImageUrl<'a> },
    File { file: FileData<'a> },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ImageUrl<'a> {
    #[serde(flatten)]
    image: ChatImageSource<'a>,
    detail: &'static str,
}

/// [`ImageSource`] by the names Chat Completions has for it. The one of a file
/// is Volcengine Ark's: OpenAI names no image's file here.
#[derive(Debug, Clone, PartialEq, Serialize)]
enum ChatImageSource<'a> {
    #[serde(rename = "url")]
    Url(Cow<'a, str>),
    #[serde(rename = "file_id")]
    File(String),
}

impl<'a> From<ImageSource<'a>> for ImageUrl<'a> {
    fn from(source: ImageSource<'a>) -> Self {
        let image = match source {
            ImageSource::Url(url) => ChatImageSource::Url(url),
            ImageSource::File(id) => ChatImageSource::File(id),
        };
        Self { image, detail: "auto" }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FileData<'a> {
    filename: &'a str,
    file_data: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChatToolCall<'a> {
    id: &'a str,
    #[serde(rename = "type")]
    kind: &'static str,
    function: ChatFunctionCall<'a>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChatFunctionCall<'a> {
    name: &'a str,
    arguments: String,
}

/// A tool definition in a Chat Completions request.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChatTool<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    function: ChatFunction<'a>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChatFunction<'a> {
    name: &'a str,
    description: &'a str,
    parameters: &'a serde_json::Map<String, serde_json::Value>,
}

impl<'a> From<&'a ToolDefinition> for ChatTool<'a> {
    fn from(tool: &'a ToolDefinition) -> Self {
        Self {
            kind: "function",
            function: ChatFunction {
                name: &tool.name,
                description: &tool.description,
                parameters: &tool.input_schema,
            },
        }
    }
}

/// The transcript as Chat Completions messages for model `model_id`: a system
/// message when the prompt is not blank, then consecutive assistant text and
/// tool calls as one assistant message, each tool result as a tool message.
///
/// With `interleaved_thinking` ([`ModelWire`](jush_shared_types::ModelWire)),
/// the thinking `model_id` wrote goes back as `reasoning_content` on the
/// assistant message it preceded, and an empty one on a tool-call message
/// without thinking. Thinking is read from `reasoning_content` only, so only
/// unsigned thinking of the same model goes back: another model's, or one
/// another API signed, is no reasoning this endpoint gave.
///
/// The images the vendor holds as files are named in `files`.
pub fn chat_messages<'a>(
    system_prompt: &'a str,
    items: &'a [InferenceItem],
    model_id: &str,
    interleaved_thinking: bool,
    files: Option<&Named>,
) -> Vec<ChatMessage<'a>> {
    let mut messages = Vec::new();
    if !jush_shared_types::is_blank(system_prompt) {
        messages.push(ChatMessage::System {
            content: system_prompt,
        });
    }
    let mut turn = AssistantTurn::default();
    for item in items {
        match item {
            InferenceItem::UserMessage { content } | InferenceItem::UserSteer { content } => {
                turn.flush(&mut messages, interleaved_thinking);
                messages.push(ChatMessage::User {
                    content: chat_user_content(content, files),
                });
            }
            InferenceItem::DeveloperContext { text } => {
                turn.flush(&mut messages, interleaved_thinking);
                messages.push(ChatMessage::User {
                    content: ChatContent::Text(text.clone()),
                });
            }
            InferenceItem::ReasoningUpdate { .. } => {}
            InferenceItem::AssistantText { text, .. } => {
                turn.open().content.push_str(text);
            }
            InferenceItem::ToolUse {
                tool_use_id,
                tool_name,
                input,
                ..
            } => {
                turn.open().tool_calls.push(ChatToolCall {
                    id: tool_use_id,
                    kind: "function",
                    function: ChatFunctionCall {
                        name: tool_name,
                        arguments: tool_arguments(input),
                    },
                });
            }
            InferenceItem::ToolResult {
                tool_use_id,
                output,
                ..
            } => {
                turn.flush(&mut messages, interleaved_thinking);
                messages.push(ChatMessage::Tool {
                    tool_call_id: tool_use_id,
                    content: tool_output_text(output),
                });
                push_tool_media(&mut messages, tool_use_id, output, files);
            }
            InferenceItem::AssistantThinking {
                model_id: thinker,
                text,
                signature,
                ..
            } => {
                if interleaved_thinking && signature.is_none() && thinker == model_id {
                    turn.think(text);
                }
            }
            InferenceItem::Opaque { .. } => {}
        }
    }
    turn.flush(&mut messages, interleaved_thinking);
    messages
}

/// The assistant message being assembled, and thinking that came before it.
#[derive(Default)]
struct AssistantTurn<'a> {
    open: Option<OpenAssistant<'a>>,
    /// Thinking not yet followed by assistant text or a tool call.
    pending_reasoning: String,
}

struct OpenAssistant<'a> {
    content: String,
    tool_calls: Vec<ChatToolCall<'a>>,
    reasoning: String,
}

impl<'a> AssistantTurn<'a> {
    /// The assistant message being assembled, opened with the thinking
    /// before it.
    fn open(&mut self) -> &mut OpenAssistant<'a> {
        let pending = &mut self.pending_reasoning;
        self.open.get_or_insert_with(|| OpenAssistant {
            content: String::new(),
            tool_calls: Vec::new(),
            reasoning: std::mem::take(pending),
        })
    }

    fn think(&mut self, text: &str) {
        match &mut self.open {
            Some(open) => open.reasoning.push_str(text),
            None => self.pending_reasoning.push_str(text),
        }
    }

    /// Ends the assistant message; thinking that no message followed goes
    /// with it, since it belonged to nothing the vendor will see.
    fn flush(&mut self, messages: &mut Vec<ChatMessage<'a>>, interleaved_thinking: bool) {
        self.pending_reasoning.clear();
        let Some(open) = self.open.take() else {
            return;
        };
        let reasoning_content = (interleaved_thinking
            && (!open.reasoning.is_empty() || !open.tool_calls.is_empty()))
        .then_some(open.reasoning);
        messages.push(ChatMessage::Assistant {
            content: (!open.content.is_empty()).then_some(open.content),
            tool_calls: open.tool_calls,
            reasoning_content,
        });
    }
}

/// A user message's content as Chat Completions parts, as plain text when
/// every part is text.
fn chat_user_content<'a>(content: &'a [UserPart], files: Option<&Named>) -> ChatContent<'a> {
    let mut parts = Vec::new();
    for part in content {
        match part {
            UserPart::Text(text) => parts.push(ChatPart::Text {
                text: Cow::Borrowed(text),
            }),
            UserPart::Document { bytes, file_name } => parts.push(ChatPart::File {
                file: FileData {
                    filename: file_name,
                    file_data: data_url(bytes),
                },
            }),
            UserPart::Image(medium) => parts.push(ChatPart::ImageUrl {
                image_url: image_source(medium, files).into(),
            }),
            UserPart::Video(medium) => parts.push(ChatPart::Text {
                text: Cow::Owned(medium.unsent_text(ModelMediaKind::Video)),
            }),
            UserPart::Audio(bytes) => parts.push(ChatPart::Text {
                text: Cow::Owned(bytes.unsent_text()),
            }),
        }
    }
    let texts: Option<Vec<&str>> = parts
        .iter()
        .map(|part| match part {
            ChatPart::Text { text } => Some(text.as_ref()),
            ChatPart::ImageUrl { .. } | ChatPart::File { .. } => None,
        })
        .collect();
    match texts {
        Some(texts) => ChatContent::Text(texts.join("\n")),
        None => ChatContent::Parts(parts),
    }
}

/// The images and documents a tool returned, in a user message after the
/// tool's output: a tool message is text only.
fn push_tool_media<'a>(
    messages: &mut Vec<ChatMessage<'a>>,
    tool_use_id: &str,
    output: &'a [ResultPart],
    files: Option<&Named>,
) {
    let mut parts: Vec<ChatPart<'_>> = output
        .iter()
        .filter_map(|part| match part {
            ResultPart::Image(bytes) => Some(ChatPart::ImageUrl {
                image_url: image_bytes(bytes, files).into(),
            }),
            ResultPart::Video(bytes) | ResultPart::Audio(bytes) => Some(ChatPart::Text {
                text: Cow::Owned(bytes.unsent_text()),
            }),
            ResultPart::Document { bytes, file_name } => Some(ChatPart::File {
                file: FileData {
                    filename: file_name,
                    file_data: data_url(bytes),
                },
            }),
            ResultPart::Text(_) => None,
        })
        .collect();
    if !parts.is_empty() {
        let note = format!("[media returned by tool call {tool_use_id}]");
        parts.insert(
            0,
            ChatPart::Text {
                text: Cow::Owned(note),
            },
        );
        messages.push(ChatMessage::User {
            content: ChatContent::Parts(parts),
        });
    }
}

/// A tool's output as text, for formats without media in a tool's output:
/// each medium becomes a placeholder that names its type,
/// such as `[image:image/png]`.
pub fn tool_output_text(output: &[ResultPart]) -> String {
    output
        .iter()
        .map(|part| match part {
            ResultPart::Text(text) => text.clone(),
            ResultPart::Image(bytes)
            | ResultPart::Video(bytes)
            | ResultPart::Audio(bytes)
            | ResultPart::Document { bytes, .. } => bytes.unsent_text(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A tool call's input as the arguments text a vendor receives: a string as
/// it is, any other value as JSON, and no input as an empty object.
pub fn tool_arguments(input: &serde_json::Value) -> String {
    match input {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Null => "{}".to_owned(),
        value => value.to_string(),
    }
}

fn image_source<'a>(medium: &'a Medium, files: Option<&Named>) -> ImageSource<'a> {
    match medium {
        Medium::Bytes(bytes) => image_bytes(bytes, files),
        Medium::Url(url) => ImageSource::Url(Cow::Borrowed(url)),
    }
}

fn image_bytes<'a>(bytes: &MediaBytes, files: Option<&Named>) -> ImageSource<'a> {
    match files.and_then(|files| files.id(bytes)) {
        Some(id) => ImageSource::File(id),
        None => ImageSource::Url(Cow::Owned(data_url(bytes))),
    }
}

/// A medium's bytes as a `data:` URL of its media type, base64 encoded.
fn data_url(bytes: &MediaBytes) -> String {
    format!(
        "data:{};base64,{}",
        bytes.media_type,
        STANDARD.encode(&bytes.data)
    )
}
