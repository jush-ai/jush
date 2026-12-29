//! A user's devices as their runners connect.
//!
//! Each device has one slot holding its connection, `Online` with the
//! connection's link or `Offline` with the account its runner last reported,
//! and every device handle of the device watches that slot. A device holds one
//! live connection: a new hello with its token is refused while the held
//! connection answers its ping, and adopted once a silent one finished tearing
//! down.
//!
//! A runner reconnects by itself, so a device whose connection dropped is
//! returning for a while (`docs/decisions/0011-a-runner-that-drops-is-awaited.md`):
//! it counts as online in everything its owner's pages are told, and an
//! operation that needs it waits for the runner, until the runner is back
//! or the wait is over. Only an end the backend chose, a revocation or
//! a disconnect of the device, leaves it offline at once. The runners hear
//! only whether a peer's runner is connected, which the wait does not change.
//!
//! ```text
//!  connection drops ──▶ returning (the runners' tuning; 30 s from a start)
//!                         ├── runner back ──▶ online
//!                         └── time is up  ──▶ offline, announced
//! ```
//!
//! A device handle is made here only for one of the ways to a device
//! (`crates/core-device-access/src/lib.rs`):
//!
//! - A conversation's, against a lease of its file gate.
//! - Device access, while the runner is connected.
//! - Machine access, under the admission of whoever starts and stops it.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use jush_core_store::StorageError;
use jush_core_store::store::CoreStore;
use jush_core_store::devices::{DeviceRecord, RunnerReport};
use jush_core_sync::{Part, UserMarks};
use jush_runner_client::{
    Admission, DeviceJobs, DeviceLink, DeviceSession, Link, LinkDriver, LinkEnd, RemoteDevice, close_frame,
    socket_frame,
};
use jush_device_interface::{DeviceIdentity, DeviceKey};
use jush_runner_protocol::wire::{
    self, DeviceArtifact, Inbound, RunnerPlatform,
};
use jush_web_api_protocol::devices::{DeviceDto, DeviceLogo, DeviceRunner, DeviceState};
use jush_web_api_protocol::ids::{DeviceId, UserId};
use futures_util::future::ready;
use futures_util::{SinkExt as _, StreamExt as _};
use tokio::sync::watch;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;

use crate::file_gate::FileLease;
use crate::device_key::{DeviceOwner, device_key};

/// Why a revoked device's connection ended.
const REVOKED: &str = "device revoked";

/// Why a revoked device's commands are lost.
const REVOKED_LOST: &str = "its device was revoked";

/// Why a replaced device's previous connection ended.
const REPLACED: &str = "device replaced";

/// Why a replaced device's commands on the superseded runner are lost.
const REPLACED_LOST: &str = "its device was replaced";

/// Why the backend's shutdown ended a connection.
const SHUTTING_DOWN: &str = "backend shutting down";

/// How long after the backend starts a device the last shutdown
/// disconnected is returning (`crates/runner-client/src/device_jobs.rs`).
pub const RETURN_GRACE: Duration = Duration::from_secs(30);

/// The devices whose connections their core's last close ended, whose
/// runners connect again by themselves soon after the core starts again,
/// and until when each is returning. A device leaves the set once its runner
/// is back.
#[derive(Debug, Default)]
pub struct Returning {
    /// Different cores can start at different times and reuse device IDs.
    starts: std::sync::Mutex<HashMap<UserId, Start>>,
}

#[derive(Debug)]
struct Start {
    until: Instant,
    ended: HashSet<DeviceId>,
}

impl Returning {
    fn starts(&self) -> std::sync::MutexGuard<'_, HashMap<UserId, Start>> {
        self.starts.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Takes what the last close of the cores of `stores`, each with its user,
    /// recorded, as they start now: their devices are returning for the grace
    /// after it.
    pub async fn take(&self, stores: &[(UserId, CoreStore)]) -> Result<(), StorageError> {
        let until = Instant::now() + RETURN_GRACE;
        self.starts().retain(|_, start| start.until > Instant::now());
        for (user, store) in stores {
            let ended = store.take_devices_ended_by_shutdown().await?;
            self.starts().insert(user.clone(), Start { until, ended: ended.into_iter().collect() });
        }
        Ok(())
    }

    /// The devices whose runners the start waits for, each with its core's
    /// user.
    pub fn devices(&self) -> Vec<(UserId, DeviceId)> {
        self.starts()
            .iter()
            .flat_map(|(user, start)| start.ended.iter().map(move |device| (user.clone(), device.clone())))
            .collect()
    }

