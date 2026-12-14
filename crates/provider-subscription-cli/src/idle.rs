//! The idle CLI processes of a machine, of every CLI it runs.
//!
//! A process is idle while no action uses it: a runtime's kept process between
//! the session's actions, and a prepared one before its request takes it, as
//! Claude Code's are (`crates/provider-claude-code/src/prepared.rs`). A process
//! waiting on its tool calls belongs to its action and is never idle, however
//! long its tools run.
//!
//! An idle Claude Code process holds memory of its own, from about 40 MB to
//! about 100 MB by sandbox and session, and saves its next request about a
//! second of starting. So every idle process takes a seat among its
//! machine's, and closes, SIGTERM first:
//!
//! - after five idle minutes, whatever pages show its conversation; the next
//!   request starts a new process, which resumes the session;
//! - when the machine's runner reports less than its reserve available, a
//!   quarter of its memory up to 1 GiB and never under a tenth, the oldest
//!   first, one for each report, so that the next report, 10 seconds later,
//!   says whether that was enough;
//! - a prepared one, when its entry's active account changed, since it runs in
//!   the previous account's directory.
//!
//! ```text
//! runtime (user's shard)        IdleProcesses (the machine's, any shard)
//!   action ends:  Kept ---seat---> [oldest ... newest]
//!   prepare:  Prepared --seat--->      | five idle minutes, or a report
//!   next run takes it: seat freed      v under the reserve available:
//!                                        the holder closes the oldest
//! runner's usage report, every 10 s ---> hold_memory(total, available)
//! ```

use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::Future;
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use futures_util::future::LocalBoxFuture;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;

use crate::placement::{Placement, WorkLease};

/// How long a process stays idle before it is closed.
///
/// In the replayed history of a Cloud used all day, 99% of the turns that took
/// a kept process came within 5.5 minutes of the last.
pub const IDLE_FOR: Duration = Duration::from_secs(5 * 60);

/// The most of a machine's memory its reserve holds.
const RESERVE_MOST: u64 = 1024 * 1024 * 1024;

/// The memory of a machine of `total` bytes that stays available for its own
/// work: below it, idle processes close. A quarter of the machine's memory,
/// at most 1 GiB, and never less than a tenth.
///
/// The quarter, up to 1 GiB, is room for the machine's own work, a build or a
/// browser, to grow in the 10 seconds between two reports, which does not
/// grow with the machine: an idle process saves a second when it is used
/// again, while that work cannot be started again for free. The tenth is
/// where an out-of-memory guard such as earlyoom acts, which idle processes
/// never push a large machine toward.
fn reserve(total: u64) -> u64 {
    (total / 4).min(RESERVE_MOST).max(total / 10)
}

/// What an idle process is waiting as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Idle {
    /// Kept by a runtime after its action ended.
    Kept,
    /// Prepared ahead of the request it waits for.
    Prepared,
}

impl Idle {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Kept => "kept",
            Self::Prepared => "prepared",
        }
    }
}

/// The idle CLI processes of one machine, of every runtime and user whose
/// processes start there, oldest first.
///
/// It lives with the machine on the backend, which tells it the machine's
/// memory as the machine's runner reports it.
#[derive(Default)]
pub struct IdleProcesses {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    seats: VecDeque<SeatRecord>,
    /// How many seats were taken, which numbers them.
    taken: u64,
    /// The machine's last memory report that no close answered yet; none
    /// before its runner's first report.
    reading: Option<MemoryReading>,
}

/// The machine's memory as its runner reported it.
#[derive(Debug, Clone, Copy)]
struct MemoryReading {
    total: u64,
    available: u64,
}

impl MemoryReading {
    fn reserve(self) -> u64 {
        reserve(self.total)
    }

    fn short(self) -> bool {
        self.available < self.reserve()
    }
}

struct SeatRecord {
    id: u64,
    /// The provider entry whose runtime holds the process.
    entry: String,
    /// The account whose directory the process runs in; none for a provider
    /// built without one.
    account: Option<String>,
    idle: Idle,
    close: CancellationToken,
}

