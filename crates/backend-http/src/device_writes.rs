//! A lost response on a reused HTTP connection can make the browser
//! resend even a POST. Only the first request with a ticket can proceed.
//! This is not authorization: the session gate and device admission still
//! apply. A direct channel delivers its final message at most once.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use axum::Json;
use axum::extract::{FromRequestParts, State};
use axum::http::{StatusCode, request::Parts};
use jush_shared_types::Timestamp;
use jush_web_api_protocol::{error::ErrorCode, ids::DeviceId, sessions::SessionId};
use uuid::Uuid;

use super::{AppState, error::ApiError, gate::CurrentSession};

/// A browser can leave tickets unused indefinitely. Bound one session's
/// outstanding reservations to about 24 KiB. Even an evicted ticket fails
/// closed. A write, once admitted, no longer occupies a slot.
const OUTSTANDING: usize = 1024;

#[derive(Default)]
pub struct DeviceWrites(Mutex<HashMap<SessionId, VecDeque<(Uuid, Timestamp)>>>);

impl DeviceWrites {
    fn issue(&self, session: SessionId, expires: Timestamp) -> Uuid {
        let ticket = Uuid::new_v4();
        let mut all = self.0.lock().expect("the ticket table is intact");
        let tickets = all.entry(session).or_default();
        if tickets.len() == OUTSTANDING {
            tickets.pop_front();
        }
        tickets.push_back((ticket, expires));
        ticket
    }

    pub(super) fn take(&self, session: &SessionId, ticket: Uuid, now: Timestamp) -> bool {
        let mut all = self.0.lock().expect("the ticket table is intact");
        let Some(tickets) = all.get_mut(session) else { return false };
        let Some(at) = tickets.iter().position(|(id, _)| *id == ticket) else { return false };
        let valid = tickets.remove(at).is_some_and(|(_, expires)| expires > now);
        if tickets.is_empty() {
            all.remove(session);
        }
        valid
    }

    pub(super) fn reap(&self, now: Timestamp) {
        self.0.lock().expect("the ticket table is intact").retain(|_, tickets| {
            tickets.retain(|(_, expires)| *expires > now);
            !tickets.is_empty()
        });
    }
}

pub(super) async fn issue(State(state): State<AppState>, session: CurrentSession) -> Json<String> {
    Json(state.writes.issue(session.id, session.expires_at).simple().to_string())
}

/// A ticket identifies an upload across requests. Only the initial
/// reservation (or a cancellation before it) spends it on the shard.
pub(super) struct WriteTicket {
    pub ticket: Uuid,
    pub device: DeviceId,
}

pub(super) fn single<'a>(headers: &'a axum::http::HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

fn missing() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT, ErrorCode::DeviceOperationFailed,
        "The device write has no unused ticket for this session",
    )
}

impl FromRequestParts<AppState> for WriteTicket {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &AppState) -> Result<Self, ApiError> {
        let ticket = single(&parts.headers, "x-jush-write").and_then(|id| Uuid::try_parse(id).ok());
        let device = single(&parts.headers, "x-jush-device").and_then(|id| DeviceId::try_from(id).ok());
        Ok(Self { ticket: ticket.ok_or_else(missing)?, device: device.ok_or_else(missing)? })
    }
}

/// Spend before reading any body. A move during the round trip for a
/// ticket must not send the write to a different primary device.
pub(super) struct WriteOn(pub(super) DeviceId);

impl FromRequestParts<AppState> for WriteOn {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let session = CurrentSession::from_request_parts(parts, state).await?;
        let WriteTicket { ticket, device } = WriteTicket::from_request_parts(parts, state).await?;
        state.writes.take(&session.id, ticket, state.services.clock.now()).then_some(Self(device)).ok_or_else(missing)
    }
}

/// Only a declared control that changes a device spends a ticket. Resolve
/// it at the header, before the request body can block or be replayed.
pub(super) struct ControlWrite(pub(super) Option<DeviceId>);

impl FromRequestParts<AppState> for ControlWrite {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        use jush_plugin_interface::{CallKind, Scope};
        let axum::extract::Path((_, plugin, name)) = axum::extract::Path::<(String, String, String)>::from_request_parts(parts, state)
            .await.map_err(|_| ApiError::invalid_body("Invalid control path"))?;
        let binding = state.services.plugins.method(&plugin, &name, Scope::Conversation)
            .and_then(|method| method.binding());
        if matches!(binding, Some((_, control)) if control.kind == CallKind::Operates) {
            let WriteOn(expected) = WriteOn::from_request_parts(parts, state).await?;
            return Ok(Self(Some(expected)));
        }
        Ok(Self(None))
    }
}