    /// Forgets the `device` of `user`, whose runner does not come back by
    /// itself, as a kept device that does not run after an upgrade stopped it,
    /// or is back.
    pub fn forget(&self, user: &UserId, device: &DeviceId) {
        if let Some(start) = self.starts().get_mut(user) {
            start.ended.remove(device);
        }
    }

    /// Until when the `device` of `user` is returning, when the last shutdown
    /// ended its connection and its runner is not back yet.
    fn until(&self, user: &UserId, device: &DeviceId) -> Option<Instant> {
        let starts = self.starts();
        let start = starts.get(user)?;
        start.ended.contains(device).then_some(start.until)
    }
}

/// The user's devices, each with its connection slot.
pub struct Devices {
    user: UserId,
    slots: RefCell<HashMap<DeviceId, Rc<DeviceSlot>>>,
    /// The devices the backend's last shutdown disconnected.
    returning: Arc<Returning>,
    /// How long a device whose connection dropped is returning.
    wait: Duration,
    /// The owner's pages, which hear when a device stops returning.
    marks: UserMarks,
    /// Cancelled once the shutdown began, when no operation waits for a
    /// returning device any longer.
    shutting_down: CancellationToken,
}

/// A device's wait for its runner: until `until`, whose end `_expiry`
/// announces to the owner's pages; dropped, it stops.
struct Return {
    until: Instant,
    _expiry: AbortOnDropHandle<()>,
}

impl Return {
    /// A wait until `until`, whose end the device's pages hear of, since
    /// the device then shows offline. The runners hear only of connections,
    /// so the end tells them nothing.
    fn new(until: Instant, marks: UserMarks) -> Self {
        let expiry = tokio::spawn(async move {
            tokio::time::sleep_until(until).await;
            marks.mark(Part::Devices);
        });
        Self {
            until,
            _expiry: AbortOnDropHandle::new(expiry),
        }
    }
}

/// One device's connection, which its devices watch, and its jobs, which
/// outlive each connection.
struct DeviceSlot {
    link: watch::Sender<DeviceLink>,
    jobs: DeviceJobs,
    /// The link's session and the calls that go on across the connections.
    session: DeviceSession,
    /// Pending `Inbound::Revoked` frames keyed by the exact connection that
    /// must receive each one as it closes (empty project list when replaced in
    /// place). Kept per link so a newly bound runner on a replaced slot never
    /// consumes its predecessor's revocation and back-to-back revocations never
    /// overwrite an earlier closing link's frame.
    revoked: RefCell<Vec<(Link, Vec<String>)>>,
    /// Set while the backend ends the live connection itself, whose end
    /// then leaves the device offline at once.
    ended_by_backend: Cell<bool>,
    /// The wait for the runner since the connection last failed, which a
    /// new connection ends; a past `until` is a wait that is over.
    returning: RefCell<Option<Return>>,
    /// The installation directory its runner reported when it last
    /// connected; none before it ever did since the backend started, or
    /// when its runner reported none.
    installation: RefCell<Option<String>>,
    /// The target its runner reported when it last connected, whose
    /// executables it runs; none before it ever did since the backend
    /// started, or when its runner reported none.
    target: RefCell<Option<String>>,
}

/// A duration as the integer `_ms` fields of the log hold it.
fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

impl DeviceSlot {
    fn new(device: &DeviceId, returning: Option<Return>) -> Rc<Self> {
        Rc::new(Self {
            link: watch::Sender::new(DeviceLink::Offline { last: None }),
            jobs: DeviceJobs::default(),
            session: DeviceSession::new(device.as_str()),
            revoked: RefCell::new(Vec::new()),
            ended_by_backend: Cell::new(false),
            returning: RefCell::new(returning),
            installation: RefCell::new(None),
            target: RefCell::new(None),
        })
    }

    /// The connection, while one serves the device.
    fn live(&self) -> Option<Link> {
        match &*self.link.borrow() {
            DeviceLink::Online(link) if !link.is_closed() => Some(link.clone()),
            _ => None,
        }
    }

    /// The account the device's runner reports now, or reported when it was
    /// last connected.
    fn identity(&self) -> Option<DeviceIdentity> {
        match &*self.link.borrow() {
            DeviceLink::Online(link) => Some(link.identity().clone()),
            DeviceLink::Offline { last } => last.clone(),
        }
    }

