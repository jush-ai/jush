//! When the rate control probes its path, as libwebrtc's probe controller
//! (`probe_controller.cc`) does for a screen share:
//!
//! - With a view's first picture, two probes at 3 and 6 times the estimate.
//! - While the last probe finds the path carries at least 70% of its rate,
//!   another at twice what it found.
//! - While the sender is application-limited (`bwe::alr`), a probe at twice
//!   the estimate 5 seconds after it became so or after the last probe,
//!   whichever is later, sent after a picture, which probes further as the
//!   first ones do. Unlike a video track with a standing allocation, a
//!   full-size, full-rate screen only asks for more when its recent pictures
//!   cost at least as much as the burst. Otherwise, or near the codec limit,
//!   a small check looks for a slower path before motion resumes. The search
//!   it replaced can start as soon as the pictures need it.
//! - After a large drop: when the estimate fell below 66% of what it was and
//!   the path recovers within 5 seconds, while the sender is
//!   application-limited or was until 3 seconds ago, one probe at 85% of the
//!   estimate before the drop, at most every 5 seconds. A drop a still
//!   picture's next to nothing caused comes back at once; one the path
//!   caused fails its probe and stays.
//! - No probe above the codec level's bit rate, which no encoder is asked for.
//!
//! A text's pictures rarely spend their budget, and the delay-based estimate
//! rises only to 1.5 times what they spend, so without probes it stays where
//! it started even on a loopback path. A probe is padding sent at its rate
//! for up to 15 ms, in at least 5 chunks, which the page acknowledges and drops
//! (`bwe::probe` measures it). A still screen sends no pictures, so it sends
//! no periodic probes either.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use jush_live_view_protocol::{CHUNK_BYTES, VIDEO_MAX_BITRATE};

use crate::{
    bwe::{Bitrate, alr, probe::{ProbeCluster, Purpose}},
    rate::INITIAL_BITRATE,
};

/// The first probes, as multiples of the estimate.
const START: [f64; 2] = [3.0, 6.0];
/// The share of its rate a probe must find for the next to follow.
const FURTHER_THRESHOLD: f64 = 0.7;
/// The next probe's rate, as a multiple of what the last found.
const FURTHER_SCALE: f64 = 2.0;
/// How long a probe's result is waited for before probing on stops.
const RESULT_WAIT: Duration = Duration::from_secs(1);
/// How long after the sender became application-limited, or after the last
/// probe, a periodic probe follows.
const ALR_INTERVAL: Duration = Duration::from_secs(5);
/// A probe's rate while the sender is application-limited, as a multiple of
/// the estimate.
const ALR_SCALE: f64 = 2.0;
/// An estimate below this share of the one before is a large drop.
const DROP_THRESHOLD: f64 = 0.66;
/// How long after a large drop a recovery probes back.
const DROP_TIMEOUT: Duration = Duration::from_secs(5);
/// How long after the sender stopped being application-limited a recovery
/// still probes back.
const ALR_ENDED_TIMEOUT: Duration = Duration::from_secs(3);
/// The least time between two probes back after a drop.
const DROP_PROBE_INTERVAL: Duration = Duration::from_secs(5);
/// The probe back's rate, as a share of the estimate before the drop.
const AFTER_DROP: f64 = 0.85;
/// The share of a probe's rate it is expected to find at the least.
const PROBE_UNCERTAINTY: f64 = 0.05;
/// How long a probe sends at its rate.
const DURATION: Duration = Duration::from_millis(15);
/// The fewest chunks a probe takes, so that its measure counts
/// (`bwe::probe` needs 4 of them received).
const MIN_CHUNKS: usize = 5;

/// What can trigger another probe after the most recent one.
#[derive(Debug, Default)]
enum Next {
    #[default]
    Periodic,
    Result(Instant),
    Confirm { at: Instant, rate: Bitrate },
}

/// A quiet picture can defer a search across a check and its confirmation.
/// A falling estimate can make the same picture look busy, and a delayed
/// page can spoil the search itself. In either case only a recovery signal
/// from the delay controller can give motion another chance.
#[derive(Debug, Default)]
enum DeferredSearch {
    #[default]
    None,
    OnMotion,
    OnRecovery(Instant),
}

