//! What a Codex request sends: the Responses body as the Codex backend wants
//! a transcript replayed, and the headers that name the account and the
//! session (`crates/shared-types/src/model.rs`).

use std::borrow::Cow;

use bytes::Bytes;
use jush_provider_common::{
    InferenceRequest, RequestPurpose, Searches, json_body,
    openai_request::{
        AssistantReplay, InputItem, Reasoning, ReasoningReplay, ResponsesDialect, ResponsesTool,
        SummaryOff, ToolMedia, prompt_cache_key, responses_input, responses_reasoning,
    },
};
use http::{
    HeaderMap, HeaderValue,
    header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, USER_AGENT},
};
use jush_shared_types::{ThinkingConfig, is_blank};
use serde::Serialize;
use tokio_tungstenite::tungstenite::Utf8Bytes;

use crate::{SIGNATURE_TAG, auth::Credentials, session::TURN_STATE_HEADER};

/// The catalog effort name for persistent reasoning, and the wire value the
/// Codex Responses endpoint expects to lift the per-turn effort cap.
const PERSISTENT_EFFORT: &str = "persistent";
const PERSISTENT_WIRE_EFFORT: &str = "disabled";

/// Legacy Codex CLI alias dropped from the catalog. Pre-upgrade conversations
/// or restored subagents that still hold `"ultra"` resolve to `"xhigh"` on the
/// wire, matching Codex CLI's own fallback, instead of failing with HTTP 400.
const LEGACY_ULTRA_EFFORT: &str = "ultra";
const LEGACY_ULTRA_WIRE_EFFORT: &str = "xhigh";

/// Developer guidance added when persistent reasoning is selected. Kept
/// concise and free of timestamps so the prefix stays cacheable, and free of
/// Codex-CLI-only tools that Jush does not expose.
const PERSISTENT_MODE_INSTRUCTIONS: &str = "<persistent_mode>\n\
Persistent mode is active for this session. Work thoroughly end-to-end: treat a \
first passing result as a starting point, check for weaknesses or gaps within \
the user's scope, and verify your work before ending the turn. Do not stop at \
partial progress or diminishing returns; stay within the user's authorization \
and do not invent unrelated work.\n\
</persistent_mode>";

/// One encoded `input` item, kept with its raw JSON and lightweight semantic
/// shape so incremental WebSocket continuations can match previously sent and
/// server-emitted items without re-parsing large user or tool-output payloads.
#[derive(Debug, Clone)]
pub(crate) struct EncodedItem {
    pub(crate) raw_json: String,
    pub(crate) semantic: SemanticItem,
}

#[derive(Debug, Clone)]
pub(crate) enum SemanticItem {
    SentOnly,
    Reasoning {
        id: Option<String>,
        encrypted_content: Option<String>,
    },
    FunctionCall {
        call_id: String,
        name: String,
        arguments: serde_json::Value,
    },
    AssistantText(String),
    Recorded(serde_json::Value),
}

/// A request's body, encoded once: over server-sent events as it is, over a
/// fresh WebSocket as one full `response.create` message with the same fields
/// in the same bytes, and over a reused WebSocket as an incremental
/// `response.create` message carrying only the suffix after
/// `previous_response_id`.
#[derive(Debug, Clone)]
pub(crate) struct Encoded {
    /// Serialized JSON object of every non-`input` field: serves as both the
    /// exact wire prefix and the non-input equality signature for incremental
    /// continuation checks.
    pub(crate) meta_json: String,
    pub(crate) items: Vec<EncodedItem>,
    pub(crate) http: Bytes,
    /// Present when the transport may use a WebSocket.
    pub(crate) websocket: Option<Utf8Bytes>,
}

impl Encoded {
    /// Builds an incremental WebSocket `response.create` carrying
    /// `previous_response_id` and only `self.items[from_index..]`.
    pub(crate) fn websocket_incremental(
        &self,
        previous_response_id: &str,
        from_index: usize,
    ) -> Utf8Bytes {
        let meta_fields = &self.meta_json[1..self.meta_json.len() - 1];
        let prev_json = serde_json::to_string(previous_response_id)
            .expect("a response id serializes as a JSON string");
        let suffix = &self.items[from_index..];
        let suffix_len: usize = suffix.iter().map(|item| item.raw_json.len() + 1).sum();
        let mut message =
            String::with_capacity(self.meta_json.len() + prev_json.len() + suffix_len + 64);
        message.push_str("{\"type\":\"response.create\",");
        message.push_str(meta_fields);
        message.push_str(",\"previous_response_id\":");
        message.push_str(&prev_json);
        message.push_str(",\"input\":[");
        append_items(&mut message, suffix);
        message.push_str("]}");
        Utf8Bytes::from(message)
    }
}

