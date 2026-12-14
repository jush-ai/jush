//! `WS /api/acp`: an ACP client's connection, the WebSocket profile of ACP's
//! remote transport draft
//! (<https://agentclientprotocol.com/rfds/streamable-http-websocket-transport>),
//! whose sessions the user's shard serves
//! (`crates/backend-user-shard/src/acp/mod.rs`).
//!
//! - The client authenticates with its web session's token, as
//!   `Authorization: Bearer`, the token a browser's cookie holds. No cookie is
//!   set or read. The upgrade renews the session as a request does, since a
//!   client makes no other request.
//! - The origin check in front of every web app route applies (`gate.rs`): a
//!   program sends no `Origin`, and a page of another site is refused.
//! - No subprotocol is required: the official SDK's client offers none.
//! - `Acp-Connection-Id` in the 101 names the connection, by the request id of
//!   its upgrade.
//! - One JSON-RPC 2.0 message per text frame. A binary frame is ignored. A
//!   frame that is no message, a batch included, is answered -32700 or -32600.
//!   The shard is passed requests and notifications only, their envelopes
//!   checked.
//! - The connection starts with one `initialize` whose params are its own. A
//!   request before it or a second one is answered -32600, and a notification
//!   before it is dropped.
//! - A ping goes once nothing was written for the page connection's heartbeat
//!   interval, so no proxy takes a quiet turn's connection for an idle one.
//! - The connection ends with its session, signed out or expired, with close
//!   code 4401 and reason `session_ended`. However it ends, the turns of its
//!   sessions go on.
//!
//! The connection runs in two tasks, so that a client that stops reading never
//! stops the reads that end it:
//!
//! ```text
//!  client --> reader (this task) --- messages --> the user's shard
//!  client <-- writer <------------- replies ----- the user's shard
//! ```

use std::time::Duration;

use agent_client_protocol_schema::v1::{
    AGENT_METHOD_NAMES, Error, InitializeRequest, JsonRpcMessage, RequestId,
    Response as RpcResponse,
};
use axum::Extension;
use axum::extract::State;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade, close_code};
use axum::http::header::AUTHORIZATION;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::Response;
use futures_util::stream::SplitSink;
use futures_util::{SinkExt as _, StreamExt as _};
use jush_backend_database::accounts::{ResolvedSession, TokenHash};
use jush_backend_user_shard::acp::{AcpClient, AcpMessage};
use jush_shared_types::MODEL_MEDIA_MAX_BYTES;
use jush_web_api_protocol::error::ErrorCode;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::Instrument as _;

use super::AppState;
use super::connection::{Closing, session_expiry};
use super::error::ApiError;
use super::gate;
use super::page_client::PageClient;

/// The header of the 101 that names the connection.
const CONNECTION_ID: HeaderName = HeaderName::from_static("acp-connection-id");

/// The close code of a connection whose session was signed out or expired: a
/// private code that reads as HTTP's 401.
const SESSION_ENDED: u16 = 4401;

/// The most bytes of one message of the client's: a prompt that holds an
/// inline model medium as base64, with room for its text.
///
/// Bounded because a WebSocket JSON message is read whole into memory.
const MAX_MESSAGE_BYTES: usize = MODEL_MEDIA_MAX_BYTES as usize / 3 * 4 + 1024 * 1024;

/// The most bytes of a message parsed on the reader's task; a longer one, with
/// a file in it, takes more than about a millisecond and is parsed on the
/// blocking pool.
const INLINE_BYTES: usize = 64 * 1024;

/// The messages between the reader, the shard and the writer that wait for the
/// next to take them.
///
/// Bounded so that a client that sends or reads slowly holds its sender back
/// instead of growing a queue.
const QUEUE: usize = 16;

/// `WS /api/acp`: a missing or ended session answers 401 before the upgrade.
pub(super) async fn connect(
    State(state): State<AppState>,
    Extension(Closing(closing)): Extension<Closing>,
    headers: HeaderMap,
    client: PageClient,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Result<Response, ApiError> {
    let token = bearer(&headers).ok_or_else(ApiError::unauthenticated)?;
    let session = gate::resolve_session(&state.services, token)
        .await?
        .ok_or_else(ApiError::unauthenticated)?;
    tracing::Span::current().record("user_id", tracing::field::display(&session.user.id));
    if session.user.chooses_password {
        return Err(ApiError::password_choice_required());
    }
    let upgrade = upgrade.map_err(|_| {
        ApiError::new(
            StatusCode::UPGRADE_REQUIRED,
            ErrorCode::UpgradeRequired,
            "The ACP endpoint is a WebSocket",
        )
    })?;
    let token = TokenHash::of(token);
    let id = HeaderValue::from_str(client.request.as_str()).expect("a request ID is visible ASCII");
    let span = tracing::Span::current();
    let mut response = upgrade
        .max_message_size(MAX_MESSAGE_BYTES)
        .max_frame_size(MAX_MESSAGE_BYTES)
        .on_upgrade(move |socket| serve(socket, state, closing, client, session, token).instrument(span));
    response.headers_mut().insert(CONNECTION_ID, id);
    Ok(response)
}

/// The token of the request's `Authorization: Bearer`.
fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme
        .eq_ignore_ascii_case("Bearer")
        .then(|| token.trim())
        .filter(|token| !token.is_empty())
}