    /// Waits until no connection of the device is closing: a closing one ends
    /// first, and its end marks the device offline. Answers how long it
    /// waited, none when no connection was closing.
    async fn settled(&self) -> Option<Duration> {
        let mut watching = self.link.subscribe();
        let closing = |link: &DeviceLink| matches!(link, DeviceLink::Online(link) if link.is_closed());
        if !closing(&watching.borrow()) {
            return None;
        }
        let started = std::time::Instant::now();
        // The slot holds the sender while anyone watches it.
        let _ = watching.wait_for(|link| !closing(link)).await;
        Some(started.elapsed())
    }

    /// The state the device is in: `online`, `tolerating` (its connection
    /// dropped and its runner is awaited) or `offline`.
    fn state_name(&self) -> &'static str {
        if self.live().is_some() {
            "online"
        } else if self.rest().is_some() {
            "tolerating"
        } else {
            "offline"
        }
    }

    /// The rest of the wait for the runner, while no connection serves the
    /// device and the wait is not over.
    fn rest(&self) -> Option<Duration> {
        if self.live().is_some() {
            return None;
        }
        let returning = self.returning.borrow();
        let rest = returning.as_ref()?.until.saturating_duration_since(Instant::now());
        Some(rest).filter(|rest| !rest.is_zero())
    }

    /// Marks the device offline once `link` ended, unless a newer connection
    /// serves it already; unless the backend ended it, the device is
    /// returning for `wait`, whose end `marks` announces. Answers the state
    /// the device is in then: none when a newer connection serves it.
    fn went_offline(&self, link: &Link, identity: DeviceIdentity, wait: Duration, marks: &UserMarks) -> Option<&'static str> {
        let ended = self.link.send_if_modified(|current| {
            let ended = matches!(current, DeviceLink::Online(current) if current == link);
            if ended {
                *current = DeviceLink::Offline {
                    last: Some(identity),
                };
            }
            ended
        });
        if ended {
            if self.ended_by_backend.replace(false) || wait.is_zero() {
                self.returning.take();
            } else if self.returning.borrow().is_none() {
                *self.returning.borrow_mut() = Some(Return::new(Instant::now() + wait, marks.clone()));
            }
        }
        ended.then(|| self.state_name())
    }

    /// Publishes `link` as the device's connection: a wait for the runner
    /// is over.
    fn publish(&self, link: &Link) {
        self.ended_by_backend.set(false);
        self.returning.take();
        self.link.send_replace(DeviceLink::Online(link.clone()));
    }
}

impl Devices {
    /// The devices of a user, whose pages `marks` tells of them: of these,
    /// `returning` names those the backend's last shutdown disconnected, and
    /// one whose connection drops is returning for `wait`.
    pub fn new(user: UserId, returning: Arc<Returning>, wait: Duration, marks: UserMarks) -> Self {
        Self {
            user,
            slots: RefCell::default(),
            returning,
            wait,
            marks,
            shutting_down: CancellationToken::new(),
        }
    }

    /// The device's slot; a new one is returning when the last shutdown
    /// ended the device's connection.
    fn slot(&self, device: &DeviceId) -> Rc<DeviceSlot> {
        self.slots
            .borrow_mut()
            .entry(device.clone())
            .or_insert_with(|| {
                let returning = self
                    .returning
                    .until(&self.user, device)
                    .filter(|until| Instant::now() < *until)
                    .map(|until| Return::new(until, self.marks.clone()));
                DeviceSlot::new(device, returning)
            })
            .clone()
    }

    /// The device's jobs, which each connection of its runner takes up.
    pub fn jobs(&self, device: &DeviceId) -> DeviceJobs {
        self.slot(device).jobs.clone()
    }

    /// The device's session, which each connection of its runner carries on.
    pub fn session(&self, device: &DeviceId) -> DeviceSession {
        self.slot(device).session.clone()
    }

    /// The device's connection, while its runner is connected.
    pub fn link(&self, device: &DeviceId) -> Option<Link> {
        self.slots.borrow().get(device).and_then(|slot| slot.live())
    }

    /// The devices whose runners are connected now, each with its
    /// connection.
    pub fn links(&self) -> Vec<(DeviceId, Link)> {
        self.slots
            .borrow()
            .iter()
            .filter_map(|(device, slot)| Some((device.clone(), slot.live()?)))
            .collect()
    }

