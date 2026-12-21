//! `/hooks/<id>`: a call of a schedule's URL, which another system makes.
//!
//! No session gates it: its id and its secret are its only keys. The edge
//! counts it against its schedule's rate, or its caller's for an id no
//! schedule has, finds the user whose core holds the schedule, and hands
//! the call to that core's schedules plugin (`jush_plugin_schedules`), which
//! checks the secret. An unknown address and a wrong secret get one answer,
//! so its caller cannot tell which addresses exist; an unknown one is
//! refused before its body is read.

use std::time::Instant;

use axum::extract::{Path, Request, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use jush_backend_user_shard::hook_limits::CALLS_PER_MINUTE;
use jush_core_api::body::read;
use jush_core_api::error::ApiError;
use jush_core_api::page_client::client_address;
use jush_plugin_schedules::{CallAnswer, FromServer, HookCall, PLUGIN};
use jush_shared_types::{B64Bytes, ScheduleId};
use jush_web_api_protocol::error::ErrorCode;

use super::AppState;

/// The one answer an unknown address and a wrong secret share.
fn unauthorized() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        ErrorCode::Unauthenticated,
        "The call carries no valid secret for this address",
    )
}

fn too_many() -> ApiError {
    ApiError::new(
        StatusCode::TOO_MANY_REQUESTS,
        ErrorCode::RateLimited,
        format!("This address takes {CALLS_PER_MINUTE} calls a minute"),
    )
}

/// `POST /hooks/:id`: a call of a schedule's URL.
pub(super) async fn hook(State(state): State<AppState>, Path(id): Path<String>, request: Request) -> Result<Response, ApiError> {
    let limits = &state.services.hook_limits;
    let (parts, body) = request.into_parts();
    let now = Instant::now();
    let id = ScheduleId::try_from(id).ok();
    let owner = match &id {
        Some(id) => state.services.control.schedule_owner(id.clone()).await?,
        None => None,
    };
    let (id, owner) = match (id, owner) {
        (Some(id), Some(owner)) => {
            if !limits.admit_known(&id, now) {
                return Err(too_many());
            }
            (id, owner)
        }
        _ => {
            if !limits.admit_unknown(client_address(&parts), now) {
                return Err(too_many());
            }
            return Err(unauthorized());
        }
    };
    if parts.method != Method::POST {
        return Err(unauthorized());
    }
    let method = parts.method.to_string();
    let headers = parts
        .headers
        .iter()
        .filter_map(|(name, value)| Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned())))
        .collect();
    let body = read(Request::from_parts(parts, body), &state).await?;
    let call = FromServer::Call { schedule: id, call: HookCall { method, headers, body: B64Bytes::new(body) } };
    let call = serde_json::to_value(call).expect("a call encodes as JSON");
    let answer = state
        .api
        .shards
        .of(&owner)
        .call(move |core, _| async move { core.plugins().starter_message(PLUGIN, call).await.map_err(|error| error.to_string()) })
        .await?
        .map_err(|message| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, ErrorCode::InternalError, message))?;
    match serde_json::from_value(answer) {
        Ok(CallAnswer::Taken) => Ok(StatusCode::OK.into_response()),
        Ok(CallAnswer::Unknown | CallAnswer::Secret) => Err(unauthorized()),
        Err(error) => Err(ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, ErrorCode::InternalError, error.to_string())),
    }
}
