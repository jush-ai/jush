//! How a Codex request reaches the Responses backend.
//!
//! The transport is one of these:
//!
//! - the session's kept WebSocket
//!   (`crates/provider-common/src/responses_socket/mod.rs`), from the backend
//!   or through the entry's device alike;
//! - server-sent events;
//! - the WebSocket first, with server-sent events as the fallback.
//!
//! Both transports capture `x-codex-turn-state` sticky-routing tokens (from
//! HTTP/101 headers and WebSocket `codex.response.metadata` events) and echo
//! them on retries, reconnects and continuations within the same turn.
//!
//! Every answer of the service, a refusal included, is shown to the account's
//! quota, and the windows it reported are kept for the call's usage ledger row.

use std::{cell::{Cell, RefCell}, rc::Rc, sync::Arc};

use jush_provider_common::{
    CallEvent, ErrorCode, ProviderEvent, ProviderFailure, SendError, Socket, SocketError, encode_body,
    form::coded,
    quota::Observation,
    responses_socket::{Answer, Encoded, Events, Unanswered, Wire, log_fallback},
    wire::{
        WireError, decode_tagged, decode_untagged,
        responses::{Received, ResponsesEvent, sse_events},
    },
};
use jush_shared_types::{Metered, QuotaWindow, Timestamp};
use futures_util::StreamExt;
use http::{
    HeaderMap, HeaderValue, StatusCode,
    header::{ACCEPT, CONTENT_ENCODING, CONTENT_TYPE},
};
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use crate::{
    LABEL, Shared, TransportMode,
    session::{Session, TURN_STATE_HEADER},
};

/// Quota reports belong to one attempt, not to the kept socket. They update
/// the account even before the first output, but must not count as that
/// output: a dead socket can still reconnect after a quota event.
pub(crate) struct Reports {
    shared: Arc<Shared>,
    windows: RefCell<Vec<QuotaWindow>>,
    /// The bytes of the attempt's bodies, whichever way each went.
    sent: Rc<Cell<u64>>,
}

impl Reports {
    pub(crate) fn new(shared: Arc<Shared>) -> Rc<Self> {
        Rc::new(Self { shared, windows: RefCell::default(), sent: Rc::default() })
    }

    fn observe(&self, observation: Observation<'_>, started: Timestamp) {
        if let Some(windows) = self.shared.quota.observe(observation, started) {
            self.windows.borrow_mut().extend(windows);
        }
    }

    pub(crate) fn take(&self) -> Option<ProviderEvent> {
        let windows = self.windows.take();
        (!windows.is_empty()).then_some(ProviderEvent::Call(CallEvent::Observed(windows)))
    }

    /// The bytes sent since the last time, for the call's log line.
    pub(crate) fn take_sent(&self) -> Option<ProviderEvent> {
        let sent = self.sent.take();
        (sent > 0).then_some(ProviderEvent::Call(CallEvent::Sent(sent)))
    }
}

/// Why a request did not open.
pub(crate) enum OpenError {
    /// The service answered with a failure status.
    Refused(Box<Refusal>),
    /// No answer: the connection failed or timed out.
    Failed(ProviderFailure),
}

/// A failure answer, whole: the record keeps it.
#[derive(Debug, Clone)]
pub(crate) struct Refusal {
    pub(crate) status: StatusCode,
    pub(crate) headers: HeaderMap,
    pub(crate) body: String,
}

/// What a kept socket must have been opened for to serve a request.
pub(crate) struct SocketScope<'a> {
    pub(crate) account_id: &'a str,
    pub(crate) cache_session: &'a str,
    pub(crate) thread_id: &'a str,
}

/// A request that went over a WebSocket, as far as its first event.
enum Tried {
    Answering(Answer),
    Unanswered(Unanswered),
    Cancelled,
}

