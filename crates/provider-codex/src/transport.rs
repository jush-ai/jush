//! How a Codex request reaches the Responses backend.
//!
//! The transport is one of these:
//!
//! - a kept WebSocket reused across calls of the session (with incremental
//!   `previous_response_id` continuations when the prefix matches, and a
//!   background Ping/Pong pump while idle between calls);
//! - server-sent events;
//! - the WebSocket first, with server-sent events as the fallback.
//!
//! Both transports capture `x-codex-turn-state` sticky-routing tokens (from
//! HTTP/101 headers and WebSocket `codex.response.metadata` events) and echo
//! them on retries, reconnects and continuations within the same turn.
//!
//! Every answer of the service, a refusal included, is shown to the account's
//! quota, and the windows it reported are kept for the call's usage ledger row.

use std::{cell::RefCell, collections::BTreeMap, rc::Rc, sync::Arc, time::Duration};

use jush_provider_common::{
    CallEvent, ProviderEvent, ProviderFailure,
    quota::Observation,
    wire::{
        WireError, decode_tagged, decode_untagged,
        responses::{Received, ResponsesEvent, sse_events},
        undecodable,
    },
};
use jush_shared_types::{Metered, QuotaWindow, Timestamp};
use futures_util::{SinkExt, StreamExt, stream::LocalBoxStream};
use http::{
    HeaderMap, HeaderValue, StatusCode,
    header::{ACCEPT, CONTENT_TYPE},
};
use serde::Deserialize;
use tokio::sync::mpsc;
// tokio-tungstenite rather than a higher-level client: the handshake must
// carry Codex's own headers.
use tokio_tungstenite::tungstenite::{
    self, Message, Utf8Bytes,
    client::IntoClientRequest,
    protocol::{CloseFrame, frame::coding::CloseCode},
};
use tokio_util::sync::CancellationToken;

use crate::{
    LABEL, Shared, TransportMode,
    request::Encoded,
    session::{
        ServerItem, Session, TURN_STATE_HEADER, WsCommand, WsEvent, WsHandle,
        server_item_from_done, server_items_from_completed,
    },
};

/// The events of an opened request, each with the text it arrived as, until
/// the response ends or the token fires.
pub(crate) type Events = LocalBoxStream<'static, Result<Received, ProviderFailure>>;

/// Quota reports belong to one attempt, not to the kept socket. They update
/// the account even before the first output, but must not count as that
/// output: a dead socket can still reconnect after a quota event.
pub(crate) struct Reports {
    shared: Arc<Shared>,
    windows: RefCell<Vec<QuotaWindow>>,
}

impl Reports {
    pub(crate) fn new(shared: Arc<Shared>) -> Rc<Self> {
        Rc::new(Self { shared, windows: RefCell::default() })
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

/// Routing identity of the request for socket reuse checks.
pub(crate) struct SocketScope<'a> {
    pub(crate) account_id: &'a str,
    pub(crate) cache_session: &'a str,
    pub(crate) thread_id: &'a str,
}

/// Opens the request by the provider's transport.
///
/// With a kept WebSocket, a reused socket (incremental or full) that fails
/// before its first event or reports `previous_response_not_found` /
/// `websocket_connection_limit_reached` transparently reconnects once with the
/// full request and current `x-codex-turn-state`.
///
/// With `TransportMode::Auto`, a fresh WebSocket that fails before its first
/// event gives way to server-sent events unless the run was cancelled.
///
/// An entry that connects through a device sends server-sent events alone,
/// whatever its transport: the WebSocket would leave from the backend.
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
    if http.goes_through_device() {
        session.drop_websocket("device_sse");
        return sse(http, session, headers, body, cancel, observed).await;
    }
    match shared.transport {
        TransportMode::Sse => {
            session.drop_websocket("sse_mode");
            sse(http, session, headers, body, cancel, observed).await
        }
        TransportMode::WebSocket => {
            open_websocket_strict(
                open_websocket(session, scope, headers, body, cancel, observed, false).await,
            )
            .await
        }
        TransportMode::Auto => {
            if websocket_unreachable(shared) {
                session.drop_websocket("websocket_unreachable");
                return sse(http, session, headers, body, cancel, observed).await;
            }
            match open_websocket(session, scope, headers, body, cancel, observed, true).await
            {
                Ok(Some(events)) => return Ok(events),
                Ok(None) => {}
                Err(OpenError::Failed(_)) => {
                    let until = shared
                        .clock
                        .now()
                        .to_jiff()
                        .checked_add(WEBSOCKET_RETRY_AFTER);
                    *unreachable_until(shared) = until.ok().map(Timestamp::truncate);
                }
                // A 401 refusal on handshake must reach the caller's token
                // refresh loop instead of retrying the expired token over SSE.
                Err(OpenError::Refused(refusal)) if refusal.status == StatusCode::UNAUTHORIZED => {
                    return Err(OpenError::Refused(refusal));
                }
                Err(OpenError::Refused(_)) => {}
            }
            if cancel.is_cancelled() {
                return Ok(futures_util::stream::empty().boxed_local());
            }
            let headers = with_latest_turn_state(headers, session);
            sse(http, session, &headers, body, cancel, observed).await
        }
    }
}