/// When the rate control probes, and the probes planned.
#[derive(Debug, Default)]
pub(crate) struct Probes {
    next_id: u32,
    last_picture: Option<Instant>,
    /// Picture bytes over the sender's budget window, exponentially weighted.
    picture_bytes: f64,
    deferred: DeferredSearch,
    next: Next,
    /// When the last probe was planned.
    last_probe: Option<Instant>,
    /// The estimate as it last was.
    estimate: Option<Bitrate>,
    /// The last large drop: when, and the estimate before it.
    drop: Option<(Instant, Bitrate)>,
    /// When a recovery last allowed a probe.
    probed_back: Option<Instant>,
    planned: VecDeque<ProbeCluster>,
}

impl Probes {
    /// A picture's chunk left at `now`. A reduced frame rate or resolution
    /// needs a chance to recover even when the screen is nearly still.
    pub fn picture(&mut self, now: Instant, bytes: usize, reduced: bool, estimate: Bitrate, limited: Option<Instant>) {
        let Some(last) = self.last_picture.replace(now) else {
            self.picture_bytes = bytes as f64;
            for scale in START {
                self.plan(estimate * scale, Purpose::Search, now);
            }
            return;
        };
        // The sender can be idle for minutes between two chunks. Age the
        // pictures, not the padding: a probe must never justify the next one.
        let elapsed = now.saturating_duration_since(last).as_secs_f64();
        self.picture_bytes = self.picture_bytes * (-elapsed / alr::WINDOW.as_secs_f64()).exp() + bytes as f64;
        self.expire(now);
        if self.probing() {
            return;
        }
        if let Next::Confirm { at, rate } = self.next {
            if now < at {
                return;
            }
            if now.saturating_duration_since(at) < DROP_TIMEOUT {
                self.plan(estimate.min(rate), Purpose::ConfirmDrop, now);
                return;
            }
            self.next = Next::Periodic;
        }
        let target = (estimate * ALR_SCALE).min(Self::ceiling());
        let can_grow = estimate < Self::ceiling() * (1.0 - PROBE_UNCERTAINTY);
        let busy = self.picture_bytes >= (target * DURATION).as_bytes_f64();
        // Motion can consume the spare capacity before the next periodic probe.
        let resumed = busy && matches!(self.deferred, DeferredSearch::OnMotion);
        let due = limited.is_some_and(|since| {
            now >= self.last_probe.map_or(since, |last| last.max(since)) + ALR_INTERVAL
        });
        if can_grow && (resumed || (due && (reduced || busy))) {
            self.plan(target, Purpose::Search, now);
            if resumed {
                self.deferred = DeferredSearch::OnRecovery(now);
            }
        } else if due {
            self.plan(estimate, Purpose::CheckForDrop, now);
            if can_grow {
                self.deferred = DeferredSearch::OnMotion;
            }
        }
    }

    /// A small check cannot measure the peak. Only two large drops relative
    /// to the actual send rate say the path slowed, rather than the page's
    /// main thread briefly falling behind while it received one burst.
    pub fn measurement(&mut self, cluster: &ProbeCluster, sent: Bitrate, measured: Bitrate, now: Instant) -> bool {
        if !matches!(cluster.purpose, Purpose::CheckForDrop | Purpose::ConfirmDrop) {
            return true;
        }
        if cluster.id != self.next_id {
            return false;
        }
        self.next = Next::Periodic;
        if measured >= sent.min(cluster.target) * DROP_THRESHOLD || self.estimate.is_some_and(|rate| measured >= rate) {
            return false;
        }
        if cluster.purpose == Purpose::CheckForDrop {
            self.next = Next::Confirm { at: now + RESULT_WAIT, rate: measured * ALR_SCALE };
            return false;
        }
        self.deferred = DeferredSearch::None;
        true
    }

    /// The estimate is `estimate` at `now`.
    pub fn estimate(&mut self, estimate: Bitrate, now: Instant) {
        if let Some(before) = self.estimate {
            if estimate < before && matches!(self.deferred, DeferredSearch::OnMotion) {
                self.deferred = DeferredSearch::OnRecovery(now);
            }
            if estimate < before * DROP_THRESHOLD {
                self.drop = Some((now, before));
            }
        }
        self.estimate = Some(estimate);
    }

