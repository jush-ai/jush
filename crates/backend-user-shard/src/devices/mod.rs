//! The user's devices as Jush's server keeps them beside the core, which
//! knows a device by its id and serves whatever runner its token brings.
//!
//! ```text
//!  a runner without a token            the user, or an agent of theirs
//!        | waits under a code                  | types the code
//!        v                                     v
//!   codes, claims ---------------------------> pairing
//!                                                | the rows and the token,
//!                                                | then the runner's socket
//!                                                v
//!   updates, expiry  <--- connected, left --- the core
//! ```
//!
//! - `claims` holds the runners that wait to be paired, under the codes they
//!   print (`codes`), and `pairing` gives one its device: a new one, or that
//!   of the runner it takes the place of.
//! - `updates` follows each runner that replaces itself with the server's
//!   release, and `expiry` revokes an ephemeral device that stays offline.
//! - A device's row (`crates/backend-product-store/src/devices.rs`) says how
//!   it came to be and its mark; its page reads it beside the core's record.

pub mod claims;
mod codes;
pub mod expiry;
pub mod pairing;
pub mod updates;

use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use jush_backend_product_store::devices::{DeviceOrigin, ProductDevice};
use jush_core::Core;
use jush_core_store::StorageError;
use jush_core_store::devices::{DeviceChange, DeviceRecord};
use jush_core_sync::Part;
use jush_plugin_devices::server::ServerFacts;
use jush_runner_protocol::installation::start_command;
use jush_web_api_protocol::devices::{
    DeviceDto, DeviceKind, DeviceLogo, DeviceMark, DeviceState, ListedDevice, ListedDeviceState,
};
use jush_web_api_protocol::ids::DeviceId;

use crate::list::{ConversationList, projects_changed};
use crate::port_forwards;
use crate::server_starter::{ServerCore, ServerSide};
use expiry::EphemeralExpiry;
use updates::RunnerUpdates;

/// How the server pairs runners and shows their updates. Tests shorten the
/// times.
#[derive(Debug, Clone, Copy)]
pub struct PairingTuning {
    /// How long a pairing code lives before its waiting runner gets a new one.
    pub claim_lifetime: Duration,
    /// How many pairing codes one user may try within a minute.
    pub claims_per_minute: usize,
    /// How long a device shows as updating after the 409 that sent its
    /// runner to an update, or after the last byte of its download served,
    /// unless a hello comes first.
    pub updating: Duration,
}

impl Default for PairingTuning {
    fn default() -> Self {
        Self {
            claim_lifetime: Duration::from_secs(10 * 60),
            claims_per_minute: 10,
            updating: Duration::from_secs(2 * 60),
        }
    }
}

/// What the server keeps of the user's devices while the core lives.
#[derive(Default)]
pub struct DeviceSide {
    updates: RunnerUpdates,
    expiry: EphemeralExpiry,
}

impl DeviceSide {
    fn of(core: &Core) -> &Self {
        &ServerSide::of(core).devices
    }

    /// Ends the server's own work on the devices, as the core closes.
    pub(crate) fn close(&self) {
        self.expiry.clear();
    }
}

/// The user's devices as their pages list them: the paired ones, that paired
/// first first, then the Cloud once its first use made it.
pub async fn listed_devices(core: &Core) -> Result<Vec<ListedDevice>, StorageError> {
    let rows = ConversationList::of(core).store().devices().await?;
    let mut records: HashMap<DeviceId, DeviceRecord> = core
        .store()
        .devices()
        .await?
        .into_iter()
        .map(|record| (record.id.clone(), record))
        .collect();
    // One that only one side has is being paired, or was removed meanwhile.
    Ok(rows
        .into_iter()
        .filter_map(|row| records.remove(&row.id).map(|record| listed(core, record, row)))
        .collect())
}

/// The user's device `id` as their pages list it; none for one the user does
/// not have.
pub async fn listed_device(core: &Core, id: &DeviceId) -> Result<Option<ListedDevice>, StorageError> {
    let Some(row) = ConversationList::of(core).store().device(id.clone()).await? else {
        return Ok(None);
    };
    let record = core.store().device(id.clone()).await?.filter(DeviceRecord::is_device);
    Ok(record.map(|record| listed(core, record, row)))
}

