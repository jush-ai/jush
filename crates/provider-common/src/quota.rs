//! The vendor quota of a subscription account.
//!
//! The module holds:
//!
//! - a family's quota source, which probes the vendor's usage endpoint and
//!   reads the quota a live response reports;
//! - the account's snapshot store;
//! - the one merge both paths update the snapshot by;
//! - the helpers a source reads a vendor's windows with.
//!
//! The snapshot's shape is `core`'s, because the web app receives it.
//!
//! Every probe is free: it reads a usage endpoint and spends no inference. That
//! matters most when the limit is reached, since a request is then refused and
//! a probe that needed one could not say why. An observation costs nothing
//! extra and never fails a request: a response it cannot read is ignored.
//!
//! A snapshot is information for the user, for an agent that asks
//! (`jush providers accounts list`) and for choosing an account under rotation.
//! Inference admission never reads it, and no prompt holds it. A window the
//! vendor does not report is absent, never a made-up percentage.
//!
//! An account is probed one probe at a time, through the gate every provider
//! of the account shares ([`ProbeGate`]): a probe asked while another runs
//! answers what that one answered. A vendor refuses a usage endpoint read too
//! often, and a refusal makes a failing account's snapshot stay old, which
//! would have the backend's own probes ask again at every account choice. So
//! a routine probe waits after each attempt, longer after each failure in a
//! row ([`routine_wait`]); the user's Refresh usage does not wait.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use jush_shared_types::{
    Clock, Metered, QuotaPlan, QuotaSeverity, QuotaSnapshot, QuotaWindow, SnapshotSource, Timestamp,
    images_window_id,
};
use futures_util::{Stream, StreamExt, future::BoxFuture};
use http::{HeaderMap, StatusCode};

/// The quota of the one account a provider stands for.
///
/// Its probes and observations read and write that account's snapshot only, so
/// a request that outlives a change of the active account still credits the
/// account that made it.
pub struct ProviderQuota {
    source: Box<dyn QuotaSource>,
    store: Arc<dyn QuotaSnapshotStore>,
    clock: Arc<dyn Clock>,
}

