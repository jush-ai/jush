//! The devices a program starts and stops, as each of its cores' device
//! access holds them (`crates/core-device-access/src/keeper.rs`).
//!
//! ```text
//! work --- hold ---> no runner: start(device) ---> the program brings one
//!                    a runner:  goes on
//! nobody used it for stopAfter: stop(device) ----> the program stops it
//! ```
//!
//! A program that starts or stops devices declares it for the process, as it
//! declares its addresses, and the last declaration stands. Its calls travel
//! on the core's device lanes (`crate::device_lanes`).
//!
//! A device's gate orders the two: work holds it, one stop reserves it, and
//! work that comes during the stop waits for its end and then starts the
//! device again. A start is one for all the work that waits for it, and goes
//! on when that work gave up. A conversation's work waits for its end, also
//! once a runner serves the device; the program's own scripts and file calls
//! do not, since its start may set the machine up with them.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use futures_util::future::LocalBoxFuture;
use jush_core::Core;
use jush_core_device_access::keeper::{Asks, DeviceHold, DeviceKeeper, StartError};
use jush_core_idle_watch::{Activity, IdlePolicy, Retirement};
use jush_core_store::StorageError;
use jush_device_interface::DeviceError;
use jush_runner_client::Admission;
use jush_shared_gates::{ActivityGate, Purpose};
use jush_web_api_protocol::cores::ProgramDevices;
use jush_web_api_protocol::devices::DeviceCall;
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::ids::{DeviceId, UserId};
use jush_web_api_protocol::storage::StorageRules;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;

use super::cores::OpenCores;
use super::{Authorized, Process};
use crate::body::JsonBody;
use crate::device_lanes::{CallError, DeviceLanes};
use crate::error::ApiError;

/// Why a device's connection ended once its program stopped it.
const STOPPED: &str = "the device was stopped";

/// How often the use of a device is read.
const POLL: Duration = Duration::from_secs(5);