/// `record` with the row `row` that the server keeps of the same device.
fn listed(core: &Core, record: DeviceRecord, row: ProductDevice) -> ListedDevice {
    let devices = core.devices();
    let updates = &DeviceSide::of(core).updates;
    let paired = row.origin == DeviceOrigin::Paired;
    let start_command = core.services().public_url.get().filter(|_| paired).map(|backend| {
        let installation = devices.installation(&record.id);
        start_command(backend.url(), installation.as_deref(), record.home.as_deref(), record.platform)
    });
    let (autostart_unavailable, elevation) = record
        .report
        .as_ref()
        .map(|report| (report.autostart_unavailable.clone(), report.elevation))
        .unwrap_or_default();
    let elevation_prompt = devices.link(&record.id).is_some_and(|link| *link.watch_elevation_prompt().borrow());
    let restricted = record.restricted;
    let DeviceDto {
        id,
        name,
        about: _,
        route,
        state,
        last_seen_at,
        logo,
        runner,
    } = devices.dto(record);
    ListedDevice {
        kind: if paired { DeviceKind::User } else { DeviceKind::Managed },
        name,
        claimed_at: row.added_at,
        last_seen_at,
        state: match state {
            DeviceState::Online => ListedDeviceState::Online,
            DeviceState::Offline if updates.shows(&id) => ListedDeviceState::Updating,
            DeviceState::Offline => ListedDeviceState::Offline,
        },
        download_percent: updates.download(&id).map(|download| download.percent()),
        id,
        runner,
        mark: paired.then(|| DeviceMark {
            logo,
            number: row.mark.and_then(|mark| mark.number),
        }),
        route,
        start_command,
        autostart_unavailable,
        elevation,
        elevation_prompt,
        ephemeral: row.ephemeral,
        restricted,
    }
}

/// Changes what the user says of their paired device `id`, and answers it as
/// their pages list it; none once it is gone.
pub async fn change_device(core: &Core, id: DeviceId, change: DeviceChange) -> Result<Option<ListedDevice>, StorageError> {
    let restricts = change.restricted == Some(true);
    core.change_device(id.clone(), change).await?;
    if restricts {
        port_forwards::restricted(core, &id).await?;
    }
    listed_device(core, &id).await
}

/// What the server knows of the user's devices that `jush device` tells the
/// agent.
pub(crate) async fn facts(core: &Core) -> Result<ServerFacts, StorageError> {
    let store = ConversationList::of(core).store();
    let updates = &DeviceSide::of(core).updates;
    let mut facts = ServerFacts {
        cloud: store.cloud(),
        ..ServerFacts::default()
    };
    for row in store.devices().await? {
        if updates.shows(&row.id) {
            facts.updating.insert(row.id.clone());
        }
        if row.ephemeral {
            facts.ephemeral.insert(row.id);
        }
    }
    Ok(facts)
}

/// The runner of `device` connected, and its report is recorded: an update it
/// was sent to is over, an expiry armed for it is off, the device has the mark
/// of its system, and its projects are where its home is.
pub(crate) async fn connected(core: &Core, device: &DeviceId) {
    let side = DeviceSide::of(core);
    side.expiry.cancel(device);
    if side.updates.ended(device) {
        core.mark(Part::Devices);
    }
    if let Err(error) = settle(core, device).await {
        // The next hello settles them again.
        tracing::warn!(event = "device_hello.record_failed", device_id = %device, what = "mark_and_projects", error = &error as &dyn std::error::Error, "what a device's report changes of the server's records was not recorded");
    }
}

async fn settle(core: &Core, device: &DeviceId) -> Result<(), StorageError> {
    let store = ConversationList::of(core).store();
    let Some(record) = core.store().device(device.clone()).await? else {
        return Ok(());
    };
    if store.mark_device(device.clone(), DeviceLogo::of(record.platform, record.os())).await? {
        core.mark(Part::Devices);
    }
    let Some(home) = record.home else {
        return Ok(());
    };
    // A project whose directory was named from the home before the device
    // reported it, or that turns out to be the home.
    let paths = record.platform.paths();
    let resolved: HashMap<String, String> = store
        .directories_on(device.clone())
        .await?
        .into_iter()
        .map(|directory| (directory.clone(), paths.from_home(&home, &directory)))
        .filter(|(directory, under_home)| directory != under_home || paths.trimmed(directory) == paths.trimmed(&home))
        .collect();
    if !resolved.is_empty() {
        projects_changed(core, store.settle_first_home(device.clone(), home, resolved).await?);
    }
    Ok(())
}

/// The connection of `device`'s runner ended, and no other took its place yet.
pub(crate) fn left(core: &Rc<Core>, device: &DeviceId) {
    let (held, device) = (core.clone(), device.clone());
    core.tasks().spawn_local(async move { expiry::device_left(&held, device).await });
}

/// `device` is being removed: what the server keeps of it goes, and its token
/// reaches nothing. Answers the names of the projects that went with it.
pub(crate) async fn removed(core: &Core, device: &DeviceId) -> Result<Vec<String>, StorageError> {
    let side = DeviceSide::of(core);
    side.expiry.cancel(device);
    side.updates.forget(device);
    core.server_services().control.forget_device_owner(device.clone()).await?;
    let store = ConversationList::of(core).store();
    let projects = store.projects().await?;
    projects_changed(core, store.remove_device(device.clone()).await?);
    // Its port forwards went with its row.
    port_forwards::give(core).await?;
    Ok(projects.into_iter().filter(|project| project.device == *device).map(|project| project.name).collect())
}
