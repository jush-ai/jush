//! Runner adoption (`crates/runner-protocol/src/wire/mod.rs`).
//!
//! The shard of a device's owner:
//!
//! - takes the socket the edge accepted, binds it to the device with the
//!   connection's policy, and serves it until either end closes it;
//! - revokes a device, which ends its connection for good;
//! - renames a device.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::time::Duration;

use axum::extract::ws::Message;
use jush_backend_database::StorageError;
use jush_backend_database::accounts::TokenHash;
use jush_backend_database::control::ControlService;
use jush_backend_database::running::RecordedJob;
use jush_backend_device_access::DeviceShard;
use jush_backend_database::devices::{
    DeviceChange, DeviceRecord, DeviceRemoval, FirstHome, ReplaceDeviceRefusal,
};
use jush_backend_page_sync::Part;
use jush_plugin_host::Lost;
use jush_runner_client::{Beginning, DeviceSession, Hello, Link, LinkOptions, RemoteDevice, device_identity};
use jush_device_interface::{DeviceErrorKind, DeviceFs as _};
use jush_backend_runners::claims::{ClaimOptions, ClaimRefusal};
use jush_backend_runners::codes::new_device_token;
use jush_backend_runners::devices::{
    DeviceRecorder, Download, RETURN_GRACE, Reported, RunnerSocket, Serving, Updating, send,
};
use jush_runner_protocol::wire::{HelloErrorCode, Inbound, KeptJob, Resume, RunnerInfo};
use jush_web_api_protocol::devices::DeviceKind;
use jush_web_api_protocol::ids::ConversationId;
use jush_web_api_protocol::devices::DeviceDto;
use jush_web_api_protocol::ids::DeviceId;
use std::sync::Arc;

use jush_backend_runners::prefetch::NextRelease;
use jush_runner_protocol::release::PrefetchState;
use tokio::sync::{oneshot, watch};
use tokio_util::task::AbortOnDropHandle;

use super::{Shard, Shards};
use super::policy::ShardPolicy;

/// One opener per conversation. Repeated hellos during an outage add
/// only jobs the next pass must check, not another retry task.
pub(super) type JobOpenings = RefCell<HashMap<ConversationId, HashMap<String, RecordedJob>>>;

/// Why a connection that did not answer its ping ended when a new one of
/// its device arrived.
const REPLACED: &str = "replaced by a new connection of the device's runner";

/// How often a device's pages hear of its download's progress, at most
/// (`crates/runner/src/update.rs`).
const DOWNLOAD_ANNOUNCED_EVERY: Duration = Duration::from_secs(1);

/// How long an ephemeral paired device may remain offline before it is revoked
/// automatically.
pub const EPHEMERAL_OFFLINE_GRACE: Duration = Duration::from_secs(10 * 60);

/// Backoff before retrying an ephemeral expiry check or revocation after a
/// transient storage error.
const EPHEMERAL_RETRY_BACKOFF: Duration = Duration::from_secs(30);

/// Pending auto-revocation timers for offline ephemeral paired devices,
/// generation-stamped so a stale timer can never revoke a reconnected or
/// rescheduled device.
#[derive(Default)]
pub(crate) struct EphemeralExpiry {
    timers: RefCell<HashMap<DeviceId, ArmedEphemeral>>,
    next_generation: Cell<u64>,
}

struct ArmedEphemeral {
    generation: u64,
    task: AbortOnDropHandle<()>,
}

impl EphemeralExpiry {
    /// Ends every timer, for the shard's close.
    pub(crate) fn clear(&self) {
        self.timers.borrow_mut().clear();
    }

    /// Cancels any pending expiry timer for `device`.
    pub(crate) fn cancel(&self, device: &DeviceId) {
        self.timers.borrow_mut().remove(device);
    }

    fn is_armed(&self, device: &DeviceId) -> bool {
        self.timers.borrow().contains_key(device)
    }

    fn next_generation(&self) -> u64 {
        let next = self.next_generation.get().wrapping_add(1);
        self.next_generation.set(next);
        next
    }

    fn current(&self, device: &DeviceId, generation: u64) -> bool {
        self.timers
            .borrow()
            .get(device)
            .is_some_and(|armed| armed.generation == generation)
    }

    /// Detaches and removes the timer for `device` when its generation still
    /// matches, so the firing task continues running without self-aborting.
    fn release(&self, device: &DeviceId, generation: u64) -> bool {
        let mut timers = self.timers.borrow_mut();
        if timers
            .get(device)
            .is_some_and(|armed| armed.generation == generation)
            && let Some(armed) = timers.remove(device)
        {
            drop(armed.task.detach());
            return true;
        }
        false
    }
}

/// Starts each shard that owns an ephemeral paired device at backend startup
/// so offline ephemeral devices left from a prior run expire on time.
pub async fn start_ephemeral_expiry(
    control: &ControlService,
    shards: &Shards,
) -> Result<(), StorageError> {
    for user in control.owners_of_ephemeral_devices().await? {
        if let Err(error) = shards.of(&user).call(|_, _| async {}).await {
            tracing::warn!(
                event = "ephemeral_devices.start_failed",
                %user,
                %error,
                "ephemeral devices were not reconciled on startup"
            );
        }
    }
    Ok(())
}

/// What a runner's hello says of the jobs it keeps (`crates/runner/src/connection/kept.rs`).
pub struct KeptJobs {
    /// The number this start of the runner drew.
    pub instance: u64,
    pub jobs: Vec<KeptJob>,
    /// The session the runner carries on, if it had one.
    pub resume: Option<Resume>,
}