/// Tries a kept WebSocket first (when alive and matching `scope`), then opens
/// a fresh WebSocket carrying the latest `x-codex-turn-state` if reuse was
/// unavailable or failed recoverably before streaming output.
///
/// Returns `Ok(None)` only when `allow_sse_fallback` is true and a fresh
/// WebSocket failed or closed before its first event.
async fn open_websocket(
    session: &Session,
    scope: SocketScope<'_>,
    headers: &HeaderMap,
    body: &Encoded,
    cancel: &CancellationToken,
    observed: &Rc<Reports>,
    allow_sse_fallback: bool,
) -> Result<Option<Events>, OpenError> {
    if let Some(reused) = session.take_reusable_websocket(
        scope.account_id,
        scope.cache_session,
        scope.thread_id,
        body,
    ) {
        let mut events = stream_on_socket(
            reused.handle,
            reused.message,
            observed.clone(),
            cancel.clone(),
            session.clone(),
            body.clone(),
        );
        match events.next().await {
            Some(Ok(first)) if is_inband_unauthorized(&first) => {
                drop(events);
                session.drop_websocket("auth_expired");
                return Err(OpenError::Refused(Box::new(Refusal {
                    status: StatusCode::UNAUTHORIZED,
                    headers: HeaderMap::new(),
                    body: first.text,
                })));
            }
            Some(Ok(first)) if !is_recoverable_ws_error(&first.event, reused.incremental) => {
                return Ok(Some(
                    futures_util::stream::once(async { Ok(first) })
                        .chain(events)
                        .boxed_local(),
                ));
            }
            Some(_) | None if cancel.is_cancelled() => {
                return Ok(Some(futures_util::stream::empty().boxed_local()));
            }
            // Reused socket died or rejected stale continuation before output:
            // drop it and retry once on a fresh socket with full input.
            Some(_) | None => {
                drop(events);
                session.drop_websocket("reconnect");
            }
        }
    }

    let headers = with_latest_turn_state(headers, session);
    let mut events = open_fresh_websocket(session, scope, &headers, body, cancel, observed).await?;

    if !allow_sse_fallback {
        return Ok(Some(events));
    }
    match events.next().await {
        Some(Ok(first)) if is_inband_unauthorized(&first) => {
            drop(events);
            session.drop_websocket("auth_expired");
            Err(OpenError::Refused(Box::new(Refusal {
                status: StatusCode::UNAUTHORIZED,
                headers: HeaderMap::new(),
                body: first.text,
            })))
        }
        Some(Ok(first)) if !is_recoverable_ws_error(&first.event, false) => Ok(Some(
            futures_util::stream::once(async { Ok(first) })
                .chain(events)
                .boxed_local(),
        )),
        Some(_) | None if cancel.is_cancelled() => {
            Ok(Some(futures_util::stream::empty().boxed_local()))
        }
        Some(_) | None => {
            drop(events);
            session.drop_websocket("sse_fallback");
            Ok(None)
        }
    }
}

