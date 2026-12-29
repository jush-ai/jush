//! `/api/devices`: the devices a user paired, as their pages manage them:
//! pairing the runner waiting under the code it printed, renaming and routes,
//! revocation, and a Windows runner's elevation. Browsing one's directories is
//! the core's (`crates/core-api/src/devices.rs`).

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use jush_backend_product_store::devices::DeviceOrigin;
use jush_backend_user_shard::devices::claims::{self, ClaimRefusal, PairOptions};
use jush_backend_user_shard::devices::{change_device, listed_devices};
use jush_core_api::body::JsonBody;
use jush_core_api::caller::Principal;
use jush_core_api::devices::{device_not_found, owned_device};
use jush_core_api::error::ApiError;
use jush_core_store::devices::DeviceChange;
use jush_web_api_protocol::devices::{
    ChangeDevice, Claim, DeviceElevation, DeviceKind, ListedDeviceAnswer, ListedDevices,
};
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::ids::{DeviceId, UserId};
use jush_web_api_protocol::text::Trimmed;

use super::AppState;

/// `POST /devices/claim`: pairs the runner waiting under the code with the
/// caller: the device is made, or the runner takes the place of the paired
/// device `replace` names, its token goes to that runner alone, and the
/// runner's socket moves into the caller's core.
pub(super) async fn claim(
    State(state): State<AppState>,
    Principal(user): Principal,
    JsonBody(Claim {
        code,
        replace,
        ephemeral,
        restricted,
    }): JsonBody<Claim>,
) -> Result<(StatusCode, Json<ListedDeviceAnswer>), ApiError> {
    let status = if replace.is_some() { StatusCode::OK } else { StatusCode::CREATED };
    let options = PairOptions { replace, ephemeral, restricted };
    match claims::claim(&state.services, &user, &code, options).await {
        Ok(device) => Ok((status, Json(ListedDeviceAnswer { device }))),
        Err(ClaimRefusal::TooManyAttempts) => Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            ErrorCode::RateLimited,
            "Too many claim attempts",
        )),
        Err(ClaimRefusal::UnknownCode) => Err(ApiError::new(
            StatusCode::NOT_FOUND,
            ErrorCode::InvalidCode,
            "Unknown or expired pairing code",
        )),
        Err(ClaimRefusal::DeviceNotFound) => Err(device_not_found()),
        Err(ClaimRefusal::DeviceManaged) => Err(managed("The Cloud cannot be replaced by pairing")),
        Err(ClaimRefusal::Storage(error)) => Err(error.into()),
    }
}

pub(super) async fn list(State(state): State<AppState>, Principal(user): Principal) -> Result<Json<ListedDevices>, ApiError> {
    let shards = &state.api.shards;
    let mut devices = shards.of(&user).call(|core, _| async move { listed_devices(&core).await }).await??;
    devices.retain(|device| device.kind == DeviceKind::User);
    Ok(Json(ListedDevices { devices }))
}

/// Renames a paired device, sets its route, or whether it is restricted.
pub(super) async fn change(
    State(state): State<AppState>,
    Principal(user): Principal,
    Path(id): Path<String>,
    JsonBody(ChangeDevice { name, route, restricted }): JsonBody<ChangeDevice>,
) -> Result<Json<ListedDeviceAnswer>, ApiError> {
    let kept = "The Cloud keeps its name and is always reached through the server";
    let device = paired_device(&state, &user, &id).await?.ok_or_else(|| managed(kept))?;
    let change = DeviceChange {
        name: name.map(Trimmed::into_string),
        route,
        restricted,
        ..DeviceChange::default()
    };
    let changed = state
        .api
        .shards
        .of(&user)
        .call(move |core, _| async move { change_device(&core, device, change).await })
        .await??;
    // A revocation between the lookup and the change took the device.
    let device = changed.ok_or_else(device_not_found)?;
    Ok(Json(ListedDeviceAnswer { device }))
}

/// Revokes a paired device, 204, which nothing refuses.
pub(super) async fn revoke(
    State(state): State<AppState>,
    Principal(user): Principal,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let device = paired_device(&state, &user, &id).await?.ok_or_else(device_not_found)?;
    let shards = &state.api.shards;
    shards.of(&user).call(move |core, _| async move { core.remove_device(device).await }).await??;
    Ok(StatusCode::NO_CONTENT)
}

/// Asks a paired device's Windows runner to run elevated, and answers once
/// the User Account Control prompt shows on its desktop, or could not
/// (`crates/runner/src/elevation.rs`); the device's elevation says later what
/// came of it. A device whose runner is not connected answers 409
/// `device_offline`.
pub(super) async fn elevate(
    State(state): State<AppState>,
    Principal(user): Principal,
    Path(id): Path<String>,
) -> Result<Json<DeviceElevation>, ApiError> {
    let device = paired_device(&state, &user, &id).await?.ok_or_else(device_not_found)?;
    let answered = state
        .api
        .shards
        .of(&user)
        .call(move |core, _| async move {
            let link = core.devices().link(&device)?;
            Some(link.elevate().await)
        })
        .await?;
    match answered {
        Some(Ok(outcome)) => Ok(Json(DeviceElevation { outcome })),
        Some(Err(error)) => Err(ApiError::device_operation(error)),
        None => Err(ApiError::device_offline()),
    }
}

/// The device `id` of the caller, 404 without one; none when nobody paired it,
/// as the Cloud.
async fn paired_device(state: &AppState, user: &UserId, id: &str) -> Result<Option<DeviceId>, ApiError> {
    let device = owned_device(&state.api, user, id).await?.id;
    let row = state.services.product_stores.of(user).await?.device(device.clone()).await?;
    Ok(row.filter(|row| row.origin == DeviceOrigin::Paired).map(|_| device))
}

fn managed(message: &str) -> ApiError {
    ApiError::new(StatusCode::CONFLICT, ErrorCode::DeviceManaged, message)
}