impl Shard {
    /// Takes the socket of a runner that presented `device`'s token.
    pub async fn adopt_runner(
        self: Rc<Self>,
        device: DeviceRecord,
        token_hash: TokenHash,
        runner: RunnerInfo,
        kept: KeptJobs,
        mut socket: RunnerSocket,
    ) {
        let _gate = self.device_gates().acquire(device.id.clone()).await;
        // Re-verify the device token under the per-device lifecycle gate so a
        // runner authenticated just before a revocation or in-place
        // replacement cannot bind afterwards.
        let device = match self.services().control.device_by_token(token_hash).await {
            Ok(Some(fresh)) if fresh.id == device.id && fresh.user == *self.user() => fresh,
            Ok(_) => {
                let refusal = Inbound::HelloError {
                    code: HelloErrorCode::UnknownDevice,
                    reason: "unknown device".into(),
                };
                if send(&mut socket, &refusal).await.is_ok() {
                    let _ = socket.send(Message::Close(None)).await;
                }
                return;
            }
            Err(error) => {
                tracing::warn!(
                    event = "runner_adoption.read_failed",
                    device_id = %device.id,
                    what = "device_token",
                    outcome = "runner_reconnects",
                    error = &error as &dyn std::error::Error,
                    "the device's token could not be verified"
                );
                return;
            }
        };
        // The update the runner was sent to is over, whatever this hello
        // comes to.
        if self.devices().hello(&device.id) {
            self.mark(Part::Devices);
        }
        // The jobs the backend recorded on the device, which a backend that
        // started again takes up (`crates/runner-client/src/device_jobs.rs`).
        let recorded = match self.services().control.running_jobs(device.id.clone()).await {
            Ok(recorded) => recorded,
            Err(error) => {
                // Without them a restarted backend stops the device's jobs
                // as ones it has no command for, and their commands stay
                // running in their conversations' records.
                tracing::warn!(event = "runner_adoption.read_failed", device_id = %device.id, what = "running_jobs", error = &error as &dyn std::error::Error, "the device's running jobs could not be read; the runner reconnects");
                return;
            }
        };
        // The user's conversations, archived ones included, whose scratch
        // directories the runner keeps, and which of them are archived, whose
        // recordings it removes (`crates/runner-jobs/src/scratch.rs`).
        // Without them the runner would remove every one, so a runner whose
        // welcome cannot name them is dropped and connects again.
        let idle = self.idle_released();
        let on_device = match self.services().control.conversations_on(self.user().clone(), device.id.clone()).await {
            Ok(held) => held,
            Err(error) => {
                tracing::warn!(event = "runner_adoption.read_failed", device_id = %device.id, what = "held_conversations", outcome = "runner_reconnects", error = &error as &dyn std::error::Error, "the conversations the device holds could not be read");
                return;
            }
        };
        let with_agents = self.conversations_with_agents_on(&device.id);
        // Restricted devices learn only the non-archived conversations that
        // currently reach them: `conversations` keeps scratch directories for
        // every still-attached conversation (idle or active), while `held`
        // keeps resident processes only for active ones, and `archived` stays
        // empty so unrelated conversation UUIDs never leave the backend.
        let (conversations, archived, held) = if device.restricted {
            let reachable: std::collections::BTreeSet<ConversationId> =
                on_device.into_iter().chain(with_agents).collect();
            let conversations: Vec<String> = reachable.iter().map(ToString::to_string).collect();
            let held: Vec<String> = reachable
                .iter()
                .filter(|id| !idle.contains(*id))
                .map(ToString::to_string)
                .collect();
            (conversations, Vec::new(), held)
        } else {
            let named = match self.services().control.every_conversation(self.user().clone()).await {
                Ok(named) => named,
                Err(error) => {
                    tracing::warn!(event = "runner_adoption.read_failed", device_id = %device.id, what = "conversations", outcome = "runner_reconnects", error = &error as &dyn std::error::Error, "the user's conversations could not be read");
                    return;
                }
            };
            let conversations = named.iter().map(|named| named.id.to_string()).collect();
            let archived = named.iter().filter(|named| named.archived).map(|named| named.id.to_string()).collect();
            let marked = match self.services().control.interrupted_turns(self.user().clone()).await {
                Ok(marked) => marked.into_iter().map(|mark| mark.conversation),
                Err(error) => {
                    tracing::warn!(event = "runner_adoption.read_failed", device_id = %device.id, what = "interrupted_turns", outcome = "runner_reconnects", error = &error as &dyn std::error::Error, "the conversations a restart resumes could not be read");
                    return;
                }
            };
            let resuming = self.restart_resumes().all();
            let held: Vec<String> = on_device
                .into_iter()
                .chain(marked)
                .chain(resuming)
                .chain(with_agents)
                .filter(|id| !idle.contains(id))
                .map(|id| id.to_string())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            (conversations, archived, held)
        };
        let storage = match self.storage_rules().await {
            Ok(rules) => crate::shard::storage::wire_rules(rules),
            Err(error) => {
                tracing::warn!(event = "runner_adoption.read_failed", device_id = %device.id, what = "storage_rules", outcome = "runner_reconnects", error = &error as &dyn std::error::Error, "the user's storage rules could not be read");
                return;
            }
        };
        let stopped = match self.plugins().stopped_packages().await {
            Ok(stopped) => stopped,
            Err(error) => {
                tracing::warn!(event = "runner_adoption.read_failed", device_id = %device.id, what = "stopped_packages", outcome = "runner_reconnects", error = &error as &dyn std::error::Error, "the packages of the plugins turned off could not be read");
                return;
            }
        };
        let session = self.devices().session(&device.id);
        // A held connection that answers its ping keeps the device; one
        // that does not is the same runner's, lost without a close, and
        // gives way. A runner that carries its session on is the same one,
        // which lost the connection a network left held, so the held one
        // gives way without a ping.
        loop {
            self.devices().settled(&device.id).await;
            // From this check until the link is published nothing awaits, so
            // two runners of one device never both become online.
            let Some(held) = self.devices().link(&device.id) else {
                break;
            };
            if session.resumes(kept.instance, kept.resume) {
                tracing::info!(
                    event = "link.replaced",
                    device_id = %device.id,
                    cause = "resumed",
                    runner_name = %runner.name,
                    platform = %runner.platform,
                    "the device's runner carries its session on over a new connection, which replaces the held one"
                );
                held.disconnect(REPLACED);
                continue;
            }
            if held.answers(self.services().runners.probe).await {
                tracing::warn!(
                    event = "link.refused",
                    device_id = %device.id,
                    cause = "already_connected",
                    runner_name = %runner.name,
                    platform = %runner.platform,
                    "a runner's hello was refused: the device has a live connection"
                );
                let refusal = Inbound::HelloError {
                    code: HelloErrorCode::AlreadyConnected,
                    reason: format!("device {} already has a live connection", device.id),
                };
                // A runner that went away needs no refusal.
                if send(&mut socket, &refusal).await.is_ok() {
                    let _ = socket.send(Message::Close(None)).await;
                }
                return;
            }
            tracing::info!(
                event = "link.replaced",
                device_id = %device.id,
                cause = "no_answer",
                runner_name = %runner.name,
                platform = %runner.platform,
                "the device's connection did not answer its ping and gives way to a new one"
            );
            held.disconnect(REPLACED);
        }
        // Nothing awaits from the last check of the held connection until the
        // link is published, so the session carries on, or begins, for the
        // connection that is published.
        let beginning = session.begin(kept.instance, kept.resume);
        tracing::info!(
            event = if matches!(beginning, Beginning::Resumed { .. }) { "link.resumed" } else { "link.session_started" },
            device_id = %device.id,
            received = beginning.received(),
            "a runner's connection took the link's session"
        );
        let welcome = Inbound::HelloOk {
            device_id: device.id.to_string(),
            device_name: device.name.clone(),
            conversations,
            archived,
            held,
            stopped,
            session: session.number(),
            received: beginning.received(),
            storage,
        };
        // A runner that started anew kept nothing of its packages' state
        // (`crates/command-protocol/src/messages.rs`).
        let started_anew = device
            .runner_instance
            .is_some_and(|last| last != kept.instance);
        let hello = Hello {
            instance: kept.instance,
            release: runner.version.clone(),
            jobs: kept.jobs,
            last_release: device.runner_version.clone(),
            last_instance: device.runner_instance,
            managed: device.kind == DeviceKind::Managed,
            // A job whose start waits for the device was never sent: its
            // agent sends it once it takes it up.
            recorded: recorded
                .iter()
                .filter(|recorded| recorded.dispatch.sent())
                .map(|recorded| recorded.job.clone())
                .collect(),
        };
        // A closing shard takes no runner; dropping the socket closes it.
        let Some((serving, reported)) = self.bind(&device.id, device.restricted, runner, hello) else {
            return;
        };
        let jobs = self.devices().jobs(&device.id);
        for job in recorded {
            if job.dispatch.sent() {
                let shard = Rc::downgrade(&self);
                let unclaimed = job.clone();
                jobs.on_unclaimed_end(&job.job, move || {
                    if let Some(shard) = shard.upgrade() {
                        shard.take_up(unclaimed.conversation.clone(), Some(unclaimed));
                    }
                });
            }
            self.take_up(job.conversation.clone(), Some(job));
        }
        if started_anew {
            let shard = self.clone();
            let device = device.id.clone();
            self.tasks().spawn_local(async move {
                shard.package_lost(&device, Lost::Every).await;
            });
        }
        // The report is recorded before the welcome: the work the
        // connection queued runs after it, so no answer of that work reaches
        // an agent whose next context block still names what the runner no
        // longer reports.
        if let Some(settle) = reported.await {
            self.tasks().spawn_local(settle);
        }
        // A runner that went away before its welcome ends its connection at
        // once, as the connection reads its socket. What the connection
        // queued meanwhile leaves after the welcome.
        let _ = send(&mut socket, &welcome).await;
        self.forwards_presence(&device.id, true).await;
        self.projects_presence(&device.id).await;
        drop(_gate);
        serving.serve(socket).await;
        self.forwards_presence(&device.id, false).await;
        self.maybe_schedule_ephemeral_expiry(device.id).await;
    }