impl State {
    /// Tells the oldest seat to close when the last report showed the machine
    /// short of memory. The close answers the report: the next one says
    /// whether it was enough.
    fn trim(&mut self) {
        let Some(reading) = self.reading.filter(|reading| reading.short()) else {
            return;
        };
        let Some(oldest) = self.seats.pop_front() else {
            return;
        };
        self.reading = None;
        oldest.close.cancel();
        tracing::info!(
            event = "subscription_cli_process.idle_closed",
            provider = oldest.entry,
            process = oldest.idle.as_str(),
            reason = "memory",
            available_bytes = reading.available,
            reserve_bytes = reading.reserve(),
            "an idle CLI process was closed: the machine has less than its reserve of memory available"
        );
    }
}

impl IdleProcesses {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        // The state stays whole whatever panicked while it was held.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the machine's memory as its runner reported it now, `total`
    /// bytes of which `available` are available, and closes the oldest idle
    /// process when less than its reserve is.
    pub fn hold_memory(&self, total: u64, available: u64) {
        let mut state = self.state();
        state.reading = Some(MemoryReading { total, available });
        state.trim();
    }

    /// A seat for a process of `entry`'s runtime in the directory of
    /// `account`, idle from now; the oldest is told to close when the machine's
    /// last report showed it short of memory and no close answered it yet.
    pub fn seat(self: &Arc<Self>, entry: &str, account: Option<&str>, idle: Idle) -> Seat {
        let close = CancellationToken::new();
        let mut state = self.state();
        let id = state.taken;
        state.taken += 1;
        state.seats.push_back(SeatRecord {
            id,
            entry: entry.to_owned(),
            account: account.map(str::to_owned),
            idle,
            close: close.clone(),
        });
        state.trim();
        Seat {
            id,
            set: Arc::downgrade(self),
            close,
            until: Instant::now() + IDLE_FOR,
        }
    }

    /// Closes every process prepared for the provider entry `entry` in another
    /// account's directory than `active`'s, the entry's active account, as
    /// when that changed.
    ///
    /// Every user's shard follows the change, so one prepared again in the
    /// active account's directory, by a shard that followed it first, stays.
    pub fn close_prepared_of(&self, entry: &str, active: Option<&str>) {
        self.close_prepared_where(|seat| seat.entry == entry && seat.account.as_deref() != active);
    }

    /// Closes every process prepared on the machine, as when the account
    /// changes they were prepared before were missed.
    pub fn close_prepared(&self) {
        self.close_prepared_where(|_| true);
    }

    fn close_prepared_where(&self, closes: impl Fn(&SeatRecord) -> bool) {
        self.state().seats.retain(|seat| {
            let closed = seat.idle == Idle::Prepared && closes(seat);
            if closed {
                seat.close.cancel();
            }
            !closed
        });
    }
}

/// An idle process's place among its machine's; leaving it, when the process
/// is used or closed, frees it.
pub struct Seat {
    id: u64,
    set: Weak<IdleProcesses>,
    close: CancellationToken,
    /// When the process has been idle too long.
    until: Instant,
}

/// Why a seat says its process closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Closing {
    /// It was idle for five minutes.
    Unused,
    /// The machine needs its memory, or its account changed.
    Told,
}

impl Seat {
    /// Resolves when the process is to close, and says why.
    pub fn closing(&self) -> impl Future<Output = Closing> + 'static {
        let told = self.close.clone().cancelled_owned();
        let unused = tokio::time::sleep_until(self.until);
        async move {
            tokio::select! {
                () = told => Closing::Told,
                () = unused => Closing::Unused,
            }
        }
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        if let Some(set) = self.set.upgrade() {
            set.state().seats.retain(|seat| seat.id != self.id);
        }
    }
}

/// Logs that a process of `entry`'s, serving the session `node`, waiting as
/// `idle`, was closed after five idle minutes.
pub fn log_unused(entry: &str, node: &str, idle: Idle) {
    tracing::info!(
        event = "subscription_cli_process.idle_closed",
        provider = %entry,
        node,
        process = idle.as_str(),
        reason = "unused",
        ms = u64::try_from(IDLE_FOR.as_millis()).unwrap_or(u64::MAX),
        "an idle CLI process was closed"
    );
}