/// The body of `request`, and its WebSocket message when `websocket`.
/// OpenAI's web search goes with every request while the entry turns it on,
/// beside Jush's tools, live, as the Codex CLI's `--search` sends it, and with
/// the sources of each search (`crates/provider-common/src/wire/responses.rs`).
pub(crate) fn encode(request: &InferenceRequest, websocket: bool, searches: Searches) -> Encoded {
    let dialect = ResponsesDialect {
        signature_tag: SIGNATURE_TAG,
        assistant: AssistantReplay::Identified,
        reasoning: ReasoningReplay::Whole,
        tool_media: ToolMedia::Inline,
        searches: Some(searches),
    };
    // The system prompt goes at the start of `input` as a developer message
    // rather than in the top-level `instructions` field, matching the Codex
    // CLI: newer models on the Codex backend render `instructions` after the
    // conversation history, leaving it out of the cached prefix on every turn.
    let resolved = resolve_reasoning(request.thinking.as_ref());
    let mut input = responses_input(&request.items, &dialect);
    let mut prefix = Vec::with_capacity(2);
    if !is_blank(&request.system_prompt) {
        prefix.push(InputItem::developer(&request.system_prompt));
    }
    if let Some(instructions) = persistent_instructions_for(resolved.persistent, request.purpose) {
        prefix.push(InputItem::developer(instructions));
    }
    if !prefix.is_empty() {
        input.splice(0..0, prefix);
    }
    let items: Vec<EncodedItem> = input.into_iter().map(encode_item).collect();
    let meta = BodyMeta {
        model: &request.model_id,
        tools: request
            .tools
            .iter()
            .map(|tool| Tool::Function(ResponsesTool::new(tool, true)))
            .chain(searches.web.then_some(Tool::Hosted(HostedTool::WebSearch {
                external_web_access: true,
            })))
            .collect(),
        tool_choice: "auto",
        parallel_tool_calls: true,
        store: false,
        stream: true,
        include: if searches.web { &INCLUDE_SEARCH } else { &INCLUDE },
        prompt_cache_key: prompt_cache_key(request.cache_session()),
        text: Text { verbosity: "low" },
        reasoning: resolved.wire,
        service_tier: request.service_tier_id.as_deref(),
    };
    let meta_json = String::from_utf8(json_body(&meta)).expect("a JSON body is UTF-8");
    let items_len: usize = items.iter().map(|item| item.raw_json.len() + 1).sum();
    let mut http_text = String::with_capacity(meta_json.len() + items_len + 16);
    http_text.push_str(&meta_json[..meta_json.len() - 1]);
    http_text.push_str(",\"input\":[");
    append_items(&mut http_text, &items);
    http_text.push_str("]}");
    let websocket = websocket.then(|| websocket_message(http_text.as_bytes()));
    Encoded {
        meta_json,
        items,
        http: Bytes::from(http_text.into_bytes()),
        websocket,
    }
}

fn append_items(out: &mut String, items: &[EncodedItem]) {
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&item.raw_json);
    }
}

fn encode_item(item: InputItem<'_>) -> EncodedItem {
    let raw_json = serde_json::to_string(&item).expect("an input item serializes to JSON");
    let semantic = match item {
        InputItem::Developer(_) | InputItem::User(_) | InputItem::FunctionCallOutput(_) => {
            SemanticItem::SentOnly
        }
        InputItem::Reasoning(reasoning) => SemanticItem::Reasoning {
            id: reasoning.id,
            encrypted_content: reasoning.encrypted_content,
        },
        InputItem::FunctionCall(_) => parse_function_call(&raw_json),
        InputItem::Assistant(_) => parse_assistant_text(&raw_json),
        InputItem::Recorded(_) => serde_json::from_str(&raw_json)
            .map(SemanticItem::Recorded)
            .unwrap_or(SemanticItem::SentOnly),
    };
    EncodedItem { raw_json, semantic }
}

fn parse_function_call(raw_json: &str) -> SemanticItem {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw_json) else {
        return SemanticItem::SentOnly;
    };
    let (Some(call_id), Some(name), Some(arguments)) = (
        value.get("call_id").and_then(serde_json::Value::as_str),
        value.get("name").and_then(serde_json::Value::as_str),
        value.get("arguments").and_then(serde_json::Value::as_str),
    ) else {
        return SemanticItem::SentOnly;
    };
    let parsed = serde_json::from_str(arguments)
        .unwrap_or_else(|_| serde_json::Value::String(arguments.to_owned()));
    SemanticItem::FunctionCall {
        call_id: call_id.to_owned(),
        name: name.to_owned(),
        arguments: parsed,
    }
}

fn parse_assistant_text(raw_json: &str) -> SemanticItem {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw_json) else {
        return SemanticItem::SentOnly;
    };
    let text = value
        .get("content")
        .and_then(serde_json::Value::as_array)
        .and_then(|parts| parts.first())
        .and_then(|part| part.get("text"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    match text {
        Some(text) => SemanticItem::AssistantText(text),
        None => SemanticItem::SentOnly,
    }
}

struct ResolvedReasoning<'a> {
    wire: Option<Reasoning<'a>>,
    persistent: bool,
}

