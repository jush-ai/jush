//! The user's port forwards: their records are the server's
//! (`crates/backend-product-store/src/port_forwards.rs`), and the user's core
//! runs those that are on (`crates/core/src/port_forwards.rs`).
//!
//! The core stores none, so the server gives it the whole list as it opens
//! and at each change ([`give`]).

use std::collections::BTreeSet;

use jush_backend_cloud::user_core::CloudOfCore as _;
use jush_backend_product_store::port_forwards::{PortForwardRecord, PortForwardRefusal};
use jush_core::Core;
use jush_core_store::StorageError;
use jush_web_api_protocol::ids::{DeviceId, PortForwardId};
use jush_web_api_protocol::port_forwards::{PortForward, PortForwardDto, PortForwardPatch, PortForwardState};

use crate::list::ConversationList;
use crate::server_starter::ServerSide;

/// Why a change of a forward was refused.
#[derive(Debug, thiserror::Error)]
pub enum PortForwardError {
    #[error(transparent)]
    Refused(#[from] PortForwardRefusal),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

/// The user's forwards as a page lists them, oldest first, each with what its
/// Listen On runner last announced of it.
pub async fn port_forwards(core: &Core) -> Result<Vec<PortForwardDto>, StorageError> {
    let records = ConversationList::of(core).store().port_forwards().await?;
    let states = core.port_forward_states();
    Ok(records.into_iter().map(|record| dto(record, &states)).collect())
}

/// Makes a forward from its defaults with `patch` over them, listening by
/// default on the user's first paired device that is not restricted, or else
/// on the Cloud.
pub async fn create(core: &Core, patch: PortForwardPatch) -> Result<PortForwardDto, PortForwardError> {
    let store = ConversationList::of(core).store();
    let restricted = restricted_devices(core).await?;
    // The paired devices come first.
    let first = match store.devices().await?.into_iter().find(|device| !restricted.contains(&device.id)) {
        Some(device) => device.id,
        None => core.cloud_core().cloud_device().await?.id,
    };
    let stored = store.create_port_forward(first, patch, restricted).await??;
    changed(core, stored).await
}

pub async fn change(core: &Core, id: PortForwardId, patch: PortForwardPatch) -> Result<PortForwardDto, PortForwardError> {
    let restricted = restricted_devices(core).await?;
    let stored = ConversationList::of(core).store().change_port_forward(id, patch, restricted).await??;
    changed(core, stored).await
}

/// The devices that open no connection to another one, as the core has them.
async fn restricted_devices(core: &Core) -> Result<BTreeSet<DeviceId>, StorageError> {
    let devices = core.store().devices().await?;
    Ok(devices.into_iter().filter(|device| device.restricted).map(|device| device.id).collect())
}

/// `device` was restricted: the forwards it listens for, which no longer run,
/// are turned off.
pub(crate) async fn restricted(core: &Core, device: &DeviceId) -> Result<(), StorageError> {
    if ConversationList::of(core).store().turn_off_port_forwards(device.clone()).await? {
        give(core).await?;
    }
    Ok(())
}

/// Removes a forward: its listener closes and its connections end.
pub async fn remove(core: &Core, id: PortForwardId) -> Result<(), PortForwardError> {
    if !ConversationList::of(core).store().remove_port_forward(id).await? {
        return Err(PortForwardRefusal::NotFound.into());
    }
    Ok(give(core).await?)
}

/// Try Again, which the Listen On runner of the forward does when its port was
/// in use; nothing for one that does not run, whose next start tries.
pub async fn retry(core: &Core, id: &PortForwardId) -> Result<(), PortForwardError> {
    if core.retry_port_forward(id) {
        return Ok(());
    }
    let records = ConversationList::of(core).store().port_forwards().await?;
    if records.iter().any(|record| record.id == *id) { Ok(()) } else { Err(PortForwardRefusal::NotFound.into()) }
}

/// Gives the core the forwards that run: those that are on, with a device to
/// connect on.
pub(crate) async fn give(core: &Core) -> Result<(), StorageError> {
    // One after another, so the list read last is the one that stays.
    let _turn = ServerSide::of(core).forwards_given.acquire().await;
    let records = ConversationList::of(core).store().port_forwards().await?;
    core.set_port_forwards(records.into_iter().filter_map(running).collect()).await;
    Ok(())
}

async fn changed(core: &Core, record: PortForwardRecord) -> Result<PortForwardDto, PortForwardError> {
    give(core).await?;
    Ok(dto(record, &core.port_forward_states()))
}

/// `record` as the core runs it; none while it is off or connects nowhere.
fn running(record: PortForwardRecord) -> Option<PortForward> {
    record.enabled.then_some(())?;
    Some(PortForward {
        id: record.id,
        listen_device: record.listen_device,
        listen_port: record.listen_port,
        connect_device: record.connect_device?,
        connect_address: record.connect_address,
    })
}

fn dto(record: PortForwardRecord, states: &[PortForwardState]) -> PortForwardDto {
    PortForwardDto {
        state: states.iter().find(|each| each.id == record.id).map(|each| each.state.clone()),
        id: record.id,
        listen_device: record.listen_device,
        listen_port: record.listen_port,
        connect_device: record.connect_device,
        connect_address: record.connect_address,
        enabled: record.enabled,
        created_at: record.created_at,
    }
}
