//! The routing of the machine manager's events to the cores of the Clouds'
//! owners, and the sweep of accounts' machines as the backend starts.

use std::sync::Arc;

use jush_backend_cloud::user_core::CloudOfCore;
use jush_core_store::StorageError;
use jush_web_api_protocol::ids::DeviceId;
use tokio::sync::mpsc;

use jush_core::pool::Shards;
use crate::services::Services;

/// Starts the removal of the machines of accounts' own that no account is on,
/// as a sign-in the last run cut short left them, with their storage: each on
/// its owner's core, in the background.
pub async fn sweep_account_machines(services: &Services, shards: &Shards) {
    for owner in services.cloud.account_machine_owners() {
        let left_over = async {
            let store = services.stores.of(&owner).await?;
            for machine in services.cloud.machines_of(&owner) {
                if store.account_ids_on(machine.device).await?.is_empty() {
                    return Ok(true);
                }
            }
            Ok::<_, StorageError>(false)
        };
        match left_over.await {
            Ok(false) => {}
            Ok(true) => {
                // A core that is closing sweeps at the next start.
                let _ = shards
                    .of(&owner)
                    .call(|core, _| async move {
                        let swept = core.clone();
                        core.tasks().spawn_local(async move { swept.cloud_core().sweep_account_machines().await });
                    })
                    .await;
            }
            Err(error) => {
                tracing::warn!(event = "account_machine.sweep_failed", user = %owner, %error, "the machines no account is on could not be read");
            }
        }
    }
}

/// Routes each death the machine manager reports to the core of the
/// device's owner (`crates/backend/src/lib.rs`), until the backend closes.
pub async fn route_deaths(
    mut deaths: mpsc::Receiver<jush_machine_manager_protocol::DeviceId>,
    services: Arc<Services>,
    shards: Shards,
) {
    while let Some(device) = deaths.recv().await {
        let Ok(id) = DeviceId::try_from(device.as_str()) else {
            continue;
        };
        let owner = match services.control.device_owner(id.clone()).await {
            Ok(Some(owner)) => owner,
            // A device the backend no longer has is no one's to stop.
            Ok(None) => continue,
            Err(error) => {
                tracing::error!(event = "cloud.death_unrouted", device_id = %id, %error, "the death of a Cloud could not be routed");
                continue;
            }
        };
        // A core that is closing has no Cloud left to stop.
        let _ = shards
            .of(&owner)
            .call(move |core, _| async move { core.cloud_core().cloud_died(&id).await })
            .await;
    }
}

/// Marks the Cloud part of the owner's pages changed for each device the
/// machine manager reports a new status of, until the backend closes.
pub async fn route_statuses(
    mut statuses: mpsc::Receiver<jush_machine_manager_protocol::DeviceId>,
    services: Arc<Services>,
    shards: Shards,
) {
    while let Some(device) = statuses.recv().await {
        let Ok(id) = DeviceId::try_from(device.as_str()) else {
            continue;
        };
        let owner = match services.control.device_owner(id.clone()).await {
            Ok(Some(owner)) => owner,
            // A device the backend no longer has shows on no page.
            Ok(None) => continue,
            Err(error) => {
                tracing::error!(event = "cloud.status_unrouted", device_id = %id, %error, "a Cloud's new status could not be routed");
                continue;
            }
        };
        // A core that is closing has no page left to tell.
        let _ = shards
            .of(&owner)
            .call(move |core, _| async move { core.cloud_core().marks().mark(jush_core_sync::Part::Cloud) })
            .await;
    }
}
