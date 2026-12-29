//! A Responses request over the session's WebSocket
//! (`crates/provider-common/src/responses_socket/mod.rs`), as far as its
//! endpoint can take one.
//!
//! OpenAI's endpoint can, and so may a compatible one. An endpoint that cannot
//! does one of the following:
//!
//! - It refuses the handshake.
//! - It says nothing of a request, or refuses one that it then takes over HTTP.
//! - It does not know the response it just gave on the same socket.
//! - It cuts one answer after another off.
//!
//! The request then goes over server-sent events, and so do the entry's next
//! ones for a while.

use std::{cell::Cell, rc::Rc, time::Duration};

use http::{HeaderMap, StatusCode, header::AUTHORIZATION};
use jush_provider_common::{
    ProviderFailure, ProviderHttp, SendError, Socket, SocketError, DeviceRefusal, read_http_failure,
    responses_socket::{Encoded, Events, KeptSocket, Missed, Wire, log_fallback},
    wire::{WireError, responses::{Received, ResponsesEvent, decode_frame}},
};
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use crate::{Shared, run::LABEL};

/// How long a WebSocket may take to open.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long an endpoint may take to say anything of a request, the first word
/// that it took it included. One that takes the handshake and then says
/// nothing would hold the request for good, where server-sent events work.
const SILENCE: Duration = Duration::from_secs(60);

/// What came of a request offered to the WebSocket.
pub(crate) enum Offered {
    Answering(Events),
    /// The vendor refused the request itself, or the entry's device is gone.
    Refused(ProviderFailure),
    /// The request goes over server-sent events.
    NotTaken,
    /// The endpoint refused what came over the WebSocket: the request itself,
    /// or a request that comes this way, such as one that names the response
    /// before. It goes over server-sent events, whose answer tells which
    /// ([`works_over_http`]).
    Doubted,
}

/// The endpoint takes over HTTP the request it refused on its WebSocket, so
/// the entry's requests leave the WebSocket for a while.
pub(crate) fn works_over_http(shared: &Shared) {
    shared.socket_pause.start(&*shared.clock);
}

/// The request as the socket takes it.
pub(crate) struct Ask<'a> {
    pub(crate) body: &'a Encoded,
    /// The session whose cache the request reads, and its own.
    pub(crate) scope: [&'a str; 2],
    /// The conversation it serves, which the entry's headers may name.
    pub(crate) conversation: Option<&'a str>,
    pub(crate) cancel: &'a CancellationToken,
    /// The bytes of the request's bodies, whichever way each went.
    pub(crate) sent: &'a Rc<Cell<u64>>,
}

/// Offers a request to the session's WebSocket. A cancelled one is not taken.
pub(crate) async fn offer(shared: &Shared, http: &ProviderHttp, kept: &KeptSocket, ask: Ask<'_>) -> Offered {
    let clock = &*shared.clock;
    if kept.keeps_cutting_off() {
        shared.socket_pause.start(clock);
    }
    if !shared.over_socket || shared.socket_pause.is_on(clock) {
        kept.drop_socket("sse");
        return Offered::NotTaken;
    }
    let wire = Wire {
        label: LABEL,
        silence: Some(SILENCE),
        idle: None,
        decode: Rc::new(decode),
        sent: ask.sent.clone(),
    };
    let answer = match kept.go_on(&ask.scope, ask.body, &wire, ask.cancel).await {
        Ok(answer) => answer,
        Err(_) if ask.cancel.is_cancelled() => return Offered::NotTaken,
        // It would treat its next answers or requests alike.
        Err(Missed::Forgotten | Missed::Silent) => {
            log_fallback();
            shared.socket_pause.start(clock);
            return Offered::NotTaken;
        }
        Err(Missed::NoSocket | Missed::Lost) => {
            let socket = match connect(shared, http, ask.conversation).await {
                Ok(socket) => socket,
                Err(NotOpen::Device(failure)) => return Offered::Refused(failure),
                Err(NotOpen::Unable) => {
                    shared.socket_pause.start(clock);
                    return Offered::NotTaken;
                }
                Err(NotOpen::Key) => return Offered::NotTaken,
            };
            match kept.start(socket, &ask.scope, ask.body, &wire, ask.cancel).await {
                Ok(answer) => answer,
                Err(_) => {
                    if !ask.cancel.is_cancelled() {
                        log_fallback();
                        kept.drop_socket("unanswered");
                        shared.socket_pause.start(clock);
                    }
                    return Offered::NotTaken;
                }
            }
        }
    };
    match refusal(&answer.first, shared) {
        // The key, its rate and the vendor's own troubles are no matter of how
        // a request comes.
        Some((Some(status), failure))
            if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS)
                || status.is_server_error() =>
        {
            Offered::Refused(failure)
        }
        Some(_) => Offered::Doubted,
        None => Offered::Answering(answer.events()),
    }
}

