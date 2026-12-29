//! The conversation's device access: the one way to a conversation's primary
//! device, another it reached, or a device one of its live subagents works on
//! (`crates/agent-server/src/node/mod.rs`).
//!
//! Each conversation has one slot in its user's core, with its file gate, its
//! open transfers and the gate its open user streams hold.
//!
//! An operation passes through these checks:
//!
//! - It takes the conversation's file gate, so it excludes a release or a
//!   target switch.
//! - The target is resolved, and a device that is not bound is refused. A
//!   released conversation holds its devices again.
//! - In the grace after the backend starts, a device its last shutdown
//!   disconnected is waited for. A restart is not a device going away: its
//!   runners connect again by themselves within seconds.
//! - After the grace, an agent's job on its own device, the primary one or a
//!   subagent's, waits for its device's runner however long it takes, when
//!   nobody starts the device. Another device it reached without a live
//!   runner is refused with its offline error.
//! - A device that whoever runs the core starts and stops is held, which
//!   starts it when no runner serves it (`crates/core-device-access/src/keeper.rs`).
//!
//! The file gate is let go while any of these waits. Then the operation runs
//! once.
//!
//! Admission is a loop, because the two things it waits for, the conversation's
//! file gate and the hold of a device, are also what a transition takes, a
//! reset of a kept device among them:
//!
//! ```text
//! 1. Take the conversation's file gate.        Waits while a transition
//!                                              holds it.
//! 2. Resolve the target; check the binding     Refused: a device that is
//!    and the owner.                            not bound.
//! 3. A kept device this attempt does not hold yet: release the file
//!    gate, ask its keeper for a hold (starts a stopped device, joins
//!    a start, waits for a reset under way), and go back to 1.
//! 4. Run the operation, once.
//! 5. Release the file gate and the hold.
//! ```
//!
//! The file gate is released before waiting for a device because a reset takes
//! the file gates of the conversations it holds: a caller that kept its own
//! while it waited would wait for the reset forever.
//!
//! For the same reason nothing enters a conversation's file gate while it holds
//! a lease of it. The gate is first-in, first-out, so a reservation queued
//! between the two entries would wait for the first lease while the second
//! waits behind the reservation. A conversation lane's frame is therefore
//! handled under one lease, and a frame with uploads is admitted once on the
//! primary device through this entry, its uploads written through that admission.
//!
//! Going back to step 1 repeats every check, since while the attempt waited the
//! conversation may have been released, switched or have left the device.
//! Only an attempt that has not dispatched its operation waits and starts over.
//! A dispatched operation runs once and is never retried: if a reset or the
//! loss of its device cuts it off, it fails with that cause.
//!
//! An agent's command on its own device without a live runner waits for it as
//! for a held conversation, so the agent sees a command that is slow, never one
//! that failed for the device's absence. The user's Stop ends every waiting
//! command, which never runs, since a user who stops expects nothing to start
//! later.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::rc::Rc;
use std::time::Duration;

use jush_core_blobs::ObjectError;
use crate::keeper::{Asks, DeviceHold, StartError};
use jush_core_store::StorageError;
use jush_core_store::conversation_index::{ConversationRecord, ExecutionTarget, RecordChange};
use jush_core_store::devices::DeviceRecord;
use jush_agent_tools::duration;
use jush_runner_client::{Admission, Link, RemoteDevice, WeakLink, Withdrawal};
use jush_core_devices::file_gate::{FileGate, FileLease};
use jush_device_interface::{Device as _, DeviceError, DeviceErrorKind, DeviceFs};
use jush_runner_protocol::files::FsFailure;
use jush_shared_gates::{ActivityGate, GateLease, Purpose, SerialGate};
use jush_shared_types::NodeId;
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use futures_util::future::join_all;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::DeviceCore;
use crate::transfer::{OpenTransfer, TransferSet, TransfersClosed};

/// A slot has one file gate for as long as anyone can use it, keyed by
/// the ID as the conversation's record spells it. Recent demand outlives
/// its lease: the device idle clocks can still need its end time.
pub struct Conversations {
    slots: RefCell<HashMap<ConversationId, Rc<ConversationSlot>>>,
    idle_window: Duration,
    /// The core stops taking work before the sessions save for the last time.
    pub(crate) checkpoints_finished: CancellationToken,
}

/// One conversation's part of its user's core.
pub struct ConversationSlot {
    /// Every operation on the conversation's devices holds a lease of it, and a
    /// transition reserves it. Only device access takes its leases, the ones a
    /// conversation's device is made against (`Devices::conversation_device`).
    /// Other work holds the conversation through `file_gate`.
    files: FileGate,
    /// Every open user stream holds a demand lease of it: someone watches the
    /// conversation's device, which is activity
    /// (`crates/core/src/lifecycle/mod.rs`). Nothing reserves it,
    /// since a transition ends the streams instead of waiting for them.
    pub streams: ActivityGate,
    /// The open file transfers and user streams.
    pub transfers: Rc<TransferSet>,
    /// Orders the changes of the conversation's model settings, one at a
    /// time; an open of its tree takes the same turn, so it opens with the
    /// selection the record holds.
    pub settings: SerialGate,
    /// A reconnect must not discard an index entry between the two
    /// writes that register a job. No device or command wait holds this.
    pub(crate) registering: SerialGate,
    /// One cleanup per job, even if another hello lists it. Checkpoints
    /// wake these waiters; the database, not the notification, decides.
    pub(crate) retiring: RefCell<HashSet<String>>,
    pub(crate) checkpoint: Notify,
    /// Its running shell jobs, each with its device, the admission it holds
    /// when it holds one, and the request that stops it when the conversation
    /// leaves that device.
    jobs: RefCell<Vec<Rc<JobAdmission>>>,
    /// Told whenever a job lets go of its admission.
    jobs_ended: Notify,
    /// The agent's jobs whose start waits for the conversation's primary
    /// device to come back (§ device operations).
    waiting: RefCell<Vec<Rc<WaitingJob>>>,
    /// Directory checks can be repeated after the slot is reclaimed.
    checked: RefCell<Vec<(DeviceId, String, WeakLink)>>,
}

