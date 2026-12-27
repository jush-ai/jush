//! One run: the request, then the endpoint's event stream mapped onto
//! provider events by the shared mapper of its wire (`crates/provider-common/src/contract.rs`).
//! A Responses request goes over the session's WebSocket when its endpoint has
//! one (`socket.rs`), and over HTTP otherwise.

use std::{cell::Cell, rc::Rc, sync::Arc};

use bytes::Bytes;

use jush_provider_common::{
    CallEvent, InferenceRequest, PromptCache, ProviderEvent, ProviderFailure, encode_body, http_failure,
    read_http_failure,
    responses_socket::{Encoded, KeptSocket},
    wire::{Vendor, chat_completions, responses::{self, RecordOwner}},
};
use jush_shared_types::{CacheTtl, WireApi};
use futures_util::{Stream, StreamExt};
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};

use crate::{
    Shared, request,
    socket::{self, Ask, Offered},
};

/// How failure messages name the vendor.
pub(crate) const LABEL: &str = "OpenAI";

/// A request's body, on its wire.
enum Body {
    Responses(Encoded),
    ChatCompletions(Bytes),
}

impl Body {
    fn http(&self) -> Bytes {
        match self {
            Self::Responses(body) => body.http(),
            Self::ChatCompletions(body) => body.clone(),
        }
    }
}

/// A run of `request`. It checks its token before each step and races every
/// wait on the vendor against it; a cancelled run ends without a further
/// event, and dropping the stream drops the connection.
pub(crate) fn run(
    shared: Arc<Shared>,
    http: jush_provider_common::ProviderHttp,
    kept: KeptSocket,
    request: InferenceRequest,
) -> impl Stream<Item = ProviderEvent> {
    async_stream::stream! {
        let cancel = request.cancel.clone();
        if cancel.is_cancelled() {
            return;
        }
        let wire = shared.wire;
        let interleaved_thinking = shared.models.of(&request.model_id).interleaved_thinking;
        let model = request.model_id.clone();
        let conversation = request.conversation.clone();
        let cache_session = request.cache_session().to_owned();
        let session = request.session_id.clone();
        let tag = shared.signature_tag.clone();
        // Only a session's request asks for a lifetime.
        let lifetime = shared
            .cache_ttl
            .as_ref()
            .filter(|_| matches!(request.prompt_cache, PromptCache::Session { .. }))
            .map(CacheTtl::duration);
        let ttl = shared.cache_ttl.clone();
        let body = encode_body(LABEL, move || {
            let ttl = ttl.as_ref().map(CacheTtl::as_str);
            match wire {
                WireApi::Responses => Body::Responses(request::responses(&request, &tag, ttl)),
                WireApi::ChatCompletions => {
                    Body::ChatCompletions(request::chat_completions(&request, interleaved_thinking, ttl).into())
                }
            }
        });
        let body = tokio::select! {
            biased;
            () = cancel.cancelled() => None,
            body = body => Some(body),
        };
        let body = match body {
            None => return,
            Some(Ok(body)) => body,
            Some(Err(failure)) => {
                yield ProviderEvent::Error(failure);
                return;
            }
        };
        let vendor = Vendor {
            label: LABEL,
            reader: read_http_failure,
            clock: shared.clock.clone(),
            model,
        };
        let owner = RecordOwner { tag: shared.signature_tag.clone(), name: shared.label.clone() };
        let sent = Rc::new(Cell::new(0));
        let offered = match &body {
            Body::ChatCompletions(_) => Offered::NotTaken,
            Body::Responses(body) => {
                let ask = Ask {
                    body,
                    scope: [&cache_session, &session],
                    conversation: conversation.as_deref(),
                    cancel: &cancel,
                    sent: &sent,
                };
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => return,
                    offered = socket::offer(&shared, &http, &kept, ask) => offered,
                }
            }
        };
        if cancel.is_cancelled() {
            return;
        }
        let events = match offered {
            Offered::Answering(received) => {
                yield ProviderEvent::Call(CallEvent::Sent(sent.take()));
                if let Some(lifetime) = lifetime {
                    yield ProviderEvent::CacheLifetime(lifetime);
                }
                responses::map_events(received, vendor, owner, cancel).boxed_local()
            }
            Offered::Refused(failure) => {
                yield ProviderEvent::Call(CallEvent::Sent(sent.take()));
                yield ProviderEvent::Error(failure);
                return;
            }
            offered @ (Offered::NotTaken | Offered::Doubted) => {
                let body = body.http();
                yield ProviderEvent::Call(CallEvent::Sent(sent.take() + body.len() as u64));
                let mut send = http.post(shared.url.clone()).for_conversation(conversation.as_deref());
                if let Some(authorization) = &shared.authorization {
                    send = send.header(AUTHORIZATION, authorization.clone());
                }
                let send = send
                    .header(CONTENT_TYPE, "application/json")
                    .header(ACCEPT, "text/event-stream")
                    .body(body)
                    .send();
                let sent = tokio::select! {
                    biased;
                    () = cancel.cancelled() => None,
                    sent = send => Some(sent),
                };
                let response = match sent {
                    None => return,
                    Some(Ok(response)) => response,
                    Some(Err(error)) => {
                        yield ProviderEvent::Error(ProviderFailure::transport(LABEL, error));
                        return;
                    }
                };
                if !response.status().is_success() {
                    let failure = tokio::select! {
                        biased;
                        () = cancel.cancelled() => None,
                        failure = http_failure(response, LABEL, read_http_failure, &*shared.clock) => Some(failure),
                    };
                    if let Some(failure) = failure {
                        yield ProviderEvent::Error(failure);
                    }
                    return;
                }
                if matches!(offered, Offered::Doubted) {
                    socket::works_over_http(&shared);
                }
                if let Some(lifetime) = lifetime {
                    yield ProviderEvent::CacheLifetime(lifetime);
                }
                let answer = response.bytes_stream();
                match wire {
                    WireApi::Responses => {
                        let received = responses::sse_events(answer, LABEL, cancel.clone());
                        responses::map_events(received, vendor, owner, cancel).boxed_local()
                    }
                    WireApi::ChatCompletions => chat_completions::map_sse(answer, vendor, cancel).boxed_local(),
                }
            }
        };
        let mut events = events;
        while let Some(event) = events.next().await {
            yield event;
        }
    }
}
