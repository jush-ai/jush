//! One run: the request, then the Messages API's event stream mapped onto
//! provider events (`crates/provider-common/src/contract.rs`).

use std::{cell::Cell, collections::HashMap, sync::Arc};

use jush_provider_common::{
    CallEvent, CallOutcome, EarlyEnd, ErrorCode, InferenceRequest, OpaqueStep, PromptCache, ProviderEvent, ProviderFailure, Sending, ToolCall,
    read_http_failure, tagged_wire,
    files::Named,
    wire::{
        NonEmpty, ReportedString, Tagged, decode_tagged,
        messages::{CallUsage, MessagesUsage},
        sse_data,
    },
};
use jush_shared_types::{CacheTtl, Clock, Entry, FailureSource, OpaqueStatus, OpaqueView, ProviderErrorDiagnostics};
use futures_util::{Stream, StreamExt};
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderValue};
use serde::Deserialize;

use crate::{
    Shared,
    request::{self, SIGNATURE_TAG},
};

/// How failure messages name the vendor.
const LABEL: &str = "Anthropic";

/// The Messages API version the provider speaks.
pub(crate) const ANTHROPIC_VERSION: &str = "2023-06-01";

/// A run of `request`. It checks its token before each step and races every
/// wait on the vendor against it; a cancelled run ends without a further
/// event, and dropping the stream drops the connection.
pub(crate) fn run(
    shared: Arc<Shared>,
    http: jush_provider_common::ProviderHttp,
    request: InferenceRequest,
) -> impl Stream<Item = ProviderEvent> {
    async_stream::stream! {
        let cancel = request.cancel.clone();
        if cancel.is_cancelled() {
            return;
        }
        let model = request.model_id.clone();
        let conversation = request.conversation.clone();
        let session = if shared.messages_url.host_str() != Some("api.anthropic.com") && conversation.is_some() {
            HeaderValue::from_str(request.gateway_session()).ok()
        } else {
            None
        };
        // Only a session's request marks what it caches.
        let lifetime = shared
            .cache_ttl
            .as_ref()
            .filter(|_| matches!(request.prompt_cache, PromptCache::Session { .. }))
            .map(CacheTtl::duration);
        let form = shared.models.of(&request.model_id).thinking_form;
        let ttl = shared.cache_ttl.clone();
        let sent = Cell::new(0);
        let sending = Sending {
            label: LABEL,
            http: &http,
            clock: &*shared.clock,
            // A thinking block's signature binds everything before it as it was
            // written: a picture's bytes, and each file of the same picture,
            // count as different content. One that changed its form would have
            // every later request refused.
            files: None,
            form: &shared.form,
            sent: &sent,
        };
        let encode = move |request: &InferenceRequest, _: &Named| {
            request::encode(request, form, ttl.as_ref().map(CacheTtl::as_str)).into()
        };
        let sending = sending.send(Arc::new(request), encode, |body| {
            let mut post = http.post(shared.messages_url.clone()).for_conversation(conversation.as_deref());
            if let Some(key) = &shared.api_key {
                post = post.header("x-api-key", key.clone());
            }
            if let Some(id) = &session {
                post = post.header("x-claude-code-session-id", id.clone());
            }
            post.header("anthropic-version", ANTHROPIC_VERSION)
                .header(CONTENT_TYPE, "application/json")
                .header(ACCEPT, "text/event-stream")
                .body(body)
        });
        let response = tokio::select! {
            biased;
            () = cancel.cancelled() => None,
            response = sending => Some(response),
        };
        yield ProviderEvent::Call(CallEvent::Sent(sent.get()));
        let Some(response) = response else {
            return;
        };
        let response = match response {
            Ok(response) => response,
            Err(failure) => {
                yield ProviderEvent::Error(failure);
                return;
            }
        };
        if let Some(lifetime) = lifetime {
            yield ProviderEvent::CacheLifetime(lifetime);
        }
        let mut frames = Box::pin(sse_data(response.bytes_stream()));
        let mut mapper = Mapper::new(shared.clock.clone(), model);
        loop {
            let next = tokio::select! {
                biased;
                () = cancel.cancelled() => None,
                next = frames.next() => Some(next),
            };
            let Some(next) = next else {
                return;
            };
            match next {
                // A stream that ends without `message_stop` never said the
                // reply is complete.
                None => {
                    yield ProviderEvent::Error(ProviderFailure::cut_short());
                    return;
                }
                Some(Err(error)) => {
                    yield ProviderEvent::Error(ProviderFailure::event_stream(LABEL, error));
                    return;
                }
                Some(Ok(data)) => match mapper.frame(&data) {
                    Next::Nothing => {}
                    Next::Event(event) => yield event,
                    // The call ends with the run, with its message's id and
                    // its own counts for the usage ledger.
                    Next::Last(event) => {
                        let outcome = match &event {
                            ProviderEvent::Error(failure) => CallOutcome::Refused(failure.code.clone()),
                            _ => CallOutcome::Answered,
                        };
                        yield ProviderEvent::Call(CallEvent::Ended(mapper.usage.call(outcome)));
                        yield event;
                        return;
                    }
                },
            }
        }
    }
}

