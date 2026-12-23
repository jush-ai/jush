//! The sign-ins of subscription accounts and the install of their CLIs, as a
//! server serves them: it gives each its device, where the core's own routes
//! (`crates/core-api/src/accounts.rs`) take it from the caller.
//!
//! - A sign-in that connects through the server runs on the Subscriptions
//!   machine, or on a machine of the account's own where the server gives each
//!   account one.
//! - A sign-in through a proxy runs on a machine of the account's own.
//! - An entry without an account installs its CLI on the Subscriptions
//!   machine.
//!
//! The rest of an entry's accounts and a sign-in's own routes are the core's.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use jush_backend_cloud::accounts::SignInMachine;
use jush_backend_cloud::user_core::CloudOfCore;
use jush_backend_user_shard::services::Services;
use jush_core::conversation::subscription_cli::start_install;
use jush_core::pool::Shards;
use jush_core_api::accounts::{started, subscription};
use jush_core_api::body::{JsonBody, OptionalJsonBody};
use jush_core_api::error::ApiError;
use jush_core_api::provider_cli::process_entry;
use jush_core_api::request_id;
use jush_core_providers::vault::logins::LoginRefusal;
use jush_provider_registry::entry::ProviderEntry;
use jush_provider_registry::families::family_name;
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::ids::{DeviceId, UserId};
use jush_web_api_protocol::providers::{CredentialKind, LoginMethod, LoginStarted};
use jush_web_api_protocol::proxies::{ServerAccountLogin, ServerSubscriptionLogin, Through};
use jush_web_api_protocol::settings::SubscriptionMachines;
use tokio::sync::oneshot;
use tracing::Instrument as _;

use super::gate::AuthUser;
use super::proxies::{not_through, proxies_available};

/// The device a sign-in runs its CLI on.
enum SignInDevice {
    /// The family's CLI does not sign in.
    None,
    Subscriptions(DeviceId),
    /// Held until the sign-in ended.
    Own(SignInMachine),
}

impl SignInDevice {
    fn id(&self) -> Option<DeviceId> {
        match self {
            Self::None => None,
            Self::Subscriptions(device) => Some(device.clone()),
            Self::Own(machine) => Some(machine.device.clone()),
        }
    }
}

/// Starts a login into a new entry of the family the body names.
pub(super) async fn start_login(
    State(services): State<Arc<Services>>,
    State(shards): State<Shards>,
    AuthUser(user): AuthUser,
    JsonBody(login): JsonBody<ServerSubscriptionLogin>,
) -> Result<(StatusCode, Json<LoginStarted>), ApiError> {
    // Whoever manages no subscriptions has no machine made.
    if !services.vault.owners(&user.id).await?.manages(CredentialKind::Subscription) {
        return Err(LoginRefusal::NotOffered.into());
    }
    let family = login.provider_type;
    let label = match login.label {
        Some(label) => label.into_string(),
        None => family_name(&family).to_owned(),
    };
    sign_in(services, shards, user.id, family, label, None, login.method, login.through).await
}

/// Starts a login of another account into the entry, which the login holds
/// until it ends.
pub(super) async fn login_into(
    State(services): State<Arc<Services>>,
    State(shards): State<Shards>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
    OptionalJsonBody(login): OptionalJsonBody<ServerAccountLogin>,
) -> Result<(StatusCode, Json<LoginStarted>), ApiError> {
    let entry = subscription(&services.core, &user.id, &id).await?;
    let (family, label) = (entry.family.clone(), entry.label.clone());
    sign_in(services, shards, user.id, family, label, Some(entry), login.method, login.through).await
}

/// Starts a sign-in on the device it gets, and removes a machine made for it
/// that no account is on once it ended.
///
/// It runs to its end though the caller goes away meanwhile, which would leave
/// the machine behind.
#[allow(clippy::too_many_arguments)]
async fn sign_in(
    services: Arc<Services>,
    shards: Shards,
    user: UserId,
    family: String,
    label: String,
    existing: Option<ProviderEntry>,
    method: LoginMethod,
    through: Option<Through>,
) -> Result<(StatusCode, Json<LoginStarted>), ApiError> {
    let request = request_id::current_or_new();
    let (answer, answered) = oneshot::channel();
    let signing_in = async move {
        let device = match sign_in_device(&services, &shards, &user, &family, through).await {
            Ok(device) => device,
            Err(error) => {
                // A caller that went away wants no answer, here and below.
                let _ = answer.send(Err(error));
                return;
            }
        };
        let login = services
            .logins
            .start(user.clone(), family, label, existing, method, device.id(), request)
            .await;
        let id = login.as_ref().ok().cloned();
        let _ = answer.send(login.map_err(ApiError::from));
        let SignInDevice::Own(machine) = device else { return };
        // A login that did not start leaves its machine with no account too.
        if let Some(id) = id {
            services.logins.until_ended(&id).await;
        }
        drop(machine);
        // A core that is closing sweeps at the next start.
        let _ = shards
            .of(&user)
            .call(|core, _| async move { core.cloud_core().sweep_account_machines().await })
            .await;
    };
    tokio::spawn(signing_in.in_current_span());
    let login = answered.await.expect("a sign-in's task answers before it ends")?;
    Ok(started(login))
}

/// The device a sign-in of `family` by `user` runs its CLI on, which reaches
/// the network as `through` says.
async fn sign_in_device(
    services: &Services,
    shards: &Shards,
    user: &UserId,
    family: &str,
    through: Option<Through>,
) -> Result<SignInDevice, ApiError> {
    // The login refuses a family it does not know in its own words.
    let runs_cli = services.provider_registry.family(family).is_ok_and(|family| family.cli().is_some());
    if !runs_cli {
        return Ok(SignInDevice::None);
    }
    let proxy = match through {
        Some(Through::Proxy { id }) => {
            proxies_available(services)?;
            if services.cloud.proxy_config(&id).await?.is_none() {
                return Err(not_through());
            }
            Some(id)
        }
        None if services.cloud.has_proxies().await? => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                ErrorCode::ChooseThrough,
                "Choose whether the account connects through the server or a proxy",
            ));
        }
        Some(Through::Server) | None => None,
    };
    if proxy.is_none() && services.control.subscription_machines().await? == SubscriptionMachines::Shared {
        return Ok(match subscriptions_machine(services, shards).await? {
            Some(device) => SignInDevice::Subscriptions(device),
            None => SignInDevice::None,
        });
    }
    let made = shards
        .of(user)
        .call(move |core, _| async move { core.cloud_core().new_account_machine(proxy).await })
        .await??;
    made.map(SignInDevice::Own).ok_or_else(not_through)
}

/// The Subscriptions machine, a device of the master's core; none before the
/// server has a master.
async fn subscriptions_machine(services: &Services, shards: &Shards) -> Result<Option<DeviceId>, ApiError> {
    let Some(master) = services.control.master().await? else {
        return Ok(None);
    };
    let device = shards
        .of(&master)
        .call(|core, _| async move { core.cloud_core().subscriptions_machine().await })
        .await??;
    Ok(Some(device))
}

/// Starts the install of the entry's CLI again: on the device of its active
/// account, or on the Subscriptions machine for an entry without one.
pub(super) async fn install(
    State(services): State<Arc<Services>>,
    State(shards): State<Shards>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let (entry, cli) = process_entry(&services.core, &user.id, &id).await?;
    let device = match entry.active() {
        Some(_) => None,
        None => subscriptions_machine(&services, &shards).await?,
    };
    start_install(&services.core, &shards, &user.id, &entry.id, cli, device).await;
    Ok(StatusCode::ACCEPTED)
}
