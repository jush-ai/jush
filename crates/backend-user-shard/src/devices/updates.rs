//! The runners that replace themselves with the server's release, as the
//! pages of their owner see them (`crates/runner/src/update.rs`).
//!
//! The server counts the bytes it serves of a runner executable to the device
//! whose token the request carries, and the device's pages hear of the
//! progress at most once a second.
//!
//! - A prefetch shows the device online with its percent.
//! - From the 409 that named the executable until its next hello, the device is
//!   updating, for as long as its download moves, so a slow link that keeps
//!   receiving shows updating, never offline.
//! - The device shows offline once no byte was served to it for the window and
//!   no hello came.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use jush_core::Core;
use jush_core_sync::Part;
use jush_web_api_protocol::ids::DeviceId;
use tokio::sync::watch;
use tokio::time::Instant;
use tokio_util::task::AbortOnDropHandle;

use super::DeviceSide;
use crate::server_starter::ServerCore;

/// How often a device's pages hear of its download's progress, at most.
const DOWNLOAD_ANNOUNCED_EVERY: Duration = Duration::from_secs(1);

/// How much of a runner executable's compressed copy the server has
/// served a device: `served` of its `size` bytes, counting those the
/// device had when its download resumed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Download {
    pub served: u64,
    pub size: u64,
}

impl Download {
    /// The share served, in whole percent.
    pub fn percent(&self) -> u8 {
        let percent = self.served.saturating_mul(100) / self.size.max(1);
        u8::try_from(percent.min(100)).expect("at most 100")
    }
}

/// The updates and the downloads of the user's runners.
#[derive(Default)]
pub(super) struct RunnerUpdates {
    updating: RefCell<HashMap<DeviceId, Updating>>,
    /// The download served to each device now, by the number of its request.
    downloads: RefCell<HashMap<DeviceId, (u64, Download)>>,
    requests: Cell<u64>,
}

/// A runner's update as the pages show it: until `until`, which each byte of
/// its download served moves on, unless the device's next hello comes first.
struct Updating {
    until: Instant,
    /// Ends the window for the device's pages; dropped, it stops.
    _expiry: AbortOnDropHandle<()>,
    began: Instant,
    /// The download that moved the update on, once it ended.
    downloaded: Option<Downloaded>,
}

/// A finished download of an update's runner executable.
#[derive(Clone, Copy)]
struct Downloaded {
    bytes: u64,
    ms: u64,
    at: Instant,
}

impl Updating {
    /// How the update went until now, for the line that ends it.
    fn log_ended(&self, device: &DeviceId, outcome: &'static str) {
        tracing::info!(
            event = "runner_update.ended",
            device_id = %device,
            outcome,
            update_ms = millis(self.began.elapsed()),
            bytes = self.downloaded.map(|downloaded| downloaded.bytes),
            download_ms = self.downloaded.map(|downloaded| downloaded.ms),
            restart_ms = self.downloaded.map(|downloaded| millis(downloaded.at.elapsed())),
            "a runner's update ended"
        );
    }
}

impl RunnerUpdates {
    /// Whether `device` shows as updating while its runner is away.
    pub(super) fn shows(&self, device: &DeviceId) -> bool {
        self.until(device).is_some_and(|until| Instant::now() < until)
    }

    /// The download of a runner executable the server serves `device` now, if
    /// any.
    pub(super) fn download(&self, device: &DeviceId) -> Option<Download> {
        self.downloads.borrow().get(device).map(|(_, download)| *download)
    }

    /// The runner of `device` said hello: an update it was sent to is over.
    /// Whether one was shown.
    pub(super) fn ended(&self, device: &DeviceId) -> bool {
        let Some(updating) = self.updating.borrow_mut().remove(device) else {
            return false;
        };
        let shown = Instant::now() < updating.until;
        updating.log_ended(device, if shown { "restarted" } else { "abandoned" });
        shown
    }

    /// Forgets `device`, which was removed.
    pub(super) fn forget(&self, device: &DeviceId) {
        self.updating.borrow_mut().remove(device);
        self.downloads.borrow_mut().remove(device);
    }

    /// When the update the device's runner was sent to stops showing,
    /// unless more of its download is served first; none without one since
    /// its last hello.
    fn until(&self, device: &DeviceId) -> Option<Instant> {
        self.updating.borrow().get(device).map(|updating| updating.until)
    }
}