/// What one frame means for the run.
enum Next {
    Nothing,
    Event(ProviderEvent),
    /// The run's last event.
    Last(ProviderEvent),
}

/// The state of one stream: the model it answers for, the tool-use blocks
/// being streamed, by index, the message's token counts, and the stop reason
/// the message named, with its frame.
struct Mapper {
    model: String,
    tools: HashMap<u32, ToolBlock>,
    usage: CallUsage,
    stopped: Option<(String, String)>,
    clock: Arc<dyn Clock>,
}

/// A tool-use block whose input arrives as JSON text, one piece per delta.
struct ToolBlock {
    id: String,
    name: String,
    initial_input: Option<serde_json::Value>,
    input_json: String,
}

impl Mapper {
    fn new(clock: Arc<dyn Clock>, model: String) -> Self {
        Self {
            model,
            tools: HashMap::new(),
            usage: CallUsage::default(),
            stopped: None,
            clock,
        }
    }

    fn frame(&mut self, data: &str) -> Next {
        let event = match decode_tagged::<StreamEvent>(data) {
            Ok(Some(event)) => event,
            // An event type Jush does not map, such as `ping`.
            Ok(None) => return Next::Nothing,
            Err(error) => {
                let message = format!("{LABEL} API stream sent a frame Jush cannot read: {error}");
                return Next::Last(ProviderEvent::Error(ProviderFailure::protocol(
                    message, data,
                )));
            }
        };
        match event {
            StreamEvent::Error(event) => {
                Next::Last(ProviderEvent::Error(self.failure(event, data)))
            }
            StreamEvent::MessageStart(start) => {
                self.usage.start(start.message.id, start.message.usage);
                Next::Nothing
            }
            StreamEvent::MessageDelta(message) => {
                if let Some(counts) = message.usage {
                    self.usage.delta(counts);
                }
                if let Some(reason) = message.delta.and_then(|delta| delta.stop_reason) {
                    self.stopped = Some((reason, data.to_owned()));
                }
                Next::Nothing
            }
            StreamEvent::MessageStop(_) => Next::Last(self.stop()),
            StreamEvent::BlockStart(start) => self.block_start(start),
            StreamEvent::BlockDelta(delta) => self.block_delta(delta),
            StreamEvent::BlockStop(stop) => match self.tools.remove(&stop.index) {
                Some(block) => Next::Event(ProviderEvent::ToolCall(block.call())),
                None => Next::Nothing,
            },
        }
    }

    /// The run's end at `message_stop`: the response when the model finished,
    /// else the failure that says why the reply is cut short.
    ///
    /// A message that named no stop reason finished, as `message_stop` says.
    /// The response carries the message's counts as its `message_delta` stated
    /// them, and none when no `message_delta` did.
    fn stop(&self) -> ProviderEvent {
        let response = || ProviderEvent::response(self.usage.usage(), LABEL, &self.model);
        let Some((reason, received)) = &self.stopped else {
            return response();
        };
        let end = match reason.as_str() {
            "end_turn" | "tool_use" | "stop_sequence" => return response(),
            "max_tokens" | "model_context_window_exceeded" => EarlyEnd::OutputLimit,
            "refusal" => EarlyEnd::Filter,
            _ => EarlyEnd::Other,
        };
        ProviderEvent::Error(ProviderFailure::ended_early(end, reason, received.as_str()))
    }