/// A job whose start waits for its offline primary device, `device`, and
/// why it will never start, once a move of the conversation decided that
/// (§ Switch the primary target).
struct WaitingJob {
    device: DeviceId,
    /// Whether the job's agent works where the conversation does.
    follows: bool,
    failed: RefCell<Option<String>>,
    /// Cancelled once `failed` is set.
    ended: CancellationToken,
}

/// A job's registration as waiting for its device, until it drops.
struct HeldWait {
    slot: Rc<ConversationSlot>,
    entry: Rc<WaitingJob>,
}

impl HeldWait {
    /// Why the job will never start, once a move decided it.
    fn failed(&self) -> Option<String> {
        self.entry.failed.borrow().clone()
    }

    /// Resolves with why the job will never start, once a move decides it.
    async fn until_failed(&self) -> String {
        self.entry.ended.cancelled().await;
        self.failed().unwrap_or_default()
    }
}

impl Drop for HeldWait {
    fn drop(&mut self) {
        self.slot
            .waiting
            .borrow_mut()
            .retain(|entry| !Rc::ptr_eq(entry, &self.entry));
    }
}

/// Whose a job is, which decides what a move and a leave do to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobAgent {
    /// The root's or a side question's, which work where the conversation
    /// does, or a `jush device shell`'s.
    Following,
    /// The subagent `node`'s: a move leaves it where it runs, and a leave
    /// stops it unless the subagent works on that device then. Whether a
    /// call named the device decides nothing: the subagent's calls that name
    /// a device and those on its own device share one environment there,
    /// and it may move to a device it named.
    Subagent(NodeId),
}

impl JobAgent {
    /// Whether the job's agent works where the conversation does.
    pub fn follows(&self) -> bool {
        matches!(self, Self::Following)
    }
}

/// A running job, held until the job ends: its admission, unless a move
/// away from the job's offline device leaves the job to that device's runner
/// without it, or the job holds none of its own, and the request that ends it
/// when the conversation leaves its device (`crates/core-device-access/src/transition.rs`).
struct JobAdmission {
    device: DeviceId,
    agent: JobAgent,
    /// Whether the job runs without an admission of its own: it runs inside
    /// one that its caller holds, or was taken up after a restart. Such a
    /// job counts as running until it lets go.
    unadmitted: bool,
    admitted: RefCell<Option<Admitted>>,
    withdrawal: Rc<Withdrawal>,
}

/// Which jobs on an offline device let go of their admissions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Leaving {
    /// Those of the agents that work where the conversation does, as a move
    /// away from the device leaves them.
    Following,
    /// Every job, as a deletion leaves them.
    Every,
}

/// A job's hold of its admission, registered with its conversation's slot
/// until it drops.
pub(crate) struct HeldJob {
    slot: Rc<ConversationSlot>,
    entry: Rc<JobAdmission>,
}

impl Drop for HeldJob {
    fn drop(&mut self) {
        self.slot
            .jobs
            .borrow_mut()
            .retain(|entry| !Rc::ptr_eq(entry, &self.entry));
        self.slot.jobs_ended.notify_waiters();
    }
}

impl ConversationSlot {
    /// Jobs, waiters, and checkpoint retries hold the slot. A permit or a
    /// transfer can outlive that reference and must not get a second gate.
    fn in_use(self: &Rc<Self>, idle_window: Duration) -> bool {
        let needed = |gate: &ActivityGate| gate.is_shared()
            || gate.state().last_demand_end.is_some_and(|end| end.elapsed() < idle_window);
        Rc::strong_count(self) > 1 || Rc::strong_count(&self.transfers) > 1
            || needed(self.file_gate()) || needed(&self.streams)
            || self.settings.is_shared() || self.registering.is_shared()
    }

    /// Holds the job on `device` while it runs, with its `admitted` when it
    /// holds one: a job that runs inside an admission of its own holds none.
    /// A leave of `device` makes `withdrawal`'s request, as
    /// [`Self::withdraw_jobs_on`] says.
    pub(crate) fn hold_job(
        self: &Rc<Self>,
        device: DeviceId,
        agent: JobAgent,
        admitted: Option<Admitted>,
        withdrawal: Rc<Withdrawal>,
    ) -> HeldJob {
        let entry = Rc::new(JobAdmission {
            device,
            agent,
            unadmitted: admitted.is_none(),
            admitted: RefCell::new(admitted),
            withdrawal,
        });
        self.jobs.borrow_mut().push(entry.clone());
        HeldJob {
            slot: self.clone(),
            entry,
        }
    }

    /// Lets go of the admissions of the jobs running on `device`, an offline
    /// device: the jobs run on there, left to its runner, and no longer hold the
    /// conversation's file gate. A move that leaves the device lets go of
    /// the jobs of the agents that work where the conversation does, and a
    /// subagent's job holds its admission, as the subagent stays; a deletion
    /// lets go of every job, `Leaving::Every`.
    pub fn leave_jobs_on(&self, device: &DeviceId, leaving: Leaving) {
        let left: Vec<Admitted> = self
            .jobs
            .borrow()
            .iter()
            .filter(|entry| entry.device == *device && (entry.agent.follows() || leaving == Leaving::Every))
            .filter_map(|entry| entry.admitted.take())
            .collect();
        drop(left);
        self.jobs_ended.notify_waiters();
    }

    /// Resolves once no job of the conversation runs on `device`, one whose
    /// admission a move left to its offline device's runner excepted: at once
    /// when none runs there.
    pub async fn jobs_ended_on(&self, device: &DeviceId) {
        loop {
            // Made before the check, so an end after it is not missed.
            let ended = self.jobs_ended.notified();
            if !self.jobs_run_on(device) {
                return;
            }
            ended.await;
        }
    }

    /// Whether a job of the conversation runs on `device`, as
    /// [`Self::jobs_ended_on`] waits for.
    pub fn jobs_run_on(&self, device: &DeviceId) -> bool {
        self.jobs
            .borrow()
            .iter()
            .any(|entry| entry.device == *device && (entry.unadmitted || entry.admitted.borrow().is_some()))
    }

