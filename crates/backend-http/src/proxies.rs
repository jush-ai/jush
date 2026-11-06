//! The server's proxies, which subscription accounts on machines of their own
//! connect through (`crates/machine-manager-protocol/src/proxy.rs`).
//!
//! - Settings › Proxies: the list, adding, editing, testing and deleting,
//!   which admins do.
//! - The complete proxies any user may choose for an account, and an
//!   account's choice.
//!
//! A proxy's password and outbound are never returned.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use jush_backend_cloud::client::MachinesError;
use jush_backend_cloud::user_core::CloudOfCore;
use jush_core_providers::vault::proxies::{ProxyEditRefusal, ProxyRemoval};
use jush_core::pool::Shards;
use jush_backend_user_shard::services::Services;
use jush_machine_manager_protocol::TestProxyParams;
use jush_web_api_protocol::auth::{Role, UserDto};
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::ids::{CredentialId, DeviceId, ProxyId, UserId};
use jush_web_api_protocol::proxies::{
    Proxies, ProxyAnswer, ProxyChoices, ProxyPatch, ProxyTested, SetAccountThrough, Through,
};

use jush_core_api::body::JsonBody;
use jush_core_api::error::ApiError;
use jush_core_api::providers::{managed, reserve};

use super::gate::AuthUser;

fn administers(user: &UserDto) -> Result<(), ApiError> {
    match user.role {
        Role::Master | Role::Admin => Ok(()),
        Role::User => Err(ApiError::forbidden("Only admins manage the server's proxies")),
    }
}

fn proxy_not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, ErrorCode::ProxyNotFound, "The proxy doesn't exist")
}

fn proxy_id(id: String) -> Result<ProxyId, ApiError> {
    ProxyId::try_from(id).map_err(|_| proxy_not_found())
}

/// Every proxy, with why the machine manager can't run proxies, when it
/// can't.
pub(super) async fn list(
    State(services): State<Arc<Services>>,
    AuthUser(user): AuthUser,
) -> Result<Json<Proxies>, ApiError> {
    administers(&user)?;
    Ok(Json(Proxies {
        proxies: services.core.vault.proxies().await?,
        unavailable: services.cloud.machines.proxies_unavailable(),
    }))
}

/// The complete proxies, which any user may choose for an account.
pub(super) async fn choices(
    State(services): State<Arc<Services>>,
    AuthUser(_): AuthUser,
) -> Result<Json<ProxyChoices>, ApiError> {
    Ok(Json(ProxyChoices {
        proxies: services.core.vault.proxy_choices().await?,
    }))
}

/// Adds a proxy with no settings yet, named "Proxy".
pub(super) async fn create(
    State(services): State<Arc<Services>>,
    AuthUser(user): AuthUser,
) -> Result<(StatusCode, Json<ProxyAnswer>), ApiError> {
    administers(&user)?;
    let proxy = services.core.vault.create_proxy().await?;
    Ok((StatusCode::CREATED, Json(ProxyAnswer { proxy })))
}

/// Changes a proxy. A change of what reaches it stops the machines that
/// connect through it, which start with it at their next request.
pub(super) async fn update(
    State(services): State<Arc<Services>>,
    State(shards): State<Shards>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
    JsonBody(patch): JsonBody<ProxyPatch>,
) -> Result<Json<ProxyAnswer>, ApiError> {
    administers(&user)?;
    let id = proxy_id(id)?;
    // A task of its own, from the change to the last stop, so that a request
    // given up midway still stops every machine of a saved change.
    let changing = tokio::spawn(async move {
        let edited = match services.core.vault.update_proxy(id.clone(), patch).await {
            Ok(edited) => edited,
            Err(refusal) => {
                let message = refusal.to_string();
                return Err(match refusal {
                    ProxyEditRefusal::NameTaken(_) => {
                        ApiError::new(StatusCode::CONFLICT, ErrorCode::ProxyNameTaken, message)
                    }
                    ProxyEditRefusal::Missing => proxy_not_found(),
                    ProxyEditRefusal::Invalid(_) => ApiError::invalid_body(message),
                    ProxyEditRefusal::Storage(error) => error.into(),
                });
            }
        };
        if edited.reach_changed {
            let mut kept = false;
            for (device, owner) in services.core.vault.proxy_machines(&id).await? {
                kept |= !stop_machine(&shards, owner, device).await;
            }
            if kept {
                return Err(machines_kept());
            }
        }
        Ok(Json(ProxyAnswer { proxy: edited.proxy }))
    });
    changing.await.map_err(|error| ApiError::internal(&error))?
}

/// Deletes a proxy that no machine connects through.
pub(super) async fn delete(
    State(services): State<Arc<Services>>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    administers(&user)?;
    match services.core.vault.delete_proxy(proxy_id(id)?).await? {
        ProxyRemoval::Removed => Ok(StatusCode::NO_CONTENT),
        ProxyRemoval::Missing => Err(proxy_not_found()),
        ProxyRemoval::InUse { accounts, .. } => {
            let message = match accounts {
                0 => "A sign-in is connecting through this proxy. Try again when it ends.".to_owned(),
                1 => "1 account connects through this proxy. Choose another for it first.".to_owned(),
                _ => format!("{accounts} accounts connect through this proxy. Choose another for them first."),
            };
            Err(ApiError::new(StatusCode::CONFLICT, ErrorCode::ProxyInUse, message))
        }
    }
}