/// How a connection ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ending {
    /// The client closed the connection, or it broke.
    ClientGone,
    /// A write to the client failed.
    WriteFailed,
    BackendClosing,
    /// The session was signed out, or expired.
    SessionEnded,
    /// The session could not be read at its expiry.
    SessionUnread,
}

impl Ending {
    /// The close the client hears, none when it hears nothing more.
    fn close(self) -> Option<(u16, &'static str)> {
        match self {
            Self::ClientGone | Self::WriteFailed => None,
            Self::BackendClosing => Some((close_code::AWAY, "backend_closing")),
            Self::SessionEnded => Some((SESSION_ENDED, "session_ended")),
            Self::SessionUnread => Some((close_code::ERROR, "internal_error")),
        }
    }

    fn reason(self) -> &'static str {
        match self {
            Self::ClientGone => "client closed",
            Self::WriteFailed => "write failed",
            Self::BackendClosing => "backend closing",
            Self::SessionEnded => "session ended",
            Self::SessionUnread => "session unread",
        }
    }
}

/// What the reader does with a message of the client's.
enum Read {
    /// The shard takes it.
    Forward(AcpMessage),
    /// The transport refuses it, with this answer.
    Refuse(String),
    /// Nothing is owed for it.
    Drop,
}

/// Serves a connection until it ends, then logs why.
async fn serve(
    socket: WebSocket,
    state: AppState,
    closing: CancellationToken,
    client: PageClient,
    session: ResolvedSession,
    token: TokenHash,
) {
    let opened_at = Instant::now();
    let connection = client.request.clone();
    let user = session.user.id.clone();
    tracing::info!(
        event = "acp_connection.opened",
        request_id = %connection,
        user = %user,
        session = %session.id,
        cf_ray = client.ray.as_deref(),
        user_agent = client.user_agent.as_deref(),
        "an ACP connection opened"
    );
    let tuning = state.services.pages;
    let (sink, mut stream) = socket.split();
    let (to_shard, messages) = mpsc::channel(QUEUE);
    let (replies, from_shard) = mpsc::channel(QUEUE);
    let (finish, finished) = oneshot::channel();
    let mut writer = tokio::spawn(write(sink, from_shard, finished, tuning.heartbeat).in_current_span());
    let watch = state.services.sync.watch_session(&user, token.clone());
    let expiry = session_expiry(state.services.clone(), token, session.expires_at);
    tokio::pin!(expiry);
    // Cancelled however the connection ends.
    let ended = CancellationToken::new();
    let _ended = ended.clone().drop_guard();
    let acp = AcpClient {
        connection: connection.clone(),
        messages,
        ended: ended.clone(),
        replies: replies.clone(),
    };
    // A shard that is closing takes no connection, and the backend's close
    // follows.
    let _ = state.shards.of(&user).adopt(move |shard| shard.serve_acp(acp)).await;
    let mut initialized = false;
    // The message the shard has not taken yet, ahead of which no other is read.
    let mut pending: Option<AcpMessage> = None;
    let mut refusal: Option<String> = None;
    let ending = loop {
        tokio::select! {
            biased;
            () = closing.cancelled() => break Ending::BackendClosing,
            () = watch.marked() => {
                if watch.take().session_ended {
                    break Ending::SessionEnded;
                }
            }
            ended = &mut expiry => match ended {
                Ok(()) => break Ending::SessionEnded,
                Err(error) => {
                    tracing::error!(event = "acp_connection.session_read_failed", error = &error as &dyn std::error::Error, "an ACP connection's session could not be read");
                    break Ending::SessionUnread;
                }
            },
            _ = &mut writer => break Ending::WriteFailed,
            // The shard stopped serving, which it does as it closes.
            () = to_shard.closed() => break Ending::BackendClosing,
            permit = to_shard.reserve(), if pending.is_some() => match (permit, pending.take()) {
                (Ok(permit), Some(message)) => permit.send(message),
                _ => break Ending::BackendClosing,
            },
            permit = replies.reserve(), if refusal.is_some() => match (permit, refusal.take()) {
                (Ok(permit), Some(answer)) => permit.send(answer),
                _ => break Ending::WriteFailed,
            },
            message = stream.next(), if pending.is_none() && refusal.is_none() => match message {
                Some(Ok(Message::Text(text))) => match read(parse(text).await, &mut initialized) {
                    Read::Forward(message) => pending = Some(message),
                    Read::Refuse(answer) => refusal = Some(answer),
                    Read::Drop => {}
                },
                // Binary frames are ignored, and pings are answered by the
                // socket itself.
                Some(Ok(Message::Binary(_) | Message::Ping(_) | Message::Pong(_))) => {}
                Some(Ok(Message::Close(_)) | Err(_)) | None => break Ending::ClientGone,
            },
        }
    };
    // The shard's sessions end; their turns go on.
    ended.cancel();
    let close = ending.close();
    let mut close_late = false;
    if let Some(close) = close
        && !writer.is_finished()
    {
        // A client that stopped reading holds the close no longer than its
        // bound.
        let _ = finish.send(close);
        close_late = tokio::time::timeout(tuning.close_wait, &mut writer).await.is_err();
    }
    writer.abort();
    let (close_code, close_reason) = close.unzip();
    tracing::info!(
        event = "acp_connection.ended",
        request_id = %connection,
        user = %user,
        reason = ending.reason(),
        close_code,
        close_reason,
        close_late,
        life_ms = millis(opened_at.elapsed()),
        "an ACP connection ended"
    );
}

