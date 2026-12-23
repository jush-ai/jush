//! A process provider's command-line tool
//! (`crates/core/src/conversation/subscription_cli.rs`).
//!
//! The routes:
//!
//! - Read the vendor's newest version, without waking the account's device.
//! - Install again, on the device the caller names or the active account's; the
//!   install's state reaches the pages with the entry's.
//!
//! A sign-in installs the tool it runs itself.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use jush_provider_registry::entry::ProviderEntry;
use jush_provider_subscription_cli::Cli;
use jush_web_api_protocol::ids::UserId;
use jush_web_api_protocol::providers::{InstallCli, NewestVersion, ProviderCli};
use jush_web_api_protocol::query::Refresh;

use crate::body::OptionalJsonBody;
use crate::error::ApiError;
use crate::caller::Principal;
use crate::providers::scoped;
use crate::query::QueryParams;
use jush_core::conversation::subscription_cli::start_install;
use jush_core::services::CoreServices;
use jush_core::pool::Shards;

/// The entry the path names, with the CLI its provider runs as a process; an
/// entry whose provider runs none has no tool to read or install.
pub async fn process_entry(
    services: &CoreServices,
    user: &UserId,
    id: &str,
) -> Result<(ProviderEntry, &'static Cli), ApiError> {
    let entry = scoped(services, user, id).await?;
    match services.provider_registry.cli(&entry) {
        Some(cli) => Ok((entry, cli)),
        None => Err(ApiError::provider_not_found()),
    }
}

/// The entry's tool: `refresh=true` reads the vendor's newest version at
/// once.
pub(crate) async fn read(
    State(services): State<Arc<CoreServices>>,
    Principal(user): Principal,
    Path(id): Path<String>,
    QueryParams(Refresh { refresh }): QueryParams<Refresh>,
) -> Result<Json<ProviderCli>, ApiError> {
    let (_, cli) = process_entry(&services, &user, &id).await?;
    let newest = match services.cli_releases.of(cli) {
        Some(releases) => match releases.latest(refresh.0).await {
            Ok(release) => NewestVersion::Read {
                version: release.version,
            },
            Err(error) => NewestVersion::Unreadable {
                message: error.to_string(),
            },
        },
        None => NewestVersion::Unreadable {
            message: format!("This backend reads none of {}'s releases", cli.name),
        },
    };
    Ok(Json(ProviderCli { newest }))
}

/// Starts the install on the device the caller names again, or on that of the
/// entry's active account.
pub(crate) async fn install(
    State(services): State<Arc<CoreServices>>,
    State(shards): State<Shards>,
    Principal(user): Principal,
    Path(id): Path<String>,
    OptionalJsonBody(install): OptionalJsonBody<InstallCli>,
) -> Result<StatusCode, ApiError> {
    let (entry, cli) = process_entry(&services, &user, &id).await?;
    start_install(&services, &shards, &user, &entry.id, cli, install.device).await;
    Ok(StatusCode::ACCEPTED)
}