    fn block_start(&mut self, start: BlockStart) -> Next {
        let Tagged(Some(block)) = start.content_block else {
            return Next::Nothing;
        };
        match block {
            // The call's start is for display; the call is whole at its
            // block's end (`crates/provider-common/src/contract.rs`).
            ContentBlock::ToolUse(tool) => {
                let start_event = ProviderEvent::ToolCallStart {
                    tool_use_id: tool.id.0.clone(),
                    tool_name: tool.name.0.clone(),
                };
                self.tools.insert(
                    start.index,
                    ToolBlock {
                        id: tool.id.0,
                        name: tool.name.0,
                        initial_input: tool.input,
                        input_json: String::new(),
                    },
                );
                Next::Event(start_event)
            }
            ContentBlock::Thinking(_) => Next::Event(ProviderEvent::ThinkingStart),
            ContentBlock::RedactedThinking(block) => {
                let value = serde_json::json!({ "type": "redacted_thinking", "data": block.data });
                let entry = Entry::new(SIGNATURE_TAG, &value).expect("a JSON value serializes");
                Next::Event(ProviderEvent::Opaque(OpaqueStep {
                    call_id: None,
                    status: OpaqueStatus::Completed,
                    view: OpaqueView::Reasoning,
                    entries: vec![entry],
                }))
            }
            // A text block usually opens empty and fills through deltas.
            ContentBlock::Text(block) if block.text.is_empty() => Next::Nothing,
            ContentBlock::Text(block) => Next::Event(ProviderEvent::TextDelta(block.text)),
        }
    }

    fn block_delta(&mut self, delta: BlockDelta) -> Next {
        let Tagged(Some(piece)) = delta.delta else {
            return Next::Nothing;
        };
        match piece {
            Delta::Text(piece) if piece.text.is_empty() => Next::Nothing,
            Delta::Text(piece) => Next::Event(ProviderEvent::TextDelta(piece.text)),
            Delta::Thinking(piece) if piece.thinking.is_empty() => Next::Nothing,
            Delta::Thinking(piece) => Next::Event(ProviderEvent::ThinkingDelta(piece.thinking)),
            Delta::Signature(piece) if piece.signature.is_empty() => Next::Nothing,
            Delta::Signature(piece) => {
                Next::Event(ProviderEvent::ThinkingSignature(tagged(&piece.signature)))
            }
            Delta::InputJson(piece) => {
                let Some(block) = self.tools.get_mut(&delta.index) else {
                    return Next::Nothing;
                };
                if piece.partial_json.is_empty() {
                    return Next::Nothing;
                }
                block.input_json.push_str(&piece.partial_json);
                Next::Event(ProviderEvent::ToolCallInput {
                    tool_use_id: block.id.clone(),
                    partial_json: piece.partial_json,
                })
            }
        }
    }

    /// An error event: the failure rides in a nested `error` whose `type` is
    /// the vendor's error class; without it only the event's own tag is left
    /// to classify by. The record is the frame as received.
    fn failure(&self, event: ErrorEvent, data: &str) -> ProviderFailure {
        let vendor_code = event.error.as_ref().and_then(|error| error.kind.as_deref());
        let message = event
            .error
            .as_ref()
            .and_then(|error| error.message.as_deref())
            .or(event.message.as_deref())
            .unwrap_or("Anthropic API stream error")
            .to_owned();
        let failure = ProviderFailure {
            code: ErrorCode::classify(Some(vendor_code.unwrap_or("error")), &message),
            message,
            diagnostics: Some(Box::new(ProviderErrorDiagnostics {
                source: FailureSource::Stream,
                client_request_id: None,
                provider_request_id: None,
                provider_response_id: None,
                provider_code: vendor_code.map(str::to_owned),
                http_status: None,
                upstream: Some(data.to_owned()),
            })),
            retry_after: None,
        };
        failure.with_retry_wait(read_http_failure, self.clock.now())
    }
}