fn resolve_reasoning(thinking: Option<&ThinkingConfig>) -> ResolvedReasoning<'_> {
    let Some(mut reasoning) = responses_reasoning(thinking, SummaryOff::Auto) else {
        return ResolvedReasoning {
            wire: None,
            persistent: false,
        };
    };
    let persistent = reasoning.effort == PERSISTENT_EFFORT;
    if persistent {
        reasoning.effort = PERSISTENT_WIRE_EFFORT;
    } else if reasoning.effort == LEGACY_ULTRA_EFFORT {
        reasoning.effort = LEGACY_ULTRA_WIRE_EFFORT;
    }
    ResolvedReasoning {
        wire: Some(reasoning),
        persistent,
    }
}

/// Keep the persistent developer message on both turns and compaction so
/// compaction repeats the session's cached prefix, while leaving one-shot
/// utility calls (titles, suggested replies) without it.
fn persistent_instructions_for(persistent: bool, purpose: RequestPurpose) -> Option<&'static str> {
    (persistent && matches!(purpose, RequestPurpose::Turn | RequestPurpose::Compaction))
        .then_some(PERSISTENT_MODE_INSTRUCTIONS)
}

/// The persistent-mode developer instructions prepended to `request`, if any.
/// Shared with `CodexRuntime::prompt_prefix_addition` so prompt hashing and
/// encoding stay in lockstep.
pub(crate) fn persistent_mode_instructions(request: &InferenceRequest) -> Option<&'static str> {
    let resolved = resolve_reasoning(request.thinking.as_ref());
    persistent_instructions_for(resolved.persistent, request.purpose)
}

/// The body as the WebSocket's `response.create` message: the type, then
/// the body's own fields.
fn websocket_message(body: &[u8]) -> Utf8Bytes {
    // The body is a JSON object with at least its model, so it opens with a
    // brace followed by its first field, and JSON text is UTF-8.
    let fields = std::str::from_utf8(&body[1..]).expect("a JSON body is UTF-8");
    let mut message = String::with_capacity(body.len() + 26);
    message.push_str("{\"type\":\"response.create\",");
    message.push_str(fields);
    Utf8Bytes::from(message)
}

#[derive(Serialize)]
struct BodyMeta<'a> {
    model: &'a str,
    tools: Vec<Tool<'a>>,
    tool_choice: &'static str,
    parallel_tool_calls: bool,
    /// Stateless: every full request carries its whole transcript.
    store: bool,
    stream: bool,
    include: &'static [&'static str],
    prompt_cache_key: Cow<'a, str>,
    text: Text,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning: Option<Reasoning<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    service_tier: Option<&'a str>,
}

/// What a response includes: its reasoning's ciphertext, and each web search's
/// sources while the entry searches.
const INCLUDE: [&str; 1] = ["reasoning.encrypted_content"];
const INCLUDE_SEARCH: [&str; 2] = ["reasoning.encrypted_content", "web_search_call.action.sources"];

/// A tool of a request: one of Jush's, or a search OpenAI runs.
#[derive(Serialize)]
#[serde(untagged)]
enum Tool<'a> {
    Function(ResponsesTool<'a>),
    Hosted(HostedTool),
}

/// A search OpenAI runs on its side.
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum HostedTool {
    WebSearch { external_web_access: bool },
}

#[derive(Serialize)]
struct Text {
    verbosity: &'static str,
}

pub(crate) fn account_headers(credentials: &Credentials, user_agent: &HeaderValue) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, credentials.access_token.bearer());
    headers.insert("chatgpt-account-id", credentials.account_id.header_value());
    if credentials.fedramp {
        headers.insert("x-openai-fedramp", HeaderValue::from_static("true"));
    }
    headers.insert(USER_AGENT, user_agent.clone());
    headers
}

/// The headers of an inference request: the account's, the Responses beta, the
/// cache-routing session id, the node's own thread id, the request id, and the
/// turn's sticky-routing token when captured.
///
/// The backend derives cache routing affinity from `session-id` and refuses
/// values over 64 characters, so both `session-id` and `thread-id` are clamped
/// as the body's cache key is.
pub(crate) fn inference_headers(
    credentials: &Credentials,
    user_agent: &HeaderValue,
    cache_session: &str,
    thread_id: &str,
    request_id: &str,
    turn_state: Option<&str>,
) -> HeaderMap {
    let mut headers = account_headers(credentials, user_agent);
    headers.insert(
        "openai-beta",
        HeaderValue::from_static("responses=experimental"),
    );
    headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    // An id that is not header text cannot name the session in a header; the
    // body's cache key still does.
    if let Ok(session) = HeaderValue::from_str(&prompt_cache_key(cache_session)) {
        headers.insert("session-id", session);
    }
    if let Ok(thread) = HeaderValue::from_str(&prompt_cache_key(thread_id)) {
        headers.insert("thread-id", thread);
    }
    if let Ok(request) = HeaderValue::from_str(request_id) {
        headers.insert("x-client-request-id", request);
    }
    if let Some(turn_state) = turn_state
        && let Ok(value) = HeaderValue::from_str(turn_state)
    {
        headers.insert(TURN_STATE_HEADER, value);
    }
    headers
}
