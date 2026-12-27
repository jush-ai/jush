//! Each subscription account's quota snapshot: held in memory by the process
//! that uses the account and written through to the account's record, so that
//! it outlives a rebuilt provider and a restart.
//!
//! A write that fails is logged. It costs at most a later probe.
//!
//! Whether an account can be used is what routes a request, so the pages are
//! told when it changes: when a snapshot is written, when an account is marked
//! used up and when the mark ends.
//!
//! After a request, a missing or partial report leaves one background read
//! pending per account. New uses advance the time it must cover without
//! pushing the read further away. No session or page has to stay open.
//!
//! A window's reset makes its snapshot old, and nothing else may read the
//! account again: nobody uses an idle one. So each account has a timer for
//! the earliest reset that would change what it shows, and 30 seconds after
//! it, the account is probed, and its new snapshot written and announced.
//!
//! - A reset changes what a window shows only when some of it was used and
//!   its value was read before the reset; a window the vendor keeps rolling
//!   while nothing is used is not waited for.
//! - A reset is read for once: a vendor that still reports a passed reset,
//!   or a probe that fails, leaves the snapshot until the account's next
//!   use, Smart's choice or Refresh usage. The process forgets it as it
//!   stops, so a failed read is tried once more after a restart.
//! - A probe that meets the wait of the account's probes reads nothing, and
//!   the reset is read for as the wait ends.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::Duration;

use jush_provider_common::quota::{ProbeGate, QuotaSnapshotStore};
use jush_shared_types::{Clock, QuotaKind, QuotaSnapshot, QuotaWindow, SnapshotSource, Timestamp};
use futures_util::FutureExt as _;
use jush_web_api_protocol::ids::{CredentialId, ProviderId};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::registry::ProviderRegistry;
use crate::store::{RegistryStore, StoredAccount};

type Account = (ProviderId, CredentialId);

/// How long after a window's reset its account is read again: a vendor
/// whose clock runs a little behind the server's has rolled the window over
/// by then, as CodexBar waits too.
const READ_AFTER_RESET: Duration = Duration::from_secs(30);

/// What a background usage read came to.
pub(crate) enum BackgroundRead {
    /// The probe wrote the account's new snapshot.
    Read,
    Failed,
    /// No read took place. The pending work remains until then.
    Waits(Timestamp),
    /// The account was removed or signed out: it is not read again.
    Gone,
}

/// The windows a usage probe reads, the plan's limits and credits: a rate in
/// a chat response says nothing about a credit balance, and a probe cannot
/// update an image window.
pub(crate) fn probed_windows(snapshot: Option<&QuotaSnapshot>) -> impl Iterator<Item = &QuotaWindow> {
    snapshot.into_iter().flat_map(|snapshot| &snapshot.windows)
        .filter(|window| !window.on_images() && matches!(window.kind, QuotaKind::Limit | QuotaKind::Credits))
}

/// Whether the snapshot's probed windows are all known and `reported`.
fn covers(snapshot: Option<&QuotaSnapshot>, reported: impl Fn(&QuotaWindow) -> bool) -> bool {
    let mut windows = probed_windows(snapshot).peekable();
    windows.peek().is_some() && windows.all(|window| window.used_percent.is_some() && reported(window))
}

#[derive(Default)]
struct AccountProbes {
    gate: Arc<ProbeGate>,
    /// The latest request the account's one background task must cover.
    pending: Option<Timestamp>,
}

/// The resets of `snapshot` that change what it shows: of windows with some
/// use, whose value was read before the reset and that no read at a reset
/// (`read`) has passed yet. An image window is left out: a probe does not
/// read it.
fn unread_resets(snapshot: &QuotaSnapshot, read: Option<Timestamp>) -> impl Iterator<Item = Timestamp> + '_ {
    snapshot
        .windows
        .iter()
        .filter(|window| !window.on_images())
        .filter(|window| window.used_percent.is_some_and(|used| used > 0.0))
        .filter_map(move |window| {
            let reset = window.resets_at?;
            let read_past = window.requested_at.is_some_and(|at| at >= reset)
                || read.is_some_and(|read| read >= reset);
            (!read_past).then_some(reset)
        })
}