/// Connects through the proxy from the machine manager, with no machine, and
/// answers the address the internet saw.
pub(super) async fn test(
    State(services): State<Arc<Services>>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
) -> Result<Json<ProxyTested>, ApiError> {
    administers(&user)?;
    let id = proxy_id(id)?;
    let Some((_, proxy)) = services.core.vault.proxy_to_test(&id).await? else {
        return match services.core.vault.proxy_name(&id).await? {
            Some(_) => Err(ApiError::invalid_body("Finish the proxy's settings before testing it")),
            None => Err(proxy_not_found()),
        };
    };
    proxies_available(&services)?;
    match services.cloud.machines.call(TestProxyParams { proxy }).await {
        Ok(tested) => Ok(Json(ProxyTested {
            address: tested.address,
            ms: tested.ms,
        })),
        Err(error @ MachinesError::Unavailable { .. }) => Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::CloudUnavailable,
            error.to_string(),
        )),
        Err(error) => Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::InvalidBody,
            format!("The proxy didn't connect: {error}"),
        )),
    }
}

/// Chooses how an account on a machine of its own reaches the network. The
/// machine stops now and starts with the choice at its next request; an
/// account on the Subscriptions machine signs in again instead.
pub(super) async fn set_through(
    State(services): State<Arc<Services>>,
    State(shards): State<Shards>,
    AuthUser(user): AuthUser,
    Path((id, account)): Path<(String, String)>,
    JsonBody(request): JsonBody<SetAccountThrough>,
) -> Result<StatusCode, ApiError> {
    let entry = managed(&services.core, &user.id, &id).await?;
    let held = reserve(&services.core, &entry)?;
    let account = CredentialId::try_from(account).map_err(|_| ApiError::account_not_found())?;
    let place = services
        .core
        .vault
        .store_of(&entry.id)
        .await?
        .account_place(entry.id.clone(), account)
        .await?
        .ok_or_else(ApiError::account_not_found)?;
    let (owner, device) = match place {
        (owner, Some(device)) => (owner, device),
        (_, None) if request.through == Through::Server => return Ok(StatusCode::NO_CONTENT),
        (_, None) => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                ErrorCode::AccountOnSharedMachine,
                "This account is on the Subscriptions machine. Sign in to it again to connect through a proxy.",
            ));
        }
    };
    let proxy = match request.through {
        Through::Server => None,
        Through::Proxy { id } => {
            proxies_available(&services)?;
            Some(id)
        }
    };
    // A task of its own, so that a request given up between saving the
    // choice and stopping the machine still stops it.
    let changing = tokio::spawn({
        let services = services.clone();
        async move {
            let _held = held;
            let store = services.stores.of(&owner).await?;
            let written = match &proxy {
                Some(id) => {
                    let name = store.set_machine_proxy(device.clone(), proxy.clone());
                    services.core.vault.naming_proxy(id, name).await?
                }
                None => Some(store.set_machine_proxy(device.clone(), None).await?),
            };
            match written {
                None => return Err(ApiError::invalid_body("The account can't connect through this proxy")),
                Some(false) => return Err(ApiError::account_not_found()),
                Some(true) => {}
            }
            let stopped = stop_machine(&shards, owner, device).await;
            services.core.vault.mark_changed(&entry.owner, entry.kind()).await;
            Ok(stopped)
        }
    });
    let stopped = changing
        .await
        .map_err(|error| ApiError::internal(&error))??;
    if !stopped {
        return Err(machines_kept());
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Refuses a new use of a proxy while the machine manager says it can't run
/// machines behind one; uses made before stay, and fail at their machine's
/// start with the reason.
pub(super) fn proxies_available(services: &Services) -> Result<(), ApiError> {
    match services.cloud.machines.proxies_unavailable() {
        Some(reason) => Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::ProxiesUnavailable,
            format!("This server can't connect through proxies: {reason}"),
        )),
        None => Ok(()),
    }
}

/// The answer to a change that was saved while a machine didn't stop: it
/// takes no new work and stops before its next.
fn machines_kept() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        ErrorCode::MachineNotStopped,
        "The change is saved, but an account's machine didn't stop. It takes no new requests and stops before its next one.",
    )
}

/// Stops the account machine `device` of `owner`, whose next start takes its
/// proxy anew; answers whether it stopped.
async fn stop_machine(shards: &Shards, owner: UserId, device: DeviceId) -> bool {
    let stopping = device.clone();
    let stopped = shards
        .of(&owner)
        .call(move |core, _| async move { core.cloud_core().stop_account_machine(&stopping).await })
        .await;
    let error = match stopped {
        Ok(Ok(())) => return true,
        Ok(Err(error)) => error.to_string(),
        Err(error) => error.to_string(),
    };
    tracing::warn!(event = "account_machine.stop_failed", device_id = %device, %error, "an account's machine did not stop for its new proxy");
    false
}