    /// Claims a waiting runner's socket into this shard — creating a new
    /// paired device or replacing an existing one in place under its
    /// per-device lifecycle gate — and reports the outcome on `bound`.
    ///
    /// Runs inside the runner's own shard task so cancelling the calling HTTP
    /// or CLI request mid-flight never aborts the handover or its rollback.
    /// Delivering `Inbound::Claimed` to the new runner is the irreversible
    /// commit point: once the runner holds its new token, the database record
    /// is never rolled back even if the shard begins closing.
    pub async fn adopt_claimed(
        self: Rc<Self>,
        runner: RunnerInfo,
        instance: u64,
        options: ClaimOptions,
        mut socket: RunnerSocket,
        bound: oneshot::Sender<Result<DeviceDto, ClaimRefusal>>,
    ) {
        let token = new_device_token();
        let hash = TokenHash::of(token.expose());
        let session_number = DeviceSession::draw_number();

        let (device, replacing, _gate) = if let Some(target) = options.replace {
            let gate = self.device_gates().acquire(target.clone()).await;
            if self.is_closing() {
                let _ = bound.send(Err(ClaimRefusal::UnknownCode));
                return;
            }
            let replaced = match self
                .services()
                .control
                .replace_device(
                    self.user().clone(),
                    target.clone(),
                    runner.platform,
                    hash.clone(),
                    options.ephemeral,
                    options.restricted,
                )
                .await
            {
                Ok(Ok(replaced)) => replaced,
                Ok(Err(ReplaceDeviceRefusal::NotFound)) => {
                    let _ = bound.send(Err(ClaimRefusal::DeviceNotFound));
                    return;
                }
                Ok(Err(ReplaceDeviceRefusal::Managed)) => {
                    let _ = bound.send(Err(ClaimRefusal::DeviceManaged));
                    return;
                }
                Err(error) => {
                    let _ = bound.send(Err(ClaimRefusal::Storage(error)));
                    return;
                }
            };
            let claimed = Inbound::Claimed {
                device_token: token,
                device_id: replaced.device.id.to_string(),
                device_name: replaced.device.name.clone(),
                session: session_number,
            };
            // Before `Claimed` is sent, the previous device and runner have not
            // been touched; a failure restores the old record cleanly.
            if send(&mut socket, &claimed).await.is_err() {
                let was_ephemeral = replaced.rollback.was_ephemeral();
                if let Err(error) = self
                    .services()
                    .control
                    .restore_replaced_device(replaced.rollback, hash)
                    .await
                {
                    tracing::error!(
                        event = "runner_adoption.rollback_failed",
                        device_id = %target,
                        error = &error as &dyn std::error::Error,
                        "failed to restore replaced device after claim send failure"
                    );
                } else if was_ephemeral
                    && !self.devices().connected(&target)
                    && !self.ephemeral_expiry().is_armed(&target)
                {
                    self.schedule_ephemeral_expiry(target, EPHEMERAL_OFFLINE_GRACE);
                }
                let _ = bound.send(Err(ClaimRefusal::UnknownCode));
                return;
            }
            // COMMIT POINT: the new runner now holds the rotated token.
            // Tear down any superseded runner, wait for its driver and pipes
            // to settle, and clear machine-specific persisted state before
            // starting the new session and binding.
            self.devices().revoke_for_replacement(&replaced.device.id);
            self.devices().settled(&replaced.device.id).await;
            let restricted_tightened =
                replaced.device.restricted && !replaced.rollback.was_restricted();
            if restricted_tightened {
                self.project_files().clear_device(&replaced.device.id);
            }
            match self
                .services()
                .control
                .clear_replaced_device_state(replaced.device.id.clone(), restricted_tightened)
                .await
            {
                Ok(cleared) => {
                    for conversation in cleared.running {
                        self.take_up(conversation, None);
                    }
                    for conversation in cleared.conversations {
                        self.mark(Part::Conversation(conversation));
                    }
                    if cleared.disabled_forwards {
                        self.mark(Part::PortForwards);
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        event = "runner_adoption.clear_failed",
                        device_id = %replaced.device.id,
                        what = "replaced_device_state",
                        error = &error as &dyn std::error::Error,
                        "the replaced device's previous runtime state could not be cleared"
                    );
                }
            }
            (replaced.device, true, Some(gate))
        } else {
            if self.is_closing() {
                let _ = bound.send(Err(ClaimRefusal::UnknownCode));
                return;
            }
            let device = match self
                .services()
                .control
                .create_device(
                    self.user().clone(),
                    runner.name.clone(),
                    runner.platform,
                    hash,
                    options.ephemeral,
                    options.restricted,
                )
                .await
            {
                Ok(device) => device,
                Err(error) => {
                    let _ = bound.send(Err(ClaimRefusal::Storage(error)));
                    return;
                }
            };
            let gate = self.device_gates().acquire(device.id.clone()).await;
            let claimed = Inbound::Claimed {
                device_token: token,
                device_id: device.id.to_string(),
                device_name: device.name.clone(),
                session: session_number,
            };
            if send(&mut socket, &claimed).await.is_err() {
                if let Err(error) = self
                    .services()
                    .control
                    .delete_device(device.id.clone())
                    .await
                {
                    tracing::error!(
                        event = "runner_adoption.rollback_failed",
                        device_id = %device.id,
                        error = &error as &dyn std::error::Error,
                        "failed to delete newly created device after claim send failure"
                    );
                }
                let _ = bound.send(Err(ClaimRefusal::UnknownCode));
                return;
            }
            (device, false, Some(gate))
        };

        // Past the commit point: if the shard is closing now, the new runner
        // already holds its token and will reconnect when the backend starts.
        let session = self.devices().session(&device.id);
        session.begin_numbered(instance, session_number);
        let hello = Hello {
            instance,
            release: runner.version.clone(),
            jobs: Vec::new(),
            last_release: None,
            last_instance: None,
            managed: false,
            recorded: Default::default(),
        };
        let Some((serving, reported)) = self.bind(&device.id, device.restricted, runner, hello) else {
            let _ = bound.send(Ok(self
                .devices()
                .dto(device, self.services().public_url.get())));
            return;
        };
        if replacing {
            // Plugins holding residents or cached CLI versions for the old
            // machine must drop them, as they do when a runner starts anew.
            let shard = self.clone();
            let device_id = device.id.clone();
            self.tasks().spawn_local(async move {
                shard.package_lost(&device_id, Lost::Every).await;
            });
        }
        if let Some(settle) = reported.await {
            self.tasks().spawn_local(settle);
        }
        let id = device.id.clone();
        // Refresh the stored record so the returned DTO carries the newly
        // recorded OS, runner version, mark number, and ephemeral flag.
        let dto_record = self
            .services()
            .control
            .device(id.clone())
            .await
            .ok()
            .flatten()
            .unwrap_or(device);
        let _ = bound.send(Ok(self
            .devices()
            .dto(dto_record, self.services().public_url.get())));
        if replacing {
            self.forwards_changed().await;
        }
        self.forwards_presence(&id, true).await;
        self.projects_presence(&id).await;
        drop(_gate);
        serving.serve(socket).await;
        self.forwards_presence(&id, false).await;
        self.maybe_schedule_ephemeral_expiry(id).await;
    }

