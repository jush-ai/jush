//! A device's jobs, which outlive each connection of its runner
//! (`crates/runner/src/connection/kept.rs`).
//!
//! A connection that ends leaves its jobs waiting for the next. The next one's
//! hello lists the jobs its runner keeps, and each job the backend knows takes
//! one of these paths:
//!
//! - It goes on there.
//! - It ends with the status the runner kept.
//! - It is lost with the reason the backend can tell from what it knows of the
//!   device.
//!
//! A job a restarted backend knows only from its records is parked here until
//! the agent that ran it takes it up again. An exit ends the job's live
//! authority, not its ownership of the output: until the consumer releases
//! it, another connection can still report the same exit.

use std::{
    cell::{RefCell, RefMut},
    collections::{HashMap, HashSet},
    rc::Rc,
};

use jush_device_interface::ProcessEnd;
use jush_runner_protocol::wire::{self, Inbound, JOB_VIEW_BYTES, KeptJob};
use jush_shared_types::StreamKind;
use tokio::{sync::watch, time::Instant};
use tokio_util::sync::CancellationToken;

use jush_shared_gates::GateLease;

use crate::{
    WeakLink,
    link::{JobEnd, JobMedium, JobOrigin, JobOutput, Link, Shared, process_end},
    manifest::CommandSelection,
};

/// Why a job is lost when Jush was upgraded and the runner that kept it
/// replaced itself with the new release's (`upgrades.md`).
pub const UPGRADED: &str = "Jush was upgraded and the device's runner replaced itself";
/// Why a Cloud's job is lost when its runner started anew.
pub const CLOUD_RESTARTED: &str = "the Cloud restarted";
/// Why a paired device's job is lost when its runner started anew.
pub const RUNNER_RESTARTED: &str = "the device's runner started anew after it ended";
/// Why a job is lost that the runner which kept its connection's jobs never
/// received, when the backend cannot send it again: it sent it again once
/// already, or a restarted backend knows it only from its records.
pub const NEVER_RECEIVED: &str = "its device's runner never received it";

/// A device's jobs. Cloning it is cheap; the clones share the table.
#[derive(Clone, Default)]
pub struct DeviceJobs(Rc<RefCell<Table>>);

#[derive(Default)]
struct Table {
    jobs: HashMap<String, JobEntry>,
    /// The origins of the jobs that ended while the runner keeps their
    /// execution context for what they left running, until it says the
    /// context ended: what that work runs of the job's declared commands is
    /// still the job's own. An exit can precede the claim that supplies
    /// the origin. Only the runner can keep that place open for it.
    contexts: HashMap<String, Option<Rc<JobOrigin>>>,
    /// The instance and the release of the device's runner that last said
    /// hello since the backend started.
    runner: Option<(u64, String)>,
    /// Why every job of the device is lost for good, once the device is
    /// gone: a job taken up afterwards is lost at once, since no runner
    /// will list it.
    gone: Option<String>,
    /// Cancelled while the device is restricted: jobs receive native-only
    /// manifests, backend RPCs are unconditionally refused, and ended jobs
    /// never retain detached RPC contexts.
    full_access: CancellationToken,
}

/// One job of the device.
pub(crate) struct JobEntry {
    pub(crate) shared: Rc<Shared<JobEnd, JobOutput>>,
    /// The media the runner announced, in order; they outlive the entry.
    pub(crate) media: Rc<RefCell<Vec<JobMedium>>>,
    /// Whose job it is; none while a restarted backend parks it.
    pub(crate) origin: Option<Rc<JobOrigin>>,
    pub(crate) commands: Option<CommandSelection>,
    /// Cancelled when the job ends: its artifact resolutions stop.
    pub(crate) cancel: CancellationToken,
    /// Cancelled when the job's command is stopped, which stops each of its
    /// rpc calls at once, the token each handler watches being its child.
    pub(crate) stop: CancellationToken,
    /// Holds the device's admission while the job runs.
    lease: Option<GateLease>,
    /// The connection it runs on now; none while it waits for the next.
    attached: Option<WeakLink>,
    /// Since when it has waited for a connection, as far as the backend
    /// knows: since its connection ended, or since a restarted backend
    /// took it up before its runner connected.
    away_since: Option<Instant>,
    /// Changes each time the job goes on over a new connection.
    attachments: watch::Sender<u64>,
    /// How much of each stream's first `JOB_VIEW_BYTES` reached its
    /// consumer, so output the backend read again is not delivered twice.
    head: [u64; 2],
    /// Where the last output of each stream that reached its consumer ends.
    seen: [u64; 2],
    /// While its kept output is read after a new connection, what arrives
    /// meanwhile, which follows what the read delivers.
    resyncing: Option<Resync>,
    /// What the runner confirmed before the consumer could take the end.
    pending_end: Option<PendingEnd>,
    /// A parked job may have no saved command to hear of its end.
    unclaimed_end: Option<Box<dyn FnOnce()>>,
    /// Whether an agent took it up and said whose it is; true for a job
    /// started here.
    claimed: watch::Sender<bool>,
    /// The instance of the runner its start went to, once it went.
    sent_to: Option<u64>,
    /// Its start, while the backend may send it again: until the runner
    /// lists the job, or the start went again once.
    start: Option<Inbound>,
    /// Whether its start waits to go again over the connection that
    /// serves: its controls wait for it.
    resending: bool,
    /// When the backend learned of the job, for its `command.ended` line.
    began: Instant,
    /// The device whose runner has it, for the same line; none until a
    /// runner serves a job a restarted backend took up.
    device_id: Option<String>,
}