    /// Whether the device's runner is connected now.
    pub fn connected(&self, device: &DeviceId) -> bool {
        self.link(device).is_some()
    }

    /// Whether the device counts as online: its runner is connected, or it
    /// is returning.
    pub fn online(&self, device: &DeviceId) -> bool {
        self.connected(device) || self.returning(device).is_some()
    }

    /// Whether the device's runner serves it now.
    pub fn state(&self, device: &DeviceId) -> DeviceState {
        if self.online(device) {
            DeviceState::Online
        } else {
            DeviceState::Offline
        }
    }

    /// The installation directory the device's runner reported when it last
    /// connected; none before it ever did since the backend started.
    pub fn installation(&self, device: &DeviceId) -> Option<String> {
        let slots = self.slots.borrow();
        slots.get(device)?.installation.borrow().clone()
    }

    /// The target the device's runner reported when it last connected.
    pub fn target(&self, device: &DeviceId) -> Option<String> {
        let slots = self.slots.borrow();
        slots.get(device)?.target.borrow().clone()
    }

    /// Resolves once a live connection serves the device, as the start
    /// of a device waits for its runner.
    pub async fn until_online(&self, device: &DeviceId) {
        let mut link = self.slot(device).link.subscribe();
        // The slot keeps the sender while the core lives.
        let _ = link
            .wait_for(|link| matches!(link, DeviceLink::Online(link) if !link.is_closed()))
            .await;
    }

    /// Resolves once no live connection serves the device: at once while
    /// none does.
    pub async fn until_away(&self, device: &DeviceId) {
        let mut link = self.slot(device).link.subscribe();
        // The slot keeps the sender while the shard lives.
        let _ = link
            .wait_for(|link| !matches!(link, DeviceLink::Online(link) if !link.is_closed()))
            .await;
    }

    /// How long an operation that starts now waits for `device`'s runner:
    /// the rest of its wait while it is returning; none otherwise.
    pub fn returning(&self, device: &DeviceId) -> Option<Duration> {
        self.slot(device).rest()
    }

    /// Work due at startup can precede the first hello after a crash,
    /// when no clean shutdown recorded the device. Do not extend a later
    /// disconnection or count an unseen device as online on the page.
    pub fn reconnect_wait(&self, device: &DeviceId) -> Option<Duration> {
        let slot = self.slot(device);
        if slot.identity().is_none() {
            self.returning.starts().get(&self.user)?.until.checked_duration_since(Instant::now())
        } else {
            slot.rest()
        }
    }

    /// Resolves once `device`'s runner is connected, after `rest`, the rest
    /// of the wait `returning` answered, or once the shutdown began, whichever
    /// comes first.
    pub async fn returned(&self, device: &DeviceId, rest: Duration) {
        // A runner still not back: the operation answers as it does for any
        // device that is away.
        tokio::select! {
            _ = tokio::time::timeout(rest, self.until_online(device)) => {}
            () = self.shutting_down.cancelled() => {}
        }
    }

    /// Whether the device's runner is connected, once a returning device's
    /// runner is back or its wait is over.
    pub async fn reached(&self, device: &DeviceId) -> bool {
        if let Some(rest) = self.returning(device) {
            self.returned(device, rest).await;
        }
        self.connected(device)
    }

    /// Waits until no connection of the device is closing: a closing one
    /// ends first, and its end marks the device offline.
    pub async fn settled(&self, device: &DeviceId) {
        if let Some(waited) = self.slot(device).settled().await {
            tracing::info!(
                event = "device_wait.ended",
                device_id = %device,
                what = "settle",
                waited_ms = millis(waited),
                outcome = "ready",
                "a closing connection of a device ended"
            );
        }
    }

    /// The home directory the device's runner reported when it last
    /// connected; none before it ever did since the backend started.
    pub fn home(&self, device: &DeviceId) -> Option<String> {
        let identity = self
            .slots
            .borrow()
            .get(device)
            .and_then(|slot| slot.identity());
        identity.map(|identity| identity.home_dir)
    }

    /// A device on the device, which serves whenever the device's runner is
    /// connected.
    fn device(
        &self,
        device: &DeviceId,
        key: DeviceKey,
        cwd: String,
        admission: Admission,
    ) -> RemoteDevice {
        let slot = self.slot(device);
        RemoteDevice::new(key, cwd, slot.link.subscribe(), slot.jobs.clone(), admission)
    }