    /// Asks every job of the conversation on `device`, a device it left, to
    /// stop for `reason`, except the jobs of a subagent that `works_there`
    /// says still works there; waits for none.
    pub fn withdraw_jobs_on(&self, device: &DeviceId, reason: &str, works_there: impl Fn(&NodeId) -> bool) {
        for entry in self.jobs.borrow().iter().filter(|entry| entry.device == *device) {
            if let JobAgent::Subagent(node) = &entry.agent
                && works_there(node)
            {
                continue;
            }
            entry.withdrawal.withdraw(reason);
        }
    }

    /// Registers a job as waiting for `device`, the offline device of its
    /// agent's device; `follows` says whether the agent works where the
    /// conversation does.
    fn wait_for_device(self: &Rc<Self>, device: DeviceId, follows: bool) -> HeldWait {
        let entry = Rc::new(WaitingJob {
            device,
            follows,
            failed: RefCell::new(None),
            ended: CancellationToken::new(),
        });
        self.waiting.borrow_mut().push(entry.clone());
        HeldWait {
            slot: self.clone(),
            entry,
        }
    }

    /// Fails the jobs that wait for `device`, which a move left, of the
    /// agents that work where the conversation does: none of them was sent,
    /// and each ends with `reason`. A subagent's job waits on.
    pub fn fail_waiting_for(&self, device: &DeviceId, reason: &str) {
        for entry in self.waiting.borrow().iter().filter(|entry| entry.device == *device && entry.follows) {
            entry.failed.replace(Some(reason.to_owned()));
            entry.ended.cancel();
        }
    }

    /// Whether `root` on `device` was created and named over `link`.
    fn directory_checked(&self, device: &DeviceId, root: &str, link: &Link) -> bool {
        self.checked
            .borrow()
            .iter()
            .any(|(checked, path, over)| checked == device && path == root && over.is(link))
    }

    /// Notes that `link` created and named each of `roots` on `device`, and
    /// forgets what an earlier connection of the device did.
    fn remember_directory(&self, device: &DeviceId, roots: [&str; 2], link: &Link) {
        let mut checked = self.checked.borrow_mut();
        checked.retain(|(other, _, over)| other != device || over.is(link));
        for root in roots {
            checked.push((device.clone(), root.to_owned(), link.downgrade()));
        }
    }

    /// The conversation's file gate, which a transition reserves, an idle
    /// watch reads, and work that holds the conversation without reaching
    /// its device, such as a frame of its socket, enters. A lease of it names
    /// no conversation, so it makes no device.
    pub fn file_gate(&self) -> &ActivityGate {
        self.files.gate()
    }
}

impl Conversations {
    pub fn new(idle_window: Duration) -> Self {
        Self {
            slots: RefCell::default(),
            idle_window,
            checkpoints_finished: CancellationToken::new(),
        }
    }

    /// No more saves can accept a command's result. Check once more and
    /// leave anything still pending for the next backend.
    pub fn finish_checkpoints(&self) {
        self.checkpoints_finished.cancel();
    }

    /// A node saved, closed, or went away. A saved command's watch may
    /// no longer need its recovery index.
    pub fn checkpoint_changed(&self, id: &ConversationId) {
        if let Some(slot) = self.existing(id) {
            slot.checkpoint.notify_waiters();
        }
    }

    pub fn slot_count(&self) -> usize {
        self.slots.borrow().len()
    }

    /// An activity check shouldn't allocate a slot for a cold conversation.
    pub fn existing(&self, id: &ConversationId) -> Option<Rc<ConversationSlot>> {
        self.slots.borrow().get(id).cloned()
    }

    pub fn slot(&self, id: &ConversationId) -> Rc<ConversationSlot> {
        let mut slots = self.slots.borrow_mut();
        if let Some(slot) = slots.get(id) { return slot.clone() }
        if slots.len() == slots.capacity() {
            slots.retain(|_, slot| slot.in_use(self.idle_window));
            // Leave room proportional to the live set. Reclaiming a single
            // slot must not make each new conversation scan all the others.
            let live = slots.len();
            slots.reserve(live);
        }
        let slot = Rc::new(ConversationSlot {
            files: FileGate::new(id.clone()),
            streams: ActivityGate::new(),
            transfers: TransferSet::new(),
            settings: SerialGate::new(),
            registering: SerialGate::new(),
            retiring: RefCell::default(),
            checkpoint: Notify::new(),
            jobs: RefCell::default(),
            jobs_ended: Notify::new(),
            waiting: RefCell::default(),
            checked: RefCell::default(),
        });
        slots.insert(id.clone(), slot.clone());
        slot
    }

    /// Ends every conversation's open transfers and user streams, for the
    /// core's close; they stay closed while the answer is held.
    pub async fn end_transfers(&self) -> Vec<TransfersClosed> {
        let slots: Vec<Rc<ConversationSlot>> = self.slots.borrow().values().cloned().collect();
        join_all(slots.iter().map(|slot| slot.transfers.close())).await
    }
}