/// `PUT /devices`: declares whether the program starts and stops devices and
/// how long Jush's files stay on them, in place of what was declared before,
/// 204. The devices that are connected hear new rules at once.
pub(super) async fn declare(
    State(process): State<Arc<Process>>,
    _: Authorized,
    JsonBody(devices): JsonBody<ProgramDevices>,
) -> Result<StatusCode, ApiError> {
    // The same declaration again, as of a program that connects again,
    // changes nothing: a device nobody uses stops when it would have.
    let rules = devices.storage.unwrap_or_default();
    let mut new_rules = false;
    process.devices.send_if_modified(|declared| {
        let changed = *declared != devices;
        new_rules = declared.storage.unwrap_or_default() != rules;
        *declared = devices;
        changed
    });
    if new_rules {
        // Every core hears them though the caller goes away meanwhile: the
        // same declaration again would tell none.
        let telling = tokio::spawn(async move {
            for core in process.cores.all_serving() {
                // A core that closed meanwhile reads them as it opens again.
                let _ = process
                    .api
                    .shards
                    .of(&core)
                    .call(move |core, _| async move { core.send_storage_rules(rules) })
                    .await;
            }
        });
        telling.await.map_err(|error| ApiError::internal(&error))?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// The devices of one core, as its program starts and stops them.
pub(crate) struct ProgramKeeper {
    user: UserId,
    core: Weak<Core>,
    cores: Arc<OpenCores>,
    declared: watch::Receiver<ProgramDevices>,
    /// How long a call waits for the program to open a lane.
    returning: Duration,
    devices: RefCell<HashMap<DeviceId, Rc<Kept>>>,
    /// Cancelled as the core closes, which starts and stops nothing more.
    closing: CancellationToken,
}

/// What the keeper has of one device.
#[derive(Default)]
struct Kept {
    /// Work holds it, and a stop reserves it.
    gate: ActivityGate,
    /// The end of the start under way, for the work that waits for it.
    starting: RefCell<Option<watch::Receiver<Option<Result<(), StartError>>>>>,
    /// Stops the device once nobody used it, while its runner is connected.
    watching: RefCell<Option<AbortOnDropHandle<()>>>,
}

impl ProgramKeeper {
    pub(super) fn new(
        user: UserId,
        core: Weak<Core>,
        cores: Arc<OpenCores>,
        declared: watch::Receiver<ProgramDevices>,
        returning: Duration,
    ) -> Self {
        Self {
            user,
            core,
            cores,
            declared,
            returning,
            devices: RefCell::default(),
            closing: CancellationToken::new(),
        }
    }

    /// The rules for Jush's files on the devices, as the program declared
    /// them.
    pub(super) fn storage_rules(&self) -> StorageRules {
        self.declared.borrow().storage.unwrap_or_default()
    }

    fn kept(&self, device: &DeviceId) -> Rc<Kept> {
        self.devices.borrow_mut().entry(device.clone()).or_default().clone()
    }

    fn core(&self) -> Result<Rc<Core>, StartError> {
        self.core.upgrade().ok_or_else(closing)
    }

    /// `device`'s runner connected: from now on it stops once nobody used it.
    pub(super) fn connected(&self, device: &DeviceId) {
        let Some(core) = self.core.upgrade() else {
            return;
        };
        let lanes = self.cores.device_lanes(&self.user);
        let watching = core.tasks().spawn_local(stop_when_unused(
            self.declared.clone(),
            Unused {
                core: self.core.clone(),
                lanes,
                kept: self.kept(device),
                device: device.clone(),
                returning: self.returning,
                closing: self.closing.clone(),
            },
        ));
        self.kept(device).watching.replace(Some(AbortOnDropHandle::new(watching)));
    }

    /// `device`'s runner went, and no other took its place.
    pub(super) fn left(&self, device: &DeviceId) {
        self.kept(device).watching.take();
    }

    /// Has the program start `device`, joining a start under way.
    async fn start(&self, device: &DeviceId, kept: &Rc<Kept>) -> Result<(), StartError> {
        let core = self.core()?;
        let under_way = kept.starting.borrow().clone();
        let mut started = match under_way {
            Some(started) => started,
            None => {
                let (sender, started) = watch::channel(None);
                kept.starting.replace(Some(started.clone()));
                let lanes = self.cores.device_lanes(&self.user);
                let (returning, closed) = (self.returning, self.closing.clone());
                let (device, kept, weak) = (device.clone(), kept.clone(), self.core.clone());
                core.tasks().spawn_local(async move {
                    let began = std::time::Instant::now();
                    let answer = tokio::select! {
                        answer = call(lanes, |call| DeviceCall::Start { call, device: device.clone() }, returning) => answer,
                        () = closed.cancelled() => return,
                    };
                    let ms = u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX);
                    let outcome = match answer {
                        Ok(()) => {
                            tracing::info!(event = "device_start.ended", device_id = %device, ms, "the program started a device");
                            Ok(())
                        }
                        Err(error) => {
                            tracing::warn!(event = "device_start.failed", device_id = %device, ms, ?error, "the program did not start a device");
                            let name = match weak.upgrade() {
                                Some(core) => core.device_name(&device).await,
                                None => device.to_string(),
                            };
                            Err(StartError {
                                code: ErrorCode::DeviceStartFailed,
                                status: 503,
                                message: match error {
                                    CallError::Unreachable => format!("{name} did not start: the program that starts it is not connected"),
                                    CallError::Failed(reason) => format!("{name} did not start: {reason}"),
                                },
                            })
                        }
                    };
                    kept.starting.take();
                    sender.send_replace(Some(outcome));
                });
                started
            }
        };
        match started.wait_for(Option::is_some).await {
            Ok(outcome) => outcome.clone().unwrap_or(Ok(())),
            // The task ended without an answer: the core closes.
            Err(_) => Err(closing()),
        }
    }
}

impl DeviceKeeper for ProgramKeeper {
    /// Every device of the program's cores is its own to start and to stop.
    fn keeps(&self, _: &DeviceId) -> bool {
        let declared = self.declared.borrow();
        declared.start || declared.stop_after.is_some()
    }

    fn hold<'a>(&'a self, device: &'a DeviceId, asks: Asks) -> LocalBoxFuture<'a, Result<Option<DeviceHold>, StartError>> {
        Box::pin(async move {
            let core = self.core()?;
            let kept = self.kept(device);
            // Waits out a stop under way.
            let held = kept.gate.enter(Purpose::Demand).await;
            if self.closing.is_cancelled() {
                return Err(closing());
            }
            let joins = asks == Asks::Conversation && kept.starting.borrow().is_some();
            if joins || (!core.devices().connected(device) && self.declared.borrow().start) {
                self.start(device, &kept).await?;
            }
            if !core.devices().connected(device) {
                return Ok(None);
            }
            Ok(Some(DeviceHold::new(device.clone(), admission(&kept), held)))
        })
    }

    fn operation_admission<'a>(&'a self, device: &'a DeviceId) -> LocalBoxFuture<'a, Result<Admission, StorageError>> {
        Box::pin(std::future::ready(Ok(admission(&self.kept(device)))))
    }

    fn stop(&self) {
        self.closing.cancel();
    }

    /// The program finishes what it is at by itself, and a runner it brings
    /// is taken once the core opens again.
    fn close(&self) -> LocalBoxFuture<'_, ()> {
        self.devices.borrow_mut().clear();
        Box::pin(std::future::ready(()))
    }
}