impl ProviderQuota {
    /// Connects a family's quota source to the account's snapshot store.
    pub fn new(
        source: Box<dyn QuotaSource>,
        store: Arc<dyn QuotaSnapshotStore>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            source,
            store,
            clock,
        }
    }

    /// The account's kept snapshot. Reading it never probes.
    pub fn latest(&self) -> Option<Arc<QuotaSnapshot>> {
        self.store.latest()
    }

    /// Follows a subscription run before the ledger takes its reports. Only
    /// this call's own windows count: a concurrent probe can finish before
    /// the vendor charges for this answer.
    pub fn follow<'a>(&self, events: impl Stream<Item = crate::ProviderEvent> + 'a) -> crate::ProviderRun<'a> {
        use crate::{CallEvent, ErrorCode, ProviderEvent};

        if self.probe_cost() != Some(ProbeCost::Free) {
            return events.boxed_local();
        }
        let store = self.store.clone();
        async_stream::stream! {
            let mut events = std::pin::pin!(events);
            let mut reported = Vec::new();
            let mut tools = false;
            while let Some(event) = events.next().await {
                match &event {
                    ProviderEvent::Call(CallEvent::Started) => reported.clear(),
                    ProviderEvent::Call(CallEvent::Observed(windows)) => {
                        reported.extend(windows.iter().filter(|w| w.used_percent.is_some()).map(|w| w.id.clone()));
                    }
                    ProviderEvent::ToolCall(_) => tools = true,
                    ProviderEvent::Response(_) => {
                        tools = false;
                        store.after_use(&reported);
                    }
                    ProviderEvent::Error(failure) => {
                        tools = false;
                        if failure.code == Some(ErrorCode::UsageLimit) {
                            store.after_use(&reported);
                        }
                    }
                    _ => {}
                }
                yield event;
            }
            // A CLI can end at a batch of tools without a Response. Other
            // transports can report limits after the last tool in the batch.
            if tools {
                store.after_use(&reported);
            }
        }.boxed_local()
    }

    /// When the account can be used again for what `metered` says after a
    /// usage limit received at `received_at`, as its kept snapshot says.
    ///
    /// It is the latest reset still to come among the windows that count for
    /// it and that it shows used up, since a request succeeds only once every
    /// one has reset; `None` when it shows none.
    pub fn used_up_until(&self, metered: Metered, received_at: Timestamp) -> Option<Timestamp> {
        self.latest()?
            .windows
            .iter()
            .filter(|window| window.counts_for(metered))
            .filter(|window| window.used_percent.is_some_and(|used| used >= 100.0))
            .filter_map(|window| window.resets_at)
            .filter(|reset| *reset > received_at)
            .max()
    }

    /// What a probe of the account costs; `None` when the family cannot
    /// probe.
    pub fn probe_cost(&self) -> Option<ProbeCost> {
        self.source.probe_cost()
    }

    /// Asks the vendor's usage endpoint about the account and merges the answer
    /// into its snapshot, one probe of the account at a time, under the wait
    /// of a routine probe for `ask`.
    ///
    /// The probe sets the plan and the account label and replaces the windows
    /// it names whose value comes from a request that started no later than the
    /// probe. A family whose probe would spend an inference request is never
    /// probed. A probe asked while another of the account ran answers what
    /// that one answered, and reads nothing itself.
    pub async fn probe(&self, ask: ProbeAsk) -> Result<Arc<QuotaSnapshot>, QuotaError> {
        match self.source.probe_cost() {
            None => return Err(QuotaError::Unsupported),
            Some(ProbeCost::Inference) => return Err(QuotaError::RequiresInference),
            Some(ProbeCost::Free) => {}
        }
        let gate = self.store.gate();
        let ended = gate.ended.load(Ordering::Acquire);
        let mut last = gate.last.lock().await;
        if gate.ended.load(Ordering::Acquire) != ended
            && let Some(attempt) = last.as_ref()
        {
            return attempt.outcome.clone();
        }
        let requested_at = self.clock.now();
        if ask == ProbeAsk::Routine
            && let Some(attempt) = last.as_ref()
        {
            let until = attempt.waits_until();
            if requested_at < until {
                return Err(QuotaError::Waiting { until, failed: attempt.outcome.clone().err().map(Box::new) });
            }
        }
        let outcome = self.read(requested_at, ask).await;
        // A device that runs nothing now read nothing, and leaves the
        // account's wait as it was.
        if matches!(outcome, Err(QuotaError::Stopped)) {
            return outcome;
        }
        let failures = match (&outcome, last.as_ref()) {
            (Ok(_), _) => 0,
            (Err(_), previous) => previous.map_or(0, |attempt| attempt.failures) + 1,
        };
        *last = Some(Attempt {
            started: requested_at,
            failures,
            outcome: outcome.clone(),
        });
        gate.ended.fetch_add(1, Ordering::Release);
        outcome
    }

    /// One read of the vendor's usage endpoint, started at `requested_at`,
    /// merged into the account's snapshot, within `PROBE_LIMIT`.
    async fn read(&self, requested_at: Timestamp, ask: ProbeAsk) -> Result<Arc<QuotaSnapshot>, QuotaError> {
        let reading = tokio::time::timeout(PROBE_LIMIT, self.source.probe(ask))
            .await
            .map_err(|_| {
                QuotaError::Unavailable(format!(
                    "the usage read did not end within {} seconds",
                    PROBE_LIMIT.as_secs()
                ))
            })??;
        let observed_at = self.clock.now();
        let mut reading = Some(reading);
        Ok(self.store.update(&mut |previous| {
            // The store calls the merge once; a second call would find the
            // reading taken and merge an empty one.
            let reading = reading.take().unwrap_or_default();
            merge(previous, Update::Probe(reading), requested_at, observed_at)
        }))
    }

    /// Merges the windows a live response reports into the account's snapshot,
    /// keeping its plan and label, and answers them.
    ///
    /// The answered windows are what the call's usage ledger row keeps
    /// (`crates/core-store/src/usage.rs`). `requested_at` is when the
    /// inference request whose response it reads started: a window whose value
    /// comes from a request that started later keeps it. A response the source
    /// cannot read changes nothing and answers none, and observing never fails
    /// the request.
    pub fn observe(
        &self,
        observation: Observation<'_>,
        requested_at: Timestamp,
    ) -> Option<Vec<QuotaWindow>> {
        let report = self.reported(observation)?;
        let windows = report.windows.clone();
        let observed_at = self.clock.now();
        let mut merged = Some(report);
        self.store.update(&mut |previous| {
            let report = merged.take().unwrap_or_default();
            merge(previous, Update::Observation(report), requested_at, observed_at)
        });
        Some(windows)
    }

    /// The windows `observation` reports, without merging them into the
    /// snapshot, for a provider that merged them as it read the response
    /// and reports them to the usage ledger later.
    pub fn windows(&self, observation: Observation<'_>) -> Option<Vec<QuotaWindow>> {
        self.reported(observation).map(|report| report.windows)
    }

    /// What `observation` reports, as the account's image windows when it
    /// answers an image: the same headers there describe the image limit, not
    /// the account's own.
    fn reported(&self, observation: Observation<'_>) -> Option<ObservedWindows> {
        let report = self.source.observe(observation)?;
        let images = matches!(observation, Observation::Response { metered: Metered::Images, .. });
        if !images {
            return Some(report);
        }
        Some(ObservedWindows {
            windows: report.windows.into_iter().map(QuotaWindow::of_images).collect(),
            absent: report.absent.iter().map(|id| images_window_id(id)).collect(),
        })
    }

    /// [`Self::observe`] as the run's event for the usage ledger, none when
    /// the response reported no window.
    pub fn observed(
        &self,
        observation: Observation<'_>,
        requested_at: Timestamp,
    ) -> Option<crate::ProviderEvent> {
        let windows = self
            .observe(observation, requested_at)
            .filter(|windows| !windows.is_empty())?;
        Some(crate::ProviderEvent::Call(crate::CallEvent::Observed(windows)))
    }
}