/// Why the conversation's device access admitted no operation, or why the device
/// failed one.
#[derive(Debug, thiserror::Error)]
pub enum DeviceAccessError {
    /// The user has no conversation of the id.
    #[error("No such conversation")]
    Missing,
    #[error(transparent)]
    Refused(#[from] Refusal),
    /// The device could not be started.
    #[error(transparent)]
    Start(#[from] StartError),
    /// The requester left while the admission waited.
    #[error("the request went away")]
    Cancelled,
    /// The device failed an operation.
    #[error(transparent)]
    Device(#[from] DeviceError),
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error(transparent)]
    Objects(#[from] ObjectError),
    /// A put of a fitted upload image through the agent's view of the blob
    /// namespace failed.
    #[error(transparent)]
    Store(#[from] jush_agent_store::StoreError),
}

impl DeviceAccessError {
    /// The code and HTTP status the error answers with.
    pub fn code(&self) -> (ErrorCode, u16) {
        match self {
            Self::Missing => (ErrorCode::ConversationNotFound, 404),
            Self::Refused(Refusal::NotReached) => (ErrorCode::DeviceNotAttached, 404),
            Self::Refused(Refusal::Busy) => (ErrorCode::ConversationBusy, 409),
            Self::Refused(Refusal::Stopped) => (ErrorCode::DeviceStopped, 409),
            Self::Refused(Refusal::DeviceGone) => (ErrorCode::DeviceNotFound, 404),
            Self::Refused(Refusal::HomeUnknown) => (ErrorCode::DeviceHomeUnknown, 409),
            Self::Start(error) => (error.code, error.status),
            Self::Device(error) => device_error_code(error),
            Self::Cancelled | Self::Storage(_) | Self::Objects(_) | Self::Store(_) => {
                (ErrorCode::InternalError, 500)
            }
        }
    }
}

/// The code and HTTP status of a device's failure of a file operation:
/// nothing at the path answers 404, no permission 403, a listing over the
/// runner's message limit 413.
pub fn device_error_code(error: &DeviceError) -> (ErrorCode, u16) {
    match &error.kind {
        DeviceErrorKind::Offline => (ErrorCode::DeviceOffline, 409),
        DeviceErrorKind::Unavailable => (ErrorCode::CloudUnavailable, 503),
        DeviceErrorKind::TooLarge => (ErrorCode::DirectoryTooLarge, 413),
        DeviceErrorKind::Failed { code } => match FsFailure::of(code.as_deref()) {
            FsFailure::NotFound => (ErrorCode::FsError, 404),
            FsFailure::Forbidden => (ErrorCode::FsError, 403),
            FsFailure::Failed => (ErrorCode::DeviceOperationFailed, 500),
        },
        DeviceErrorKind::Protocol | DeviceErrorKind::Interrupted => {
            (ErrorCode::DeviceOperationFailed, 500)
        }
    }
}

/// What the conversation's state refuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    /// The conversation neither runs on the device nor reached it.
    #[error("No such device in this conversation")]
    NotReached,
    /// A transition is ending the conversation's transfers and streams.
    #[error("The conversation is changing; its file transfers and streams are closed")]
    Busy,
    /// The device is stopped, and the operation does not start it.
    #[error("The device is stopped")]
    Stopped,
    /// The conversation's target names a device the user no longer has,
    /// such as a revoked one.
    #[error("The conversation's device no longer exists")]
    DeviceGone,
    /// A path from `~` on a device whose runner never reported its home.
    #[error("The device has not said where its home is")]
    HomeUnknown,
}

/// A conversation's device as an admitted operation reaches it.
#[derive(Clone)]
pub struct ConversationDevice {
    pub device: RemoteDevice,
    /// Where the conversation's work starts on this device.
    pub root: String,
    /// The home directory the device's runner reported when it last
    /// connected.
    pub home: Option<String>,
}

impl ConversationDevice {
    /// `path` as a request names it on this device: from `~`, under the home
    /// its runner reported, while it reported one; any other as it is.
    pub fn path(&self, path: &str) -> String {
        match &self.home {
            Some(home) => self.device.identity().paths.from_home(home, path),
            None => path.to_owned(),
        }
    }

    /// `path`, absolute or from `~`, as an absolute path on this device; a
    /// path from `~` while its runner reported no home is refused.
    pub fn rooted(&self, path: &str) -> Result<String, Refusal> {
        let path = self.path(path);
        if self.device.identity().paths.is_absolute(&path) {
            Ok(path)
        } else {
            Err(Refusal::HomeUnknown)
        }
    }
}

/// An admitted operation's hold. The fields drop in order: the device, the
/// file lease, then the hold of the device.
pub struct Admitted {
    pub device: ConversationDevice,
    /// The device and the conversation's directory there, when a read makes
    /// it once it let go of the file gate.
    unmade: Option<(DeviceId, String)>,
    _files: FileLease,
    _held: Option<DeviceHold>,
}

/// What an admission that never wakes the device is to the conversation's
/// activity (`crates/core/src/lifecycle/mod.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Attention {
    /// An open user stream: someone watches the device, and the conversation
    /// is active until the stream ends.
    Watches,
    /// An operation of the user's on what runs there, such as closing a
    /// conversation browser tab: activity that ends at once.
    Operates,
    /// A look at what runs there, such as listing the conversation
    /// browser's tabs: no activity.
    Looks,
}

/// A user stream's hold on the conversation's primary device: registered with
/// the conversation's open transfers, it holds no file gate, and a stream
/// holds its lease of the conversation's stream gate.
pub(crate) struct StreamAccess {
    /// The conversation's id as its record spells it.
    pub conversation: ConversationId,
    pub admitted: ConversationDevice,
    pub device: DeviceId,
    /// Whether it is the conversation's primary device, whose `root` is the
    /// conversation's working tree.
    pub primary: bool,
    pub open: OpenTransfer,
    /// A stream's lease of the conversation's stream gate; none for a call.
    pub watching: Option<GateLease>,
}

/// What ends an admission's waits: the requester leaving, and, for a file
/// transfer, a transition that ends the conversation's transfers. An agent's
/// job also says how it waits for an offline primary device, `device`.
#[derive(Clone, Copy)]
pub struct Waits<'a> {
    pub cancel: &'a CancellationToken,
    pub ended: Option<&'a CancellationToken>,
    pub device: Option<DeviceWait<'a>>,
    /// Whether the admission may make the conversation's directory on its
    /// device, as its first use does (`first_use`). A turn's work, a transfer
    /// and a `jush device` command do; a request the user makes to read does
    /// not, and finds a directory that is not there missing, except one that
    /// is its device's keeper's to make.
    pub creates: bool,
    /// Whether it is for a subagent's own device
    /// (`crates/agent-server/src/node/mod.rs`): its shells start where the
    /// device's do, whatever the device is to the conversation, so the device
    /// is the same one however the conversation moves, and its jobs wait for
    /// the device as the primary device's do.
    pub agent: bool,
    /// Whether the subagent may have ended, so the conversation may reach
    /// its device no more: a change watch of its schedule runs where it last
    /// worked, on any device the user owns. An agent's job reaches only the
    /// devices the conversation reaches, which its own live device is.
    pub unreached: bool,
}

/// How an agent's job waits while the conversation's primary device has
/// no live runner and nobody starts it (§ device operations): what shows the
/// job waiting for the device it names, or no longer waiting with `None`.
#[derive(Clone, Copy)]
pub struct DeviceWait<'a> {
    pub shown: &'a dyn Fn(Option<String>),
    /// Whether the job's agent works where the conversation does, the root
    /// or a side question: a move away from the device fails its wait, and
    /// a subagent's waits on.
    pub follows: bool,
}

