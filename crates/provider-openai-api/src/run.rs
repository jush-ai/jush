//! One run: the request, then the endpoint's event stream mapped onto
//! provider events by the shared mapper of its wire (`crates/provider-common/src/contract.rs`).
//! A Responses request goes over the session's WebSocket when its endpoint has
//! one (`socket.rs`), and over HTTP otherwise, naming the images its vendor
//! holds as files (`files.rs`).

use std::{cell::Cell, rc::Rc, sync::Arc};

use jush_provider_common::{
    CallEvent, InferenceRequest, PromptCache, ProviderEvent, Sending, encode_body, read_http_failure,
    files::Named,
    openai_request::{reasoning_effort, session_header},
    responses_socket::{Encoded, KeptSocket},
    wire::{Vendor, chat_completions, responses::{self, RecordOwner, persistent::Protocol}},
};
use jush_shared_types::{CacheTtl, PERSISTENT_EFFORT, WireApi};
use futures_util::{Stream, StreamExt};
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap};

use crate::{
    Shared, request,
    socket::{self, Ask, Offered},
};

/// How failure messages name the vendor.
pub(crate) const LABEL: &str = "OpenAI";

impl Shared {
    pub(super) fn inference_headers(&self, cache_session: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(authorization) = &self.authorization {
            headers.insert(AUTHORIZATION, authorization.clone());
        }
        if self.gateway.is_some() && let Some(session) = session_header(cache_session) {
            headers.insert("session-id", session);
        }
        headers
    }

    /// The wire of this turn and, on a gateway's first request, its choice
    /// to keep with the input. A later directory refresh is for a new turn.
    async fn protocol(
        &self,
        http: &jush_provider_common::ProviderHttp,
        request: &InferenceRequest,
    ) -> (Option<Protocol>, Option<ProviderEvent>) {
        if self.wire != WireApi::Responses || reasoning_effort(request.thinking.as_ref()) != Some(PERSISTENT_EFFORT) {
            return (None, None);
        }
        let Some(gateway) = &self.gateway else { return (Some(Protocol::Hosted), None) };
        if let Some(chosen) = Protocol::chosen(&self.signature_tag, request) {
            return (Some(chosen), None);
        }
        let codex = gateway.codex_persistent(
            http, &self.url, self.authorization.as_ref(), request.conversation.as_deref(), &request.model_id,
        ).await;
        let chosen = if codex { Protocol::Codex } else { Protocol::Hosted };
        (Some(chosen), chosen.remember(&self.signature_tag, request))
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
        let (protocol, choice) = tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            selected = shared.protocol(&http, &request) => selected,
        };
        if let Some(event) = choice {
            yield event;
        }
        let interleaved_thinking = shared.models.of(&request.model_id).interleaved_thinking;
        let model = request.model_id.clone();
        let conversation = request.conversation.clone();
        let cache_session = if shared.gateway.is_some() { request.gateway_session() } else { request.cache_session() }.to_owned();
        let session = request.session_id.clone();
        let tag = shared.signature_tag.clone();
        // Only a session's request asks for a lifetime.
        let lifetime = shared
            .cache_ttl
            .as_ref()
            .filter(|_| matches!(request.prompt_cache, PromptCache::Session { .. }))
            .map(CacheTtl::duration);
        let ttl = shared.cache_ttl.clone();
        let request = Arc::new(request);
        let vendor = Vendor {
            label: LABEL,
            reader: read_http_failure,
            clock: shared.clock.clone(),
            model,
        };
        let owner = RecordOwner { tag: shared.signature_tag.clone(), name: shared.label.clone() };
        let clock = (protocol == Some(Protocol::Hosted)).then(|| {
            responses::persistent::Recorder::new(&tag, &request.model_id, &request.turn_id, request.items.len().saturating_sub(1))
        });
        let sent = Rc::new(Cell::new(0));
        // The body a WebSocket did not take, which HTTP then carries.
        let mut left: Option<Encoded> = None;
        let mut doubted = false;
        let mut answering = None;
        if shared.over_socket {
            let (asked, tag, ttl) = (request.clone(), tag.clone(), ttl.clone());
            let key = cache_session.clone();
            let encoded = encode_body(LABEL, move || request::responses(&asked, &tag, protocol, &key, ttl.as_ref().map(CacheTtl::as_str), None));
            let encoded = tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                encoded = encoded => encoded,
            };
            let body = match encoded {
                Ok(body) => body,
                Err(failure) => {
                    yield ProviderEvent::Error(failure);
                    return;
                }
            };
            let ask = Ask {
                body: &body,
                scope: [&cache_session, &session],
                conversation: conversation.as_deref(),
                cancel: &cancel,
                sent: &sent,
            };
            let offered = tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                offered = socket::offer(&shared, &http, &kept, ask) => offered,
            };
            if cancel.is_cancelled() {
                return;
            }
            match offered {
                Offered::Answering(received) => answering = Some(received),
                Offered::Refused(failure) => {
                    yield ProviderEvent::Call(CallEvent::Sent(sent.get()));
                    yield ProviderEvent::Error(failure);
                    return;
                }
                Offered::NotTaken => left = Some(body),
                Offered::Doubted => {
                    left = Some(body);
                    doubted = true;
                }
            }
        }
        let events = if let Some(received) = answering {
            yield ProviderEvent::Call(CallEvent::Sent(sent.get()));
            responses::map_events(received, vendor, owner, cancel, clock).boxed_local()
        } else {
            let key = cache_session.clone();
            let encode = move |request: &InferenceRequest, files: &Named| {
                let ttl = ttl.as_ref().map(CacheTtl::as_str);
                match (&left, wire) {
                    (Some(body), _) => body.http(),
                    (None, WireApi::Responses) => request::responses(request, &tag, protocol, &key, ttl, Some(files)).http(),
                    (None, WireApi::ChatCompletions) => {
                        request::chat_completions(request, interleaved_thinking, ttl, files).into()
                    }
                }
            };
            let sending = Sending {
                label: LABEL,
                http: &http,
                clock: &*shared.clock,
                files: shared.files.as_ref(),
                form: &shared.form,
                sent: &sent,
            };
            let sending = sending.send(request, encode, |body| {
                http.post(shared.url.clone()).for_conversation(conversation.as_deref())
                    .headers(shared.inference_headers(&cache_session))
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
            if doubted {
                socket::works_over_http(&shared);
            }
            let answer = response.bytes_stream();
            match wire {
                WireApi::Responses => {
                    let received = responses::sse_events(answer, LABEL, cancel.clone());
                    responses::map_events(received, vendor, owner, cancel, clock).boxed_local()
                }
                WireApi::ChatCompletions => chat_completions::map_sse(answer, vendor, cancel).boxed_local(),
            }
        };
        if let Some(lifetime) = lifetime {
            yield ProviderEvent::CacheLifetime(lifetime);
        }
        let mut events = events;
        while let Some(event) = events.next().await {
            yield event;
        }
    }
}