    /// Reconciles persisted ephemeral paired devices for this user when the
    /// shard starts, arming expiry timers for any that are offline based on
    /// `COALESCE(last_seen_at, claimed_at)`.
    ///
    /// Always enforces at least `RETURN_GRACE` (3× the runner's 10 s maximum
    /// reconnect backoff) after startup so an ephemeral device that was online
    /// continuously before an unclean crash has time to reconnect before being
    /// considered offline.
    pub(crate) async fn reconcile_ephemeral_devices(self: Rc<Self>) {
        let devices = loop {
            if self.is_closing() {
                return;
            }
            match self
                .services()
                .control
                .ephemeral_devices(self.user().clone())
                .await
            {
                Ok(devices) => break devices,
                Err(error) => {
                    tracing::warn!(
                        event = "ephemeral_devices.reconcile_failed",
                        user = %self.user(),
                        error = &error as &dyn std::error::Error,
                        "ephemeral devices could not be listed on shard start; retrying"
                    );
                    tokio::time::sleep(EPHEMERAL_RETRY_BACKOFF).await;
                }
            }
        };
        if self.is_closing() {
            return;
        }
        let now = self.services().clock.now().to_jiff();
        for device in devices {
            if self.devices().connected(&device.id) || self.ephemeral_expiry().is_armed(&device.id) {
                continue;
            }
            let since = device.last_seen_at.unwrap_or(device.claimed_at).to_jiff();
            let elapsed = Duration::try_from(now.duration_since(since)).unwrap_or(Duration::ZERO);
            let remaining = EPHEMERAL_OFFLINE_GRACE.saturating_sub(elapsed);
            let returning = self
                .devices()
                .returning(&device.id)
                .unwrap_or(Duration::ZERO);
            self.schedule_ephemeral_expiry(
                device.id,
                remaining.max(RETURN_GRACE).max(returning),
            );
        }
    }