impl<'a> Waits<'a> {
    pub fn request(cancel: &'a CancellationToken) -> Self {
        Self {
            cancel,
            ended: None,
            device: None,
            creates: true,
            agent: false,
            unreached: false,
        }
    }

    /// The waits of an agent's job, which waits for its offline device as
    /// `device` says; a subagent's job is on its own device.
    pub fn job(cancel: &'a CancellationToken, device: DeviceWait<'a>) -> Self {
        Self {
            cancel,
            ended: None,
            device: Some(device),
            creates: true,
            agent: !device.follows,
            unreached: false,
        }
    }

    /// These waits, for a subagent's own device.
    pub fn for_agent(self) -> Self {
        Self { agent: true, ..self }
    }

    /// These waits, for the device of a subagent that may have ended.
    pub fn for_ended_agent(self) -> Self {
        Self {
            agent: true,
            unreached: true,
            ..self
        }
    }

    /// The waits of a file transfer or a user stream, which also end when a
    /// transition ends the conversation's transfers, `ended`.
    pub fn until_ended(cancel: &'a CancellationToken, ended: &'a CancellationToken) -> Self {
        Self {
            cancel,
            ended: Some(ended),
            device: None,
            creates: true,
            agent: false,
            unreached: false,
        }
    }

    /// These waits, for an admission that makes no directory: a read the
    /// user asks for.
    pub fn reading(self) -> Self {
        Self { creates: false, ..self }
    }

    /// `work`'s outcome, unless the requester leaves or a transition ends
    /// the transfer first; dropping `work` must be safe.
    pub async fn wait<T>(self, work: impl Future<Output = T>) -> Result<T, DeviceAccessError> {
        let ended = async {
            match self.ended {
                Some(ended) => ended.cancelled().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => Err(DeviceAccessError::Cancelled),
            () = ended => Err(Refusal::Busy.into()),
            value = work => Ok(value),
        }
    }
}

/// The device an operation reaches, before it is held.
struct Selected {
    device: DeviceRecord,
    root: String,
    /// The directory as the conversation's target keeps it, which its device
    /// creates and names on its first use over a connection
    /// (`first_use`); none for a device's home, a directory on another device,
    /// a stream and a read the user asks for, which create nothing.
    typed: Option<String>,
    /// Whether it is the conversation's primary device. An agent's job waits for
    /// it while its runner is away. Its other operations are admitted, as a
    /// command taken up again is, and the device answers them offline.
    /// Another device the conversation reached is refused.
    primary: bool,
}

/// A device the conversation reaches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReachableDevice {
    pub name: String,
    pub device: DeviceId,
    /// Where a shell there starts.
    pub path: String,
    pub role: DeviceRole,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceRole {
    Primary,
    /// A device the conversation left something on beside its primary one.
    Reached,
    /// A device a live subagent of the conversation works on, which a move of
    /// the conversation left it on (`crates/agent-server/src/node/mod.rs`):
    /// its jobs wait for its device as the primary device's do.
    Agent,
}

impl dyn DeviceCore + '_ {
    /// The user's conversation of `id`, in whichever case it is spelled; a
    /// conversation of another user answers as a missing one. Every core
    /// entry that names a conversation starts here, which makes it the one
    /// check that a request reaches its owner's conversation.
    pub async fn owned_conversation(
        &self,
        id: &ConversationId,
    ) -> Result<ConversationRecord, DeviceAccessError> {
        self.store().conversation(id.clone()).await?.ok_or(DeviceAccessError::Missing)
    }

    /// Runs `operation` once on the conversation's device: its primary device, or
    /// the bound device `device` names. The operation holds the
    /// conversation's file gate, and a kept device, until it returns.
    /// An admission that waits ends when `cancel` does.
    pub async fn with_device<T>(
        &self,
        id: &ConversationId,
        device: Option<&DeviceId>,
        cancel: &CancellationToken,
        operation: impl AsyncFnOnce(&ConversationDevice) -> T,
    ) -> Result<T, DeviceAccessError> {
        let admitted = self.admit_device(id, device, Waits::request(cancel)).await?;
        let output = operation(&admitted.device).await;
        drop(admitted);
        Ok(output)
    }

    /// [`Self::with_device`] on the device `device` that the conversation's
    /// subagent works on, or last worked on once it has ended, which the
    /// conversation may reach no more: a change watch of the subagent's
    /// schedule runs there.
    pub async fn with_agent_device<T>(
        &self,
        id: &ConversationId,
        device: &DeviceId,
        cancel: &CancellationToken,
        operation: impl AsyncFnOnce(&ConversationDevice) -> T,
    ) -> Result<T, DeviceAccessError> {
        let admitted = self.admit_device(id, Some(device), Waits::request(cancel).for_ended_agent()).await?;
        let output = operation(&admitted.device).await;
        drop(admitted);
        Ok(output)
    }

    /// [`Self::with_device`] for a request the user makes of a device that is not
    /// a read of its files, such as starting a plugin's resident: it makes no
    /// directory.
    pub async fn with_reading_device<T>(
        &self,
        id: &ConversationId,
        device: Option<&DeviceId>,
        cancel: &CancellationToken,
        operation: impl AsyncFnOnce(&ConversationDevice) -> T,
    ) -> Result<T, DeviceAccessError> {
        let admitted = self.admit_device(id, device, Waits::request(cancel).reading()).await?;
        let output = operation(&admitted.device).await;
        drop(admitted);
        Ok(output)
    }

    /// Runs `operation` once on the conversation's device as a request the user
    /// makes of it, such as a read of its files in the Files window: the
    /// conversation's file gate resolves the device and its directory and is let
    /// go before `operation` calls the device, so what the device is slow to answer
    /// holds nothing a transition, a message or a deletion waits behind. A
    /// kept device stays held until the operation returns.
    pub async fn with_unheld_device<T>(
        &self,
        id: &ConversationId,
        device: Option<&DeviceId>,
        cancel: &CancellationToken,
        operation: impl AsyncFnOnce(&ConversationDevice) -> T,
    ) -> Result<T, DeviceAccessError> {
        let Admitted { device: admitted, unmade, _files, _held } =
            self.admit_device(id, device, Waits::request(cancel).reading()).await?;
        drop(_files);
        if let Some((device, root)) = unmade {
            self.make_directory(id, &device, &root, &admitted).await;
        }
        let output = operation(&admitted).await;
        drop(admitted);
        drop(_held);
        Ok(output)
    }