/// A process a runtime keeps between its session's actions.
pub trait KeptProcess: 'static {
    /// The session it serves, which the logs name.
    fn node(&self) -> String;

    /// Closes it, SIGTERM first, and waits for its end.
    fn close(self) -> LocalBoxFuture<'static, ()>;
}

/// A runtime's process kept from its last action, seated idle until the next
/// run takes it; meanwhile its seat may close it.
pub struct Kept<T> {
    live: Rc<RefCell<Option<T>>>,
    _closer: AbortOnDropHandle<()>,
}

impl<T: KeptProcess> Kept<T> {
    /// Seats `live`, a process of `entry`'s runtime in the directory of
    /// `account`, which no action uses any more, among the idle processes of
    /// its machine, `idle`.
    pub fn seat(idle: &Arc<IdleProcesses>, entry: &str, account: Option<&str>, live: T) -> Self {
        let seat = idle.seat(entry, account, Idle::Kept);
        let live = Rc::new(RefCell::new(Some(live)));
        let closer = {
            let live = live.clone();
            let entry = entry.to_owned();
            let closing = seat.closing();
            tokio::task::spawn_local(async move {
                let closing = closing.await;
                drop(seat);
                let Some(live) = live.borrow_mut().take() else {
                    return;
                };
                if closing == Closing::Unused {
                    log_unused(&entry, &live.node(), Idle::Kept);
                }
                // A close of its own, which a run taking the process
                // meanwhile cannot cut short.
                tokio::task::spawn_local(live.close());
            })
        };
        Self {
            live,
            _closer: AbortOnDropHandle::new(closer),
        }
    }

    /// The process, which leaves its seat; none when its seat closed it.
    pub fn take(self) -> Option<T> {
        self.live.borrow_mut().take()
    }

    /// What `read` reads of the process while it is still kept; none when its
    /// seat closed it.
    pub fn read<R>(&self, read: impl FnOnce(&T) -> R) -> Option<R> {
        self.live.borrow().as_ref().map(read)
    }
}

/// A runtime's one kept process: held while its session's action goes on,
/// seated idle once the action ended, and the hold of the machine for the
/// action, from its first request to its end, across the tool calls between
/// its requests, so that a process waiting on a long tool keeps its machine
/// awake (`crates/backend-cloud/src/lib.rs`).
pub struct ProcessSlot<T> {
    live: Option<T>,
    kept: Option<Kept<T>>,
    action: Option<WorkLease>,
}

impl<T> Default for ProcessSlot<T> {
    fn default() -> Self {
        Self {
            live: None,
            kept: None,
            action: None,
        }
    }
}

impl<T: KeptProcess> ProcessSlot<T> {
    /// A request of the session's action: the machine is held from now to
    /// the action's end.
    pub fn act(&mut self, placement: &dyn Placement) {
        if self.action.is_none() {
            self.action = Some(placement.work());
        }
    }

    /// The kept process, whether its action goes on or not; none when there
    /// is none or its seat closed it.
    pub fn take(&mut self) -> Option<T> {
        self.live.take().or_else(|| self.kept.take().and_then(Kept::take))
    }

    /// Keeps `live` while the action goes on.
    pub fn keep(&mut self, live: T) {
        self.live = Some(live);
    }

    /// What `read` reads of the kept process; none when there is none.
    pub fn read<R>(&self, read: impl FnOnce(&T) -> R) -> Option<R> {
        match (&self.live, &self.kept) {
            (Some(live), _) => Some(read(live)),
            (None, Some(kept)) => kept.read(read),
            (None, None) => None,
        }
    }

    /// The action ended: the machine is no longer held for it, and the
    /// process kept from its last run is seated idle among the processes of
    /// `placement`'s machine, as one of `entry`'s runtime in the directory of
    /// `account`.
    pub fn idle(&mut self, placement: &dyn Placement, entry: &str, account: Option<&str>) {
        self.action = None;
        if let Some(live) = self.live.take() {
            self.kept = Some(Kept::seat(&placement.idle(), entry, account, live));
        }
    }

    /// Lets the machine go and closes the kept process, SIGTERM first.
    pub async fn close(&mut self) {
        self.action = None;
        if let Some(live) = self.take() {
            live.close().await;
        }
    }
}