/// How a family reads its vendor's quota.
pub trait QuotaSource: Send + Sync {
    /// What a probe costs; `None` when the family cannot probe.
    fn probe_cost(&self) -> Option<ProbeCost>;

    /// Asks the vendor's usage endpoint about the account, for `ask`.
    fn probe(&self, ask: ProbeAsk) -> BoxFuture<'_, Result<ProbeReading, QuotaError>>;

    /// The windows a live response reports. It is pure and never fails a
    /// run: a response it cannot read gives `None`.
    fn observe(&self, observation: Observation<'_>) -> Option<ObservedWindows>;
}

/// The windows a live response reports: the ones it states, and the ids of
/// the ones it states do not exist, which leave the snapshot.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ObservedWindows {
    pub windows: Vec<QuotaWindow>,
    pub absent: Vec<String>,
}

impl From<Vec<QuotaWindow>> for ObservedWindows {
    fn from(windows: Vec<QuotaWindow>) -> Self {
        Self {
            windows,
            absent: Vec::new(),
        }
    }
}

/// What a probe costs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeCost {
    /// It reads a usage endpoint and spends no inference.
    Free,
    /// It spends an inference request, which Jush never runs as a probe.
    Inference,
}

/// A live response that may carry quota.
#[derive(Debug, Clone, Copy)]
pub enum Observation<'a> {
    /// An HTTP response of the vendor's service, a refusal included, to a
    /// request for what `metered` says: the windows of an image's answer
    /// are the account's image windows.
    Response {
        status: StatusCode,
        headers: &'a HeaderMap,
        metered: Metered,
    },
    /// A JSON event from a response stream or a CLI's output.
    Event(&'a serde_json::Value),
}

/// What a probe read about the account.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProbeReading {
    pub plan: Option<QuotaPlan>,
    pub account_label: Option<String>,
    pub windows: Vec<QuotaWindow>,
    /// The ids of the windows the vendor states do not exist, which leave
    /// the snapshot; a window the probe does not mention stays.
    pub absent: Vec<String>,
}

/// How long one read may hold the account's probe gate. Every probe of the
/// account waits behind it, Smart's choice of an account among them, so a
/// read that never ends must not hold them for good; twice Claude Code's
/// own limit on its usage request, whose process must start first.
const PROBE_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

/// Who asks for a probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeAsk {
    /// The user's Refresh usage, which never waits for the account's wait:
    /// it reads, or answers what a probe in progress as it was asked read.
    User,
    /// The backend's own, for Smart's choice or after use or a reset. It
    /// runs only once the account's wait has passed.
    Routine,
}

/// How long a routine probe waits after an attempt that ended `failures`
/// failures in a row: 5 minutes after a success, as Smart reads a snapshot
/// older than that again; 5, 10, 20 and 40 minutes after failures, then 60.
/// An hour is the longest Claude Code's CLI keeps a refused usage read before
/// it asks the vendor again: waiting longer would only leave the snapshot
/// older.
pub fn routine_wait(failures: u32) -> std::time::Duration {
    const FIRST: std::time::Duration = std::time::Duration::from_secs(5 * 60);
    const LONGEST: std::time::Duration = std::time::Duration::from_secs(60 * 60);
    let doublings = failures.saturating_sub(1).min(8);
    FIRST.saturating_mul(1 << doublings).min(LONGEST)
}