/// Why no WebSocket opened.
enum NotOpen {
    /// The device the entry connects through is removed or offline, which
    /// the same request over HTTP would meet too.
    Device(ProviderFailure),
    /// The endpoint, or the way to it, has none.
    Unable,
    /// The endpoint refused the key or its rate, which says nothing of its
    /// WebSocket: the same request over HTTP brings its words.
    Key,
}

async fn connect(shared: &Shared, http: &ProviderHttp, conversation: Option<&str>) -> Result<Socket, NotOpen> {
    let mut headers = HeaderMap::new();
    if let Some(authorization) = &shared.authorization {
        headers.insert(AUTHORIZATION, authorization.clone());
    }
    let opening = http.websocket(&shared.url, &headers, conversation);
    let error = match tokio::time::timeout(CONNECT_TIMEOUT, opening).await {
        Ok(Ok((socket, _))) => return Ok(socket),
        Ok(Err(error)) => error,
        Err(_) => SocketError::Failed(format!("it did not open within {} s", CONNECT_TIMEOUT.as_secs())),
    };
    Err(match error {
        SocketError::Device(refusal @ (DeviceRefusal::Removed | DeviceRefusal::Offline { .. })) => {
            NotOpen::Device(ProviderFailure::transport(LABEL, SendError::Device(refusal)))
        }
        SocketError::Refused(answer)
            if matches!(answer.status(), StatusCode::UNAUTHORIZED | StatusCode::TOO_MANY_REQUESTS) =>
        {
            NotOpen::Key
        }
        error => {
            tracing::info!(
                event = "responses_socket.not_opened",
                provider = %shared.label,
                error = %error,
                "an endpoint opened no WebSocket: its requests go over server-sent events for a while"
            );
            NotOpen::Unable
        }
    })
}

/// Reads one message. A gateway may write an error without its `type`, as
/// `{"error": {…}}`, which is an error all the same.
fn decode(text: &str) -> Result<Option<Received>, WireError> {
    let untyped = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(text)
        .ok()
        .filter(|message| !message.contains_key("type") && message.contains_key("error"));
    let Some(mut message) = untyped else {
        return decode_frame(text);
    };
    message.insert("type".into(), "error".into());
    let typed = serde_json::Value::Object(message).to_string();
    // The record keeps what arrived.
    Ok(decode_frame(&typed)?.map(|received| Received {
        event: received.event,
        text: text.to_owned(),
    }))
}

/// The failure of a request the endpoint refused in its first event, read as
/// the HTTP answer it stands for, with that answer's status: the event carries
/// it beside the error an HTTP body holds, or reads as HTTP 400 without one.
/// None for any other event.
fn refusal(first: &Received, shared: &Shared) -> Option<(Option<StatusCode>, ProviderFailure)> {
    #[derive(Deserialize)]
    struct Status {
        #[serde(alias = "status_code")]
        status: u16,
    }
    if !matches!(first.event, ResponsesEvent::Error(_)) {
        return None;
    }
    let status = serde_json::from_str(&first.text)
        .ok()
        .and_then(|Status { status }| StatusCode::from_u16(status).ok());
    let failure = ProviderFailure::refused(
        LABEL,
        status.unwrap_or(StatusCode::BAD_REQUEST),
        &HeaderMap::new(),
        first.text.clone(),
        read_http_failure,
        shared.clock.now(),
    );
    Some((status, failure))
}