    /// The conversation's device on the device, starting work in `cwd`, for
    /// the operation that holds `files`, a lease of the conversation's file
    /// gate (`crates/core-device-access/src/access.rs`): the handle is the
    /// conversation's the lease names.
    pub fn conversation_device(
        &self,
        device: &DeviceId,
        files: &FileLease,
        cwd: String,
        admission: Admission,
    ) -> RemoteDevice {
        let key = device_key(device, DeviceOwner::Conversation(files.conversation()), &cwd);
        self.device(device, key, cwd, admission)
    }

    /// The conversation's device on the device for taking up the commands its
    /// agents ran there, which holds no lease of the conversation's file gate
    /// and waits for nothing: its key is the one [`Self::conversation_device`]
    /// makes, so the commands taken up belong to the node's environment for
    /// the conversation's device.
    pub fn adopting_device(
        &self,
        device: &DeviceId,
        conversation: &jush_web_api_protocol::ids::ConversationId,
        cwd: String,
        admission: Admission,
    ) -> RemoteDevice {
        let key = device_key(device, DeviceOwner::Conversation(conversation), &cwd);
        self.device(device, key, cwd, admission)
    }

    /// Machine access (`crates/core-device-access/src/lib.rs`): a kept
    /// device starting in `home`, whose operations take `admission`, its
    /// keeper's; it touches no conversation's files.
    pub fn machine_device(
        &self,
        device: &DeviceId,
        home: String,
        admission: Admission,
    ) -> RemoteDevice {
        let key = device_key(device, DeviceOwner::MachineAccess, &home);
        self.device(device, key, home, admission)
    }

    /// Device access (`crates/core-device-access/src/lib.rs`): the
    /// device's device for work that touches no conversation's files, while
    /// its runner is connected, once a returning device's runner is back.
    /// It takes nothing and wakes nothing.
    pub async fn device_access(&self, device: &DeviceId) -> Option<RemoteDevice> {
        if !self.reached(device).await {
            return None;
        }
        Some(device_access(device, &self.slot(device)))
    }

    /// Publishes a new connection of the device, which its devices may use at
    /// once: what they send waits in the connection's queue until it serves.
    /// `seen` records when the device was last seen, once the connection
    /// ends; its start is its caller's to record.
    pub fn bind(
        &self,
        device: &DeviceId,
        link: Link,
        driver: LinkDriver,
        seen: DeviceRecorder,
        reported: Reported,
    ) -> Serving {
        let slot = self.slot(device);
        slot.installation.replace(reported.installation);
        slot.target.replace(reported.target);
        self.returning.forget(&self.user, device);
        let from = slot.state_name();
        slot.publish(&link);
        tracing::info!(
            event = "link.state_changed",
            device_id = %device,
            from,
            to = "online",
            cause = "hello",
            "a runner connected"
        );
        Serving {
            slot,
            device: device.clone(),
            identity: link.identity().clone(),
            link,
            driver,
            seen,
            wait: self.wait,
            marks: self.marks.clone(),
            connected_at: std::time::Instant::now(),
        }
    }

    /// The device of `device`, as whoever drives the core sees it.
    pub fn dto(&self, device: DeviceRecord) -> DeviceDto {
        let state = self.state(&device.id);
        let downloading = self
            .link(&device.id)
            .map(|link| link.watch_downloading().borrow().clone())
            .unwrap_or_default();
        let (os, runner_version) = device.report.map(|report| (report.os, report.version)).unzip();
        DeviceDto {
            id: device.id,
            name: device.name,
            about: device.about,
            route: device.route,
            state,
            last_seen_at: device.last_seen_at,
            logo: DeviceLogo::of(device.platform, os.as_ref()),
            runner: DeviceRunner {
                platform: device.platform,
                home: device.home,
                os,
                runner_version,
                installed: device.installed,
                downloading,
            },
        }
    }

    /// Ends the device's connection, whose runner then reconnects, and
    /// leaves the device offline at once: a returning one stops returning.
    pub fn disconnect(&self, device: &DeviceId, reason: &str) {
        let slot = self.slot(device);
        // A connection still closing ends as the backend's too.
        let connection = match &*slot.link.borrow() {
            DeviceLink::Online(link) => Some(link.clone()),
            DeviceLink::Offline { .. } => None,
        };
        if let Some(link) = connection {
            slot.ended_by_backend.set(true);
            link.disconnect(reason);
        } else if slot.rest().is_some() {
            slot.returning.take();
            self.marks.mark(Part::Devices);
        }
    }

