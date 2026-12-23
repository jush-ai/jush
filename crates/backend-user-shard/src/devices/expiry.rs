//! The revocation of ephemeral devices, such as a job's machine: one is
//! revoked once it has been offline for the grace window.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::time::Duration;

use jush_backend_product_store::devices::ProductDevice;
use jush_core::Core;
use jush_core::pool::Shards;
use jush_core_devices::devices::RETURN_GRACE;
use jush_core_store::StorageError;
use jush_web_api_protocol::ids::{DeviceId, UserId};
use tokio_util::task::AbortOnDropHandle;

use super::DeviceSide;
use crate::list::ConversationList;
use crate::services::Services;

/// How long an ephemeral device stays offline before it is revoked: long
/// enough to outlast a dropped network, a runner's update and a quick restart
/// of its machine, short enough that the machines of finished jobs do not pile
/// up in the list.
const OFFLINE_GRACE: Duration = Duration::from_secs(10 * 60);

/// How long an expiry waits before it tries again after the device's records
/// could not be read or changed.
const RETRY_BACKOFF: Duration = Duration::from_secs(30);

/// The expiries armed for the ephemeral devices that are offline, each with
/// the generation it was armed in: an expiry armed again, or cancelled by a
/// connection, never revokes on behalf of an earlier one.
#[derive(Default)]
pub(super) struct EphemeralExpiry {
    timers: RefCell<HashMap<DeviceId, Armed>>,
    next_generation: Cell<u64>,
}

struct Armed {
    generation: u64,
    task: AbortOnDropHandle<()>,
}

impl EphemeralExpiry {
    /// Ends every expiry, as the core closes.
    pub(super) fn clear(&self) {
        self.timers.borrow_mut().clear();
    }

    /// Ends the expiry of `device`, if it has one.
    pub(super) fn cancel(&self, device: &DeviceId) {
        self.timers.borrow_mut().remove(device);
    }

    pub(super) fn is_armed(&self, device: &DeviceId) -> bool {
        self.timers.borrow().contains_key(device)
    }

    fn next_generation(&self) -> u64 {
        let next = self.next_generation.get().wrapping_add(1);
        self.next_generation.set(next);
        next
    }

    fn current(&self, device: &DeviceId, generation: u64) -> bool {
        self.timers.borrow().get(device).is_some_and(|armed| armed.generation == generation)
    }

    /// Takes the expiry of `device` out of the list while its generation is
    /// still `generation`, without aborting the task that runs it, which is
    /// the caller. Answers whether it was.
    fn release(&self, device: &DeviceId, generation: u64) -> bool {
        let mut timers = self.timers.borrow_mut();
        if timers.get(device).is_some_and(|armed| armed.generation == generation)
            && let Some(armed) = timers.remove(device)
        {
            drop(armed.task.detach());
            return true;
        }
        false
    }
}

/// Opens the core of each user with an ephemeral device and arms the expiry
/// of each one offline. A server runs it once its listener takes runners
/// again, so a runner that was online before the stop connects before its
/// device's expiry looks at it.
pub async fn open_for_ephemeral_devices(services: &Services, shards: &Shards) -> Result<(), StorageError> {
    for (user, _) in services.stores.all(&services.control).await? {
        if ephemeral_ones(services, &user).await?.is_empty() {
            continue;
        }
        let armed = shards
            .of(&user)
            .call(|core, _| async move { drop(core.tasks().spawn_local(arm_offline_ones(core.clone()))) })
            .await;
        if let Err(error) = armed {
            tracing::warn!(event = "ephemeral_devices.start_failed", %user, %error, "a core with ephemeral devices did not open");
        }
    }
    Ok(())
}

async fn ephemeral_ones(services: &Services, user: &UserId) -> Result<Vec<ProductDevice>, StorageError> {
    let mut devices = services.product_stores.of(user).await?.devices().await?;
    devices.retain(|device| device.ephemeral);
    Ok(devices)
}