/// What each operation on a device takes: a lease of its gate, which a stop
/// under way refuses.
fn admission(kept: &Rc<Kept>) -> Admission {
    let kept = kept.clone();
    Admission::Leased(Rc::new(move || {
        kept.gate.try_enter(Purpose::Demand).ok_or_else(|| DeviceError::offline("the device is being stopped"))
    }))
}

/// Makes `call` on the core's lanes, which it has while it is open.
async fn call(lanes: Option<Arc<DeviceLanes>>, call: impl FnOnce(u64) -> DeviceCall, returning: Duration) -> Result<(), CallError> {
    match lanes {
        Some(lanes) => lanes.call(call, returning).await,
        None => Err(CallError::Unreachable),
    }
}

fn closing() -> StartError {
    StartError {
        code: ErrorCode::BackendClosing,
        status: 503,
        message: "the core is closing".into(),
    }
}

/// Stops the device of `unused` each time nobody used it for as long as the
/// program says now, and waits while it says nothing.
async fn stop_when_unused(mut declared: watch::Receiver<ProgramDevices>, unused: Unused) {
    loop {
        let window = declared.borrow_and_update().stop_after.map(Duration::from_millis);
        let watched = async {
            let (Some(window), Some(core)) = (window, unused.core.upgrade()) else {
                return std::future::pending().await;
            };
            let tasks = core.tasks().clone();
            drop(core);
            jush_core_idle_watch::watch(unused.clone(), window, POLL.min(window), tasks).await;
        };
        tokio::select! {
            // Stopped: its next runner is watched anew.
            () = watched => return,
            changed = declared.changed() => if changed.is_err() {
                return;
            },
            () = unused.closing.cancelled() => return,
        }
    }
}

/// When a device is unused: no work holds it, no command runs on it, and no
/// conversation that reaches it, or whose subagent works there, does anything.
#[derive(Clone)]
struct Unused {
    core: Weak<Core>,
    lanes: Option<Arc<DeviceLanes>>,
    kept: Rc<Kept>,
    device: DeviceId,
    returning: Duration,
    closing: CancellationToken,
}

impl IdlePolicy for Unused {
    async fn check(&self) -> Result<Activity, String> {
        let core = self.core.upgrade().ok_or("the core is gone")?;
        let mut activity = Activity::of(&self.kept.gate.state());
        activity.busy |= core.devices().link(&self.device).is_some_and(|link| link.running_jobs() > 0);
        let uses = core.store().device_uses(self.device.clone()).await.map_err(|error| error.to_string())?;
        let with_agents = core.conversations_with_agents_on(&self.device);
        let using = uses.iter().map(|used| &used.id).chain(&with_agents);
        Ok(using.fold(activity, |activity, id| activity.and(core.conversation_activity(id))))
    }

    async fn reserve(&self) -> Result<Option<Retirement>, String> {
        let Some(reserved) = self.kept.gate.try_reserve() else {
            return Ok(None);
        };
        let unused = self.clone();
        Ok(Some(Box::pin(async move {
            let _reserved = reserved;
            let device = &unused.device;
            let stopped = tokio::select! {
                stopped = call(unused.lanes.clone(), |call| DeviceCall::Stop { call, device: device.clone() }, unused.returning) => stopped,
                () = unused.closing.cancelled() => return Ok(()),
            };
            match stopped {
                Ok(()) => {
                    tracing::info!(event = "device_stop.ended", device_id = %device, "the program stopped a device nobody used");
                    // A machine that is paused keeps its connection open
                    // without answering on it.
                    if let Some(core) = unused.core.upgrade() {
                        core.devices().disconnect(device, STOPPED);
                    }
                    Ok(())
                }
                Err(CallError::Unreachable) => Err("the program is not connected".to_owned()),
                Err(CallError::Failed(reason)) => Err(reason),
            }
        })))
    }

    async fn changed(&self) {
        let mut gate = self.kept.gate.subscribe();
        // The keeper holds the gate's sender while its watch runs.
        let _ = gate.changed().await;
    }
}