    /// After a runner connection ends, arms the ephemeral offline expiry timer
    /// if the device is still ephemeral, still exists, and is no longer
    /// connected. On a transient read error, arms the timer conservatively so
    /// the expiry task re-checks storage when the grace window ends instead of
    /// silently leaking an ephemeral device.
    async fn maybe_schedule_ephemeral_expiry(self: &Rc<Self>, device: DeviceId) {
        if self.is_closing() || self.devices().connected(&device) {
            return;
        }
        match self.services().control.device(device.clone()).await {
            Ok(Some(record)) if record.kind == DeviceKind::User && record.ephemeral => {
                self.schedule_ephemeral_expiry(device, EPHEMERAL_OFFLINE_GRACE);
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(
                    event = "device.ephemeral_check_failed",
                    device_id = %device,
                    error = &error as &dyn std::error::Error,
                    "device could not be read after disconnect; arming conservative ephemeral check"
                );
                self.schedule_ephemeral_expiry(device, EPHEMERAL_OFFLINE_GRACE);
            }
        }
    }

    fn schedule_ephemeral_expiry(self: &Rc<Self>, device: DeviceId, delay: Duration) {
        if self.is_closing() || self.devices().connected(&device) {
            return;
        }
        let generation = self.ephemeral_expiry().next_generation();
        let task = self.tasks().spawn_local(ephemeral_expiry_timer(
            Rc::downgrade(self),
            device.clone(),
            generation,
            delay,
        ));
        self.ephemeral_expiry().timers.borrow_mut().insert(
            device,
            ArmedEphemeral {
                generation,
                task: AbortOnDropHandle::new(task),
            },
        );
    }