/// The JSON of the client's text frame `text`.
async fn parse(text: Utf8Bytes) -> serde_json::Result<Value> {
    if text.len() <= INLINE_BYTES {
        return serde_json::from_str(&text);
    }
    tokio::task::spawn_blocking(move || serde_json::from_str(&text))
        .await
        .unwrap_or_else(|error| Err(serde::de::Error::custom(error)))
}

/// The transport's rules for a message of the client's, `parsed` from its
/// frame: what the shard takes, or how it is refused. `initialized` says
/// whether `initialize` came, and is set as one that can be read comes.
fn read(parsed: serde_json::Result<Value>, initialized: &mut bool) -> Read {
    let message = match parsed {
        Ok(message) => message,
        Err(error) => return refuse(RequestId::Null, Error::parse_error().data(error.to_string())),
    };
    let Value::Object(mut message) = message else {
        // A batch, or no message at all.
        return refuse(RequestId::Null, Error::invalid_request());
    };
    // A request has an id, which may be null; a notification has none.
    let id = match message.remove("id").map(serde_json::from_value::<RequestId>) {
        None => None,
        Some(Ok(id)) => Some(id),
        Some(Err(_)) => {
            let why = "the id is no string, integer or null";
            return refuse(RequestId::Null, Error::invalid_request().data(why));
        }
    };
    let invalid = |why: &str| {
        let id = id.clone().unwrap_or(RequestId::Null);
        refuse(id, Error::invalid_request().data(why))
    };
    if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return invalid("jsonrpc is not \"2.0\"");
    }
    let method = match message.remove("method") {
        Some(Value::String(method)) => method,
        // A response, to a request Jush never makes.
        None if id.is_some() && (message.contains_key("result") || message.contains_key("error")) => {
            return Read::Drop;
        }
        _ => return invalid("the message names no method"),
    };
    let params = message.remove("params").unwrap_or(Value::Null);
    if !matches!(params, Value::Object(_) | Value::Array(_) | Value::Null) {
        return invalid("params are no object or array");
    }
    let Some(id) = id else {
        return if *initialized {
            Read::Forward(AcpMessage::Notification { method, params })
        } else {
            Read::Drop
        };
    };
    match (*initialized, method == AGENT_METHOD_NAMES.initialize) {
        (false, false) => return refuse(id, Error::invalid_request().data("initialize comes first")),
        (true, true) => {
            let why = "the connection is initialized already";
            return refuse(id, Error::invalid_request().data(why));
        }
        (false, true) => {
            if let Err(error) = serde_json::from_value::<InitializeRequest>(params.clone()) {
                return refuse(id, Error::invalid_params().data(error.to_string()));
            }
            *initialized = true;
        }
        (true, false) => {}
    }
    Read::Forward(AcpMessage::Request { id, method, params })
}

fn refuse(id: RequestId, error: Error) -> Read {
    let answer = JsonRpcMessage::wrap(RpcResponse::<Value>::new(id, Err(error)));
    Read::Refuse(serde_json::to_string(&answer).expect("an ACP message serializes to JSON"))
}

/// The writer: writes each reply as one text frame, and a ping once nothing was
/// written for `heartbeat`, until it is told how to close or a write fails.
async fn write(
    mut sink: SplitSink<WebSocket, Message>,
    mut replies: mpsc::Receiver<String>,
    mut finished: oneshot::Receiver<(u16, &'static str)>,
    heartbeat: Duration,
) {
    let mut wrote_at = Instant::now();
    loop {
        let message = tokio::select! {
            biased;
            close = &mut finished => {
                if let Ok((code, reason)) = close {
                    let frame = CloseFrame { code, reason: Utf8Bytes::from_static(reason) };
                    let _ = sink.send(Message::Close(Some(frame))).await;
                }
                return;
            }
            Some(reply) = replies.recv() => Message::Text(reply.into()),
            () = tokio::time::sleep_until(wrote_at + heartbeat) => Message::Ping(Default::default()),
        };
        if sink.send(message).await.is_err() {
            return;
        }
        wrote_at = Instant::now();
    }
}

/// A duration as the integer `_ms` fields of the log hold it.
fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}