    /// Ends the connection of a revoked device, whose runner hears that it
    /// was revoked, with the names of the `projects` that went with it, and
    /// removes itself.
    pub fn revoke(&self, device: &DeviceId, projects: Vec<String>) {
        let slot = self.slot(device);
        if let DeviceLink::Online(link) = &*slot.link.borrow() {
            let mut revoked = slot.revoked.borrow_mut();
            if let Some((_, existing)) = revoked.iter_mut().find(|(target, _)| target == link) {
                *existing = projects;
            } else {
                revoked.push((link.clone(), projects));
            }
        }
        self.disconnect(device, REVOKED);
        // The device's commands go with it, and the calls they made.
        slot.jobs.lose_for_good(REVOKED_LOST);
        slot.session.end(REVOKED_LOST);
    }

    /// Ends any previous runner serving `device` before a replacement binds:
    /// if a live link exists it receives `Inbound::Revoked` with no removed
    /// projects so the superseded runner removes itself cleanly, its live jobs
    /// are lost without permanently marking the slot gone, its session ends,
    /// and nothing of it carries on.
    pub fn revoke_for_replacement(&self, device: &DeviceId) {
        let slot = self.slot(device);
        if let DeviceLink::Online(link) = &*slot.link.borrow() {
            let mut revoked = slot.revoked.borrow_mut();
            if let Some((_, existing)) = revoked.iter_mut().find(|(target, _)| target == link) {
                existing.clear();
            } else {
                revoked.push((link.clone(), Vec::new()));
            }
        }
        self.disconnect(device, REPLACED);
        // Lose only the superseded runner's live jobs; unlike `revoke`, the
        // device slot lives on for the replacement runner.
        slot.jobs.lose_all(REPLACED_LOST);
        slot.session.end(REPLACED_LOST);
    }

    /// Loses the commands taken up on `device` from now on, which the
    /// backend's records name although the device was revoked: no runner
    /// will list them.
    pub fn removed(&self, device: &DeviceId) {
        self.slot(device).jobs.lose_for_good(REVOKED_LOST);
    }

    /// Ends every connection as the backend shuts down, and records the
    /// devices whose connections it ended: their runners connect again by
    /// themselves, and the next start waits for them (`crates/runner-client/src/device_jobs.rs`).
    pub async fn shut_down(&self, store: &CoreStore) {
        self.shutting_down.cancel();
        let links: Vec<(DeviceId, Link)> = self
            .slots
            .borrow()
            .iter()
            .filter_map(|(device, slot)| {
                let link = slot.live()?;
                // No operation waits for a runner during the shutdown; the
                // next start waits for it instead.
                slot.ended_by_backend.set(true);
                Some((device.clone(), link))
            })
            .collect();
        for (_, link) in &links {
            link.disconnect(SHUTTING_DOWN);
        }
        // The calls of every device stop, with the same grace the connections'
        // own work has: a handler committing its change finishes.
        let sessions: Vec<_> = self.slots.borrow().values().map(|slot| slot.session.clone()).collect();
        futures_util::future::join_all(sessions.iter().map(|session| session.drain(SHUTTING_DOWN))).await;
        let ended = links.into_iter().map(|(device, _)| device).collect();
        if let Err(error) = store.set_devices_ended_by_shutdown(ended).await {
            // The next start then answers for these devices at once, as for
            // any device that is away, instead of waiting for their runners.
            tracing::warn!(event = "devices.shutdown_record_failed", error = &error as &dyn std::error::Error, "the devices the shutdown disconnected were not recorded");
        }
    }
}

/// What a device's runner reported in its hello that the backend keeps for
/// the device while it runs.
pub struct Reported {
    /// Its installation directory.
    pub installation: Option<String>,
    /// The target whose executables it runs.
    pub target: Option<String>,
}

/// Device access (`crates/core-device-access/src/lib.rs`) to `device`,
/// whose slot is `slot`.
fn device_access(device: &DeviceId, slot: &DeviceSlot) -> RemoteDevice {
    let key = device_key(device, DeviceOwner::DeviceAccess, "/");
    RemoteDevice::new(key, "/".into(), slot.link.subscribe(), slot.jobs.clone(), Admission::Free)
}