/// A hello lacks the changes and media that follow it. Prefer the full
/// exit, but never turn a reported status back into a loss of the job.
enum PendingEnd {
    /// A process report carries no final lengths. The next hello can add
    /// them after the job has flushed its output.
    Reported(wire::KeptEnd, Option<wire::OutputLengths>),
    /// The exit arrived while a read of earlier output was in flight.
    Received(JobEnd),
}

impl PendingEnd {
    fn into_end(self) -> JobEnd {
        match self {
            Self::Received(end) => end,
            Self::Reported(status, output) => JobEnd {
                status: process_end(status.exit_code, status.signal, None),
                output,
                files: Vec::new(),
                path_changes: Vec::new(),
                files_truncated: true,
            },
        }
    }
}

/// What arrives of a job while its kept output is read again after a new
/// connection, which waits for the read to follow it: from a connection
/// lost before the read answered, until the next one's read. It holds what a
/// job nobody follows sends, since the kept output holds the rest and the
/// end reads what it lacks.
#[derive(Default)]
struct Resync {
    /// The bytes within each stream's first `JOB_VIEW_BYTES`, in the order
    /// they came.
    first: Vec<JobOutput>,
    /// Each stream's newest bytes beyond them.
    newest: [Newest; 2],
}

impl Resync {
    /// Holds `chunk`: its part within its stream's first `JOB_VIEW_BYTES`
    /// as it is, and its part beyond them among the stream's newest bytes.
    fn hold(&mut self, chunk: JobOutput) {
        let view = JOB_VIEW_BYTES as u64;
        let within = usize::try_from(view.saturating_sub(chunk.offset))
            .unwrap_or(usize::MAX)
            .min(chunk.bytes.len());
        if within > 0 {
            self.first.push(JobOutput {
                stream: chunk.stream,
                offset: chunk.offset,
                bytes: chunk.bytes.slice(..within),
            });
        }
        if within < chunk.bytes.len() {
            self.newest[stream_index(chunk.stream)]
                .keep(chunk.offset + within as u64, &chunk.bytes[within..]);
        }
    }

    /// Delivers what it holds to `job` before the consumer sees the exit.
    fn release(self, job: &mut JobEntry) {
        for chunk in self.first {
            job.deliver(chunk);
        }
        for (stream, newest) in [StreamKind::Stdout, StreamKind::Stderr]
            .into_iter()
            .zip(self.newest)
        {
            if !newest.is_empty() {
                job.deliver(JobOutput {
                    stream,
                    offset: newest.offset(),
                    bytes: bytes::Bytes::from(newest.into_bytes()),
                });
            }
        }
    }
}

/// A stream's newest bytes beyond its first `JOB_VIEW_BYTES`, at most
/// `JOB_VIEW_BYTES` of them, and where they start in the stream.
#[derive(Default)]
pub(crate) struct Newest {
    offset: u64,
    bytes: Vec<u8>,
}

impl Newest {
    /// Adds `bytes` at `offset`: they continue or overlap the ones before,
    /// or replace them; the newest `JOB_VIEW_BYTES` stay.
    pub(crate) fn keep(&mut self, offset: u64, bytes: &[u8]) {
        let end = self.offset + self.bytes.len() as u64;
        if self.bytes.is_empty() || offset < self.offset || offset > end {
            self.bytes = bytes.to_vec();
            self.offset = offset;
        } else {
            self.bytes
                .truncate(usize::try_from(offset - self.offset).expect("within the bytes"));
            self.bytes.extend_from_slice(bytes);
        }
        let excess = self.bytes.len().saturating_sub(JOB_VIEW_BYTES);
        self.bytes.drain(..excess);
        self.offset += excess as u64;
    }