    /// Admits an operation on the conversation's device (§ device operations):
    /// each attempt takes the file gate and checks the conversation again,
    /// since while it waited the conversation may have been released or
    /// switched, or have left its device.
    pub async fn admit_device(
        &self,
        id: &ConversationId,
        device: Option<&DeviceId>,
        waits: Waits<'_>,
    ) -> Result<Admitted, DeviceAccessError> {
        let record = self.owned_conversation(id).await?;
        let slot = self.conversations().slot(&record.id);
        let mut held: Option<DeviceHold> = None;
        let mut waited_for_return = false;
        // The device its keeper was asked for and did not start.
        let mut unstarted: Option<DeviceId> = None;
        // Registered while an agent's job waits for its device, and kept
        // until the admission ends, so that a move decided while the job
        // came back to the file gate still fails it.
        let mut waiting: Option<HeldWait> = None;
        loop {
            let files = waits.wait(slot.files.enter(Purpose::Demand)).await?;
            if let Some(reason) = waiting.as_ref().and_then(HeldWait::failed) {
                return Err(DeviceError::new(DeviceErrorKind::Unavailable, reason).into());
            }
            let mut selected = self.select_device(&record.id, device, waits.agent, waits.unreached).await?;
            let id = selected.device.id.clone();
            let keeper = self.keeper().filter(|keeper| keeper.keeps(&id));
            // A read makes a directory that is its keeper's to make, once the
            // gate is let go (`with_unheld_device`).
            let unmade = (!waits.creates && selected.typed.is_some())
                .then_some(keeper.as_ref())
                .flatten()
                .is_some_and(|keeper| keeper.makes_directory(&id, &selected.root))
                .then(|| (id.clone(), selected.root.clone()));
            if !waits.creates {
                selected.typed = None;
            }
            if !waited_for_return && let Some(rest) = self.returning(&id) {
                // As for a hold below, the wait holds no file lease.
                drop(files);
                waited_for_return = true;
                waits.wait(self.devices().returned(&id, rest)).await?;
                // A runner not back when the wait ends is away: the operation
                // that waited for it fails, rather than waiting on, unless the
                // device's keeper starts it.
                if keeper.is_none() && !self.devices().connected(&id) {
                    return Err(self.offline(&selected.device).into());
                }
                continue;
            }
            let connected = self.devices().connected(&id);
            match &keeper {
                None => held = None,
                Some(_) if held.as_ref().is_some_and(|held| held.device == id) => {}
                Some(_) if !connected && unstarted.as_ref() == Some(&id) => {}
                Some(keeper) => {
                    // Waiting for a hold holds no file lease: a reset takes
                    // the file gates of the conversations it holds, and would
                    // wait for this one forever.
                    drop(files);
                    drop(held.take());
                    held = waits.wait(keeper.hold(&id, Asks::Conversation)).await??;
                    unstarted = held.is_none().then_some(id);
                    continue;
                }
            }
            let away = held.is_none() && !connected;
            // An agent's job waits for its primary device however long it
            // takes, holding no file lease, so a move can fail it. Another
            // device without a live runner is refused with its offline error.
            // Any other operation on the primary device is admitted, and its device
            // answers it offline at once (§ device operations).
            if away && selected.primary && let Some(wait) = waits.device {
                drop(files);
                let held = waiting.get_or_insert_with(|| slot.wait_for_device(id.clone(), wait.follows));
                (wait.shown)(Some(selected.device.name.clone()));
                let woke = waits
                    .wait(async {
                        tokio::select! {
                            () = self.devices().until_online(&id) => None,
                            reason = held.until_failed() => Some(reason),
                        }
                    })
                    .await;
                (wait.shown)(None);
                if let Some(reason) = woke? {
                    return Err(DeviceError::new(DeviceErrorKind::Unavailable, reason).into());
                }
                continue;
            }
            if away && !selected.primary {
                return Err(self.offline(&selected.device).into());
            }
            let admitted = self.open_device(&files, &selected, held.as_ref()).await?;
            self.track_idle(&record.id);
            return Ok(Admitted {
                device: admitted,
                unmade,
                _files: files,
                _held: held,
            });
        }
    }

    /// Admits a user stream, or a one-shot user call that must not wake the
    /// device (§ device operations), on the conversation's primary device or the
    /// bound device `device` names.
    ///
    /// It works like any operation, with these differences:
    ///
    /// - A stopped device is refused instead of started.
    /// - The admitted stream lets go of the file gate.
    /// - It stays registered with the conversation's transfers, so a transition
    ///   ends it.
    ///
    /// `attention` says what it is to the conversation's activity. A look holds
    /// the file gate without demand while it is admitted. A stream takes its
    /// lease of the stream gate before it lets go of the file gate, so an idle
    /// watch that reserved the file gate sees every stream admitted before it.
    pub(crate) async fn admit_stream(
        &self,
        id: &ConversationId,
        device: Option<&DeviceId>,
        attention: Attention,
        cancel: &CancellationToken,
    ) -> Result<StreamAccess, DeviceAccessError> {
        let record = self.owned_conversation(id).await?;
        let slot = self.conversations().slot(&record.id);
        // As for a file transfer: no await between the check and the
        // registration.
        let open = slot.transfers.open().map_err(|_| Refusal::Busy)?;
        let waits = Waits::until_ended(cancel, &open.ended);
        let purpose = match attention {
            Attention::Watches | Attention::Operates => Purpose::Demand,
            Attention::Looks => Purpose::Maintenance,
        };
        let mut waited_for_return = false;
        let (files, mut selected) = loop {
            let files = waits.wait(slot.files.enter(purpose)).await?;
            let selected = self.select_device(&record.id, device, false, false).await?;
            match self.returning(&selected.device.id) {
                Some(rest) if !waited_for_return => {
                    drop(files);
                    waited_for_return = true;
                    waits.wait(self.devices().returned(&selected.device.id, rest)).await?;
                }
                _ => break (files, selected),
            }
        };
        if !self.devices().connected(&selected.device.id) {
            return Err(self.away(&selected.device));
        }
        // A leave of its device ends it.
        open.bind(&selected.device.id).map_err(|_| Refusal::Busy)?;
        // A stream shows what the conversation's work left: it makes no
        // directory.
        selected.typed = None;
        let admitted = self.open_device(&files, &selected, None).await?;
        self.track_idle(&record.id);
        let watching = match attention {
            Attention::Watches => Some(slot.streams.enter(Purpose::Demand).await),
            Attention::Operates | Attention::Looks => None,
        };
        drop(files);
        Ok(StreamAccess {
            conversation: record.id,
            admitted,
            device: selected.device.id,
            primary: selected.primary,
            open,
            watching,
        })
    }