/// The probes of one account, shared by every provider of the account: one
/// runs at a time, and the last attempt sets when a routine one may run.
#[derive(Debug, Default)]
pub struct ProbeGate {
    /// The attempts that ended, which a probe that waited for the gate reads
    /// to tell whether one ran meanwhile.
    ended: AtomicU64,
    /// Held for the length of a probe.
    last: tokio::sync::Mutex<Option<Attempt>>,
}

impl ProbeGate {
    /// Includes a probe in progress, once it finishes. Its failure counts
    /// too: a new use, not the same one, can trigger another attempt.
    pub async fn attempted_since(&self, since: Timestamp) -> bool {
        self.last.lock().await.as_ref().is_some_and(|last| last.started >= since)
    }
}

/// An account's last probe that read its vendor.
#[derive(Debug)]
struct Attempt {
    started: Timestamp,
    /// Failures in a row, this one included; none after a success.
    failures: u32,
    outcome: Result<Arc<QuotaSnapshot>, QuotaError>,
}

impl Attempt {
    /// When a routine probe may read again.
    fn waits_until(&self) -> Timestamp {
        let wait = i64::try_from(routine_wait(self.failures).as_millis()).unwrap_or(i64::MAX);
        Timestamp::from_millisecond(self.started.as_millisecond().saturating_add(wait)).unwrap_or(self.started)
    }
}

/// Why a probe failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum QuotaError {
    /// A routine probe met the account's wait, which ends at `until`: it read
    /// nothing. `failed` is why the attempt it waits after failed, if it did.
    #[error("{}the account's usage is read again after {until}", failed.as_ref().map(|failed| format!("{failed}; ")).unwrap_or_default())]
    Waiting { until: Timestamp, failed: Option<Box<QuotaError>> },
    /// The family has no usage endpoint to probe.
    #[error("this provider cannot read its usage")]
    Unsupported,
    /// The family cannot probe without spending an inference request.
    #[error("reading this provider's usage requires an inference request")]
    RequiresInference,
    #[error("{0}")]
    Unauthenticated(String),
    /// The usage endpoint did not answer, or refused.
    #[error("{0}")]
    Unavailable(String),
    /// The usage endpoint answered with a payload that cannot be read.
    #[error("{0}")]
    Invalid(String),
    /// A routine probe found no runner serving the account's device, which
    /// only a request or the user's own reading starts: it read nothing.
    #[error("the account's device runs nothing now")]
    Stopped,
}

/// Where an account's snapshot is kept.
pub trait QuotaSnapshotStore: Send + Sync {
    fn latest(&self) -> Option<Arc<QuotaSnapshot>>;

    /// Reads, merges and writes the account's snapshot as one step, so that a
    /// probe and an observation that arrive together both land. `next` is
    /// called once.
    fn update(
        &self,
        next: &mut dyn FnMut(Option<&QuotaSnapshot>) -> QuotaSnapshot,
    ) -> Arc<QuotaSnapshot>;

    /// Schedules a read for missing plan windows after inference. A login
    /// has no registered account to read again.
    fn after_use(&self, _reported: &[String]) {}

    /// The account's probe gate, the same for every provider of the account.
    fn gate(&self) -> Arc<ProbeGate>;
}

/// A snapshot store held in memory, such as for a provider built during a
/// login, whose account has no record yet, and for tests.
#[derive(Debug, Default)]
pub struct MemorySnapshots {
    /// A `std` mutex: probes and observations arrive from any thread, and
    /// the merge under it never awaits.
    latest: Mutex<Option<Arc<QuotaSnapshot>>>,
    gate: Arc<ProbeGate>,
}

impl MemorySnapshots {
    pub fn new() -> Self {
        Self::default()
    }
}