    /// Publishes a new connection of the device under the shard's policy, with
    /// what records its runner's hello: its system and release, and the advance
    /// of each execution context the report changes
    /// (`crates/backend-database/src/selection.rs`).
    ///
    /// The record answers what settles a paired device's first home, which its
    /// caller runs while the connection serves, since the runner resolves its
    /// directories (`crates/server/src/main.rs`).
    ///
    /// None once the shard is closing, whose close ends every connection it
    /// published before.
    fn bind(
        self: &Rc<Self>,
        device: &DeviceId,
        restricted: bool,
        runner: RunnerInfo,
        hello: Hello,
    ) -> Option<(Serving, impl Future<Output = Option<impl Future<Output = ()> + 'static>> + 'static)> {
        if self.is_closing() {
            return None;
        }
        let jobs = self.devices().jobs(device);
        jobs.set_restricted(restricted);
        let hello_instance = hello.instance;
        let home = runner.identity.home_dir.clone();
        let (link, driver) = Link::new(LinkOptions {
            device: device.to_string(),
            identity: device_identity(&runner),
            kernel: runner.kernel.clone(),
            shell: runner.shell.clone(),
            memory: runner.hardware.memory,
            booted_at: runner.booted_at,
            pipes: self.pipes().clone(),
            policy: Rc::new(ShardPolicy::new(self, device.clone())),
            ping: self.services().runners.ping,
            jobs,
            session: self.devices().session(device),
            hello,
        });
        let seen = DeviceRecorder::new(
            self.services().control.clone(),
            self.services().sync.of(self.user()),
        );
        let serving = self
            .devices()
            .bind(
                device,
                link,
                driver,
                seen.clone(),
                Reported {
                    installation: runner.installation,
                    target: runner.native_target.clone(),
                },
            );
        // Only cancel an ephemeral offline timer after the new runner is bound
        // so a failed handshake never disarms pending auto-revocation.
        self.ephemeral_expiry().cancel(device);
        // What its conversations keep of its files is searched again on the
        // new connection, and it receives the plugins' directories.
        self.project_files().online(device);
        (&**self as &dyn DeviceShard).install_on(device);
        let access = Some(serving.device_access());
        let device = device.clone();
        let shard_weak = Rc::downgrade(self);
        let reported = async move {
            let first = seen
                .hello(
                    device.clone(),
                    runner.os,
                    runner.hardware,
                    runner.version,
                    hello_instance,
                    home,
                    runner.autostart_unavailable,
                    runner.elevation,
                )
                .await?;
            Some(settle_first_home(access, seen, device, first, shard_weak))
        };
        Some((serving, reported))
    }

    /// Restores the trees of the conversations whose commands ran on the user's
    /// Cloud `device`, which does not run as the backend starts: an upgrade
    /// stopped it.
    ///
    /// Each tree's agent takes its commands up as last recorded, without waking
    /// the Cloud: they stay recorded running until its runner's next hello
    /// says they were lost, to the upgrade when the release changed
    /// (`crates/runner-client/src/device_jobs.rs`).
    pub async fn take_up_stopped_cloud(self: Rc<Self>, device: DeviceId) {
        let jobs = self.retry_handoff("read stopped Cloud jobs", &device, || {
            self.services().control.running_jobs(device.clone())
        }).await;
        for job in jobs.into_iter().flatten() {
            self.take_up(job.conversation.clone(), Some(job));
        }
    }

    /// The tree takes up its own commands. Only the entries seen at
    /// hello need reconciliation. Revocation already removed its entries.
    fn take_up(self: &Rc<Self>, conversation: ConversationId, job: Option<RecordedJob>) {
        let Some(permit) = self.use_trees() else { return };
        let mut openings = self.job_openings.borrow_mut();
        let opening = openings.contains_key(&conversation);
        let pending = openings.entry(conversation.clone()).or_default();
        if let Some(job) = job { pending.insert(job.job.clone(), job); }
        if opening { return }
        let shard = self.clone();
        self.tasks().spawn_local(async move {
            let _permit = permit;
            while !shard.is_closing() {
                let jobs: Vec<_> = shard.job_openings.borrow_mut().get_mut(&conversation)
                    .expect("the opener owns the entry").drain().map(|(_, job)| job).collect();
                if let Err(error) = shard.restore_for_work(&conversation, "open job owner").await {
                    tracing::warn!(event = "runner_adoption.tree_restore_failed", %conversation, %error);
                }
                if !jobs.is_empty() {
                    shard.retry_handoff("check job records", &conversation, || {
                        shard.device_shard().reconcile_jobs(&conversation, &jobs)
                    }).await;
                }
                shard.delegation().recheck(conversation.clone());
                if shard.job_openings.borrow()[&conversation].is_empty() { break }
            }
            shard.job_openings.borrow_mut().remove(&conversation);
        });
    }

    /// Shows `device` as updating: its runner was just sent to the backend's
    /// runner release (`crates/runner/src/update.rs`).
    ///
    /// It shows so from the first such 409 until its next hello, or until the
    /// window of the runners' tuning passes without a byte of its download served.
    /// A retry's 409 changes nothing.
    pub fn runner_updating(self: &Rc<Self>, device: &DeviceId) {
        let until = tokio::time::Instant::now() + self.services().runners.updating;
        let began = self
            .devices()
            .begin_update(device, || Updating::new(until, self.update_expiry(device)));
        if began {
            self.mark(Part::Devices);
        }
    }

    /// Announces the end of `device`'s update to its pages once its window
    /// passed, which each byte its download is served moves on; the slot's
    /// drop of the update stops it, as the next hello does.
    fn update_expiry(self: &Rc<Self>, device: &DeviceId) -> AbortOnDropHandle<()> {
        let shard = Rc::downgrade(self);
        let device = device.clone();
        AbortOnDropHandle::new(tokio::task::spawn_local(async move {
            loop {
                let Some(until) = shard
                    .upgrade()
                    .and_then(|shard| shard.devices().update_until(&device))
                else {
                    return;
                };
                if tokio::time::Instant::now() >= until {
                    if let Some(shard) = shard.upgrade() {
                        shard.devices().update_abandoned(&device);
                        shard.mark(Part::Devices);
                    }
                    return;
                }
                tokio::time::sleep_until(until).await;
            }
        }))
    }