/// Opens the request by the provider's transport.
///
/// A kept WebSocket that fails before its first event, or whose endpoint
/// forgot the response to go on from, is replaced once, by one that carries
/// the full request and the current `x-codex-turn-state`.
///
/// With `TransportMode::Auto`, a fresh WebSocket that fails before its first
/// event gives way to server-sent events, unless the run was cancelled or the
/// entry's device is what failed. Sockets that keep cutting answers off do so
/// for a while.
pub(crate) async fn open(
    http: &jush_provider_common::ProviderHttp,
    session: &Session,
    scope: SocketScope<'_>,
    headers: &HeaderMap,
    body: &Encoded,
    cancel: &CancellationToken,
    observed: &Rc<Reports>,
) -> Result<Events, OpenError> {
    let shared = &observed.shared;
    let nothing = || futures_util::stream::empty().boxed_local();
    if session.socket.keeps_cutting_off() {
        shared.socket_pause.start(&*shared.clock);
    }
    match shared.transport {
        TransportMode::Sse => {}
        TransportMode::WebSocket => {
            return Ok(match over_socket(http, session, scope, headers, body, cancel, observed).await? {
                Tried::Answering(answer) => answer.events(),
                Tried::Unanswered(unanswered) => unanswered.events(),
                Tried::Cancelled => nothing(),
            });
        }
        TransportMode::Auto if shared.socket_pause.is_on(&*shared.clock) => {}
        TransportMode::Auto => match over_socket(http, session, scope, headers, body, cancel, observed).await {
            Ok(Tried::Answering(answer)) => return Ok(answer.events()),
            Ok(Tried::Cancelled) => return Ok(nothing()),
            Ok(Tried::Unanswered(_)) => log_fallback(),
            // The same request would go out from the same device.
            Err(OpenError::Failed(failure))
                if matches!(failure.code, Some(ErrorCode::DeviceRemoved | ErrorCode::DeviceOffline)) =>
            {
                return Err(OpenError::Failed(failure));
            }
            Err(OpenError::Failed(_)) => shared.socket_pause.start(&*shared.clock),
            // A 401 refusal on handshake must reach the caller's token
            // refresh loop instead of retrying the expired token over SSE.
            Err(OpenError::Refused(refusal)) if refusal.status == StatusCode::UNAUTHORIZED => {
                return Err(OpenError::Refused(refusal));
            }
            Err(OpenError::Refused(_)) => {}
        },
    }
    if cancel.is_cancelled() {
        return Ok(nothing());
    }
    session.socket.drop_socket("sse");
    let headers = with_latest_turn_state(headers, session);
    sse(http, session, &headers, body, cancel, observed).await
}

/// Sends the request on the session's kept WebSocket, or on a new one.
async fn over_socket(
    http: &jush_provider_common::ProviderHttp,
    session: &Session,
    scope: SocketScope<'_>,
    headers: &HeaderMap,
    body: &Encoded,
    cancel: &CancellationToken,
    observed: &Rc<Reports>,
) -> Result<Tried, OpenError> {
    let scope = [scope.account_id, scope.cache_session, scope.thread_id];
    // Whatever kept the request from going on, a new socket takes the whole
    // of it.
    let gone_on = session.socket.go_on(&scope, body, &wire(session, observed), cancel).await;
    let answered = match gone_on {
        Ok(answer) => Ok(answer),
        Err(_) if cancel.is_cancelled() => return Ok(Tried::Cancelled),
        Err(_) => {
            let headers = with_latest_turn_state(headers, session);
            let socket = connect(http, session, &headers, observed).await?;
            // Its quota reports are newer than the handshake's.
            session.socket.start(socket, &scope, body, &wire(session, observed), cancel).await
        }
    };
    match answered {
        Ok(answer) if is_inband_unauthorized(&answer.first) => {
            let body = answer.first.text;
            session.socket.drop_socket("auth_expired");
            Err(OpenError::Refused(Box::new(Refusal {
                status: StatusCode::UNAUTHORIZED,
                headers: HeaderMap::new(),
                body,
            })))
        }
        Ok(answer) => Ok(Tried::Answering(answer)),
        Err(_) if cancel.is_cancelled() => Ok(Tried::Cancelled),
        Err(unanswered) => Ok(Tried::Unanswered(unanswered)),
    }
}