/// A runner's socket as the edge accepted it, with whether its writes move,
/// which ends the connection when they stop
/// (`crates/runner-protocol/src/wire/mod.rs`).
pub struct RunnerSocket {
    socket: WebSocket,
    progress: Arc<wire::WriteProgress>,
}

impl RunnerSocket {
    pub fn new(socket: WebSocket, progress: Arc<wire::WriteProgress>) -> Self {
        Self { socket, progress }
    }
}

impl std::ops::Deref for RunnerSocket {
    type Target = WebSocket;

    fn deref(&self) -> &WebSocket {
        &self.socket
    }
}

impl std::ops::DerefMut for RunnerSocket {
    fn deref_mut(&mut self) -> &mut WebSocket {
        &mut self.socket
    }
}

/// A bound connection, served over its socket by the task that adopted it.
pub struct Serving {
    slot: Rc<DeviceSlot>,
    device: DeviceId,
    identity: DeviceIdentity,
    link: Link,
    driver: LinkDriver,
    seen: DeviceRecorder,
    /// How long the device is returning once the connection drops.
    wait: Duration,
    /// The owner's pages, which hear when the device stops returning.
    marks: UserMarks,
    connected_at: std::time::Instant,
}

impl Serving {
    /// Device access (`crates/core-device-access/src/lib.rs`) over the
    /// device's connections, this one first.
    pub fn device_access(&self) -> RemoteDevice {
        device_access(&self.device, &self.slot)
    }

    /// Serves the connection until either end closes it, then marks the
    /// device offline and records when it was last seen.
    pub async fn serve(self, socket: RunnerSocket) {
        let Serving {
            slot,
            device,
            identity,
            link,
            driver,
            seen,
            wait,
            marks,
            connected_at,
        } = self;
        let RunnerSocket { socket, progress } = socket;
        let driver = driver.watching_writes(progress);
        let (mut outgoing, incoming) = socket.split();
        let incoming = incoming.filter_map(|message| ready(socket_frame(&link, message)));
        let served = driver.serve(
            incoming,
            (&mut outgoing)
                .with(|frame: Vec<u8>| ready(Ok::<_, axum::Error>(Message::Binary(frame.into())))),
        );
        // What the runner's cache downloads, and whether a prompt to elevate
        // shows, which the devices' views show while it lasts.
        let mut downloading = link.watch_downloading();
        let mut prompting = link.watch_elevation_prompt();
        let shown = {
            let marks = marks.clone();
            async move {
                loop {
                    tokio::select! {
                        Ok(()) = downloading.changed() => marks.mark(Part::Devices),
                        Ok(()) = prompting.changed() => marks.mark(Part::Devices),
                        else => break,
                    }
                }
                std::future::pending::<()>().await
            }
        };
        // What the runner's cache holds, which the device's record keeps;
        // the watch ends with the connection.
        let mut installed = link.watch_installed();
        let recorder = seen.clone();
        let held = {
            let device = device.clone();
            async move {
                while installed.changed().await.is_ok() {
                    let reported = installed.borrow_and_update().clone();
                    if let Some(artifacts) = reported {
                        recorder.installed(device.clone(), artifacts).await;
                    }
                }
                std::future::pending::<()>().await
            }
        };
        let end = tokio::select! {
            end = served => end,
            () = held => unreachable!("the installed artifacts are watched until the connection ends"),
            () = shown => unreachable!("the downloads are watched until the connection ends"),
        };
        match &end {
            // A message one end could not decode ended the connection; the
            // log names its type, never its content.
            LinkEnd::Refused(reason) => tracing::warn!(
                event = "message.refused",
                device_id = %device,
                direction = "from_runner",
                kind = wire::refused_kind(reason),
                "a message of the runner could not be decoded"
            ),
            LinkEnd::RunnerRefused(reason) => tracing::warn!(
                event = "message.refused",
                device_id = %device,
                direction = "to_runner",
                kind = wire::refused_kind(reason),
                "the runner could not decode a message of the backend"
            ),
            LinkEnd::Closed(_) | LinkEnd::Disconnected(_) => {}
        }
        let revoked_projects = {
            let mut revoked = slot.revoked.borrow_mut();
            revoked
                .iter()
                .position(|(target, _)| target == &link)
                .map(|index| revoked.swap_remove(index).1)
        };
        // Bound best-effort farewell writes so a stalled TCP peer cannot delay
        // `went_offline` / `settled()` during a replacement or reconnect.
        const FAREWELL_TIMEOUT: Duration = Duration::from_secs(2);
        if let Some(projects) = revoked_projects {
            let frame = wire::encode(&Inbound::Revoked { projects })
                .expect("the backend's own runner messages encode")
                .into_bytes();
            // A runner that went away has nothing left to remove; it learns
            // of the revocation when its token is refused.
            let _ = tokio::time::timeout(
                FAREWELL_TIMEOUT,
                outgoing.send(Message::Binary(wire::own_frame(frame).into())),
            )
            .await;
        }
        // The connection is over whether or not the close reaches the runner.
        let _ = tokio::time::timeout(
            FAREWELL_TIMEOUT,
            outgoing.send(Message::Close(close_frame(&end))),
        )
        .await;
        let to = slot.went_offline(&link, identity, wait, &marks);
        let session_ms = millis(connected_at.elapsed());
        let (cause, reason) = match &end {
            LinkEnd::Refused(reason) => ("refused", reason),
            LinkEnd::RunnerRefused(reason) => ("runner_refused", reason),
            LinkEnd::Closed(reason) => ("closed", reason),
            LinkEnd::Disconnected(reason) => ("disconnected", reason),
        };
        // A connection a newer one replaced changes nothing: the device stays online.
        let to = to.unwrap_or("online");
        let wait_ms = (to == "tolerating").then(|| millis(wait));
        // A refusal is logged as `message.refused` above, with the message's type.
        tracing::info!(event = "link.state_changed", device_id = %device, from = "online", to, cause, reason = reason.as_str(), session_ms, wait_ms, "a runner's connection ended");
        seen.touch(device).await;
    }
}