    /// Counts what a download of a runner executable has served `device`,
    /// as `served` announces it until the download ends (`crates/runner/src/update.rs`): the device's state carries the progress, its
    /// pages hear of it at most once a second, and while it moves an
    /// update the device was sent to shows on.
    pub fn runner_downloading(self: &Rc<Self>, device: DeviceId, mut served: watch::Receiver<Download>) {
        let request = self.devices().download_request();
        let shard = Rc::downgrade(self);
        // A closing shard waits for its tasks, and the download may outlast it.
        let closing = self.closing.clone();
        self.tasks().spawn_local(async move {
            let started = std::time::Instant::now();
            loop {
                let changed = tokio::select! {
                    () = closing.cancelled() => return,
                    changed = served.changed() => changed,
                };
                let Some(shard) = shard.upgrade() else {
                    return;
                };
                let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                if changed.is_err() {
                    let download = *served.borrow();
                    tracing::info!(
                        event = "runner_download.ended",
                        device_id = %device,
                        bytes = download.served,
                        total = download.size,
                        ms,
                        "a runner executable's download ended"
                    );
                    shard.devices().download_ended(&device, request, ms);
                    shard.mark(Part::Devices);
                    return;
                }
                let download = *served.borrow_and_update();
                tracing::debug!(
                    event = "runner_update.progress",
                    device_id = %device,
                    bytes = download.served,
                    total = download.size,
                    ms,
                    "a runner executable's download moved"
                );
                let until = tokio::time::Instant::now() + shard.services().runners.updating;
                shard
                    .devices()
                    .download_moved(&device, request, download, until, || shard.update_expiry(&device));
                shard.mark(Part::Devices);
                drop(shard);
                // What is served meanwhile waits for the next announcement.
                tokio::select! {
                    () = closing.cancelled() => return,
                    () = tokio::time::sleep(DOWNLOAD_ANNOUNCED_EVERY) => {}
                }
            }
        });
    }

    /// Has the runner of each of the user's paired devices that is
    /// connected download `next` ahead while it serves (`crates/runner/src/update.rs`): each is counted at once, and `next` hears how its
    /// download went, a connection that ends failing it.
    pub async fn prefetch(self: &Rc<Self>, next: Arc<NextRelease>) {
        let devices = match self.services().control.paired_devices(self.user().clone()).await {
            Ok(devices) => devices,
            Err(error) => {
                // Their runners download after the switch.
                tracing::warn!(event = "runner_release.devices_list_failed", error = &error as &dyn std::error::Error, "the devices to download the next runner cannot be listed");
                return;
            }
        };
        for device in devices {
            let Some(link) = self.devices().link(&device.id) else {
                continue;
            };
            next.begin(&device.id, &device.name);
            let target = self.devices().target(&device.id);
            let artifact = target
                .as_deref()
                .and_then(|target| next.release.targets.get(target))
                .cloned();
            let programs = next.programs(&self.services().public_url);
            let next = next.clone();
            self.tasks().spawn_local(async move {
                let state = match artifact {
                    None => PrefetchState::Failed {
                        reason: format!(
                            "the release has no runner for {}",
                            target.as_deref().unwrap_or("the device's system")
                        ),
                    },
                    Some(artifact) => match link
                        .prefetch(&next.release.release, &artifact.sha256, artifact.size, programs)
                        .await
                    {
                        Ok(()) => PrefetchState::Done,
                        Err(error) => PrefetchState::Failed {
                            reason: error.to_string(),
                        },
                    },
                };
                next.end(&device.id, &device.name, state);
            });
        }
    }

    /// Asks the device's Windows runner to run elevated, which shows a User
    /// Account Control prompt on its desktop, and answers once it shows or
    /// could not (`crates/runner/src/elevation.rs`); none when its runner is
    /// not connected.
    pub async fn elevate_device(
        &self,
        device: &DeviceId,
    ) -> Option<Result<jush_runner_protocol::wire::ElevationOutcome, jush_device_interface::DeviceError>> {
        let link = self.devices().link(device)?;
        Some(link.elevate().await)
    }

    /// Revokes a device, which nothing refuses.
    ///
    /// Its row goes with its attachments and its projects, whose conversations
    /// stay outside any project, and its runner hears that it was revoked and
    /// removes itself. The user's revocation and the runner's own request both
    /// come here.
    pub async fn revoke_device(self: &Rc<Self>, device: DeviceId) -> Result<DeviceRemoval, StorageError> {
        let _gate = self.device_gates().acquire(device.clone()).await;
        self.revoke_device_locked(device).await
    }

    async fn revoke_device_locked(self: &Rc<Self>, device: DeviceId) -> Result<DeviceRemoval, StorageError> {
        self.ephemeral_expiry().cancel(&device);
        let removal = self
            .services()
            .control
            .delete_device(device.clone())
            .await?;
        self.mark(Part::Devices);
        if !removal.projects.is_empty() {
            self.reconcile_project_pools_runtime().await;
        }
        for conversation in &removal.conversations {
            self.mark(Part::Conversation(conversation.clone()));
        }
        let projects = removal
            .projects
            .iter()
            .map(|project| project.name.clone())
            .collect();
        self.devices().revoke(&device, projects);
        // The commands recorded on it that the backend no longer holds, as
        // after a restart, are taken up to be lost with it.
        for conversation in &removal.running {
            self.take_up(conversation.clone(), None);
        }
        // The forwards it was an end of went with it.
        self.forwards_changed().await;
        Ok(removal)
    }

    /// Ends the connection of every device of the user, the Cloud included:
    /// the account was disabled, and its runners are refused until it is
    /// enabled again. Their runners connect again by themselves and are turned
    /// away without a word.
    pub async fn disconnect_runners(&self, reason: &str) -> Result<(), StorageError> {
        let control = &self.services().control;
        let mut devices = control.paired_devices(self.user().clone()).await?;
        devices.extend(control.managed_device(self.user().clone()).await?);
        for device in devices {
            // Disabling ends the authority, not just the socket. In
            // particular an upload might still have its HTTP connection.
            self.devices().session(&device.id).end(reason);
            self.devices().disconnect(&device.id, reason);
        }
        Ok(())
    }