    pub(crate) fn offset(&self) -> u64 {
        self.offset
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

/// Where a stream's facts are in a job's per-stream arrays.
fn stream_index(stream: StreamKind) -> usize {
    match stream {
        StreamKind::Stdout => 0,
        StreamKind::Stderr => 1,
    }
}

/// What a job's consumer holds of it.
pub(crate) struct Claimed {
    pub(crate) shared: Rc<Shared<JobEnd, JobOutput>>,
    pub(crate) media: Rc<RefCell<Vec<JobMedium>>>,
    pub(crate) attachments: watch::Receiver<u64>,
}

/// What a hello says of the runner and its jobs, with what the backend
/// knows of the device besides.
pub struct Hello {
    pub instance: u64,
    pub release: String,
    pub jobs: Vec<KeptJob>,
    /// The release and the instance the device's runner had when it last
    /// connected, from the device's record, which outlives a restart of the
    /// backend.
    pub last_release: Option<String>,
    pub last_instance: Option<u64>,
    /// Whether the device is a Cloud.
    pub managed: bool,
    /// The jobs the backend's records name for the device, which a
    /// restarted backend takes up again.
    pub recorded: HashSet<String>,
}

/// What a new connection does about the jobs its hello lists.
#[derive(Default)]
pub(crate) struct Adoption {
    /// Running jobs the backend has no command for: they are stopped.
    pub(crate) stop: Vec<String>,
    /// Ended jobs the backend has no command for: their directories go.
    pub(crate) release: Vec<String>,
    /// Running jobs that go on, whose output the backend reads again.
    pub(crate) resync: Vec<(String, wire::OutputLengths)>,
    /// Jobs the same runner never received, whose starts go again over the
    /// new connection, with the commands each needs.
    pub(crate) resend: Vec<(String, Inbound, Option<CommandSelection>)>,
    /// How many claimed jobs this hello ended as lost. Only a claim
    /// distinguishes a missing job from a saved result awaiting cleanup.
    pub(crate) lost: usize,
}

impl DeviceJobs {
    /// Registers a job about to start on `link`.
    pub(crate) fn start(&self, id: String, owner: JobOwner, link: &Link) -> Claimed {
        let mut job = JobEntry::parked();
        job.attached = Some(link.downgrade());
        job.device_id = Some(link.device().to_owned());
        let claimed = job.claim(owner);
        self.0.borrow_mut().jobs.insert(id, job);
        claimed
    }

    /// The start of the job `id` went to the runner of `instance`, which
    /// may not receive it: until that runner lists the job, the backend
    /// keeps `start` to send it again.
    pub(crate) fn sent(&self, id: &str, instance: u64, start: Inbound) {
        self.with(id, |job| {
            job.sent_to = Some(instance);
            job.start = Some(start);
        });
    }

    /// The start of the job `id` went again over `link`: the job goes on
    /// over it from now on. When it could not go, the connection ended
    /// first, and the start waits for the same runner's next connection.
    pub(crate) fn resent(&self, link: &Link, id: &str, start: Result<(), Inbound>) {
        self.with(id, |job| match start {
            Ok(()) if job.attached.as_ref().is_some_and(|attached| attached.is(link)) => {
                job.resending = false;
                job.attachments.send_modify(|count| *count += 1);
            }
            Ok(()) => job.resending = false,
            Err(start) => job.start = Some(start),
        });
    }

    /// Whether the start of the job `id` waits to go again over the
    /// connection that serves.
    pub(crate) fn resending(&self, id: &str) -> bool {
        self.with(id, |job| job.resending).unwrap_or(false)
    }

    /// Takes up the job `id`, which the backend recorded as running: the
    /// job a new connection's hello parked, or one that waits for the
    /// device's runner, which its next hello settles.
    pub(crate) fn claim(&self, id: &str, owner: JobOwner, connected: bool) -> Claimed {
        let mut table = self.0.borrow_mut();
        let job = table.jobs.entry(id.to_owned()).or_insert_with(|| {
            let job = JobEntry::parked();
            // A live link already accounted for every job in its hello.
            // A missing job must not await a second hello.
            if connected {
                job.shared.finish(JobEnd::lost("the device no longer holds this job"));
            }
            job
        });
        let claimed = job.claim(owner);
        if !job.receiving() {
            if let Some(end) = job.shared.ended() && matches!(end.status, ProcessEnd::Lost(_)) {
                command_ended(id, job, &end);
            }
            let origin = job.end_authority();
            // The runner can end a context while the owner is opening.
            // Filling the place is valid; recreating it is not.
            if let Some(context) = table.contexts.get_mut(id) {
                *context = origin;
            }
        } else if let Some(reason) = table.gone.clone()
            && let Some(mut job) = table.jobs.remove(id)
        {
            job.lose(id, &reason);
        }
        claimed
    }

    /// The origin of the job `id`, which ended while its runner keeps its
    /// execution context for what it left running.
    pub(crate) fn detached(&self, id: &str) -> Option<Rc<JobOrigin>> {
        self.0.borrow().contexts.get(id)?.clone()
    }

    /// Whether the device is currently marked restricted.
    pub fn is_restricted(&self) -> bool {
        self.0.borrow().full_access.is_cancelled()
    }

    /// Cancelled once the device becomes restricted, or at once when it is:
    /// what the backend does from it for the user ends then.
    pub fn full_access(&self) -> CancellationToken {
        self.0.borrow().full_access.clone()
    }

    /// Updates the device's live restricted flag. Transitioning to restricted
    /// immediately clears any detached job execution contexts.
    pub fn set_restricted(&self, restricted: bool) {
        let mut table = self.0.borrow_mut();
        if restricted {
            table.full_access.cancel();
            table.contexts.clear();
        } else if table.full_access.is_cancelled() {
            table.full_access = CancellationToken::new();
        }
    }

    /// The runner ended the execution context of the job `id`: its commands
    /// are no one's any more.
    pub(crate) fn context_ended(&self, id: &str) {
        self.0.borrow_mut().contexts.remove(id);
    }

    /// Whether an agent took the job `id` up, from now on; none for a job
    /// the device does not know.
    pub(crate) fn claimed(&self, id: &str) -> Option<watch::Receiver<bool>> {
        self.with(id, |job| job.claimed.subscribe())
    }

    /// Parks the job `id`, whose consumer let go of it while it runs: its
    /// end waits for the next consumer that takes it up.
    pub(crate) fn park(&self, id: &str) {
        if let Some(job) = self.0.borrow_mut().jobs.get_mut(id) {
            job.claimed.send_replace(false);
        }
    }

    /// The consumer can't wait for a runner that may never return. Keep
    /// its decision until release: while a save retries, the index alone
    /// would let a returning runner carry on with a withdrawn job.
    pub(crate) fn abandon(&self, id: &str, reason: &str) {
        if let Some(job) = self.0.borrow_mut().jobs.get_mut(id) {
            job.lose(id, reason);
        }
    }

    /// The reconnect itself prompts a check. If the job is still running,
    /// request another at its end unless a command takes it up first.
    pub fn on_unclaimed_end(&self, id: &str, check: impl FnOnce() + 'static) {
        if let Some(job) = self.0.borrow_mut().jobs.get_mut(id)
            && !job.is_claimed() && !job.shared.is_ended()
        {
            job.unclaimed_end = Some(Box::new(check));
        }
    }

    /// A reconnect can establish an end even when no command survived
    /// to claim it. Absence, including a device still away, proves nothing.
    pub fn ended_unclaimed(&self, id: &str) -> bool {
        self.0.borrow().jobs.get(id).is_some_and(|job| !job.is_claimed() && job.shared.is_ended())
    }

    /// Only after a saved result or a committed deletion. A concurrent
    /// claim transfers responsibility to the command instead.
    pub fn discard_unclaimed(&self, id: &str) {
        if self.0.borrow().jobs.get(id).is_some_and(|job| !job.is_claimed()) {
            self.release(id);
        }
    }

    /// Release only on a connection that still holds the job's end.
    pub(crate) fn release(&self, id: &str) {
        let mut table = self.0.borrow_mut();
        let Some(job) = table.jobs.remove(id) else { return };
        if !job.is_claimed() && table.contexts.get(id).is_some_and(Option::is_none) {
            table.contexts.remove(id);
        }
        drop(table);
        if let Some(link) = job.attached.and_then(|link| link.upgrade()) {
            if job.shared.is_ended() {
                link.post(&Inbound::JobRelease { job_id: id.to_owned() });
            } else {
                link.stop_unknown(id.to_owned());
            }
        }
    }

    /// A failed start never reached the runner.
    pub(crate) fn forget(&self, id: &str) {
        self.0.borrow_mut().jobs.remove(id);
    }

    /// Runs `f` on a live job. An exit awaiting collection authorizes
    /// neither a new RPC nor a change to its already delivered output.
    pub(crate) fn with<T>(&self, id: &str, f: impl FnOnce(&mut JobEntry) -> T) -> Option<T> {
        self.0.borrow_mut().jobs.get_mut(id).filter(|job| !job.has_exit()).map(f)
    }

    /// A listed exit still expects output and media before the full exit.
    pub(crate) fn receiving<T>(&self, id: &str, f: impl FnOnce(&mut JobEntry) -> T) -> Option<T> {
        self.0.borrow_mut().jobs.get_mut(id).filter(|job| job.receiving()).map(f)
    }

    /// Withdrawal can also end a wait for the rest of a confirmed exit.
    pub(crate) fn away(&self, id: &str) -> Option<std::time::Duration> {
        let table = self.0.borrow();
        let job = table.jobs.get(id).filter(|job| !job.shared.is_ended())?;
        Some(job.away_since?.elapsed())
    }

    /// The jobs running on `link`.
    pub(crate) fn running_on(&self, link: &Link) -> usize {
        self.0
            .borrow()
            .jobs
            .values()
            .filter(|job| !job.has_exit() && job.attached.as_ref().is_some_and(|attached| attached.is(link)))
            .count()
    }

    /// Delivers one message of the job's output, unless the job is
    /// unknown; while its kept output is read again, it waits for the read.
    pub(crate) fn output(&self, id: &str, chunk: JobOutput) {
        self.receiving(id, |job| match &mut job.resyncing {
            Some(resync) => resync.hold(chunk),
            None => job.deliver(chunk),
        });
    }

    /// Preserve a known process result if we lose the runner. This does not
    /// finish the job, drop its admission or interrupt its output.
    pub(crate) fn status(&self, id: &str, status: wire::KeptEnd) {
        if status.exit_code.is_some() == status.signal.is_some() { return; }
        self.receiving(id, |job| {
            job.pending_end.get_or_insert(PendingEnd::Reported(status, None));
        });
    }

    /// The job `id` ended with `end`: its consumer learns the end, after
    /// the output a read of its kept output in progress delivers. False
    /// when the device does not know it.
    pub(crate) fn exited(&self, link: &Link, id: &str, end: JobEnd) -> bool {
        let mut table = self.0.borrow_mut();
        let Table { jobs, contexts, full_access, .. } = &mut *table;
        let Some(job) = jobs.get_mut(id) else { return false };
        if !job.receiving() {
            job.attached = Some(link.downgrade());
            return true;
        }
        let origin = job.end_authority();
        if !full_access.is_cancelled() && (origin.is_some() || !job.is_claimed()) {
            contexts.insert(id.to_owned(), origin);
        }
        if job.resyncing.is_some() {
            job.pending_end = Some(PendingEnd::Received(end));
        } else {
            settle(table, id, end);
        }
        true
    }

    /// `link` ended: the jobs on it wait for the next connection. A read of
    /// a job's kept output under way cannot answer any more: what waits
    /// behind it, the job's end among it, waits on for the next
    /// connection's read, and the job stays as it was when the first
    /// connection was lost.
    pub(crate) fn detach(&self, link: &Link) {
        for (id, job) in self.0.borrow_mut().jobs.iter_mut() {
            if job.attached.as_ref().is_some_and(|attached| attached.is(link)) {
                job.attached = None;
                job.away_since = Some(Instant::now());
                if !job.shared.is_ended() {
                    tracing::info!(
                        event = "command.state_changed",
                        job_id = id.as_str(),
                        device_id = link.device(),
                        from = "running",
                        to = "away",
                        cause = "link_ended",
                        age_ms = job.began.elapsed().as_millis() as u64,
                        "a command's job waits for its runner's next connection"
                    );
                }
            }
        }
    }

    /// Ends every job still running as lost. An exit waiting behind an
    /// output read stays an exit, even if some output is now missing.
    pub fn lose_all(&self, reason: &str) {
        let jobs: Vec<(String, JobEntry)> = {
            let mut table = self.0.borrow_mut();
            table.contexts.clear();
            table.jobs.drain().collect()
        };
        for (id, mut job) in jobs {
            job.lose(&id, reason);
        }
    }

    /// [`DeviceJobs::lose_all`] for a device that is gone for good: a job
    /// taken up afterwards is lost for the same reason, since no runner will
    /// list it.
    pub fn lose_for_good(&self, reason: &str) {
        self.0.borrow_mut().gone = Some(reason.to_owned());
        self.lose_all(reason);
    }

    /// Matches the jobs `hello` lists with those the device knows, for the new
    /// connection `link`:
    ///
    /// - A job that runs goes on.
    /// - A job that ended waits for its exit, which follows the hello's answer.
    /// - A job the runner does not list, although it is the runner its start
    ///   went to, is sent again, once, since that runner lists every job it
    ///   received.
    /// - Any other job the runner does not list is lost.
    ///
    /// A job the backend's records name and the table does not is parked for
    /// the agent that takes it up again.
    pub(crate) fn adopt(&self, link: &Link, hello: Hello) -> Adoption {
        let mut table = self.0.borrow_mut();
        let previous = table
            .runner
            .replace((hello.instance, hello.release.clone()));
        let last_release = previous
            .as_ref()
            .map(|(_, release)| release.clone())
            .or(hello.last_release);
        let last_instance = previous.map(|(instance, _)| instance).or(hello.last_instance);
        let lost = if last_release.is_some_and(|release| release != hello.release) {
            UPGRADED
        } else if last_instance == Some(hello.instance) {
            NEVER_RECEIVED
        } else if hello.managed {
            CLOUD_RESTARTED
        } else {
            RUNNER_RESTARTED
        };
        // The execution contexts a runner that started anew or was replaced
        // kept are gone with it.
        if lost != NEVER_RECEIVED {
            table.contexts.clear();
        }
        let mut adoption = Adoption::default();
        let listed: HashSet<&str> = hello.jobs.iter().map(|job| job.job_id.as_str()).collect();
        for kept in &hello.jobs {
            let known = table.jobs.contains_key(&kept.job_id);
            if !known && !hello.recorded.contains(&kept.job_id) {
                // A job the backend has no command for is stopped, and its
                // exit releases its directory; one that ended already is
                // released now.
                if kept.ended.is_none() {
                    adoption.stop.push(kept.job_id.clone());
                } else {
                    adoption.release.push(kept.job_id.clone());
                }
                continue;
            }
            let job = table
                .jobs
                .entry(kept.job_id.clone())
                .or_insert_with(JobEntry::parked);
            if job.shared.is_ended() {
                if kept.ended.is_some() {
                    job.attached = Some(link.downgrade());
                } else {
                    // Withdrawn while away. A release can't stop a live script.
                    job.attached = None;
                    adoption.stop.push(kept.job_id.clone());
                }
                continue;
            }
            if let Some(end) = &kept.ended && !job.has_exit() {
                job.pending_end = Some(PendingEnd::Reported(end.clone(), Some(kept.output)));
                job.lease = None;
            }
            if job.attached.is_none() {
                tracing::info!(
                    event = "command.state_changed",
                    job_id = kept.job_id.as_str(),
                    device_id = link.device(),
                    from = if job.is_claimed() { "away" } else { "parked" },
                    to = if kept.ended.is_none() { "running" } else { "ended" },
                    cause = "runner_listed",
                    ms_in_from = job.away_since.map(|since| since.elapsed().as_millis() as u64),
                    "a command's job was found on its runner's new connection"
                );
            }
            job.attached = Some(link.downgrade());
            job.device_id = Some(link.device().to_owned());
            job.away_since = None;
            job.attachments.send_modify(|count| *count += 1);
            // The runner has it: its start never goes again.
            job.start = None;
            job.resending = false;
            // A restarted backend, or one whose connection missed a
            // `job_outliving`, learns from the hello what keeps the job
            // running after its script.
            if kept.ended.is_none() {
                job.shared.outlived_by(kept.outliving.clone());
            }
            // A job that runs and printed what its consumer did not
            // receive has its kept output read again, and so does one
            // whose read a lost connection left waiting, ended or not.
            let missed = kept.output.stdout_bytes > job.seen[0]
                || kept.output.stderr_bytes > job.seen[1];
            if (kept.ended.is_none() && missed) || job.resyncing.is_some() {
                job.resyncing.get_or_insert_with(Resync::default);
                adoption.resync.push((kept.job_id.clone(), kept.output));
            }
        }
        // A missing indexed job can also be an already saved command
        // whose index cleanup failed. Only its owner can report a loss.
        for id in hello.recorded {
            table.jobs.entry(id).or_insert_with(JobEntry::parked);
        }
        // A confirmed exit stays true while its consumer saves it, even
        // if a new runner has lost the directory.
        let unlisted: Vec<String> = table
            .jobs
            .iter()
            .filter(|(id, job)| {
                !listed.contains(id.as_str()) && !job.shared.is_ended()
            })
            .map(|(id, _)| id.clone())
            .collect();
        let restricted = table.full_access.is_cancelled();
        for id in unlisted {
            let Some(job) = table.jobs.get_mut(&id) else {
                continue;
            };
            // The runner its start went to, the same since, never received
            // it: it goes again, and goes on over this connection once it
            // went. Re-project the command selection if the device became
            // restricted before the runner received the original start.
            if job.sent_to == Some(hello.instance)
                && !job.stop.is_cancelled()
                && let Some(mut start) = job.start.take()
            {
                let commands = if restricted {
                    let projected = job
                        .commands
                        .as_ref()
                        .and_then(CommandSelection::native_only);
                    if let Inbound::JobStart { manifest_hash, .. } = &mut start {
                        *manifest_hash = projected
                            .as_ref()
                            .map(|selection| selection.hash().to_owned());
                    }
                    job.commands = projected.clone();
                    projected
                } else {
                    job.commands.clone()
                };
                job.attached = Some(link.downgrade());
                job.away_since = None;
                job.resending = true;
                adoption.resend.push((id, start, commands));
                continue;
            }
            if job.is_claimed() && !job.has_exit() {
                adoption.lost += 1;
            }
            job.lose(&id, lost);
        }
        adoption
    }

    /// Delivers what a read of the job's kept output over `link` gave,
    /// `output` with each stream's length `lengths`, then the output that
    /// arrived meanwhile, then the end when it came meanwhile; with no
    /// `output`, only the latter two. A read over a connection that ended
    /// first delivers nothing: what waits, waits for the next one's read.
    pub(crate) fn resynced(
        &self,
        link: &Link,
        id: &str,
        output: Option<&jush_device_interface::WholeOutput>,
        lengths: wire::OutputLengths,
    ) {
        let mut table = self.0.borrow_mut();
        let Some(job) = table.jobs.get_mut(id) else {
            return;
        };
        if !job.attached.as_ref().is_some_and(|attached| attached.is(link)) {
            return;
        }
        let Some(resync) = job.resyncing.take() else {
            return;
        };
        if let Some(output) = output {
            for chunk in kept_chunks(output, lengths) {
                job.deliver(chunk);
            }
        }
        resync.release(job);
        if matches!(job.pending_end, Some(PendingEnd::Received(_))) {
            let end = job.pending_end.take().expect("the read held the exit");
            settle(table, id, end.into_end());
        }
    }
}

/// The line a job's end writes, for the device and the conversation it ran
/// for when the backend knows them.
fn command_ended(id: &str, job: &JobEntry, end: &JobEnd) {
    let (outcome, exit, signal, reason) = match &end.status {
        ProcessEnd::Exited(code) => ("exited", Some(*code), None, None),
        ProcessEnd::Signalled(signal) => ("signalled", None, Some(signal.as_str()), None),
        ProcessEnd::NotStarted(_) => ("not_started", None, None, None),
        ProcessEnd::Lost(reason) => ("lost", None, None, Some(reason.as_str())),
    };
    let origin = job.origin.as_deref();
    let caller = origin.and_then(|origin| origin.caller.as_ref());
    tracing::info!(
        event = "command.ended",
        job_id = id,
        device_id = job.device_id.as_deref(),
        conversation = origin.map(|origin| origin.context.conversation.as_str()),
        node = caller.map(|caller| caller.node.to_string()),
        turn = caller.and_then(|caller| caller.turn.as_ref()).map(ToString::to_string),
        outcome,
        exit,
        signal,
        reason,
        ms = job.began.elapsed().as_millis() as u64,
        output_bytes = end.output.map(|output| output.stdout_bytes + output.stderr_bytes),
        "a command's job ended"
    );
}

/// Report the end once. The consumer releases the directory after saving.
fn settle(mut table: RefMut<'_, Table>, id: &str, end: JobEnd) {
    let Some(job) = table.jobs.get_mut(id) else { return };
    command_ended(id, job, &end);
    job.shared.finish(end);
    if let Some(check) = job.unclaimed_end.take() {
        drop(table);
        check();
    }
}

/// What the agent supplies on a first start or when reclaiming a job.
pub(crate) struct JobOwner {
    pub(crate) origin: Option<Rc<JobOrigin>>,
    pub(crate) commands: Option<CommandSelection>,
    pub(crate) lease: Option<GateLease>,
    pub(crate) stop: CancellationToken,
}

impl JobEntry {
    /// A job a restarted backend knows only from its records, until its
    /// agent takes it up.
    fn parked() -> Self {
        Self {
            shared: Shared::new(),
            media: Rc::default(),
            origin: None,
            commands: None,
            cancel: CancellationToken::new(),
            stop: CancellationToken::new(),
            lease: None,
            attached: None,
            away_since: None,
            attachments: watch::Sender::new(0),
            head: [0; 2],
            seen: [0; 2],
            resyncing: None,
            pending_end: None,
            unclaimed_end: None,
            claimed: watch::Sender::new(false),
            sent_to: None,
            start: None,
            resending: false,
            began: Instant::now(),
            device_id: None,
        }
    }

    fn is_claimed(&self) -> bool {
        *self.claimed.borrow()
    }

    fn claim(&mut self, owner: JobOwner) -> Claimed {
        self.origin = owner.origin;
        self.stop = owner.stop;
        self.commands = owner.commands;
        if !self.has_exit() { self.lease = owner.lease; }
        self.unclaimed_end = None;
        if self.attached.is_none() && self.away_since.is_none() {
            self.away_since = Some(Instant::now());
        }
        self.claimed.send_replace(true);
        Claimed {
            shared: self.shared.clone(),
            media: self.media.clone(),
            attachments: self.attachments.subscribe(),
        }
    }

    /// Output can still be catching up after a definitive exit.
    fn has_exit(&self) -> bool {
        self.shared.is_ended() || matches!(self.pending_end, Some(PendingEnd::Received(_) | PendingEnd::Reported(_, Some(_))))
    }

    fn receiving(&self) -> bool {
        !self.shared.is_ended() && !matches!(self.pending_end, Some(PendingEnd::Received(_)))
    }

    fn end_authority(&mut self) -> Option<Rc<JobOrigin>> {
        self.cancel.cancel();
        self.lease = None;
        self.start = None;
        self.commands.take().and_then(|_| self.origin.clone())
    }

    /// Ends the job as lost for `reason`, after the output that waited for
    /// a read of its kept output.
    fn lose(&mut self, id: &str, reason: &str) {
        if self.shared.is_ended() { return }
        if let Some(read) = self.resyncing.take() { read.release(self); }
        self.end_authority();
        let end = self.pending_end.take().map_or_else(|| JobEnd::lost(reason), PendingEnd::into_end);
        if self.is_claimed() || !matches!(end.status, ProcessEnd::Lost(_)) {
            command_ended(id, self, &end);
        }
        self.shared.finish(end);
    }

    /// Passes `chunk` to the consumer: the part of a stream's first
    /// `JOB_VIEW_BYTES` that reached it already is left out.
    fn deliver(&mut self, chunk: JobOutput) {
        let index = stream_index(chunk.stream);
        let end = chunk.offset + chunk.bytes.len() as u64;
        self.seen[index] = self.seen[index].max(end);
        if chunk.offset >= JOB_VIEW_BYTES as u64 {
            self.shared.push(chunk);
            return;
        }
        let head = self.head[index];
        if end <= head && !chunk.bytes.is_empty() {
            return;
        }
        let chunk = if chunk.offset < head {
            let skip = usize::try_from(head - chunk.offset).expect("within the chunk");
            JobOutput {
                stream: chunk.stream,
                offset: head,
                bytes: chunk.bytes.slice(skip..),
            }
        } else {
            chunk
        };
        self.head[index] = self.head[index].max(end);
        self.shared.push(chunk);
    }
}

/// The messages a read of a job's kept output stands for: each stream's
/// bytes within its first `JOB_VIEW_BYTES`, and its newest `JOB_VIEW_BYTES`
/// beyond them, at their offsets. The kept output leaves bytes out in one
/// place at most; the bytes after it end where each stream's length says.
fn kept_chunks(
    output: &jush_device_interface::WholeOutput,
    lengths: wire::OutputLengths,
) -> Vec<JobOutput> {
    use jush_device_interface::OutputRecord;
    let lengths = [lengths.stdout_bytes, lengths.stderr_bytes];
    let index = stream_index;
    let records = output.records();
    let gap = records
        .iter()
        .position(|record| matches!(record, OutputRecord::LeftOut(_)));
    // Where each record starts in its stream.
    let mut offsets: Vec<Option<u64>> = vec![None; records.len()];
    let mut before = [0u64; 2];
    for (at, record) in records.iter().enumerate().take(gap.unwrap_or(records.len())) {
        if let OutputRecord::Output(stream, bytes) = record {
            offsets[at] = Some(before[index(*stream)]);
            before[index(*stream)] += bytes.len() as u64;
        }
    }
    if let Some(gap) = gap {
        let mut after = lengths;
        for (at, record) in records.iter().enumerate().skip(gap + 1).rev() {
            if let OutputRecord::Output(stream, bytes) = record {
                let end = &mut after[index(*stream)];
                *end = end.saturating_sub(bytes.len() as u64);
                offsets[at] = Some(*end);
            }
        }
    }
    let mut chunks = Vec::new();
    let mut newest: [Vec<(u64, bytes::Bytes)>; 2] = Default::default();
    for (record, offset) in records.iter().zip(offsets) {
        let (OutputRecord::Output(stream, bytes), Some(offset)) = (record, offset) else {
            continue;
        };
        let view = JOB_VIEW_BYTES as u64;
        if offset < view {
            let take = usize::try_from((view - offset).min(bytes.len() as u64))
                .expect("within the chunk");
            chunks.push(JobOutput {
                stream: *stream,
                offset,
                bytes: bytes.slice(..take),
            });
        }
        let end = offset + bytes.len() as u64;
        if end > view {
            let start = offset.max(view);
            let skip = usize::try_from(start - offset).expect("within the chunk");
            newest[index(*stream)].push((start, bytes.slice(skip..)));
        }
    }
    for (stream, parts) in [StreamKind::Stdout, StreamKind::Stderr].into_iter().zip(newest) {
        // The stream's newest bytes, as the runner sends them while nobody
        // follows the job.
        let Some(end) = parts.last().map(|(start, bytes)| start + bytes.len() as u64) else {
            continue;
        };
        let view = JOB_VIEW_BYTES as u64;
        let from = end.saturating_sub(view).max(view);
        let mut bytes = Vec::new();
        for (start, part) in &parts {
            if start + part.len() as u64 <= from {
                continue;
            }
            let skip = usize::try_from(from.saturating_sub(*start)).expect("within the part");
            bytes.extend_from_slice(&part[skip..]);
        }
        chunks.push(JobOutput {
            stream,
            offset: from,
            bytes: bytes::Bytes::from(bytes),
        });
    }
    chunks
}