/// Reads the messages of a request that starts now.
fn wire(session: &Session, observed: &Rc<Reports>) -> Wire {
    let started = observed.shared.clock.now();
    let (session, reports) = (session.clone(), observed.clone());
    Wire {
        label: LABEL,
        silence: None,
        idle: observed.shared.stream_idle_timeout,
        decode: Rc::new(move |text| decode_message(text, &session, &reports, started)),
        sent: observed.sent.clone(),
    }
}

fn with_latest_turn_state(headers: &HeaderMap, session: &Session) -> HeaderMap {
    let mut updated = headers.clone();
    if let Some(turn_state) = session.turn_state()
        && let Ok(value) = HeaderValue::from_str(&turn_state)
    {
        updated.insert(TURN_STATE_HEADER, value);
    }
    updated
}

/// Whether an in-band WebSocket error frame reports HTTP 401 so the caller's
/// token-refresh loop can renew credentials and retry once.
fn is_inband_unauthorized(received: &Received) -> bool {
    if !matches!(
        received.event,
        ResponsesEvent::Error(_) | ResponsesEvent::Failed(_)
    ) {
        return false;
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&received.text) else {
        return false;
    };
    let frame = value
        .get("event")
        .filter(|event| event.is_object())
        .unwrap_or(&value);
    ["status", "status_code"]
        .iter()
        .find_map(|key| frame.get(key)?.as_u64())
        == Some(401)
}

/// The request over server-sent events, with a header timeout.
async fn sse(
    http: &jush_provider_common::ProviderHttp,
    session: &Session,
    headers: &HeaderMap,
    body: &Encoded,
    cancel: &CancellationToken,
    observed: &Reports,
) -> Result<Events, OpenError> {
    let shared = &observed.shared;
    // The status the service refused the request's coding with.
    let mut doubted: Option<StatusCode> = None;
    let response = loop {
        let whole = body.clone();
        let whole = encode_body(LABEL, move || whole.http()).await.map_err(OpenError::Failed)?;
        let coding = shared.form.coding().filter(|_| doubted.is_none());
        let (bytes, coding) = coded(LABEL, whole, coding).await.map_err(OpenError::Failed)?;
        observed.sent.set(observed.sent.get() + bytes.len() as u64);
        let requested_at = shared.clock.now();
        let mut post = http.post(shared.responses_url.clone()).headers(headers.clone()).body(bytes);
        if let Some(coding) = coding {
            post = post.header(CONTENT_ENCODING, coding.header());
        }
        let response = match tokio::time::timeout(shared.header_timeout, post.send()).await {
            Err(_) => {
                let message = format!(
                    "Codex SSE response headers timed out after {}ms",
                    shared.header_timeout.as_millis()
                );
                return Err(OpenError::Failed(ProviderFailure::no_answer(message)));
            }
            Ok(Err(error)) => return Err(OpenError::Failed(ProviderFailure::transport(LABEL, error))),
            Ok(Ok(response)) => response,
        };
        let status = response.status();
        observed.observe(Observation::Response {
            status,
            headers: response.headers(),
            metered: Metered::Account,
        }, requested_at);
        if coding.is_some() && shared.form.may_be_why(status) {
            doubted = Some(status);
            continue;
        }
        if status.is_success() {
            if coding.is_some() {
                shared.form.read();
            }
            if let Some(status) = doubted {
                shared.form.refused(status);
            }
        }
        break response;
    };
    if !response.status().is_success() {
        let status = response.status();
        let headers = response.headers().clone();
        // An unreadable body counts as empty; the status and headers still
        // say what failed.
        let body = response.text().await.unwrap_or_default();
        return Err(OpenError::Refused(Box::new(Refusal {
            status,
            headers,
            body,
        })));
    }
    session.capture_turn_state_headers(response.headers());
    Ok(sse_events(response.bytes_stream(), LABEL, cancel.clone()).boxed_local())
}