    /// The offline error of a device whose runner is not connected
    /// (§ device operations), worded for the model so it can decide what to
    /// do: the device's name, how long its runner has been disconnected
    /// since its record last saw it, and what becomes of the commands
    /// running there.
    pub fn offline(&self, device: &DeviceRecord) -> DeviceError {
        // A device never seen has been away as long as it has been known.
        let since = device.last_seen_at.unwrap_or(device.added_at).as_millisecond();
        let away = u64::try_from(self.clock().now().as_millisecond() - since).unwrap_or(0);
        DeviceError::offline(format!(
            "{} is offline: its runner has been disconnected for {}, so nothing can run there now; commands already running there keep running and report when it is back.",
            device.name,
            duration(away),
        ))
    }

    /// The refusal of an operation that starts nothing on `device`, whose
    /// runner is not connected: stopped for one its keeper starts, offline for
    /// any other.
    fn away(&self, device: &DeviceRecord) -> DeviceAccessError {
        if self.keeper().is_some_and(|keeper| keeper.keeps(&device.id)) {
            Refusal::Stopped.into()
        } else {
            self.offline(device).into()
        }
    }

    /// How long an operation on `device` waits for its runner first: the rest
    /// of its wait while the device is returning, after its connection
    /// dropped or the backend restarted (`crates/core-devices/src/devices.rs`).
    ///
    /// The wait comes once per admission, before anything answers that the
    /// device is offline or stopped. It holds no file lease, so a
    /// transition does not wait for it.
    fn returning(&self, device: &DeviceId) -> Option<std::time::Duration> {
        self.devices().returning(device)
    }

    /// The device an operation reaches and where its work starts, found
    /// without waiting for any device. `agent` and `unreached` are as [`Waits`]
    /// says. A released
    /// conversation holds its devices again from here on, which its caller's
    /// file lease keeps from being released before the operation ends.
    async fn select_device(
        &self,
        id: &ConversationId,
        device: Option<&DeviceId>,
        agent: bool,
        unreached: bool,
    ) -> Result<Selected, DeviceAccessError> {
        let store = self.store();
        let record = self.owned_conversation(id).await?;
        if record.released {
            store.change_conversation(record.id.clone(), RecordChange::Released(false)).await?;
        }
        let target = self.resolve_target(&record).await?;
        let named = match device {
            None => None,
            Some(device) => {
                let reached = self
                    .reachable_devices(&record, &target)
                    .await?
                    .into_iter()
                    .find(|reached| reached.device == *device);
                match reached {
                    Some(reached) => Some(reached),
                    // Its owner is checked below, as every device's is.
                    None if unreached => Some(ReachableDevice {
                        name: String::new(),
                        device: device.clone(),
                        path: String::new(),
                        role: DeviceRole::Agent,
                    }),
                    None => return Err(Refusal::NotReached.into()),
                }
            }
        };
        let id = named.as_ref().map_or(&target.device, |reached| &reached.device);
        let device = store
            .device(id.clone())
            .await?
            .filter(DeviceRecord::is_device)
            .ok_or(Refusal::DeviceGone)?;
        let (root, typed, primary) = match named {
            // A subagent's own device starts its shells where the device does,
            // whatever the device is to the conversation now, and its jobs
            // wait for the device as the primary device's do.
            Some(_) if agent => (self.devices().home(&device.id).unwrap_or_default(), None, true),
            Some(other) if other.role != DeviceRole::Primary => (other.path, None, false),
            // A device's home is as its runner reported it.
            _ => (target.path, record.target.path, true),
        };
        Ok(Selected {
            device,
            root,
            typed,
            primary,
        })
    }

    /// The admitted device of the operation that holds `files`. The first
    /// admission of a conversation's directory over a connection creates the
    /// directory and has it named (`first_use`).
    async fn open_device(
        &self,
        files: &FileLease,
        selected: &Selected,
        held: Option<&DeviceHold>,
    ) -> Result<ConversationDevice, DeviceAccessError> {
        let device = &selected.device.id;
        let admission = held.map_or(Admission::Free, |held| held.per_operation.clone());
        let mut root = selected.root.clone();
        let mut remote = self
            .devices()
            .conversation_device(device, files, root.clone(), admission.clone());
        if let Some(typed) = &selected.typed
            && let Some(canonical) = self.first_use(files.conversation(), selected, typed, &remote).await?
        {
            root = canonical;
            remote = self
                .devices()
                .conversation_device(device, files, root.clone(), admission);
        }
        Ok(ConversationDevice {
            device: remote,
            root,
            home: self.devices().home(device),
        })
    }

    /// Makes a conversation's directory that is its device's keeper's to make
    /// for a read, without the file gate, once per connection: a conversation
    /// that ran nothing yet shows an empty folder, not a missing one. Its name
    /// is the work's to settle (`first_use`): one the device names otherwise
    /// is left for the work's first use to name. A directory the device cannot
    /// make is the read's to find missing.
    async fn make_directory(&self, id: &ConversationId, device: &DeviceId, root: &str, admitted: &ConversationDevice) {
        let Some(link) = self.devices().link(device) else {
            return;
        };
        let slot = self.conversations().slot(id);
        if slot.directory_checked(device, root, &link) {
            return;
        }
        match admitted.device.directory(root, true).await {
            Ok(canonical) if canonical == root => slot.remember_directory(device, [root, root], &link),
            Ok(_) => {}
            Err(error) => tracing::warn!(
                event = "kept_directory.unmade",
                error = %error.message,
                "a conversation's directory could not be made for a read"
            ),
        }
    }

