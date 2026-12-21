//! The rate of calls the schedules' URLs take (`/hooks/<id>`), which the
//! edge counts before it finds the user's core.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use jush_shared_types::ScheduleId;

/// The calls a URL takes a minute, the refused ones included; more are
/// answered 429.
///
/// Bounded because the URL is public: anyone who knows it can call, and each
/// call may start a run.
pub const CALLS_PER_MINUTE: u32 = 30;

const MINUTE: Duration = Duration::from_secs(60);

/// The client addresses whose calls of unknown URLs are counted at once;
/// past it, the address counted longest ago is forgotten.
///
/// Bounded because the callers are held in memory and anyone can add one.
const UNKNOWN_CALLERS: usize = 4096;

/// A minute's count of calls, from its first.
#[derive(Clone, Copy)]
struct Window {
    start: Instant,
    calls: u32,
}

impl Window {
    /// Counts a call at `now`; false when it is over the limit.
    fn admit(&mut self, now: Instant) -> bool {
        if now.duration_since(self.start) >= MINUTE {
            *self = Self { start: now, calls: 0 };
        }
        self.calls = self.calls.saturating_add(1);
        self.calls <= CALLS_PER_MINUTE
    }
}

/// The calls the URLs took this minute: each schedule's in a window of
/// its own, which its deletion drops; a URL no schedule has, by the
/// address it was called from, of a bounded number of addresses.
#[derive(Default)]
pub struct HookLimits(Mutex<Limits>);

#[derive(Default)]
struct Limits {
    known: HashMap<ScheduleId, Window>,
    unknown: HashMap<Option<IpAddr>, Window>,
    /// The addresses of `unknown` in the order they were first counted.
    order: VecDeque<Option<IpAddr>>,
}

impl HookLimits {
    /// Counts a call of the schedule `id`; false when it is over the limit.
    pub fn admit_known(&self, id: &ScheduleId, now: Instant) -> bool {
        let mut limits = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        limits
            .known
            .entry(id.clone())
            .or_insert(Window { start: now, calls: 0 })
            .admit(now)
    }

    /// Drops the window of the deleted schedule `id`.
    pub fn forget(&self, id: &ScheduleId) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).known.remove(id);
    }

    /// Counts a call of a URL no schedule has from `client`; false when
    /// it is over the limit.
    pub fn admit_unknown(&self, client: Option<IpAddr>, now: Instant) -> bool {
        let mut limits = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if !limits.unknown.contains_key(&client) {
            if limits.order.len() >= UNKNOWN_CALLERS
                && let Some(oldest) = limits.order.pop_front()
            {
                limits.unknown.remove(&oldest);
            }
            limits.order.push_back(client);
        }
        limits
            .unknown
            .entry(client)
            .or_insert(Window { start: now, calls: 0 })
            .admit(now)
    }
}