impl QuotaSnapshotStore for MemorySnapshots {
    fn latest(&self) -> Option<Arc<QuotaSnapshot>> {
        self.latest
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn update(
        &self,
        next: &mut dyn FnMut(Option<&QuotaSnapshot>) -> QuotaSnapshot,
    ) -> Arc<QuotaSnapshot> {
        // A merge never panics halfway, so a poisoned lock holds a whole
        // snapshot.
        let mut latest = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
        let snapshot = Arc::new(next(latest.as_deref()));
        *latest = Some(snapshot.clone());
        snapshot
    }

    fn gate(&self) -> Arc<ProbeGate> {
        self.gate.clone()
    }
}

/// What updates a snapshot.
enum Update {
    Probe(ProbeReading),
    Observation(ObservedWindows),
}

/// The one merge both paths update a snapshot by.
///
/// - A probe sets the plan and the account label; an observation keeps them.
/// - Either removes the windows it states do not exist.
/// - Either replaces each window it names whose value comes from a request that
///   started no later than its own, `requested_at`, keeps the others, and adds
///   new ones after them in the order it read them.
/// - A window keeps the time of the request its value came from.
fn merge(
    previous: Option<&QuotaSnapshot>,
    update: Update,
    requested_at: Timestamp,
    observed_at: Timestamp,
) -> QuotaSnapshot {
    let (source, plan, account_label, windows, absent) = match update {
        Update::Probe(reading) => (
            SnapshotSource::Probe,
            reading.plan,
            reading.account_label,
            reading.windows,
            reading.absent,
        ),
        Update::Observation(report) => (
            SnapshotSource::Observation,
            previous.and_then(|snapshot| snapshot.plan.clone()),
            previous.and_then(|snapshot| snapshot.account_label.clone()),
            report.windows,
            report.absent,
        ),
    };
    let mut merged: Vec<QuotaWindow> = previous
        .map(|snapshot| snapshot.windows.clone())
        .unwrap_or_default();
    merged.retain(|kept| !absent.contains(&kept.id));
    for window in windows {
        let window = QuotaWindow {
            requested_at: Some(requested_at),
            ..window
        };
        match merged.iter_mut().find(|kept| kept.id == window.id) {
            // A request that started later already said more recently what
            // the window is: this response is older news that arrived last.
            Some(kept) if kept.requested_at.is_some_and(|kept| kept > requested_at) => {}
            Some(kept) => *kept = window,
            None => merged.push(window),
        }
    }
    QuotaSnapshot {
        observed_at,
        source,
        plan,
        account_label,
        windows: merged,
    }
}

/// A reported share used as a window's percentage: a share above 100 counts
/// as 100 and one below 0 as 0; `None` for a value that is not a finite
/// number.
pub fn clamp_used_percent(value: f64) -> Option<f64> {
    value.is_finite().then(|| value.clamp(0.0, 100.0))
}

/// The share of `limit` that `used` is, as a percentage; `None` unless the
/// limit is above zero.
pub fn used_percent_from_ratio(used: f64, limit: f64) -> Option<f64> {
    if !used.is_finite() || !limit.is_finite() || limit <= 0.0 {
        return None;
    }
    clamp_used_percent(used / limit * 100.0)
}

/// A window's severity by its share used: `critical` from 95, `warning`
/// from 80, `normal` below that, and none when the share is unknown.
pub fn severity(used_percent: Option<f64>) -> Option<QuotaSeverity> {
    let used = used_percent?;
    Some(if used >= 95.0 {
        QuotaSeverity::Critical
    } else if used >= 80.0 {
        QuotaSeverity::Warning
    } else {
        QuotaSeverity::Normal
    })
}

/// A reset time a vendor field states in Unix seconds, a fraction counted to
/// the millisecond; `None` for a value outside the range of times.
pub fn unix_seconds(seconds: f64) -> Option<Timestamp> {
    let milliseconds = (seconds * 1000.0).floor();
    // A finite value within i64 converts exactly enough for a time; the
    // range check of `from_millisecond` refuses the rest.
    if !milliseconds.is_finite() || milliseconds.abs() >= 9.0e15 {
        return None;
    }
    Timestamp::from_millisecond(milliseconds as i64).ok()
}

/// A plan as a vendor names it, shown with a capital first letter and its
/// underscores as spaces: `plus` reads `Plus`, `self_serve_business_usage_based`
/// reads `Self serve business usage based`.
pub fn plan_label(plan: &str) -> String {
    let words = plan.replace('_', " ");
    let mut characters = words.chars();
    match characters.next() {
        Some(first) => first.to_uppercase().chain(characters).collect(),
        None => words,
    }
}

/// A reset time a vendor field states as an RFC 3339 time, such as
/// `2026-08-21T10:45:24.951512+00:00`, to the millisecond; `None` for any
/// other text.
pub fn rfc3339(text: &str) -> Option<Timestamp> {
    let time: jiff::Timestamp = text.trim().parse().ok()?;
    Some(Timestamp::truncate(time))
}

/// A header read as a number: its trimmed text as a finite decimal number;
/// `None` when the header is absent, blank or not a number. Headers carry no
/// type, so a vendor that omits one or sends a word means no value.
pub fn header_number(headers: &HeaderMap, name: &str) -> Option<f64> {
    let text = headers.get(name)?.to_str().ok()?.trim();
    let number: f64 = text.parse().ok()?;
    number.is_finite().then_some(number)
}
