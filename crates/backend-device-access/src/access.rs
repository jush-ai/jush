//! The conversation's device access: the one way to a conversation's primary or
//! attached device, or to a device one of its live subagents works on
//! (`crates/agent-server/src/node/mod.rs`).
//!
//! Each conversation has one slot in its user's shard, with its file gate, its
//! open transfers and the gate its open user streams hold.
//!
//! An operation passes through these checks:
//!
//! - It takes the conversation's file gate, so it excludes an archive or a
//!   target switch.
//! - The target is resolved, and an archived conversation or a device that is
//!   not bound is refused.
//! - In the grace after the backend starts, a device its last shutdown
//!   disconnected is waited for. A restart is not a device going away: its
//!   runners connect again by themselves within seconds.
//! - After the grace, an agent's job on its own device, the primary one or a
//!   subagent's, waits for its device's runner however long it takes. An
//!   attached device without a live runner is refused with its offline error.
//! - A Cloud's admission is taken.
//!
//! The file gate is let go while any of these waits. Then the operation runs
//! once.
//!
//! Admission is a loop, because the two things it waits for, the conversation's
//! file gate and a Cloud's admission, are also what a transition takes:
//!
//! ```text
//! 1. Take the conversation's file gate.        Waits while a transition
//!                                              holds it.
//! 2. Resolve the target; check the archive,    Refused: an archived
//!    the binding and the owner.                conversation, a device that
//!                                              is not bound.
//! 3. A Cloud whose admission this attempt does not hold yet: release
//!    the file gate, take the Cloud's admission (wakes a stopped Cloud,
//!    joins a boot, waits for a running reset), and go back to 1.
//! 4. Run the operation, once.
//! 5. Release the file gate and the Cloud's admission.
//! ```
//!
//! The file gate is released before waiting for a Cloud because a reset takes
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
//! conversation may have been archived, switched or had its device detached.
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

use jush_backend_blobs::ObjectError;
use jush_backend_cloud::machine::{CloudAdmission, CloudError};
use jush_backend_database::StorageError;
use jush_backend_database::conversation_index::{ConversationRecord, ExecutionTarget};
use jush_backend_database::devices::DeviceRecord;
use jush_agent_tools::duration;
use jush_backend_database::Selection;
use jush_backend_database::projects::{DirectoryNamed, TypedDirectory};
use jush_runner_client::{Admission, Link, RemoteDevice, WeakLink, Withdrawal};
use jush_backend_runners::file_gate::{FileGate, FileLease};
use jush_device_interface::{Device as _, DeviceError, DeviceErrorKind, DeviceFs};
use jush_runner_protocol::files::FsFailure;
use jush_shared_gates::{ActivityGate, GateLease, Purpose, SerialGate};
use jush_shared_types::NodeId;
use jush_web_api_protocol::devices::DeviceKind;
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::ids::{ConversationId, DeviceId, ProjectId};
use futures_util::future::join_all;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::DeviceShard;
use crate::transfer::{OpenTransfer, TransferSet, TransfersClosed};

/// A slot has one file gate for as long as anyone can use it, keyed by
/// the ID as the conversation's record spells it. Recent demand outlives
/// its lease: the device idle clocks can still need its end time.
pub struct Conversations {
    /// A settled upload outlives its file gate and even a cold slot.
    pub(crate) uploads: crate::upload::Uploads,
    slots: RefCell<HashMap<ConversationId, Rc<ConversationSlot>>>,
    idle_window: Duration,
    /// The shard stops taking work before the sessions save for the last time.
    pub(crate) checkpoints_finished: CancellationToken,
}