impl ToolBlock {
    /// The call, with the input its deltas streamed, else the input its start
    /// carried, else an empty object. Streamed text that is not valid JSON is
    /// kept as the string the vendor sent.
    fn call(self) -> ToolCall {
        let input = if self.input_json.is_empty() {
            self.initial_input
                .unwrap_or_else(|| serde_json::Value::Object(Default::default()))
        } else {
            match serde_json::from_str(&self.input_json) {
                Ok(input) => input,
                Err(_) => serde_json::Value::String(self.input_json),
            }
        };
        ToolCall {
            tool_use_id: self.id,
            tool_name: self.name,
            input,
        }
    }
}

/// A signature as the transcript keeps it.
fn tagged(value: &str) -> String {
    format!("{SIGNATURE_TAG}{value}")
}

tagged_wire! {
    /// The stream events Jush maps; any other type, such as `ping` or one the
    /// vendor adds, is skipped.
    enum StreamEvent {
        "message_start" => MessageStart(MessageStart),
        "content_block_start" => BlockStart(BlockStart),
        "content_block_delta" => BlockDelta(BlockDelta),
        "content_block_stop" => BlockStop(BlockStop),
        "message_delta" => MessageDelta(MessageDelta),
        "message_stop" => MessageStop(MessageStop),
        "error" => Error(ErrorEvent),
    }
}

#[derive(Deserialize)]
struct MessageStart {
    message: StartedMessage,
}

#[derive(Deserialize)]
struct StartedMessage {
    #[serde(default)]
    id: Option<String>,
    usage: Option<MessagesUsage>,
}

/// `index` ties a block's start, deltas and stop together, so a block event
/// without one is a protocol failure rather than a write to block 0.
#[derive(Deserialize)]
struct BlockStart {
    index: u32,
    content_block: Tagged<ContentBlock>,
}

#[derive(Deserialize)]
struct BlockDelta {
    index: u32,
    delta: Tagged<Delta>,
}

#[derive(Deserialize)]
struct BlockStop {
    index: u32,
}

#[derive(Deserialize)]
struct MessageDelta {
    delta: Option<MessageChange>,
    usage: Option<MessagesUsage>,
}

/// What a message delta changes; Jush reads why the model stopped.
#[derive(Deserialize)]
struct MessageChange {
    stop_reason: Option<String>,
}

#[derive(Deserialize)]
struct MessageStop {}

#[derive(Deserialize)]
struct ErrorEvent {
    #[serde(default)]
    message: ReportedString,
    error: Option<ErrorBody>,
}

#[derive(Deserialize)]
struct ErrorBody {
    #[serde(default, rename = "type")]
    kind: ReportedString,
    #[serde(default)]
    message: ReportedString,
}

tagged_wire! {
    /// The content blocks Jush maps.
    enum ContentBlock {
        "text" => Text(TextBlock),
        "thinking" => Thinking(ThinkingBlock),
        "redacted_thinking" => RedactedThinking(RedactedThinkingBlock),
        "tool_use" => ToolUse(ToolUseBlock),
    }
}

#[derive(Deserialize)]
struct TextBlock {
    text: String,
}

#[derive(Deserialize)]
struct ThinkingBlock {}

#[derive(Deserialize)]
struct RedactedThinkingBlock {
    data: String,
}

#[derive(Deserialize)]
struct ToolUseBlock {
    id: NonEmpty,
    name: NonEmpty,
    input: Option<serde_json::Value>,
}

tagged_wire! {
    /// The block deltas Jush maps.
    enum Delta {
        "text_delta" => Text(TextDelta),
        "thinking_delta" => Thinking(ThinkingDelta),
        "signature_delta" => Signature(SignatureDelta),
        "input_json_delta" => InputJson(InputJsonDelta),
    }
}

#[derive(Deserialize)]
struct TextDelta {
    text: String,
}

#[derive(Deserialize)]
struct ThinkingDelta {
    thinking: String,
}

#[derive(Deserialize)]
struct SignatureDelta {
    signature: String,
}

#[derive(Deserialize)]
struct InputJsonDelta {
    partial_json: String,
}
