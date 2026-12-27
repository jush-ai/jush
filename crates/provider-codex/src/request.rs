//! What a Codex request sends: the Responses body as the Codex backend wants
//! a transcript replayed, and the headers that name the account and the
//! session (`crates/shared-types/src/model.rs`).

use std::borrow::Cow;

use jush_provider_common::{
    InferenceRequest, Searches,
    openai_request::{
        AssistantReplay, InputItem, Reasoning, ReasoningReplay, ResponsesDialect, ResponsesTool,
        SummaryOff, ToolMedia, prompt_cache_key, responses_input, responses_reasoning,
    },
    responses_socket::Encoded,
};
use http::{
    HeaderMap, HeaderValue,
    header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, USER_AGENT},
};
use jush_shared_types::{PERSISTENT_EFFORT, ThinkingConfig, is_blank};
use serde::Serialize;

use crate::{SIGNATURE_TAG, auth::Credentials, session::TURN_STATE_HEADER};

/// The wire value the Codex Responses endpoint expects for persistent
/// reasoning to lift the per-turn effort cap.
const PERSISTENT_WIRE_EFFORT: &str = "disabled";

/// Legacy Codex CLI alias dropped from the catalog. Pre-upgrade conversations
/// or restored subagents that still hold `"ultra"` resolve to `"xhigh"` on the
/// wire, matching Codex CLI's own fallback, instead of failing with HTTP 400.
const LEGACY_ULTRA_EFFORT: &str = "ultra";
const LEGACY_ULTRA_WIRE_EFFORT: &str = "xhigh";

/// The body of `request`. OpenAI's web search goes with every request while
/// the entry turns it on, beside Jush's tools, live, as the Codex CLI's
/// `--search` sends it, and with the sources of each search
/// (`crates/provider-common/src/wire/responses.rs`).
pub(crate) fn encode(request: &InferenceRequest, searches: Searches) -> Encoded {
    let dialect = ResponsesDialect {
        signature_tag: SIGNATURE_TAG,
        assistant: AssistantReplay::Identified,
        reasoning: ReasoningReplay::Whole,
        tool_media: ToolMedia::Inline,
        searches: Some(searches),
        reasoning_updates: Some(wire_effort),
        files: None,
    };
    // The system prompt goes at the start of `input` as a developer message
    // rather than in the top-level `instructions` field, matching the Codex
    // CLI: newer models on the Codex backend render `instructions` after the
    // conversation history, leaving it out of the cached prefix on every turn.
    let top_level_thinking = request
        .baseline_thinking
        .as_ref()
        .or(request.thinking.as_ref());
    let mut input = responses_input(&request.items, &dialect);
    if !is_blank(&request.system_prompt) {
        input.insert(0, InputItem::developer(&request.system_prompt));
    }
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
        reasoning: resolve_reasoning(top_level_thinking),
        service_tier: request.service_tier_id.as_deref(),
    };
    Encoded::new(&meta, input, "")
}

/// Maps a catalog reasoning effort onto the wire value the Codex backend
/// accepts. Shared between top-level `meta.reasoning` and in-band
/// `configuration_update` items.
fn wire_effort(effort: &str) -> &str {
    match effort {
        PERSISTENT_EFFORT => PERSISTENT_WIRE_EFFORT,
        LEGACY_ULTRA_EFFORT => LEGACY_ULTRA_WIRE_EFFORT,
        other => other,
    }
}

fn resolve_reasoning(thinking: Option<&ThinkingConfig>) -> Option<Reasoning<'_>> {
    let mut reasoning = responses_reasoning(thinking, SummaryOff::Auto)?;
    reasoning.effort = wire_effort(reasoning.effort);
    Some(reasoning)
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