    /// The first time a conversation's work reaches its directory over a
    /// connection: its device creates the directory with its parents and names
    /// it as its file system keeps it, once per connection, and the name
    /// replaces what the user typed (`CoreStore::name_directory`), for whoever
    /// runs the core first. Answers the name when it replaced the typed one. A
    /// directory the device names as its home stays as typed.
    ///
    /// A directory the device cannot make fails this use with the reason its
    /// runner words. A device whose runner is away is not asked: the operation
    /// fails offline as it would.
    async fn first_use(
        &self,
        conversation: &ConversationId,
        selected: &Selected,
        typed: &str,
        remote: &RemoteDevice,
    ) -> Result<Option<String>, DeviceAccessError> {
        let device = &selected.device.id;
        let Some(link) = self.devices().link(device) else {
            return Ok(None);
        };
        let slot = self.conversations().slot(conversation);
        if slot.directory_checked(device, &selected.root, &link) {
            return Ok(None);
        }
        let canonical = remote.directory(&selected.root, true).await?;
        slot.remember_directory(device, [&selected.root, &canonical], &link);
        if canonical == selected.root {
            return Ok(None);
        }
        if self.store().is_home(device.clone(), canonical.clone()).await? != Some(true) {
            self.directory_renamed(device, typed, &canonical).await?;
        }
        let named = self
            .store()
            .name_directory(device.clone(), typed.to_owned(), canonical.clone())
            .await?;
        let renamed = named.contains(conversation);
        if !named.is_empty() {
            self.directory_named(named);
        }
        Ok(renamed.then_some(canonical))
    }

    /// Whether the conversation `id` works on `device` now: its primary
    /// device's device, or the device of a device one of its live subagents works
    /// on (`crates/agent-server/src/node/mod.rs`).
    pub async fn works_on(&self, id: &ConversationId, device: &DeviceId) -> Result<bool, DeviceAccessError> {
        let record = self.owned_conversation(id).await?;
        let target = self.resolve_target(&record).await?;
        Ok(target.device == *device
            || self
                .agent_placements(id)
                .iter()
                .any(|placement| placement.device.as_deref() == Some(device.as_str())))
    }

    /// The devices the user's conversation `id` reaches, which the web app's device
    /// routes accept (`crates/core-store/src/conversation_index.rs`), the
    /// plugins' reports are read from and the pages show the work of: its
    /// primary device, then the others it reached, then those its live
    /// subagents work on.
    ///
    /// A command on the primary device starts in the conversation's directory
    /// there; the path of another is its home.
    pub async fn conversation_devices(
        &self,
        id: &ConversationId,
    ) -> Result<Vec<ReachableDevice>, DeviceAccessError> {
        let record = self.owned_conversation(id).await?;
        let target = self.resolve_target(&record).await?;
        Ok(self.reachable_devices(&record, &target).await?)
    }

    pub(crate) async fn reachable_devices(
        &self,
        record: &ConversationRecord,
        target: &ExecutionTarget,
    ) -> Result<Vec<ReachableDevice>, StorageError> {
        let store = self.store();
        let primary = &target.device;
        let name = store
            .device(primary.clone())
            .await?
            .map_or_else(|| primary.to_string(), |record| record.name);
        let mut reached = vec![ReachableDevice {
            name,
            device: primary.clone(),
            path: target.path.clone(),
            role: DeviceRole::Primary,
        }];
        for device in store.reached_devices(record.id.clone()).await? {
            if device == *primary {
                continue;
            }
            let name = store
                .device(device.clone())
                .await?
                .map_or_else(|| device.to_string(), |record| record.name);
            reached.push(ReachableDevice {
                name,
                path: self.devices().home(&device).unwrap_or_default(),
                device,
                role: DeviceRole::Reached,
            });
        }
        for placement in self.agent_placements(&record.id) {
            let Some(device) = placement.device.and_then(|device| DeviceId::try_from(device).ok()) else {
                continue;
            };
            if reached.iter().any(|each| each.device == device) {
                continue;
            }
            let name = store
                .device(device.clone())
                .await?
                .map_or_else(|| device.to_string(), |record| record.name);
            // Its shells start where the device's do: each job names its
            // subagent's directory, and a device's key stays the same whichever
            // subagents work there.
            let path = self.devices().home(&device).unwrap_or_default();
            reached.push(ReachableDevice {
                name,
                device,
                path,
                role: DeviceRole::Agent,
            });
        }
        Ok(reached)
    }

    /// Lifecycle access (§ Lifecycle access): tells each of `devices` whose
    /// runner is connected to release what its residents hold for
    /// `conversation`, by the name the runner knows it by. `over` says the
    /// conversation is released or deleted, which the runner takes as the
    /// time to remove its scratch files.
    ///
    /// It waits for no device, takes no file gate and stores nothing: a runner
    /// that is away, or whose answer is lost, holds what the backend's records
    /// say it should after its next `hello`
    /// (`crates/core/src/adoption.rs`).
    pub fn tell_release(&self, conversation: &ConversationId, devices: &[DeviceId], over: bool) {
        for device in devices {
            match self.devices().link(device) {
                Some(link) => link.tell_conversation_release(conversation.as_str(), over),
                None => tracing::info!(event = "release.away", device_id = %device, %conversation, "a device is away; its next hello names what it holds"),
            }
        }
    }

    /// Lifecycle access (§ Lifecycle access): tells every connected runner of
    /// the user to stop the residents of `packages`, which ends what they hold
    /// for each of the user's conversations, as turning their plugin off asks
    /// (`crates/plugin-host/src/lib.rs`). It waits for no device, for the
    /// reason [`Self::tell_release`] gives.
    pub async fn release_packages(&self, packages: &[String]) {
        let devices = match self.user_devices().await {
            Ok(devices) => devices,
            Err(error) => {
                tracing::warn!(event = "release.unread", packages = packages.len(), %error, "the devices of a package release could not be read");
                return;
            }
        };
        for device in &devices {
            if let Some(link) = self.devices().link(device) {
                link.tell_package_release(packages.to_vec());
            }
        }
    }

    /// Every device a conversation may run on.
    async fn user_devices(&self) -> Result<Vec<DeviceId>, StorageError> {
        Ok(self.store().devices().await?.into_iter().map(|device| device.id).collect())
    }
}