/// One conversation's part of its user's shard.
pub struct ConversationSlot {
    /// Every operation on the conversation's devices holds a lease of it, and a
    /// transition reserves it. Only device access takes its leases, the ones a
    /// conversation's device is made against (`Devices::conversation_device`).
    /// Other work holds the conversation through `file_gate`.
    files: FileGate,
    /// Every open user stream holds a demand lease of it: someone watches the
    /// conversation's device, which is activity
    /// (`crates/backend-user-shard/src/lifecycle/mod.rs`). Nothing reserves it,
    /// since a transition ends the streams instead of waiting for them.
    pub streams: ActivityGate,
    /// The open file transfers and user streams.
    pub transfers: Rc<TransferSet>,
    /// Orders the changes of the conversation's model settings, one at a
    /// time; an open of its tree takes the same turn, so it opens with the
    /// selection the record holds.
    pub settings: SerialGate,
    /// Orders the `shell` calls that bring a device into the conversation,
    /// one at a time, so a call that names a device another call is bringing
    /// in finds it attached rather than attaching it a second time.
    pub bringing: SerialGate,
    /// A reconnect must not discard an index entry between the two
    /// writes that register a job. No device or command wait holds this.
    pub(crate) registering: SerialGate,
    /// One cleanup per job, even if another hello lists it. Checkpoints
    /// wake these waiters; the database, not the notification, decides.
    pub(crate) retiring: RefCell<HashSet<String>>,
    pub(crate) checkpoint: Notify,
    /// Its running shell jobs, each with its device, the admission it holds
    /// when it holds one, and the request that stops it when that device is
    /// detached.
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

/// Whose a job is, which decides what a move and a detach do to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobAgent {
    /// The root's or a side question's, which work where the conversation
    /// does, or a `jush device shell`'s.
    Following,
    /// The subagent `node`'s: a move leaves it where it runs, and a detach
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
/// when its device is detached (`crates/backend-device-access/src/transition.rs`).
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
            || self.settings.is_shared() || self.bringing.is_shared() || self.registering.is_shared()
    }

    /// Holds the job on `device` while it runs, with its `admitted` when it
    /// holds one: a job that runs inside an admission of its own holds none.
    /// A detach of `device` makes `withdrawal`'s request, as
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

    /// Asks every job of the conversation on `device`, a device it detached, to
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
            uploads: crate::upload::Uploads::default(),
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
            bringing: SerialGate::new(),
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
    /// shard's close; they stay closed while the answer is held.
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
    #[error(transparent)]
    Cloud(#[from] CloudError),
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
            Self::Refused(Refusal::Archived) => (ErrorCode::ConversationArchived, 409),
            Self::Refused(Refusal::NotAttached) => (ErrorCode::DeviceNotAttached, 404),
            Self::Refused(Refusal::Busy) => (ErrorCode::ConversationBusy, 409),
            Self::Refused(Refusal::Stopped) => (ErrorCode::DeviceStopped, 409),
            Self::Refused(Refusal::DeviceGone) => (ErrorCode::DeviceNotFound, 404),
            Self::Refused(Refusal::HomeUnknown) => (ErrorCode::DeviceHomeUnknown, 409),
            Self::Cloud(error) => error.code(),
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
    #[error("Conversation is archived")]
    Archived,
    /// The device is neither the primary device nor attached.
    #[error("No such device in this conversation")]
    NotAttached,
    /// A transition is ending the conversation's transfers and streams.
    #[error("The conversation is changing; its file transfers and streams are closed")]
    Busy,
    /// The Cloud is stopped, and the operation does not wake it.
    #[error("The Cloud is stopped")]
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
    /// A relay write names the device on which the user saw the file, even
    /// when admission resolves the conversation's current primary.
    pub fn require_device(&self, expected: &DeviceId) -> Result<(), DeviceAccessError> {
        match self.device.device_id() {
            Some(id) if id == expected.as_str() => Ok(()),
            Some(_) => Err(DeviceError::interrupted("The device changed").into()),
            None => Err(DeviceError::offline("runner disconnected").into()),
        }
    }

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
/// file lease, then the Cloud's admission.
pub struct Admitted {
    pub device: ConversationDevice,
    pub(crate) borrowed: Option<CancellationToken>,
    /// The Cloud's device and the conversation's directory there, which a
    /// read makes once it let go of the file gate.
    unmade: Option<(DeviceId, String)>,
    _files: FileLease,
    _cloud: Option<CloudAdmission>,
}

/// What an admission that never wakes the device is to the conversation's
/// activity (`crates/backend-user-shard/src/lifecycle/mod.rs`).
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
    /// not, and finds a directory that is not there missing, except the
    /// directory of a conversation on the Cloud, which is Jush's to make.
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

/// How an agent's job waits while the conversation's primary device is a
/// paired device without a live runner (§ device operations): what shows the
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

/// Only a request from the user's page can borrow a private descendant's device.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reach<'a> {
    Work,
    Page,
    /// A verified read may come back to the same device, but may not
    /// start or recover a machine just to check the old stamp.
    Continuation(&'a DeviceId),
}

/// The device an operation reaches, before any Cloud admission.
struct Selected {
    device: DeviceRecord,
    borrowed: Option<CancellationToken>,
    root: String,
    /// The directory as the conversation's target stores it, which its device
    /// creates and names on its first use over a connection
    /// (`first_use`); none for a device's home, an attached device's directory,
    /// a stream and a read the user asks for, which create nothing.
    typed: Option<TypedDirectory>,
    /// Whether it is the conversation's primary device. An agent's job waits for
    /// it while its runner is away. Its other operations are admitted, as a
    /// command taken up again is, and the device answers them offline. An
    /// attached device is refused.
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
    Attached,
    /// A device a live subagent of the conversation works on, which a move of
    /// the conversation left it on (`crates/agent-server/src/node/mod.rs`):
    /// its jobs wait for its device as the primary device's do.
    Agent,
}

impl dyn DeviceShard + '_ {
    /// The user's conversation of `id`, in whichever case it is spelled; a
    /// conversation of another user answers as a missing one. Every shard
    /// entry that names a conversation starts here, which makes it the one
    /// check that a request reaches its owner's conversation.
    pub async fn owned_conversation(
        &self,
        id: &ConversationId,
    ) -> Result<ConversationRecord, DeviceAccessError> {
        let record = self.control().conversation(id.clone()).await?;
        record
            .filter(|record| record.owner == *self.user())
            .ok_or(DeviceAccessError::Missing)
    }

    /// Runs `operation` once on the conversation's device: its primary device, or
    /// the bound device `device` names. The operation holds the
    /// conversation's file gate, and a Cloud's admission, until it returns.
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
        let admitted = self.admit_for(id, device, Waits::request(cancel).reading(), Reach::Page).await?;
        let waits = Waits { ended: admitted.borrowed.as_ref(), ..Waits::request(cancel) };
        waits.wait(operation(&admitted.device)).await
    }

    /// Runs `operation` once on the conversation's device as a request the user
    /// makes of it, such as a read of its files in the Files window: the
    /// conversation's file gate resolves the device and its directory and is let
    /// go before `operation` calls the device, so what the device is slow to answer
    /// holds nothing a transition, a message or a deletion waits behind. A
    /// Cloud stays admitted until the operation returns.
    pub async fn with_unheld_device<T>(
        &self,
        id: &ConversationId,
        device: Option<&DeviceId>,
        cancel: &CancellationToken,
        operation: impl AsyncFnOnce(&ConversationDevice) -> T,
    ) -> Result<T, DeviceAccessError> {
        let Admitted { device: admitted, unmade, borrowed, _files, _cloud } =
            self.admit_for(id, device, Waits::request(cancel).reading(), Reach::Page).await?;
        drop(_files);
        if let Some((device, root)) = unmade {
            self.make_cloud_directory(id, &device, &root, &admitted).await;
        }
        let waits = Waits { ended: borrowed.as_ref(), ..Waits::request(cancel) };
        waits.wait(operation(&admitted)).await
    }

    /// Admits an operation on the conversation's device (§ device operations):
    /// each attempt takes the file gate and checks the conversation again,
    /// since while it waited the conversation may have been archived or
    /// switched, or its device detached.
    pub async fn admit_device(
        &self,
        id: &ConversationId,
        device: Option<&DeviceId>,
        waits: Waits<'_>,
    ) -> Result<Admitted, DeviceAccessError> {
        self.admit_for(id, device, waits, Reach::Work).await
    }

    pub(crate) async fn admit_for(
        &self,
        id: &ConversationId,
        device: Option<&DeviceId>,
        waits: Waits<'_>,
        reach: Reach<'_>,
    ) -> Result<Admitted, DeviceAccessError> {
        let record = self.owned_conversation(id).await?;
        let slot = self.conversations().slot(&record.id);
        let mut cloud: Option<CloudAdmission> = None;
        let mut waited_for_return = false;
        // Registered while an agent's job waits for its device, and kept
        // until the admission ends, so that a move decided while the job
        // came back to the file gate still fails it.
        let mut waiting: Option<HeldWait> = None;
        loop {
            let files = waits.wait(slot.files.enter(Purpose::Demand)).await?;
            if let Some(reason) = waiting.as_ref().and_then(HeldWait::failed) {
                return Err(DeviceError::new(DeviceErrorKind::Unavailable, reason).into());
            }
            let continuation = matches!(reach, Reach::Continuation(_));
            let mut selected = self.select_device(&record.id, device, !continuation, waits, reach).await?;
            if let Reach::Continuation(previous) = reach {
                if previous != &selected.device.id {
                    return Err(Refusal::NotAttached.into());
                }
                if selected.device.kind == DeviceKind::Managed {
                    cloud = Some(self.cloud_shard().resume_cloud(&selected.device)?.ok_or(Refusal::Stopped)?);
                } else if !self.devices().connected(previous) {
                    return Err(self.offline(&selected.device).into());
                }
            }
            // A read of a Cloud conversation's directory makes it, once the
            // gate is let go (`with_unheld_device`).
            let unmade = (!waits.creates && matches!(selected.typed, Some(TypedDirectory::Cloud(_))))
                .then(|| (selected.device.id.clone(), selected.root.clone()));
            if !waits.creates {
                selected.typed = None;
            }
            let away = selected.device.kind == DeviceKind::User
                && !self.devices().connected(&selected.device.id);
            if !waited_for_return && let Some(rest) = self.returning(&selected.device.id) {
                // As for the Cloud below, the wait holds no file lease.
                drop(files);
                waited_for_return = true;
                waits.wait(self.devices().returned(&selected.device.id, rest)).await?;
                // A runner not back when the wait ends is away: the operation
                // that waited for it fails, rather than waiting on for the
                // device or its Cloud.
                if !self.devices().connected(&selected.device.id) {
                    return Err(self.away(&selected.device));
                }
                continue;
            }
            // An agent's job waits for its primary device however long it
            // takes, holding no file lease, so a move can fail it. An attached
            // device without a live runner is refused with its offline error.
            // Any other operation on the primary device is admitted, and its device
            // answers it offline at once (§ device operations).
            if away && selected.primary && let Some(wait) = waits.device {
                drop(files);
                let held = waiting.get_or_insert_with(|| slot.wait_for_device(selected.device.id.clone(), wait.follows));
                (wait.shown)(Some(selected.device.name.clone()));
                let woke = waits
                    .wait(async {
                        tokio::select! {
                            () = self.devices().until_online(&selected.device.id) => None,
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
            let admitted = match selected.device.kind {
                DeviceKind::User => {
                    cloud = None;
                    true
                }
                DeviceKind::Managed => cloud
                    .as_ref()
                    .is_some_and(|cloud| cloud.device == selected.device.id),
            };
            if !admitted {
                // Waiting for the Cloud holds no file lease: a reset takes
                // the file gates of the conversations it holds, and would
                // wait for this one forever.
                drop(files);
                drop(cloud.take());
                cloud = Some(waits.wait(self.enter_cloud(&selected.device)).await??);
                continue;
            }
            let admitted = self.open_device(&files, &selected, cloud.as_ref()).await?;
            self.track_idle(&record.id);
            return Ok(Admitted {
                device: admitted,
                borrowed: selected.borrowed,
                unmade,
                _files: files,
                _cloud: cloud,
            });
        }
    }

    /// Admits a user stream, or a one-shot user call that must not wake the
    /// device (§ device operations), on the conversation's primary device or the
    /// bound device `device` names.
    ///
    /// It works like any operation, with these differences:
    ///
    /// - A stopped Cloud is refused instead of woken.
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
        self.stream_for(id, device, attention, cancel, Reach::Work).await
    }

    pub(crate) async fn stream_for(
        &self,
        id: &ConversationId,
        device: Option<&DeviceId>,
        attention: Attention,
        cancel: &CancellationToken,
        reach: Reach<'_>,
    ) -> Result<StreamAccess, DeviceAccessError> {
        let record = self.owned_conversation(id).await?;
        let slot = self.conversations().slot(&record.id);
        // As for a file transfer: no await between the check and the
        // registration.
        let mut open = slot.transfers.open().map_err(|_| Refusal::Busy)?;
        let waits = Waits::until_ended(cancel, &open.ended);
        let purpose = match attention {
            Attention::Watches | Attention::Operates => Purpose::Demand,
            Attention::Looks => Purpose::Maintenance,
        };
        let mut waited_for_return = false;
        let (files, mut selected) = loop {
            let files = waits.wait(slot.files.enter(purpose)).await?;
            let selected = self.select_device(&record.id, device, false, waits, reach).await?;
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
        // A detach of its device ends it.
        open.bind(&selected.device.id).map_err(|_| Refusal::Busy)?;
        open.until(self, selected.borrowed.as_ref())?;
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

    /// The offline error of a paired device whose runner is not connected
    /// (§ device operations), worded for the model so it can decide what to
    /// do: the device's name, how long its runner has been disconnected
    /// since its record last saw it, and what becomes of the commands
    /// running there.
    pub fn offline(&self, device: &DeviceRecord) -> DeviceError {
        // A device never seen has been away as long as it has been known.
        let since = device.last_seen_at.unwrap_or(device.claimed_at).as_millisecond();
        let away = u64::try_from(self.clock().now().as_millisecond() - since).unwrap_or(0);
        DeviceError::offline(format!(
            "{} is offline: its runner has been disconnected for {}, so nothing can run there now; commands already running there keep running and report when it is back.",
            device.name,
            duration(away),
        ))
    }

    /// The refusal of an operation on `device`, whose runner is not
    /// connected: a stopped Cloud, or a paired device's offline error.
    fn away(&self, device: &DeviceRecord) -> DeviceAccessError {
        match device.kind {
            DeviceKind::Managed => Refusal::Stopped.into(),
            DeviceKind::User => self.offline(device).into(),
        }
    }

    /// How long an operation on `device` waits for its runner first: the rest
    /// of its wait while the device is returning, after its connection
    /// dropped or the backend restarted (`crates/backend-runners/src/devices.rs`).
    ///
    /// The wait comes once per admission, before anything answers that the
    /// device is offline or the Cloud stopped. It holds no file lease, so a
    /// transition does not wait for it.
    fn returning(&self, device: &DeviceId) -> Option<std::time::Duration> {
        self.devices().returning(device)
    }

    /// Takes the Cloud's admission: it wakes a stopped Cloud, joins a boot
    /// under way, or waits for a running reset to finish (`managed`).
    async fn enter_cloud(&self, device: &DeviceRecord) -> Result<CloudAdmission, CloudError> {
        self.cloud_shard().admit_cloud(device).await
    }

    /// The device an operation reaches and where its work starts, found
    /// without waiting for any device. `allocate` makes the user's Cloud
    /// device on its first use; without it, a Cloud never made counts as
    /// stopped. `agent` and `unreached` are as [`Waits`] says.
    async fn select_device(
        &self,
        id: &ConversationId,
        device: Option<&DeviceId>,
        allocate: bool,
        waits: Waits<'_>,
        reach: Reach<'_>,
    ) -> Result<Selected, DeviceAccessError> {
        let control = self.control();
        let record = self.owned_conversation(id).await?;
        if record.archived() {
            return Err(Refusal::Archived.into());
        }
        let target = self.resolve_target(&record).await?;
        let mut borrowed = None;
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
                    None if matches!(reach, Reach::Page | Reach::Continuation(_)) => {
                        borrowed = Some(self.page_placement(&record, device).await?.ok_or(Refusal::NotAttached)?);
                        Some(ReachableDevice {
                            name: String::new(),
                            device: device.clone(),
                            path: self.devices().home(device).ok_or(Refusal::HomeUnknown)?,
                            role: DeviceRole::Agent,
                        })
                    }
                    None if waits.unreached => Some(ReachableDevice {
                        name: String::new(),
                        device: device.clone(),
                        path: String::new(),
                        role: DeviceRole::Agent,
                    }),
                    None => return Err(Refusal::NotAttached.into()),
                }
            }
        };
        let found = match (&named, &target) {
            (Some(reached), _) => control.device(reached.device.clone()).await?,
            (None, ExecutionTarget::Cloud { .. }) if allocate => {
                Some(self.cloud_shard().cloud_device().await?)
            }
            (None, ExecutionTarget::Cloud { .. }) => Some(
                control
                    .managed_device(record.owner.clone())
                    .await?
                    .ok_or(Refusal::Stopped)?,
            ),
            (
                None,
                ExecutionTarget::Device { device_id, .. }
                | ExecutionTarget::Project { device_id, .. },
            ) => control.device(device_id.clone()).await?,
        };
        let device = found
            .filter(|device| device.is_device_of(&record.owner))
            .ok_or(Refusal::DeviceGone)?;
        let (root, typed, primary) = match named {
            // A subagent's own device starts its shells where the device does,
            // whatever the device is to the conversation now, and its jobs
            // wait for the device as the primary device's do.
            Some(_) if waits.agent => (self.devices().home(&device.id).unwrap_or_default(), None, true),
            Some(other) if other.role != DeviceRole::Primary => (other.path, None, false),
            _ => {
                let typed = match (&target, &record.target) {
                    (ExecutionTarget::Cloud { path, .. }, _) => Some(TypedDirectory::Cloud(path.clone())),
                    // The work starts in the worktree, whose spelling is the
                    // worktree's, never its project's.
                    (
                        ExecutionTarget::Project { project_id, path, .. },
                        Selection::Project { worktree: Some(_), .. },
                    ) => Some(TypedDirectory::Worktree {
                        project: project_id.clone(),
                        path: path.clone(),
                    }),
                    (ExecutionTarget::Project { project_id, .. }, _) => {
                        Some(TypedDirectory::Project(project_id.clone()))
                    }
                    (ExecutionTarget::Device { .. }, _) => None,
                };
                (target.path().to_owned(), typed, true)
            }
        };
        Ok(Selected {
            device,
            borrowed,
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
        cloud: Option<&CloudAdmission>,
    ) -> Result<ConversationDevice, DeviceAccessError> {
        let device = &selected.device.id;
        let admission = cloud.map_or(Admission::Free, |cloud| cloud.per_operation.clone());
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

    /// Makes a Cloud conversation's directory for a read, without the file
    /// gate, once per connection: the Cloud is Jush's, so a conversation that
    /// ran nothing yet shows an empty folder, not a missing one. Its name is
    /// the work's to settle (`first_use`): one the Cloud names otherwise is
    /// left for the work's first use to name. A directory the Cloud cannot
    /// make is the read's to find missing.
    async fn make_cloud_directory(&self, id: &ConversationId, device: &DeviceId, root: &str, admitted: &ConversationDevice) {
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
                event = "cloud_directory.unmade",
                error = %error.message,
                "a Cloud conversation's directory could not be made for a read"
            ),
        }
    }

    /// The first time a conversation's work reaches its directory over a
    /// connection: its device creates the directory with its parents and names
    /// it as its file system keeps it, once per connection, and the name
    /// replaces what the user typed (`ControlService::name_directory`).
    /// Answers the name when it replaced the typed one.
    ///
    /// A worktree's project has its own directory named too, so a project
    /// follows its folder whichever of its conversations works first. A
    /// project whose directory is the worktree's, which no project's may be,
    /// takes instead the directory of the repository the device reported as
    /// listing the worktree. A directory the device does not find is left as
    /// stored, and a failure to name it is logged, never the work's.
    ///
    /// A directory the device cannot make fails this use with the reason its
    /// runner words. A device whose runner is away is not asked: the operation
    /// fails offline as it would.
    async fn first_use(
        &self,
        conversation: &ConversationId,
        selected: &Selected,
        typed: &TypedDirectory,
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
        let mut named = DirectoryNamed::default();
        // The worktree first: a project named into another takes its
        // conversations, which the worktree's naming finds by their project.
        if canonical != selected.root {
            named.merge(
                self.control()
                    .name_directory(conversation.clone(), typed.clone(), canonical.clone())
                    .await?,
            );
        }
        if let TypedDirectory::Worktree { project, .. } = typed {
            match self.name_worktree_project(conversation, project, selected, &canonical, remote).await {
                Ok(project) => named.merge(project),
                Err(error) => tracing::warn!(
                    event = "project_directory.unnamed",
                    %error,
                    "a worktree's project directory could not be named"
                ),
            }
        }
        if named.conversations.is_empty() {
            return Ok(None);
        }
        let renamed = named.conversations.contains(conversation) && canonical != selected.root;
        self.directory_named(conversation, named);
        Ok(renamed.then_some(canonical))
    }

    /// Names the directory of the project of the worktree at `worktree`, as
    /// [`first_use`](Self::first_use) says.
    async fn name_worktree_project(
        &self,
        conversation: &ConversationId,
        project: &ProjectId,
        selected: &Selected,
        worktree: &str,
        remote: &RemoteDevice,
    ) -> Result<DirectoryNamed, DeviceAccessError> {
        let Some(stored) = self.control().project(project.clone()).await? else {
            return Ok(DirectoryNamed::default());
        };
        let candidates = if stored.path == worktree {
            self.control()
                .repositories_of_worktree(
                    selected.device.id.clone(),
                    vec![worktree.to_owned(), selected.root.clone()],
                )
                .await?
        } else {
            vec![stored.path.clone()]
        };
        for candidate in &candidates {
            let directory = match remote.directory(candidate, false).await {
                Ok(directory) => directory,
                Err(error) if is_missing(&error) => continue,
                Err(error) => return Err(error.into()),
            };
            if directory == stored.path || directory == worktree {
                return Ok(DirectoryNamed::default());
            }
            return Ok(self
                .control()
                .name_directory(conversation.clone(), TypedDirectory::Project(project.clone()), directory)
                .await?);
        }
        Ok(DirectoryNamed::default())
    }

    /// Whether the conversation `id` works on `device` now: its primary
    /// device's device, or the device of a device one of its live subagents works
    /// on (`crates/agent-server/src/node/mod.rs`).
    pub async fn works_on(&self, id: &ConversationId, device: &DeviceId) -> Result<bool, DeviceAccessError> {
        let record = self.owned_conversation(id).await?;
        let target = self.resolve_target(&record).await?;
        Ok(target.device() == Some(device)
            || self
                .agent_placements(id)
                .iter()
                .any(|placement| placement.device.as_deref() == Some(device.as_str())))
    }

    /// The devices the user's conversation `id` reaches, which the web app's device
    /// routes and `jush device shell --device` accept
    /// (`crates/backend-database/src/conversation_index.rs`), the plugins' reports
    /// are read from and the pages show the work of: its primary device, then its
    /// attached ones, then those its live subagents work on.
    ///
    /// A command on the primary device starts in the conversation's directory
    /// there. A command on an attached device starts in the directory fixed when
    /// it was attached, or in its home when none was.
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
        let control = self.control();
        let primary = target.device();
        let mut reached = Vec::new();
        if let Some(device) = primary {
            let name = control
                .device(device.clone())
                .await?
                .map_or_else(|| device.to_string(), |record| record.name);
            reached.push(ReachableDevice {
                name,
                device: device.clone(),
                path: target.path().to_owned(),
                role: DeviceRole::Primary,
            });
        }
        for attached in control.attached_devices(record.id.clone()).await? {
            if Some(&attached.device) == primary {
                continue;
            }
            let path = attached
                .cwd
                .or_else(|| self.devices().home(&attached.device))
                .unwrap_or_default();
            reached.push(ReachableDevice {
                name: attached.name,
                device: attached.device,
                path,
                role: DeviceRole::Attached,
            });
        }
        for placement in self.agent_placements(&record.id) {
            let Some(device) = placement.device.and_then(|device| DeviceId::try_from(device).ok()) else {
                continue;
            };
            if reached.iter().any(|each| each.device == device) {
                continue;
            }
            let name = control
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
    /// `conversation`, by the name the runner knows it by. `ended` says the
    /// conversation is archived or deleted, which the runner takes as the
    /// time to remove its recordings.
    ///
    /// It waits for no device, takes no file gate and stores nothing: a runner
    /// that is away, or whose answer is lost, holds what the backend's records
    /// say it should after its next `hello`
    /// (`crates/backend-user-shard/src/shard/adoption.rs`).
    pub fn tell_release(&self, conversation: &ConversationId, devices: &[DeviceId], ended: bool) {
        for device in devices {
            match self.devices().link(device) {
                Some(link) => link.tell_conversation_release(conversation.as_str(), ended),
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

    /// Every device of the user, paired and managed.
    async fn user_devices(&self) -> Result<Vec<DeviceId>, StorageError> {
        let control = self.control();
        let mut devices: Vec<DeviceId> = control
            .paired_devices(self.user().clone())
            .await?
            .into_iter()
            .map(|device| device.id)
            .collect();
        devices.extend(control.managed_device(self.user().clone()).await?.map(|device| device.id));
        Ok(devices)
    }
}

/// Whether `error` says the path is not a directory there.
fn is_missing(error: &DeviceError) -> bool {
    matches!(&error.kind, DeviceErrorKind::Failed { code } if matches!(code.as_deref(), Some("ENOENT" | "ENOTDIR")))
}