/// Arms the expiry of each ephemeral device that is offline as the server
/// starts, for what is left of its grace window since it was last seen, and at
/// least the time a runner that was online before the stop takes to connect
/// again.
async fn arm_offline_ones(core: Rc<Core>) {
    let read = async || {
        let rows = ConversationList::of(&core).store().devices().await?;
        let records = core.store().devices().await?;
        Ok::<_, StorageError>((rows, records))
    };
    let (rows, records) = loop {
        match read().await {
            Ok(read) => break read,
            Err(error) => {
                tracing::warn!(event = "ephemeral_devices.reconcile_failed", error = &error as &dyn std::error::Error, "the ephemeral devices could not be read as the server started; trying again");
            }
        }
        tokio::select! {
            () = core.closed() => return,
            () = tokio::time::sleep(RETRY_BACKOFF) => {}
        }
    };
    let now = core.services().clock.now().to_jiff();
    for row in rows.into_iter().filter(|row| row.ephemeral) {
        if core.devices().connected(&row.id) || DeviceSide::of(&core).expiry.is_armed(&row.id) {
            continue;
        }
        let seen = records.iter().find(|record| record.id == row.id).and_then(|record| record.last_seen_at);
        let offline = Duration::try_from(now.duration_since(seen.unwrap_or(row.added_at).to_jiff())).unwrap_or(Duration::ZERO);
        let left = OFFLINE_GRACE.saturating_sub(offline);
        let returning = core.devices().returning(&row.id).unwrap_or(Duration::ZERO);
        arm(&core, row.id, left.max(RETURN_GRACE).max(returning));
    }
}

/// Arms the expiry of `device`, whose connection ended, when it is ephemeral
/// and no other connection took its place. A row that cannot be read arms it
/// too: the expiry reads it again before it revokes anything.
pub(super) async fn device_left(core: &Rc<Core>, device: DeviceId) {
    match ConversationList::of(core).store().device(device.clone()).await {
        Ok(Some(row)) if row.ephemeral => {}
        Ok(_) => return,
        Err(error) => {
            tracing::warn!(event = "device.ephemeral_check_failed", device_id = %device, error = &error as &dyn std::error::Error, "a device whose connection ended could not be read; its expiry checks it again");
        }
    }
    arm(core, device, OFFLINE_GRACE);
}

fn arm(core: &Rc<Core>, device: DeviceId, delay: Duration) {
    if core.is_closing() || core.devices().connected(&device) {
        return;
    }
    let expiry = &DeviceSide::of(core).expiry;
    let generation = expiry.next_generation();
    let task = core.tasks().spawn_local(expire(Rc::downgrade(core), device.clone(), generation, delay));
    let armed = Armed {
        generation,
        task: AbortOnDropHandle::new(task),
    };
    expiry.timers.borrow_mut().insert(device, armed);
}

/// Revokes the ephemeral device `device` once it has been offline for
/// `delay`, and what is left of a returning runner's window after it, unless
/// it connected, its expiry was armed again or cancelled, or it is no longer
/// ephemeral. It checks under the device's gate, so no runner binds between
/// the check and the revocation, and tries again after a while when its
/// records cannot be read or changed.
async fn expire(core: Weak<Core>, device: DeviceId, generation: u64, mut delay: Duration) {
    loop {
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        let Some(core) = core.upgrade() else {
            return;
        };
        let expiry = &DeviceSide::of(&core).expiry;
        if core.is_closing() || !expiry.current(&device, generation) {
            return;
        }
        let gate = core.device_gate(&device).await;
        if core.is_closing() || !expiry.current(&device, generation) {
            return;
        }
        if core.devices().connected(&device) {
            expiry.release(&device, generation);
            return;
        }
        if let Some(rest) = core.devices().returning(&device) {
            delay = rest;
            continue;
        }
        match ConversationList::of(&core).store().device(device.clone()).await {
            Ok(Some(row)) if row.ephemeral => {}
            Ok(_) => {
                expiry.release(&device, generation);
                return;
            }
            Err(error) => {
                tracing::warn!(event = "device.ephemeral_check_failed", device_id = %device, error = &error as &dyn std::error::Error, "an ephemeral device could not be read before its expiry; trying again");
                delay = RETRY_BACKOFF;
                continue;
            }
        }
        if !expiry.release(&device, generation) {
            return;
        }
        tracing::info!(event = "device.ephemeral_expired", device_id = %device, "an ephemeral device offline for its grace window is revoked");
        if let Err(error) = core.remove_device_held(device.clone(), &gate).await {
            tracing::warn!(event = "device.ephemeral_revoke_failed", device_id = %device, error = &error as &dyn std::error::Error, "an expired ephemeral device could not be revoked; trying again");
            drop(gate);
            arm(&core, device, RETRY_BACKOFF);
        }
        return;
    }
}