/// Unwraps `open_websocket` for `TransportMode::WebSocket`, where SSE fallback
/// is disabled and `Ok(None)` is unreachable.
async fn open_websocket_strict(
    result: Result<Option<Events>, OpenError>,
) -> Result<Events, OpenError> {
    match result? {
        Some(events) => Ok(events),
        None => Err(OpenError::Failed(ProviderFailure::no_answer(
            "Codex WebSocket stream ended before its first event",
        ))),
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

/// Whether `event` is a server-side WebSocket state rejection that a fresh
/// full request recovers from cleanly before any output was streamed.
fn is_recoverable_ws_error(event: &ResponsesEvent, incremental: bool) -> bool {
    let code = match event {
        ResponsesEvent::Error(error) => error
            .error
            .as_ref()
            .and_then(|inner| inner.code.as_deref())
            .or_else(|| error.code.as_deref()),
        ResponsesEvent::Failed(failed) => failed
            .response
            .as_ref()
            .and_then(|response| response.error.as_ref())
            .and_then(|inner| inner.code.as_deref()),
        _ => None,
    };
    match code {
        Some("previous_response_not_found") => incremental,
        Some("websocket_connection_limit_reached") => true,
        _ => false,
    }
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

/// How long a WebSocket that could not connect leaves the provider's requests
/// to server-sent events.
///
/// It is long enough that a network that blocks WebSockets does not cost each
/// request a failed connect, and short enough that a passing failure does not
/// cost the WebSocket for long.
const WEBSOCKET_RETRY_AFTER: Duration = Duration::from_secs(600);

/// Whether a WebSocket failed to connect within [`WEBSOCKET_RETRY_AFTER`].
fn websocket_unreachable(shared: &Shared) -> bool {
    let until = *unreachable_until(shared);
    until.is_some_and(|until| shared.clock.now() < until)
}

fn unreachable_until(shared: &Shared) -> std::sync::MutexGuard<'_, Option<Timestamp>> {
    shared
        .websocket_unreachable_until
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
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
    let requested_at = shared.clock.now();
    let send = http
        .post(shared.responses_url.clone())
        .headers(headers.clone())
        .body(body.http.clone())
        .send();
    let response = match tokio::time::timeout(shared.header_timeout, send).await {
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
    observed.observe(Observation::Response {
        status: response.status(),
        headers: response.headers(),
        metered: Metered::Account,
    }, requested_at);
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

/// Opens a new WebSocket connection, spawns its keepalive pump, stores it on
/// `session`, and sends the full `response.create` message.
async fn open_fresh_websocket(
    session: &Session,
    scope: SocketScope<'_>,
    headers: &HeaderMap,
    body: &Encoded,
    cancel: &CancellationToken,
    observed: &Rc<Reports>,
) -> Result<Events, OpenError> {
    let shared = &observed.shared;
    let Some(message) = body.websocket.clone() else {
        // The body is encoded with its WebSocket message whenever the
        // transport may use one.
        let failure = ProviderFailure::no_answer("Codex WebSocket request was not built");
        return Err(OpenError::Failed(failure));
    };
    let mut request = match shared.websocket_url.as_str().into_client_request() {
        Ok(request) => request,
        Err(error) => {
            let failure = ProviderFailure::no_answer(format!(
                "Codex WebSocket request cannot be built: {error}"
            ));
            return Err(OpenError::Failed(failure));
        }
    };
    for (name, value) in headers {
        if name != ACCEPT && name != CONTENT_TYPE {
            request.headers_mut().insert(name.clone(), value.clone());
        }
    }
    request.headers_mut().insert(
        "openai-beta",
        HeaderValue::from_static("responses_websockets=2026-02-06"),
    );
    let requested_at = shared.clock.now();
    let connect = tokio_tungstenite::connect_async(request);
    let (socket, response) = match tokio::time::timeout(shared.connect_timeout, connect).await {
        Err(_) => {
            let message = format!(
                "Codex WebSocket connect timed out after {}ms",
                shared.connect_timeout.as_millis()
            );
            return Err(OpenError::Failed(ProviderFailure::no_answer(message)));
        }
        Ok(Err(tungstenite::Error::Http(response))) => {
            observed.observe(Observation::Response {
                status: response.status(),
                headers: response.headers(),
                metered: Metered::Account,
            }, requested_at);
            let (parts, body) = (*response).into_parts();
            let body = String::from_utf8_lossy(body.as_deref().unwrap_or_default()).into_owned();
            let refusal = Refusal {
                status: parts.status,
                headers: parts.headers,
                body,
            };
            return Err(OpenError::Refused(Box::new(refusal)));
        }
        Ok(Err(error)) => {
            let failure =
                ProviderFailure::no_answer(format!("Codex WebSocket connect failed: {error}"));
            return Err(OpenError::Failed(failure));
        }
        Ok(Ok(connected)) => connected,
    };
    observed.observe(Observation::Response {
        status: response.status(),
        headers: response.headers(),
        metered: Metered::Account,
    }, requested_at);
    session.capture_turn_state_headers(response.headers());
    let handle = spawn_pump(socket);
    session.store_websocket(
        scope.account_id.to_owned(),
        scope.cache_session.to_owned(),
        scope.thread_id.to_owned(),
        handle.clone(),
    );
    Ok(stream_on_socket(
        handle,
        message,
        observed.clone(),
        cancel.clone(),
        session.clone(),
        body.clone(),
    ))
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Bound on best-effort Pong flushes and close handshakes so a stalled peer
/// never pins the pump task indefinitely.
const CONTROL_WRITE_TIMEOUT: Duration = Duration::from_secs(2);

/// Spawns a background pump that owns `socket`, replies to server `Ping`
/// frames with `Pong` while idle between calls, and forwards frames for the
/// active request.
fn spawn_pump(socket: Socket) -> WsHandle {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let task = tokio::spawn(ws_pump(socket, cmd_rx));
    WsHandle::new(cmd_tx, task.abort_handle())
}

async fn flush_control(socket: &mut Socket) -> bool {
    matches!(
        tokio::time::timeout(CONTROL_WRITE_TIMEOUT, socket.flush()).await,
        Ok(Ok(()))
    )
}

async fn ws_pump(mut socket: Socket, mut cmd_rx: mpsc::UnboundedReceiver<WsCommand>) {
    let mut active: Option<mpsc::UnboundedSender<WsEvent>> = None;
    loop {
        if let Some(reply) = active.as_ref() {
            tokio::select! {
                biased;
                cmd = cmd_rx.recv() => match cmd {
                    Some(WsCommand::Release) => {
                        active = None;
                    }
                    Some(WsCommand::Close(reason)) => {
                        close(&mut socket, reason).await;
                        return;
                    }
                    None => {
                        close(&mut socket, "closed").await;
                        return;
                    }
                    Some(WsCommand::Send { reply: next_reply, .. }) => {
                        let _ = next_reply.send(WsEvent::Closed);
                        close(&mut socket, "overlap").await;
                        return;
                    }
                },
                msg = socket.next() => match msg {
                    Some(Ok(Message::Ping(_))) => {
                        if !flush_control(&mut socket).await {
                            let _ = reply.send(WsEvent::Closed);
                            return;
                        }
                        if reply.send(WsEvent::Keepalive).is_err() {
                            close(&mut socket, "aborted").await;
                            return;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {
                        if reply.send(WsEvent::Keepalive).is_err() {
                            close(&mut socket, "aborted").await;
                            return;
                        }
                    }
                    Some(Ok(Message::Frame(_))) => {}
                    Some(Ok(Message::Text(text))) => {
                        if reply.send(WsEvent::Text(text.as_str().to_owned())).is_err() {
                            close(&mut socket, "aborted").await;
                            return;
                        }
                    }
                    Some(Ok(Message::Binary(bytes))) => {
                        let event = match String::from_utf8(bytes.to_vec()) {
                            Ok(text) => WsEvent::Text(text),
                            Err(error) => WsEvent::NotText(error.into_bytes()),
                        };
                        if reply.send(event).is_err() {
                            close(&mut socket, "aborted").await;
                            return;
                        }
                    }
                    None | Some(Ok(Message::Close(_))) => {
                        let _ = reply.send(WsEvent::Closed);
                        return;
                    }
                    Some(Err(error)) => {
                        let _ = reply.send(WsEvent::Failed(error));
                        return;
                    }
                }
            }
        } else {
            tokio::select! {
                cmd = cmd_rx.recv() => match cmd {
                    Some(WsCommand::Send { text, reply }) => {
                        if let Err(error) = socket.send(Message::Text(text)).await {
                            let _ = reply.send(WsEvent::SendFailed(error));
                            return;
                        }
                        active = Some(reply);
                    }
                    Some(WsCommand::Release) => {}
                    Some(WsCommand::Close(reason)) => {
                        close(&mut socket, reason).await;
                        return;
                    }
                    None => {
                        close(&mut socket, "closed").await;
                        return;
                    }
                },
                msg = socket.next() => match msg {
                    Some(Ok(Message::Ping(_))) => {
                        if !flush_control(&mut socket).await {
                            return;
                        }
                    }
                    Some(Ok(Message::Pong(_) | Message::Frame(_))) => {}
                    // Server closed, errored, or sent an unexpected data frame
                    // while no request was in flight: exit so the next call
                    // opens a fresh connection.
                    None
                    | Some(Ok(Message::Close(_) | Message::Text(_) | Message::Binary(_)))
                    | Some(Err(_)) => return,
                }
            }
        }
    }
}

/// Ensures an incomplete or cancelled WebSocket stream always closes and
/// drops its socket rather than leaving half-consumed frames for the next call.
struct StreamGuard {
    session: Session,
    handle: WsHandle,
    completed: bool,
    close_reason: &'static str,
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        if !self.completed {
            self.session
                .drop_websocket_if_same(&self.handle, self.close_reason);
        }
    }
}

/// Sends `message` on `handle` and streams its decoded Responses events.
///
/// - On `ResponsesEvent::Completed`, commits the continuation baseline and
///   releases the pump back to idle Ping/Pong mode so the socket stays open.
/// - On any failure, error, incomplete response, idle timeout, cancellation,
///   or early drop, the guard closes and drops the socket.
fn stream_on_socket(
    handle: WsHandle,
    message: Utf8Bytes,
    observed: Rc<Reports>,
    cancel: CancellationToken,
    session: Session,
    encoded: Encoded,
) -> Events {
    async_stream::stream! {
        let mut guard = StreamGuard {
            session: session.clone(),
            handle: handle.clone(),
            completed: false,
            close_reason: "aborted",
        };
        let idle = observed.shared.stream_idle_timeout;
        let started = observed.shared.clock.now();
        let Some(mut rx) = handle.send(message) else {
            guard.close_reason = "closed";
            yield Err(ProviderFailure::no_answer("Codex WebSocket closed before send"));
            return;
        };
        // Indexed fallback for servers that omit `response.output` on
        // completion; invalidated if any item lacks an index or if deltas
        // arrived without a matching completed item.
        let mut indexed_outputs: BTreeMap<u64, ServerItem> = BTreeMap::new();
        let mut indexed_valid = true;
        let mut saw_text_delta = false;
        let mut saw_message_done = false;
        loop {
            let next = tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    guard.close_reason = "aborted";
                    return;
                }
                next = recv_event(&mut rx, idle) => next,
            };
            let text = match next {
                Recv::Idle(idle) => {
                    guard.close_reason = "idle_timeout";
                    let message = format!("Codex WebSocket stream idled for {}ms", idle.as_millis());
                    yield Err(ProviderFailure::no_answer(message));
                    return;
                }
                Recv::Closed => {
                    guard.close_reason = "closed";
                    return;
                }
                Recv::SendFailed(error) => {
                    guard.close_reason = "send_failed";
                    yield Err(ProviderFailure::no_answer(format!("Codex WebSocket send failed: {error}")));
                    return;
                }
                Recv::Failed(error) => {
                    guard.close_reason = "failed";
                    yield Err(ProviderFailure::no_answer(format!("Codex WebSocket failed: {error}")));
                    return;
                }
                Recv::NotText(bytes) => {
                    guard.close_reason = "protocol_error";
                    let text = String::from_utf8_lossy(&bytes).into_owned();
                    let message = format!("{LABEL} API stream sent a binary message that is not UTF-8 text");
                    yield Err(ProviderFailure::protocol(message, text));
                    return;
                }
                Recv::Text(text) => text,
            };
            match decode_message(&text, &session, &observed, started) {
                Ok(None) => {}
                Ok(Some(received)) => {
                    match &received.event {
                        ResponsesEvent::TextDelta(_) => {
                            saw_text_delta = true;
                            yield Ok(received);
                        }
                        ResponsesEvent::ItemDone(done) => {
                            let item = server_item_from_done(done, &received.text);
                            if matches!(item, ServerItem::AssistantText(_)) {
                                saw_message_done = true;
                            }
                            if let Some(index) = done.output_index {
                                if indexed_outputs.insert(index, item).is_some() {
                                    indexed_valid = false;
                                }
                            } else {
                                indexed_valid = false;
                            }
                            yield Ok(received);
                        }
                        ResponsesEvent::Completed(completed) => {
                            let response_id = completed
                                .response
                                .as_ref()
                                .and_then(|response| response.id.as_deref());
                            // Prefer the authoritative server-ordered
                            // `response.output` array from the completion
                            // frame; fall back to `output_item.done` only when
                            // indices are contiguous from 0 and no streamed
                            // text was omitted.
                            let outputs = server_items_from_completed(&received.text).or_else(|| {
                                let contiguous = indexed_valid
                                    && (!saw_text_delta || saw_message_done)
                                    && indexed_outputs
                                        .keys()
                                        .enumerate()
                                        .all(|(expected, &actual)| actual == expected as u64);
                                contiguous.then(|| indexed_outputs.into_values().collect())
                            });
                            match outputs {
                                Some(outputs) => {
                                    session.commit_continuation(response_id, &encoded, outputs);
                                }
                                None => session.commit_continuation(None, &encoded, Vec::new()),
                            }
                            guard.completed = true;
                            handle.release();
                            yield Ok(received);
                            return;
                        }
                        ResponsesEvent::Failed(_)
                        | ResponsesEvent::Incomplete(_)
                        | ResponsesEvent::Error(_) => {
                            guard.close_reason = "response_failed";
                            yield Ok(received);
                            return;
                        }
                        _ => {
                            yield Ok(received);
                        }
                    }
                }
                Err(error) => {
                    guard.close_reason = "decode_error";
                    yield Err(undecodable(LABEL, &error, &text));
                    return;
                }
            }
        }
    }
    .boxed_local()
}

enum Recv {
    Text(String),
    NotText(Vec<u8>),
    Closed,
    SendFailed(tungstenite::Error),
    Failed(tungstenite::Error),
    Idle(Duration),
}

async fn recv_event(rx: &mut mpsc::UnboundedReceiver<WsEvent>, idle: Option<Duration>) -> Recv {
    loop {
        let event = match idle {
            None => rx.recv().await,
            Some(idle) => match tokio::time::timeout(idle, rx.recv()).await {
                Ok(event) => event,
                Err(_) => return Recv::Idle(idle),
            },
        };
        match event {
            None | Some(WsEvent::Closed) => return Recv::Closed,
            Some(WsEvent::Keepalive) => {}
            Some(WsEvent::SendFailed(error)) => return Recv::SendFailed(error),
            Some(WsEvent::Failed(error)) => return Recv::Failed(error),
            Some(WsEvent::NotText(bytes)) => return Recv::NotText(bytes),
            Some(WsEvent::Text(text)) => return Recv::Text(text),
        }
    }
}

/// Closes the socket with `reason`, best effort and bounded so a stalled peer
/// cannot hang the pump task.
async fn close(socket: &mut Socket, reason: &'static str) {
    let frame = CloseFrame {
        code: CloseCode::Normal,
        reason: reason.into(),
    };
    // A socket the vendor already closed has nothing to receive the frame.
    let _ = tokio::time::timeout(CONTROL_WRITE_TIMEOUT, socket.close(Some(frame))).await;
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