/// What an account's timer for its windows' resets knows.
#[derive(Default)]
struct ResetWatch {
    /// When the account was last read for a reset: a reset at or before it
    /// is read past.
    read: Option<Timestamp>,
    /// The reset the account's timer waits for, with the timer's number,
    /// which an earlier timer set later replaces.
    timer: Option<(Timestamp, u64)>,
}

/// The snapshots of every account this process uses.
pub struct AccountQuotas {
    /// Where the snapshots are stored, and who is told when they change.
    store: Arc<dyn RegistryStore>,
    /// The edge's runtime, which outlives the shards: the record writes run
    /// there, wherever the update came from.
    edge: tokio::runtime::Handle,
    writes: TaskTracker,
    /// A `std` mutex: probes at the edge and observations on the shards
    /// update snapshots from several threads, and no section awaits. An
    /// account is held from its first use; `None` holds no snapshot yet.
    held: Mutex<HashMap<Account, Option<Arc<QuotaSnapshot>>>>,
    clock: Arc<dyn Clock>,
    /// The moments a mark lets an entry's accounts be used again that a
    /// timer waits for, each once.
    awaited: Mutex<HashSet<(ProviderId, Timestamp)>>,
    /// Each account's timer for its windows' resets.
    resets: Mutex<HashMap<Account, ResetWatch>>,
    /// Each account's probe gate, which every provider of the account built
    /// in this process shares; forgotten as the process stops.
    probes: Mutex<HashMap<Account, AccountProbes>>,
    /// The number of the next timer for a reset.
    timers: AtomicU64,
    /// The registry, which builds the account a timer probes; set once as
    /// the registry is made, which holds this.
    registry: OnceLock<Weak<ProviderRegistry>>,
    /// Ends the timers when the backend closes.
    stop: CancellationToken,
}

impl AccountQuotas {
    pub fn new(store: Arc<dyn RegistryStore>, edge: tokio::runtime::Handle, clock: Arc<dyn Clock>) -> Arc<Self> {
        Arc::new(Self {
            store,
            edge,
            writes: TaskTracker::new(),
            held: Mutex::default(),
            clock,
            awaited: Mutex::default(),
            resets: Mutex::default(),
            probes: Mutex::default(),
            timers: AtomicU64::new(0),
            registry: OnceLock::new(),
            stop: CancellationToken::new(),
        })
    }

    /// Sets the registry the timers probe accounts through, once.
    pub(crate) fn set_registry(&self, registry: Weak<ProviderRegistry>) {
        if self.registry.set(registry).is_err() {
            tracing::error!(event = "account_quotas.set_twice", what = "registry", "the registry of the quota timers was set twice; the first is kept");
        }
    }

    /// Tells the pages of entry `provider`'s users that an account of it
    /// was marked used up until `until`, and again at `until`, when it can
    /// be used again.
    pub fn used_up(self: &Arc<Self>, provider: &ProviderId, until: Timestamp) {
        let quotas = self.clone();
        let entry = provider.clone();
        self.writes.spawn_on(async move { quotas.store.entry_changed(entry).await }, &self.edge);
        self.announce_at(provider, until);
    }