/// Sends one message on a runner's socket that nothing else writes to yet,
/// such as the answer to its hello.
pub async fn send(socket: &mut WebSocket, message: &Inbound) -> Result<(), axum::Error> {
    let frame = wire::encode(message)
        .expect("the backend's own runner messages encode")
        .into_bytes();
    socket.send(Message::Binary(wire::own_frame(frame).into())).await
}

/// Where a connection records what it learns of its device, which its
/// owner's pages show: that its runner was connected just now, as the
/// connection starts and as it ends, the operating system and the runner
/// release its hello names, and what the runner reports its artifact cache
/// holds. Cloning it is cheap.
#[derive(Clone)]
pub struct DeviceRecorder {
    store: CoreStore,
    /// The owner's pages, which show whether the device is online.
    marks: UserMarks,
}

impl DeviceRecorder {
    pub fn new(store: CoreStore, marks: UserMarks) -> Self {
        Self { store, marks }
    }

    /// Records what `device`'s runner said in its hello, its platform, its
    /// home and what it reported of the machine and of itself, and that it was
    /// connected just now. It advances the execution contexts the report changes
    /// (`crates/core-store/src/selection.rs`).
    pub async fn hello(&self, device: DeviceId, platform: RunnerPlatform, report: RunnerReport, home: String) {
        if let Err(error) = self.store.set_device_runner(device.clone(), platform, report, home).await {
            // The agent's context block names the device without its system,
            // or with the one recorded before, and Settings shows the device
            // without them, until the next hello records them; a node that
            // read the context before reads no new block until another
            // change advances it.
            tracing::warn!(event = "device_hello.record_failed", device_id = %device, what = "report", error = &error as &dyn std::error::Error, "what the runner reported was not recorded");
        }
        self.touch(device).await;
    }

    /// Records that `device`'s runner was connected just now.
    pub async fn touch(&self, device: DeviceId) {
        if let Err(error) = self.store.touch_device_seen(device.clone()).await {
            // The time is shown to the user and decides nothing.
            tracing::warn!(event = "device_hello.record_failed", device_id = %device, what = "last_seen", error = &error as &dyn std::error::Error, "last-seen time not recorded");
        }
        self.marks.mark(Part::Devices);
    }

    /// Records that `device`'s artifact cache holds `artifacts`.
    pub async fn installed(&self, device: DeviceId, artifacts: Vec<DeviceArtifact>) {
        if let Err(error) = self.store.set_device_installed(device.clone(), artifacts).await {
            // The list is shown to the user and offered to plugins; the next
            // report records it again.
            tracing::warn!(event = "device_hello.record_failed", device_id = %device, what = "artifacts", error = &error as &dyn std::error::Error, "installed artifacts not recorded");
        }
        self.marks.mark(Part::Devices);
    }
}
