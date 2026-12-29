//! The request bodies of the two wires (`crates/shared-types/src/model.rs`):
//! the Responses API's, and Chat Completions' for OpenAI-compatible
//! endpoints.

use std::borrow::Cow;

use jush_provider_common::{
    InferenceRequest, json_body,
    openai_request::{
        AssistantReplay, ChatMessage, ChatTool, CODEX_PERSISTENT_EFFORT, InputItem, Reasoning,
        ReasoningReplay, ResponsesDialect, ResponsesTool, SummaryOff, ToolMedia, chat_messages,
        PromptCacheOptions, prompt_cache_key, reasoning_effort, responses_input, responses_reasoning,
    },
    files::Named,
    responses_socket::Encoded,
    wire::responses::persistent::Protocol,
};
use jush_shared_types::{ThinkingSummary, is_blank};
use serde::Serialize;

/// Starting with GPT-6.2 the vendor renders `instructions` after the input,
/// beyond every cache breakpoint. Other vendors may need that field.
fn instructions_last(model: &str) -> bool {
    let Some(version) = model.strip_prefix("gpt-").and_then(|id| id.split('-').next()) else {
        return false;
    };
    let (major, minor) = version.split_once('.').unwrap_or((version, "0"));
    matches!((major.parse::<u32>(), minor.parse::<u32>()), (Ok(a), Ok(b)) if (a, b) >= (6, 2))
}

/// The body of a Responses request, for HTTP or a WebSocket.
/// `signature_tag` names the entry's vendor, whose reasoning alone is
/// replayed.
pub(crate) fn responses(
    request: &InferenceRequest,
    signature_tag: &str,
    persistent: Option<Protocol>,
    cache_session: &str,
    cache_ttl: Option<&str>,
    files: Option<&Named>,
) -> Encoded {
    let hosted = persistent == Some(Protocol::Hosted);
    let dialect = ResponsesDialect {
        signature_tag,
        assistant: if hosted { AssistantReplay::Hosted } else { AssistantReplay::Minimal },
        reasoning: if hosted { ReasoningReplay::Whole } else { ReasoningReplay::Replayable },
        tool_media: ToolMedia::FollowUp,
        searches: None,
        reasoning_updates: None,
        files,
    };
    let mut input = responses_input(request, &dialect);
    let mut instructions = (!is_blank(&request.system_prompt)).then_some(request.system_prompt.as_str());
    if (persistent.is_some() || instructions_last(&request.model_id)) && let Some(prompt) = instructions.take() {
        input.insert(0, InputItem::developer_context(prompt));
    }
    let tools: Vec<_> = request.tools.iter()
        .map(|tool| Tool::Function(ResponsesTool::new(tool, false)))
        .chain(hosted.then_some(Tool::Hosted(Hosted::Clock)))
        .collect();
    let has_tools = !tools.is_empty();
    let reasoning = responses_reasoning(request.thinking.as_ref(), SummaryOff::Omitted).map(|mut fixed| {
        match persistent {
            Some(Protocol::Hosted) => Choice::Persistent {
                experimental: Experimental { persistent: Persistent { deadline: "24h" } },
                summary: fixed.summary,
            },
            Some(Protocol::Codex) => {
                fixed.effort = CODEX_PERSISTENT_EFFORT;
                Choice::Effort(fixed)
            }
            None => Choice::Effort(fixed),
        }
    });
    // The key routes a session's requests together, and the vendor caches by
    // prefix on its own, finding an earlier entry at most 20 message endings
    // back. Replay puts each call's result right after its call, so a turn that
    // adds more than 20 (21 parallel calls) misses the previous request's entry
    // once.
    //
    // Newer models take an explicit breakpoint (`prompt_cache_breakpoint`) that
    // would read it exactly. Jush does not send it, because the API documents
    // it as unsupported on earlier models without saying they ignore it, and
    // sending it only to the models that take it would need a list of model
    // ids.
    let body = ResponsesBody {
        model: &request.model_id,
        store: false,
        include: ["reasoning.encrypted_content"],
        prompt_cache_key: prompt_cache_key(cache_session),
        prompt_cache_options: PromptCacheOptions::of(request, cache_ttl),
        max_output_tokens: request.max_output_tokens().map(|limit| limit.get()),
        instructions,
        tools,
        tool_choice: has_tools.then_some("auto"),
        parallel_tool_calls: has_tools.then_some(true),
        reasoning,
        service_tier: request.service_tier_id.as_deref(),
    };
    // A socket's messages always stream, and take no field that says so.
    Encoded::new(&body, input, "\"stream\":true")
}

#[derive(Serialize)]
#[serde(untagged)]
enum Tool<'a> {
    Function(ResponsesTool<'a>),
    Hosted(Hosted),
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Hosted {
    Clock,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Choice<'a> {
    Effort(Reasoning<'a>),
    Persistent {
        experimental: Experimental,
        #[serde(skip_serializing_if = "Option::is_none")]
        summary: Option<ThinkingSummary>,
    },
}

#[derive(Serialize)]
struct Experimental {
    persistent: Persistent,
}

#[derive(Serialize)]
struct Persistent {
    deadline: &'static str,
}

/// Every field of a Responses request but `input`.
#[derive(Serialize)]
struct ResponsesBody<'a> {
    model: &'a str,
    /// The vendor keeps no response: what a request does not carry, only its
    /// socket's memory holds.
    store: bool,
    include: [&'static str; 1],
    prompt_cache_key: Cow<'a, str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    prompt_cache_options: Option<PromptCacheOptions<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_output_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    instructions: Option<&'a str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<Tool<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parallel_tool_calls: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning: Option<Choice<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    service_tier: Option<&'a str>,
}

/// The JSON body of a Chat Completions request. It carries a cache field only
/// when the entry asks for a lifetime: OpenAI and most compatible vendors
/// cache by prefix on their own, and some compatible vendors refuse fields
/// they do not know. `interleaved_thinking` is the model's
/// ([`chat_messages`]).
pub(crate) fn chat_completions<'a>(
    request: &'a InferenceRequest,
    interleaved_thinking: bool,
    cache_ttl: Option<&'a str>,
    files: &Named,
) -> Vec<u8> {
    let body = ChatBody {
        model: &request.model_id,
        messages: chat_messages(&request.system_prompt, &request.items, &request.model_id, interleaved_thinking, Some(files)),
        stream: true,
        tools: request.tools.iter().map(ChatTool::from).collect(),
        tool_choice: (!request.tools.is_empty()).then_some("auto"),
        max_completion_tokens: request.max_output_tokens().map(|limit| limit.get()),
        reasoning_effort: reasoning_effort(request.thinking.as_ref()),
        service_tier: request.service_tier_id.as_deref(),
        stream_options: StreamOptions {
            include_usage: true,
        },
        prompt_cache_options: PromptCacheOptions::of(request, cache_ttl),
    };
    json_body(&body)
}

#[derive(Serialize)]
struct ChatBody<'a> {
    model: &'a str,
    messages: Vec<ChatMessage<'a>>,
    stream: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<ChatTool<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_completion_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    service_tier: Option<&'a str>,
    /// The last chunk carries the request's usage.
    stream_options: StreamOptions,
    #[serde(skip_serializing_if = "Option::is_none")]
    prompt_cache_options: Option<PromptCacheOptions<'a>>,
}

#[derive(Serialize)]
struct StreamOptions {
    include_usage: bool,
}