    /// Tells the pages of entry `provider`'s users at `moment`, once for
    /// each moment, unless the backend closes first.
    fn announce_at(self: &Arc<Self>, provider: &ProviderId, moment: Timestamp) {
        let key = (provider.clone(), moment);
        if !self.awaited.lock().unwrap_or_else(PoisonError::into_inner).insert(key.clone()) {
            return;
        }
        let wait = moment.to_jiff().duration_since(self.clock.now().to_jiff());
        let wait = std::time::Duration::try_from(wait).unwrap_or_default();
        let quotas = self.clone();
        self.writes.spawn_on(
            async move {
                tokio::select! {
                    () = quotas.stop.cancelled() => {}
                    () = tokio::time::sleep(wait) => quotas.store.entry_changed(key.0.clone()).await,
                }
                quotas.awaited.lock().unwrap_or_else(PoisonError::into_inner).remove(&key);
            },
            &self.edge,
        );
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<Account, Option<Arc<QuotaSnapshot>>>> {
        // A section only reads or replaces one entry, so a poisoned map is
        // whole.
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn resets(&self) -> std::sync::MutexGuard<'_, HashMap<Account, ResetWatch>> {
        // A section only reads or replaces one entry, so a poisoned map is
        // whole.
        self.resets.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets the account's timer for the earliest unread reset of `snapshot`,
    /// unless it waits for one as early; a reset that passed is read at once.
    fn watch(self: &Arc<Self>, account: &Account, snapshot: &QuotaSnapshot) {
        let mut resets = self.resets();
        let read = resets.get(account).and_then(|watch| watch.read);
        let Some(due) = unread_resets(snapshot, read).min() else {
            return;
        };
        let watch = resets.entry(account.clone()).or_default();
        if watch.timer.is_some_and(|(waits_for, _)| waits_for <= due) {
            return;
        }
        // `READ_AFTER_RESET` is 30 seconds, well within i64 milliseconds.
        self.arm(watch, account, due, due.as_millisecond() + READ_AFTER_RESET.as_millis() as i64);
    }

    /// Sets `watch`, the account's, held, to a timer for the reset `due`
    /// that reads at `read_at` milliseconds, in place of the one it had.
    fn arm(self: &Arc<Self>, watch: &mut ResetWatch, account: &Account, due: Timestamp, read_at: i64) {
        let number = self.timers.fetch_add(1, Ordering::Relaxed);
        watch.timer = Some((due, number));
        let wait = Duration::from_millis(u64::try_from(read_at - self.clock.now().as_millisecond()).unwrap_or(0));
        let quotas = self.clone();
        let account = account.clone();
        self.writes.spawn_on(
            async move {
                let stop = quotas.stop.clone();
                tokio::select! {
                    () = stop.cancelled() => {}
                    () = async {
                        tokio::time::sleep(wait).await;
                        quotas.reset_passed(account, number).await;
                    } => {}
                }
            },
            &self.edge,
        );
    }

    /// Reads the account again as the timer `number` ends, unless a later
    /// one replaced it, the account was forgotten, or a probe or a response
    /// since, such as Refresh usage after the reset, read past it. A probe
    /// that writes a snapshot sets the next timer as it writes; one that
    /// fails tells the pages and sets it from the snapshot it left.
    async fn reset_passed(self: &Arc<Self>, account: Account, number: u64) {
        let read = {
            let mut resets = self.resets();
            let Some(watch) = resets.get_mut(&account) else {
                return;
            };
            if watch.timer.map(|(_, timer)| timer) != Some(number) {
                return;
            }
            watch.timer = None;
            watch.read
        };
        let now = self.clock.now();
        let held = self.lock().get(&account).cloned().flatten();
        if let Some(snapshot) = &held
            && !unread_resets(snapshot, read).any(|reset| reset <= now)
        {
            self.watch(&account, snapshot);
            return;
        }
        let due = held
            .as_deref()
            .and_then(|snapshot| unread_resets(snapshot, read).min())
            .unwrap_or(now);
        match self.resets().get_mut(&account) {
            Some(watch) => watch.read = Some(now),
            None => return,
        }
        match self.probe(&account).await {
            BackgroundRead::Read => {}
            BackgroundRead::Gone => {
                self.resets().remove(&account);
            }
            // The reset stays unread, and is read for as the wait ends: a
            // probe that waits read nothing.
            BackgroundRead::Waits(until) => {
                let mut resets = self.resets();
                let Some(watch) = resets.get_mut(&account) else {
                    return;
                };
                watch.read = read;
                self.arm(watch, &account, due, until.as_millisecond());
            }
            BackgroundRead::Failed => {
                self.store.entry_changed(account.0.clone()).await;
                let left = self.lock().get(&account).cloned().flatten();
                if let Some(snapshot) = left {
                    self.watch(&account, &snapshot);
                }
            }
        }
    }

    /// The store of the account `record`, which starts from the record's
    /// snapshot the first time this process uses the account.
    pub fn store(
        self: &Arc<Self>,
        provider: &ProviderId,
        record: &StoredAccount,
    ) -> Arc<dyn QuotaSnapshotStore> {
        let account = (provider.clone(), record.id.clone());
        let first = {
            let mut held = self.lock();
            let first = !held.contains_key(&account);
            held.entry(account.clone())
                .or_insert_with(|| record.quota.clone().map(Arc::new));
            first
        };
        if first
            && !record.signed_out
            && let Some(snapshot) = &record.quota
        {
            self.watch(&account, snapshot);
        }
        Arc::new(AccountQuota {
            quotas: self.clone(),
            account,
        })
    }

    /// The account's snapshot now: this process's newest, else its record's,
    /// whose resets a timer then waits for.
    pub fn latest(self: &Arc<Self>, provider: &ProviderId, record: &StoredAccount) -> Option<QuotaSnapshot> {
        let account = (provider.clone(), record.id.clone());
        let held = self.lock().get(&account).cloned();
        match held {
            Some(held) => held.as_deref().cloned(),
            None => {
                if !record.signed_out
                    && let Some(snapshot) = &record.quota
                {
                    self.watch(&account, snapshot);
                }
                record.quota.clone()
            }
        }
    }

    /// The edge's runtime, where a request with a provider's own HTTP
    /// client runs (`ARCHITECTURE.md`).
    pub fn edge(&self) -> &tokio::runtime::Handle {
        &self.edge
    }

    fn probes(&self) -> std::sync::MutexGuard<'_, HashMap<Account, AccountProbes>> {
        self.probes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn probe(&self, account: &Account) -> BackgroundRead {
        let Some(registry) = self.registry.get().and_then(Weak::upgrade) else {
            return BackgroundRead::Failed;
        };
        // A panicking provider must not strand the account's pending read.
        std::panic::AssertUnwindSafe(registry.probe_account(&account.0, &account.1))
            .catch_unwind().await.unwrap_or(BackgroundRead::Failed)
    }

    /// The gate also identifies the task: forgetting an account discards
    /// its gate and any outstanding work, even if it is added again.
    async fn catch_up(&self, account: Account, gate: Arc<ProbeGate>, mut ended: Timestamp) {
        loop {
            let snapshot = self.lock().get(&account).cloned().flatten();
            let covered = covers(snapshot.as_deref(), |window| window.requested_at.is_some_and(|at| at >= ended));
            let done = covered || gate.attempted_since(ended).await || match self.probe(&account).await {
                BackgroundRead::Waits(until) => {
                    let wait = until.to_jiff().duration_since(self.clock.now().to_jiff());
                    tokio::time::sleep(Duration::try_from(wait).unwrap_or_default()).await;
                    false
                }
                BackgroundRead::Read | BackgroundRead::Failed | BackgroundRead::Gone => true,
            };
            let mut probes = self.probes();
            let Some(state) = probes.get_mut(&account).filter(|state| Arc::ptr_eq(&state.gate, &gate)) else {
                return;
            };
            let Some(latest) = state.pending else { return };
            if done && latest == ended {
                state.pending = None;
                return;
            }
            ended = latest;
        }
    }

    /// Forgets a removed account's snapshot and probes, and ends its timer.
    pub fn forget_account(&self, provider: &ProviderId, account: &CredentialId) {
        let account = (provider.clone(), account.clone());
        self.lock().remove(&account);
        self.resets().remove(&account);
        self.probes().remove(&account);
    }

    /// Forgets the snapshots and probes of a deleted entry's accounts, and
    /// ends their timers.
    pub fn forget_entry(&self, provider: &ProviderId) {
        self.lock().retain(|(held, _), _| held != provider);
        self.resets().retain(|(held, _), _| held != provider);
        self.probes().retain(|(held, _), _| held != provider);
    }

    /// Ends the timers and waits for the record writes still running.
    pub async fn close(&self) {
        self.stop.cancel();
        self.writes.close();
        self.writes.wait().await;
    }

    /// Writes the account's newest snapshot to its record. A write stores
    /// whatever is newest when it runs, so writes that run out of order
    /// still leave the newest snapshot stored.
    fn write_through(self: &Arc<Self>, account: Account) {
        let quotas = self.clone();
        self.writes.spawn_on(
            async move {
                let newest = quotas.lock().get(&account).cloned().flatten();
                let Some(snapshot) = newest else {
                    return;
                };
                quotas.watch(&account, &snapshot);
                let (provider, id) = account;
                let id_for_log = id.clone();
                let stored = quotas
                    .store
                    .set_quota(provider.clone(), id, snapshot)
                    .await;
                if let Err(error) = stored {
                    tracing::warn!(
                        event = "quota_snapshot.store_failed",
                        provider = %provider,
                        account = %id_for_log,
                        error = &error as &dyn std::error::Error,
                        "an account's quota snapshot was not stored; the next probe reads it again"
                    );
                    return;
                }
                quotas.store.entry_changed(provider).await;
            },
            &self.edge,
        );
    }
}

/// One account's snapshot store.
struct AccountQuota {
    quotas: Arc<AccountQuotas>,
    account: Account,
}

impl QuotaSnapshotStore for AccountQuota {
    fn latest(&self) -> Option<Arc<QuotaSnapshot>> {
        self.quotas.lock().get(&self.account).cloned().flatten()
    }

    fn update(
        &self,
        next: &mut dyn FnMut(Option<&QuotaSnapshot>) -> QuotaSnapshot,
    ) -> Arc<QuotaSnapshot> {
        let (before, snapshot) = {
            let mut held = self.quotas.lock();
            let kept = held.entry(self.account.clone()).or_default();
            let snapshot = Arc::new(next(kept.as_deref()));
            let before = kept.replace(snapshot.clone());
            (before, snapshot)
        };
        // Who set a window to what, when: a window flips between values when
        // several sources write it.
        let source = match snapshot.source {
            SnapshotSource::Probe => "probe",
            SnapshotSource::Observation => "response",
        };
        for window in &snapshot.windows {
            let from = before
                .as_deref()
                .and_then(|before| before.windows.iter().find(|held| held.id == window.id))
                .and_then(|held| held.used_percent);
            if from != window.used_percent {
                tracing::debug!(
                    event = "quota_window.updated",
                    provider = %self.account.0,
                    account = %self.account.1,
                    window = window.id.as_str(),
                    used_pct_from = from,
                    used_pct_to = window.used_percent,
                    source,
                    observed_at_ms = snapshot.observed_at.as_millisecond(),
                    requested_at_ms = window.requested_at.map(|at| at.as_millisecond()),
                    "an account's usage window changed"
                );
            }
        }
        self.quotas.write_through(self.account.clone());
        snapshot
    }

    fn after_use(&self, reported: &[String]) {
        if covers(self.latest().as_deref(), |window| reported.contains(&window.id)) {
            return;
        }
        let ended = self.quotas.clock.now();
        let gate = {
            let mut probes = self.quotas.probes();
            let state = probes.entry(self.account.clone()).or_default();
            if let Some(pending) = &mut state.pending {
                *pending = (*pending).max(ended);
                return;
            }
            state.pending = Some(ended);
            state.gate.clone()
        };
        let quotas = self.quotas.clone();
        let account = self.account.clone();
        self.quotas.writes.spawn_on(async move {
            tokio::select! {
                () = quotas.stop.cancelled() => {}
                () = quotas.catch_up(account, gate, ended) => {}
            }
        }, &self.quotas.edge);
    }

    fn gate(&self) -> Arc<ProbeGate> {
        self.quotas.probes().entry(self.account.clone()).or_default().gate.clone()
    }
}