/// Shows `device` as updating: its runner was just sent to the server's runner
/// release.
///
/// It shows so from the first such 409 until its next hello, or until the
/// window passes without a byte of its download served. A retry's 409 changes
/// nothing.
pub fn runner_updating(core: &Rc<Core>, device: &DeviceId) {
    let updates = &DeviceSide::of(core).updates;
    if updates.updating.borrow().contains_key(device) {
        return;
    }
    let now = Instant::now();
    let updating = Updating {
        until: now + core.server_services().pairing.updating,
        _expiry: update_expiry(core, device),
        began: now,
        downloaded: None,
    };
    updates.updating.borrow_mut().insert(device.clone(), updating);
    // A runner that is online shows so until its connection ends.
    if !core.devices().online(device) {
        tracing::info!(
            event = "link.state_changed",
            device_id = %device,
            from = "offline",
            to = "updating",
            cause = "update_sent",
            "a device's runner was sent to update"
        );
    }
    core.mark(Part::Devices);
}

/// Announces the end of `device`'s update to its pages once its window
/// passed, which each byte its download is served moves on; the update's end
/// stops it, as the next hello does.
fn update_expiry(core: &Rc<Core>, device: &DeviceId) -> AbortOnDropHandle<()> {
    let core = Rc::downgrade(core);
    let device = device.clone();
    AbortOnDropHandle::new(tokio::task::spawn_local(async move {
        loop {
            let Some(until) = core.upgrade().and_then(|core| DeviceSide::of(&core).updates.until(&device)) else {
                return;
            };
            if Instant::now() < until {
                tokio::time::sleep_until(until).await;
                continue;
            }
            if let Some(core) = core.upgrade() {
                if let Some(updating) = DeviceSide::of(&core).updates.updating.borrow().get(&device) {
                    updating.log_ended(&device, "abandoned");
                }
                core.mark(Part::Devices);
            }
            return;
        }
    }))
}

/// Counts what a download of a runner executable has served `device`, as
/// `served` announces it until the download ends: the device's pages show the
/// progress, and while it moves, an update the device was sent to shows on.
pub fn runner_downloading(core: &Rc<Core>, device: DeviceId, mut served: watch::Receiver<Download>) {
    let updates = &DeviceSide::of(core).updates;
    let request = updates.requests.get() + 1;
    updates.requests.set(request);
    let held = core.clone();
    // A closing core waits for its tasks, and the download may outlast it.
    core.tasks().spawn_local(async move {
        let core = held;
        let updates = &DeviceSide::of(&core).updates;
        let started = std::time::Instant::now();
        loop {
            let changed = tokio::select! {
                () = core.closed() => return,
                changed = served.changed() => changed,
            };
            let ms = millis(started.elapsed());
            if changed.is_err() {
                let download = *served.borrow();
                tracing::info!(
                    event = "runner_download.ended",
                    device_id = %device,
                    bytes = download.served,
                    total = download.size,
                    ms,
                    "a runner executable's download ended"
                );
                download_ended(updates, &device, request, ms);
                core.mark(Part::Devices);
                return;
            }
            let download = *served.borrow_and_update();
            tracing::debug!(
                event = "runner_update.progress",
                device_id = %device,
                bytes = download.served,
                total = download.size,
                ms,
                "a runner executable's download moved"
            );
            download_moved(&core, &device, request, download);
            core.mark(Part::Devices);
            // What is served meanwhile waits for the next announcement.
            tokio::select! {
                () = core.closed() => return,
                () = tokio::time::sleep(DOWNLOAD_ANNOUNCED_EVERY) => {}
            }
        }
    });
}

/// The server served `device` more of a runner executable, as request
/// `request`, now `download`: an update it was sent to shows for another
/// window, and one whose window had ended shows again.
fn download_moved(core: &Rc<Core>, device: &DeviceId, request: u64, download: Download) {
    let updates = &DeviceSide::of(core).updates;
    updates.downloads.borrow_mut().insert(device.clone(), (request, download));
    let now = Instant::now();
    if let Some(updating) = updates.updating.borrow_mut().get_mut(device) {
        let ended = now >= updating.until;
        updating.until = now + core.server_services().pairing.updating;
        if ended {
            updating._expiry = update_expiry(core, device);
        }
    }
}

/// Request `request`'s download, which lasted `ms`, ended; `device` shows no
/// download unless another request serves it one.
fn download_ended(updates: &RunnerUpdates, device: &DeviceId, request: u64, ms: u64) {
    let mut downloads = updates.downloads.borrow_mut();
    let Some((_, download)) = downloads.get(device).filter(|(current, _)| *current == request).copied() else {
        return;
    };
    downloads.remove(device);
    if let Some(updating) = updates.updating.borrow_mut().get_mut(device) {
        updating.downloaded = Some(Downloaded {
            bytes: download.served,
            ms,
            at: Instant::now(),
        });
    }
}

fn millis(time: Duration) -> u64 {
    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
}