    /// Changes the user's paired device `device`, its name or whether pages
    /// may reach it directly, which every page of the user's sees; none once
    /// the device is gone. The conversations that reach it go by its new
    /// name, which their pages and their agents' next context block see.
    pub async fn change_device(
        &self,
        device: DeviceId,
        change: DeviceChange,
    ) -> Result<Option<DeviceDto>, StorageError> {
        // Serialize against reconnect, replacement, and revocation so an
        // adoption pass cannot overwrite a concurrent access change or be
        // overwritten by a replacement rollback.
        let gate = self.device_gates().acquire(device.clone()).await;
        let Some(changed) = self.services().control.change_device(device.clone(), change).await? else {
            return Ok(None);
        };
        let jobs = self.devices().jobs(&device);
        let was_restricted = jobs.is_restricted();
        jobs.set_restricted(changed.device.restricted);
        if changed.device.restricted && !was_restricted {
            self.devices()
                .session(&device)
                .stop_all_calls("device was restricted");
            self.project_files().clear_device(&device);
            (self as &dyn DeviceShard).install_on(&device);
            self.mark(Part::PortForwards);
        } else if !changed.device.restricted && was_restricted {
            self.project_files().online(&device);
            (self as &dyn DeviceShard).install_on(&device);
        }
        self.mark(Part::Devices);
        for conversation in changed.conversations {
            self.mark(Part::Conversation(conversation));
        }
        drop(gate);
        // Its route decides whether its forwards' runners talk directly, and
        // restricting it immediately removes any Listen On forwards.
        self.forwards_changed().await;
        Ok(Some(
            self.devices()
                .dto(changed.device, self.services().public_url.get()),
        ))
    }

    /// The user's devices as the web app sees them.
    pub async fn device_list(&self) -> Result<Vec<DeviceDto>, StorageError> {
        self.devices()
            .device_list(
                &self.services().control,
                self.user(),
                self.services().public_url.get(),
            )
            .await
    }
}

/// Has the runner of `access` resolve each directory `first` names, then
/// records the device's first home (`crates/server/src/main.rs`). A
/// directory gone is kept as it is; a runner that went away leaves the home
/// unrecorded, which its next hello settles again.
async fn settle_first_home(
    access: Option<RemoteDevice>,
    seen: DeviceRecorder,
    device: DeviceId,
    first: FirstHome,
    shard: Weak<Shard>,
) {
    let Some(access) = access else {
        return;
    };
    let mut resolved = HashMap::new();
    for directory in &first.directories {
        match access.realpath(directory).await {
            Ok(real) => {
                resolved.insert(directory.clone(), real);
            }
            Err(error) if matches!(error.kind, DeviceErrorKind::Failed { .. }) => {}
            Err(_) => return,
        }
    }
    seen.settle_first_home(device, first, resolved).await;
    if let Some(shard) = shard.upgrade() {
        shard.reconcile_project_pools_runtime().await;
    }
}

/// Waits `delay` (plus any remaining post-restart returning window), acquires
/// the per-device lifecycle gate, re-checks connection state, generation, and
/// stored `ephemeral` flag atomically with revocation, and retries after a
/// short backoff on transient storage errors.
async fn ephemeral_expiry_timer(
    shard: Weak<Shard>,
    device: DeviceId,
    generation: u64,
    mut delay: Duration,
) {
    loop {
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        let Some(live) = shard.upgrade() else {
            return;
        };
        if live.is_closing() || !live.ephemeral_expiry().current(&device, generation) {
            return;
        }
        let _gate = live.device_gates().acquire(device.clone()).await;
        if live.is_closing() || !live.ephemeral_expiry().current(&device, generation) {
            return;
        }
        if live.devices().connected(&device) {
            live.ephemeral_expiry().release(&device, generation);
            return;
        }
        if let Some(rest) = live.devices().returning(&device) {
            drop(_gate);
            delay = rest;
            continue;
        }
        let record = match live.services().control.device(device.clone()).await {
            Ok(Some(record)) => record,
            Ok(None) => {
                live.ephemeral_expiry().release(&device, generation);
                return;
            }
            Err(error) => {
                tracing::warn!(
                    event = "device.ephemeral_check_failed",
                    device_id = %device,
                    error = &error as &dyn std::error::Error,
                    "ephemeral device could not be checked before auto-revocation; retrying"
                );
                drop(_gate);
                delay = EPHEMERAL_RETRY_BACKOFF;
                continue;
            }
        };
        if live.is_closing()
            || !live.ephemeral_expiry().current(&device, generation)
            || record.user != *live.user()
            || record.kind != DeviceKind::User
            || !record.ephemeral
            || live.devices().connected(&device)
            || live.devices().returning(&device).is_some()
        {
            live.ephemeral_expiry().release(&device, generation);
            return;
        }
        if !live.ephemeral_expiry().release(&device, generation) {
            return;
        }
        tracing::info!(
            event = "device.ephemeral_expired",
            device_id = %device,
            device_name = %record.name,
            "revoking ephemeral paired device after offline grace window"
        );
        if let Err(error) = live.revoke_device_locked(device.clone()).await {
            tracing::warn!(
                event = "device.ephemeral_revoke_failed",
                device_id = %device,
                error = &error as &dyn std::error::Error,
                "expired ephemeral device could not be revoked; retrying"
            );
            drop(_gate);
            live.schedule_ephemeral_expiry(device, EPHEMERAL_RETRY_BACKOFF);
        }
        return;
    }
}