/// Opens a new WebSocket with `headers`.
async fn connect(
    http: &jush_provider_common::ProviderHttp,
    session: &Session,
    headers: &HeaderMap,
    observed: &Reports,
) -> Result<Socket, OpenError> {
    let shared = &observed.shared;
    let mut headers = headers.clone();
    headers.remove(ACCEPT);
    headers.remove(CONTENT_TYPE);
    headers.insert(
        "openai-beta",
        HeaderValue::from_static("responses_websockets=2026-02-06"),
    );
    let requested_at = shared.clock.now();
    let observe = |status: StatusCode, headers: &HeaderMap| {
        observed.observe(Observation::Response {
            status,
            headers,
            metered: Metered::Account,
        }, requested_at);
    };
    // The entry's own headers are an API key's; a subscription has none.
    let opening = http.websocket(&shared.responses_url, &headers, None);
    let failure = match tokio::time::timeout(shared.connect_timeout, opening).await {
        Err(_) => ProviderFailure::no_answer(format!(
            "Codex WebSocket connect timed out after {}ms",
            shared.connect_timeout.as_millis()
        )),
        Ok(Ok((socket, answer))) => {
            observe(answer.status(), answer.headers());
            session.capture_turn_state_headers(answer.headers());
            return Ok(socket);
        }
        Ok(Err(SocketError::Refused(answer))) => {
            observe(answer.status(), answer.headers());
            let (parts, body) = answer.into_parts();
            return Err(OpenError::Refused(Box::new(Refusal {
                status: parts.status,
                headers: parts.headers,
                body: String::from_utf8_lossy(&body).into_owned(),
            })));
        }
        Ok(Err(SocketError::Device(refusal))) => ProviderFailure::transport(LABEL, SendError::Device(refusal)),
        Ok(Err(SocketError::Failed(cause))) => ProviderFailure::no_answer(format!("Codex WebSocket connect failed: {cause}")),
    };
    Err(OpenError::Failed(failure))
}

/// The envelope the Codex WebSocket wraps an event in: metadata frames carry
/// `headers` (including `x-codex-turn-state`), a completed response arrives as
/// `response.done` with the response beside it, other events nested under
/// `event`, and the rest as themselves.
#[derive(Deserialize)]
struct Envelope {
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    headers: Option<serde_json::Map<String, serde_json::Value>>,
    #[serde(default)]
    event: Option<serde_json::Map<String, serde_json::Value>>,
    #[serde(default)]
    response: Option<serde_json::Value>,
}

fn capture_metadata_turn_state(
    headers: Option<&serde_json::Map<String, serde_json::Value>>,
    session: &Session,
) {
    if let Some(headers) = headers {
        for (name, value) in headers {
            if name.eq_ignore_ascii_case(TURN_STATE_HEADER)
                && let Some(token) = value.as_str()
            {
                session.record_turn_state(token);
            }
        }
    }
}

/// Decodes one message: captures `x-codex-turn-state` from top-level or
/// nested `event` metadata frames and returns `None` for any event type Jush
/// does not map.
fn decode_message(text: &str, session: &Session, observed: &Reports, started: Timestamp) -> Result<Option<Received>, WireError> {
    let envelope: Envelope = decode_untagged(text)?;
    let (meta_kind, meta_headers) = match (&envelope.kind, &envelope.event) {
        (Some(kind), _) => (Some(kind.as_str()), envelope.headers.as_ref()),
        (None, Some(event)) => (
            event.get("type").and_then(serde_json::Value::as_str),
            event.get("headers").and_then(serde_json::Value::as_object),
        ),
        (None, None) => (None, None),
    };
    if meta_kind == Some("codex.rate_limits") {
        let event = match envelope.event {
            Some(event) => serde_json::Value::Object(event),
            None => decode_untagged(text)?,
        };
        observed.observe(Observation::Event(&event), started);
        return Ok(None);
    }
    if matches!(
        meta_kind,
        Some("codex.response.metadata" | "response.metadata")
    ) {
        capture_metadata_turn_state(meta_headers, session);
        return Ok(None);
    }
    let event = if envelope.kind.as_deref() == Some("response.done") {
        let completed =
            serde_json::json!({ "type": "response.completed", "response": envelope.response });
        decode_tagged::<ResponsesEvent>(&completed.to_string())?
    } else if let Some(event) = envelope.event {
        decode_tagged::<ResponsesEvent>(&serde_json::Value::Object(event).to_string())?
    } else {
        decode_tagged::<ResponsesEvent>(text)?
    };
    Ok(event.map(|event| Received {
        event,
        text: text.to_owned(),
    }))
}
