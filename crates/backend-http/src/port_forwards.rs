//! The signed-in user's port forwards
//! (`crates/backend-user-shard/src/port_forwards.rs`), which Settings › Port
//! Forwarding lists and changes.
//!
//! - A change reaches the user's pages as the `portForwards` part.
//! - Each refusal is in words for the user, which the page shows as they are.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use jush_backend_product_store::port_forwards::PortForwardRefusal;
use jush_backend_user_shard::port_forwards::{self, PortForwardError};
use jush_core_api::api::Api;
use jush_core_api::body::WordedBody;
use jush_core_api::caller::Principal;
use jush_core_api::error::ApiError;
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::ids::PortForwardId;
use jush_web_api_protocol::port_forwards::{PortForwardAnswer, PortForwardList, PortForwardPatch};

/// `GET /port-forwards`.
pub(crate) async fn list(
    State(state): State<Api>,
    Principal(user): Principal,
) -> Result<Json<PortForwardList>, ApiError> {
    let forwards = state
        .shards
        .of(&user)
        .call(move |core, _| async move { port_forwards::port_forwards(&core).await })
        .await??;
    Ok(Json(PortForwardList { forwards }))
}

/// `POST /port-forwards`: answers 201 with the forward as stored.
pub(crate) async fn create(
    State(state): State<Api>,
    Principal(user): Principal,
    WordedBody(patch): WordedBody<PortForwardPatch>,
) -> Result<(StatusCode, Json<PortForwardAnswer>), ApiError> {
    let forward = state
        .shards
        .of(&user)
        .call(move |core, _| async move { port_forwards::create(&core, patch).await })
        .await?
        .map_err(refused)?;
    Ok((StatusCode::CREATED, Json(PortForwardAnswer { forward })))
}

/// `PATCH /port-forwards/:id`.
pub(crate) async fn change(
    State(state): State<Api>,
    Principal(user): Principal,
    Path(id): Path<String>,
    WordedBody(patch): WordedBody<PortForwardPatch>,
) -> Result<Json<PortForwardAnswer>, ApiError> {
    let id = forward_id(id)?;
    let forward = state
        .shards
        .of(&user)
        .call(move |core, _| async move { port_forwards::change(&core, id, patch).await })
        .await?
        .map_err(refused)?;
    Ok(Json(PortForwardAnswer { forward }))
}

/// `DELETE /port-forwards/:id`.
pub(crate) async fn delete(
    State(state): State<Api>,
    Principal(user): Principal,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let id = forward_id(id)?;
    state
        .shards
        .of(&user)
        .call(move |core, _| async move { port_forwards::remove(&core, id).await })
        .await?
        .map_err(refused)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /port-forwards/:id/retry`: Try Again.
pub(crate) async fn retry(
    State(state): State<Api>,
    Principal(user): Principal,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let id = forward_id(id)?;
    state
        .shards
        .of(&user)
        .call(move |core, _| async move { port_forwards::retry(&core, &id).await })
        .await?
        .map_err(refused)?;
    Ok(StatusCode::NO_CONTENT)
}

/// The forward id a path names; an empty one names none of the user's.
fn forward_id(id: String) -> Result<PortForwardId, ApiError> {
    PortForwardId::try_from(id).map_err(|_| refused(PortForwardRefusal::NotFound.into()))
}

fn refused(error: PortForwardError) -> ApiError {
    let message = error.to_string();
    match error {
        PortForwardError::Refused(PortForwardRefusal::NotFound) => {
            ApiError::new(StatusCode::NOT_FOUND, ErrorCode::PortForwardNotFound, message)
        }
        PortForwardError::Refused(PortForwardRefusal::NoSuchDevice) => {
            ApiError::new(StatusCode::NOT_FOUND, ErrorCode::DeviceNotFound, message)
        }
        PortForwardError::Refused(PortForwardRefusal::RestrictedListenDevice) => {
            ApiError::new(StatusCode::CONFLICT, ErrorCode::RestrictedDevice, message)
        }
        PortForwardError::Storage(error) => error.into(),
    }
}