    /// The path recovered from an overuse at `now`; `limited` says whether
    /// the sender is application-limited, `limited_until` when it last
    /// stopped being so.
    pub fn recovered(&mut self, now: Instant, limited: bool, limited_until: Option<Instant>) {
        self.expire(now);
        if self.probed_back.is_some_and(|at| now.saturating_duration_since(at) <= DROP_PROBE_INTERVAL) {
            return;
        }
        if let DeferredSearch::OnRecovery(since) = self.deferred
            && now.saturating_duration_since(since) < DROP_TIMEOUT
        {
            self.deferred = DeferredSearch::OnMotion;
            self.probed_back = Some(now);
            return;
        }
        let (Some((dropped, before)), Some(estimate)) = (self.drop, self.estimate) else {
            return;
        };
        let lately_limited = limited_until.is_some_and(|until| now.saturating_duration_since(until) < ALR_ENDED_TIMEOUT);
        if !(limited || lately_limited) || self.probing() {
            return;
        }
        let back = before * AFTER_DROP;
        if back.as_f64() * (1.0 - PROBE_UNCERTAINTY) > estimate.as_f64()
            && now.saturating_duration_since(dropped) < DROP_TIMEOUT
        {
            self.probed_back = Some(now);
            self.plan(back, Purpose::Recovery, now);
        }
    }

    /// Probe `cluster` found the path carries `measured` at `now`.
    pub fn result(&mut self, cluster: &ProbeCluster, measured: Bitrate, now: Instant) {
        if cluster.id != self.next_id || !matches!(self.next, Next::Result(_)) {
            return;
        }
        self.next = Next::Periodic;
        if measured >= cluster.target * FURTHER_THRESHOLD && cluster.target < Self::ceiling() {
            self.plan(measured * FURTHER_SCALE, Purpose::Search, now);
        }
    }

    /// The next probe to send.
    pub fn take(&mut self) -> Option<ProbeCluster> {
        self.planned.pop_front()
    }

    /// Whether a probe is planned or its result awaited.
    fn probing(&self) -> bool {
        matches!(self.next, Next::Result(_)) || !self.planned.is_empty()
    }

    /// Stops waiting for a result that is late at `now`.
    fn expire(&mut self, now: Instant) {
        if matches!(self.next, Next::Result(until) if now >= until) {
            self.next = Next::Periodic;
        }
    }

    fn ceiling() -> Bitrate {
        Bitrate::bps(u64::from(VIDEO_MAX_BITRATE))
    }

    /// Plans a probe at `rate`, at most the codec level's. Any probe puts
    /// the next periodic one [`ALR_INTERVAL`] off, so that a periodic probe
    /// at a dropped estimate does not follow a probe back at once.
    fn plan(&mut self, rate: Bitrate, purpose: Purpose, now: Instant) {
        self.last_probe = Some(now);
        let target = rate.min(Self::ceiling());
        // Probe at the estimate: a lower rate misses a drop above it. Limit
        // the first check to the bytes of the smaller startup probe. Confirm
        // over the full span: a relay can batch two short bursts alike.
        let bytes = match purpose {
            Purpose::CheckForDrop => target.min(Bitrate::bps(u64::from(INITIAL_BITRATE)) * START[0]) * DURATION,
            _ => target * DURATION,
        };
        if purpose != Purpose::ConfirmDrop {
            self.deferred = DeferredSearch::None;
        }
        let chunks = (bytes.as_bytes_usize().div_ceil(CHUNK_BYTES)).max(MIN_CHUNKS);
        self.next_id = self.next_id.wrapping_add(1);
        self.planned.push_back(ProbeCluster {
            id: self.next_id,
            purpose,
            target,
            chunks,
            bytes,
        });
        self.next = match purpose {
            Purpose::Search | Purpose::CheckForDrop | Purpose::ConfirmDrop => Next::Result(now + RESULT_WAIT),
            Purpose::Recovery => Next::Periodic,
        };
    }
}
