//! Runner adoption (`crates/runner-protocol/src/wire/mod.rs`).
//!
//! The core of a device's owner:
//!
//! - takes the socket the edge accepted, binds it to the device with the
//!   connection's policy, and serves it until either end closes it;
//! - takes the socket of a runner a claim paired, on a device it makes or in
//!   the place of a paired one, which keeps its id, name, projects and
//!   conversations;
//! - revokes a device, which ends its connection for good, and an ephemeral
//!   one by itself once it has been offline for its grace window;
//! - renames a device.
//!
//! One gate per device orders what changes whose runner a device is: a
//! runner's reconnection, a replacement, a revocation and an ephemeral
//! device's expiry.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::time::Duration;

use axum::extract::ws::Message;
use jush_core_store::StorageError;
use jush_core_store::devices::{DeviceChange, DeviceRecord, FirstHome, ReplaceDeviceRefusal, new_device_id};
use jush_core_sync::Part;
use jush_plugin_host::Lost;
use jush_core_store::tokens::TokenHash;
use jush_runner_client::{Beginning, DeviceSession, Hello, Link, LinkOptions, RemoteDevice, device_identity};
use jush_device_interface::{DeviceErrorKind, DeviceFs as _};
use jush_core_devices::claims::{ClaimGrant, ClaimRefusal, PresentedToken};
use jush_core_devices::codes::new_device_token;
use jush_core_devices::devices::{
    DeviceRecorder, Download, RETURN_GRACE, Reported, RunnerSocket, Serving, Updating, send,
};
use jush_runner_protocol::wire::{HelloErrorCode, Inbound, KeptJob, Resume, RunnerInfo, RunnerPlatform};
use jush_web_api_protocol::devices::DeviceKind;
use jush_web_api_protocol::ids::ConversationId;
use jush_web_api_protocol::devices::DeviceDto;
use jush_web_api_protocol::ids::DeviceId;

use tokio::sync::watch;
use tokio_util::task::AbortOnDropHandle;

use super::Core;
use super::policy::CorePolicy;

/// Why a connection that did not answer its ping ended when a new one of
/// its device arrived.
const REPLACED: &str = "replaced by a new connection of the device's runner";

/// How often a device's pages hear of its download's progress, at most
/// (`crates/runner/src/update.rs`).
const DOWNLOAD_ANNOUNCED_EVERY: Duration = Duration::from_secs(1);

/// How long an ephemeral device stays offline before it is revoked: long
/// enough to outlast a dropped network, a runner's update and a quick restart
/// of its machine, short enough that the machines of finished jobs do not pile
/// up in the list.
const EPHEMERAL_OFFLINE_GRACE: Duration = Duration::from_secs(10 * 60);

/// How long an ephemeral device's expiry waits before it tries again after
/// its record could not be read or changed.
const EPHEMERAL_RETRY_BACKOFF: Duration = Duration::from_secs(30);

/// The expiries armed for the ephemeral devices that are offline, each with
/// the generation it was armed in: an expiry armed again, or cancelled by a
/// connection, never revokes on behalf of an earlier one.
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
    /// Ends every expiry, as the core closes.
    pub(crate) fn clear(&self) {
        self.timers.borrow_mut().clear();
    }

    /// Ends the expiry of `device`, if it has one.
    fn cancel(&self, device: &DeviceId) {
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

    /// Takes the expiry of `device` out of the list while its generation is
    /// still `generation`, without aborting the task that runs it, which is
    /// the caller. Answers whether it was.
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

/// What a runner's hello says of the jobs it keeps (`crates/runner/src/connection/kept.rs`).
pub struct KeptJobs {
    /// The number this start of the runner drew.
    pub instance: u64,
    pub jobs: Vec<KeptJob>,
    /// The session the runner carries on, if it had one.
    pub resume: Option<Resume>,
}

/// The name a device a program makes takes, with (2), (3) when it is taken.
const DEVICE_NAME: &str = "Device";

impl Core {
    /// Makes a device whose runner a program connects over a channel of its
    /// own: *Device*, or *Device (2)* when that name is taken, of the platform its
    /// runner's first hello reports.
    pub async fn create_device(&self) -> Result<DeviceDto, StorageError> {
        let names: Vec<String> = self
            .store()
            .paired_devices()
            .await?
            .into_iter()
            .map(|device| device.name)
            .collect();
        let name = crate::provider_settings::free_label(DEVICE_NAME.to_owned(), |name| {
            names.iter().any(|taken| taken == name)
        });
        let record = self.store().create_device(new_device_id(), name, RunnerPlatform::Linux, None, false).await?;
        self.mark(Part::Devices);
        Ok(self.devices().dto(record, self.services().public_url.get()))
    }

    /// Takes the socket of a runner for `device`, which its token found, or
    /// which the channel it came on names when it presented none.
    pub async fn adopt_runner(
        self: Rc<Self>,
        device: DeviceRecord,
        presented: Option<PresentedToken>,
        runner: RunnerInfo,
        kept: KeptJobs,
        mut socket: RunnerSocket,
    ) {
        let gate = self.device_gates().acquire(device.id.clone()).await;
        // The device was found before the gate: a revocation or a
        // replacement since then leaves this runner no device. Its token is
        // looked up again, since a record read after the lookup may already
        // be the replacement's; a device a channel names keeps its claim
        // time until a replacement gives it a new one.
        let now = match presented {
            Some(PresentedToken { tokens, token }) => match tokens.finds(self.store(), &device.id, token).await {
                Ok(true) => self.store().device(device.id.clone()).await,
                Ok(false) => Ok(None),
                Err(error) => Err(error),
            },
            None => self
                .store()
                .device(device.id.clone())
                .await
                .map(|now| now.filter(|now| now.claimed_at == device.claimed_at)),
        };
        let device = match now {
            Ok(Some(now)) => now,
            Ok(None) => {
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
                tracing::warn!(event = "runner_adoption.read_failed", device_id = %device.id, what = "device", outcome = "runner_reconnects", error = &error as &dyn std::error::Error, "the device could not be read");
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
        let recorded = match self.store().running_jobs(device.id.clone()).await {
            Ok(recorded) => recorded,
            Err(error) => {
                // Without them a restarted backend stops the device's jobs
                // as ones it has no command for, and their commands stay
                // running in their conversations' records.
                tracing::warn!(event = "runner_adoption.read_failed", device_id = %device.id, what = "running_jobs", error = &error as &dyn std::error::Error, "the device's running jobs could not be read");
                Vec::new()
            }
        };
        // The user's conversations, released ones included, whose scratch
        // directories the runner keeps, and which of them are released, whose
        // scratch directories it removes (`crates/runner-jobs/src/scratch.rs`).
        // Without them the runner would remove every one, so a runner whose
        // welcome cannot name them is dropped and connects again.
        let records = match self.store().conversations().await {
            Ok(records) => records,
            Err(error) => {
                tracing::warn!(event = "runner_adoption.read_failed", device_id = %device.id, what = "conversations", outcome = "runner_reconnects", error = &error as &dyn std::error::Error, "the user's conversations could not be read");
                return;
            }
        };
        let conversations = records.iter().map(|record| record.id.to_string()).collect();
        let over = records.iter().filter(|record| record.released).map(|record| record.id.to_string()).collect();
        // What the device is to hold services for, and the packages it is to
        // hold none of: it lets go of every other at once. Without them it
        // would release what is in use, so a runner whose welcome cannot name
        // them is dropped and connects again.
        let idle = self.idle_released();
        // Beside the conversations whose records name the device: those a
        // restart is resuming, whose trees are not open yet, first those
        // still marked, then those whose mark was taken; and last those whose
        // open tree has a live subagent there, which a move of the
        // conversation left on it. Read in that order, a conversation that
        // goes from one to the next meanwhile is named by one of them.
        let held = match self.store().conversations_on(device.id.clone()).await {
            Ok(held) => held,
            Err(error) => {
                tracing::warn!(event = "runner_adoption.read_failed", device_id = %device.id, what = "held_conversations", outcome = "runner_reconnects", error = &error as &dyn std::error::Error, "the conversations the device holds could not be read");
                return;
            }
        };
        let marked = match self.store().interrupted_turns().await {
            Ok(marked) => marked.into_iter().map(|mark| mark.conversation),
            Err(error) => {
                tracing::warn!(event = "runner_adoption.read_failed", device_id = %device.id, what = "interrupted_turns", outcome = "runner_reconnects", error = &error as &dyn std::error::Error, "the conversations a restart resumes could not be read");
                return;
            }
        };
        let resuming = self.restart_resumes().all();
        let with_agents = self.conversations_with_agents_on(&device.id);
        let held: Vec<String> = held
            .into_iter()
            .chain(marked)
            .chain(resuming)
            .chain(with_agents)
            .filter(|id| !idle.contains(id))
            .map(|id| id.to_string())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        let storage = match self.storage_rules().await {
            Ok(rules) => crate::storage::wire_rules(rules),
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
            over,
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
                .filter(|recorded| recorded.sent)
                .map(|recorded| recorded.job.clone())
                .collect(),
        };
        // A closing core takes no runner; dropping the socket closes it.
        let Some((serving, reported)) = self.bind(&device.id, runner, hello) else {
            return;
        };
        self.take_up(recorded.into_iter().map(|recorded| recorded.conversation));
        if started_anew {
            let core = self.clone();
            let device = device.id.clone();
            self.tasks().spawn_local(async move {
                core.package_lost(&device, Lost::Every).await;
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
        self.directories_presence(&device.id).await;
        drop(gate);
        serving.serve(socket).await;
        self.forwards_presence(&device.id, false).await;
        self.expire_if_ephemeral(device.id).await;
    }

    /// Takes the socket of a runner a claim handed this core: makes its
    /// device, or gives it the place of the paired device the claim names,
    /// and answers the device on the grant once the runner is bound, or why
    /// the claim was refused.
    ///
    /// The runner's own task runs it, so a caller that stops waiting for the
    /// claim never cuts a replacement or its rollback short. Sending the
    /// runner its token is the point of no return: the device stays as the
    /// runner holds it from then on, even when the core starts to close.
    pub async fn adopt_claimed(self: Rc<Self>, runner: RunnerInfo, instance: u64, grant: ClaimGrant, mut socket: RunnerSocket) {
        let ClaimGrant {
            owner,
            options,
            tokens,
            bound,
        } = grant;
        let token = new_device_token();
        let hash = TokenHash::of(token.expose());
        let number = DeviceSession::draw_number();
        let (device, replacing, gate) = if let Some(target) = options.replace {
            let gate = self.device_gates().acquire(target.clone()).await;
            if self.is_closing() {
                let _ = bound.send(Err(ClaimRefusal::UnknownCode));
                return;
            }
            let replaced = match tokens
                .replace(self.store(), &owner, target.clone(), &runner, hash, options.ephemeral)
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
                session: number,
            };
            // Until the runner holds its token, neither the device's runner
            // nor what it left was touched: a runner lost on the way leaves
            // the device as it was.
            if send(&mut socket, &claimed).await.is_err() {
                let was_ephemeral = replaced.rollback.was_ephemeral();
                match tokens.restore(self.store(), &owner, replaced).await {
                    Ok(()) => {
                        if was_ephemeral && !self.devices().connected(&target) && !self.ephemeral_expiry().is_armed(&target) {
                            self.schedule_ephemeral_expiry(target, EPHEMERAL_OFFLINE_GRACE);
                        }
                    }
                    Err(error) => {
                        tracing::error!(event = "runner_adoption.rollback_failed", device_id = %target, error = &error as &dyn std::error::Error, "a replaced device whose new runner went away could not be put back");
                    }
                }
                let _ = bound.send(Err(ClaimRefusal::UnknownCode));
                return;
            }
            // The runner holds its token. The runner it replaces removes
            // itself and loses its jobs; once its connection settled, what it
            // left on the device goes, and the commands it ran are lost.
            self.devices().revoke_for_replacement(&replaced.device.id);
            self.devices().settled(&replaced.device.id).await;
            match self.store().clear_replaced_device_state(replaced.device.id.clone()).await {
                Ok(running) => self.take_up(running.into_iter()),
                Err(error) => {
                    tracing::warn!(event = "runner_adoption.clear_failed", device_id = %replaced.device.id, what = "replaced_device_state", error = &error as &dyn std::error::Error, "what the replaced runner left on its device could not be cleared");
                }
            }
            if let Err(error) = self.starter().device_replaced(&replaced.device.id).await {
                tracing::warn!(event = "runner_adoption.clear_failed", device_id = %replaced.device.id, what = "worktrees", error = &error as &dyn std::error::Error, "what the replaced runner reported of its device could not be cleared");
            }
            (replaced.device, true, gate)
        } else {
            if self.is_closing() {
                let _ = bound.send(Err(ClaimRefusal::UnknownCode));
                return;
            }
            let device = match tokens
                .create(self.store(), &owner, new_device_id(), &runner, hash, options.ephemeral)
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
                session: number,
            };
            // A runner lost on the way leaves no device.
            if send(&mut socket, &claimed).await.is_err() {
                if let Err(error) = tokens.delete(self.store(), device.id.clone()).await {
                    tracing::error!(event = "runner_adoption.rollback_failed", device_id = %device.id, error = &error as &dyn std::error::Error, "a device whose runner went away could not be deleted");
                }
                let _ = bound.send(Err(ClaimRefusal::UnknownCode));
                return;
            }
            (device, false, gate)
        };
        // The runner's next hello resumes the session it begins now.
        self.devices().session(&device.id).begin_numbered(instance, number);
        let hello = Hello {
            instance,
            release: runner.version.clone(),
            jobs: Vec::new(),
            last_release: None,
            last_instance: None,
            managed: false,
            recorded: Default::default(),
        };
        // A closing core takes no runner, which holds its token all the same
        // and connects again once the core opens.
        let Some((serving, reported)) = self.bind(&device.id, runner, hello) else {
            let _ = bound.send(Ok(self.devices().dto(device, self.services().public_url.get())));
            return;
        };
        if replacing {
            // The plugins let go of what they kept for the machine it
            // replaced, as for a runner that started anew.
            let core = self.clone();
            let id = device.id.clone();
            self.tasks().spawn_local(async move {
                core.package_lost(&id, Lost::Every).await;
            });
        }
        if let Some(settle) = reported.await {
            self.tasks().spawn_local(settle);
        }
        // The claim that waits for this answer may have gone; the runner is
        // paired all the same. The record answered is the one the runner's
        // report left: its system, release and badge number.
        let id = device.id.clone();
        let record = self.store().device(id.clone()).await.ok().flatten().unwrap_or(device);
        let _ = bound.send(Ok(self.devices().dto(record, self.services().public_url.get())));
        self.forwards_presence(&id, true).await;
        self.directories_presence(&id).await;
        drop(gate);
        serving.serve(socket).await;
        self.forwards_presence(&id, false).await;
        self.expire_if_ephemeral(id).await;
    }

    /// Arms the expiry of each ephemeral device that is offline as the core
    /// opens, for what is left of its grace window since it was last seen,
    /// and at least the time a runner that was online before the core closed
    /// takes to connect again.
    pub(crate) async fn reconcile_ephemeral_devices(self: Rc<Self>) {
        let devices = loop {
            if self.is_closing() {
                return;
            }
            match self.store().ephemeral_devices().await {
                Ok(devices) => break devices,
                Err(error) => {
                    tracing::warn!(event = "ephemeral_devices.reconcile_failed", error = &error as &dyn std::error::Error, "the ephemeral devices could not be read as the core opened; trying again");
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
            let offline = Duration::try_from(now.duration_since(since)).unwrap_or(Duration::ZERO);
            let left = EPHEMERAL_OFFLINE_GRACE.saturating_sub(offline);
            let returning = self.devices().returning(&device.id).unwrap_or(Duration::ZERO);
            self.schedule_ephemeral_expiry(device.id, left.max(RETURN_GRACE).max(returning));
        }
    }

    /// Arms the expiry of `device`, whose connection ended, when it is an
    /// ephemeral paired device and no other connection took its place. A
    /// record that cannot be read arms it too: the expiry reads it again
    /// before it revokes anything.
    async fn expire_if_ephemeral(self: &Rc<Self>, device: DeviceId) {
        if self.is_closing() || self.devices().connected(&device) {
            return;
        }
        match self.store().device(device.clone()).await {
            Ok(Some(record)) if record.kind == DeviceKind::User && record.ephemeral => {
                self.schedule_ephemeral_expiry(device, EPHEMERAL_OFFLINE_GRACE);
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(event = "device.ephemeral_check_failed", device_id = %device, error = &error as &dyn std::error::Error, "a device whose connection ended could not be read; its expiry checks it again");
                self.schedule_ephemeral_expiry(device, EPHEMERAL_OFFLINE_GRACE);
            }
        }
    }

    fn schedule_ephemeral_expiry(self: &Rc<Self>, device: DeviceId, delay: Duration) {
        if self.is_closing() || self.devices().connected(&device) {
            return;
        }
        let generation = self.ephemeral_expiry().next_generation();
        let task = self
            .tasks()
            .spawn_local(ephemeral_expiry(Rc::downgrade(self), device.clone(), generation, delay));
        self.ephemeral_expiry().timers.borrow_mut().insert(
            device,
            ArmedEphemeral {
                generation,
                task: AbortOnDropHandle::new(task),
            },
        );
    }

    /// Publishes a new connection of the device under the core's policy, with
    /// what records its runner's hello: its system and release, and the advance
    /// of each execution context the report changes
    /// (`crates/core-store/src/selection.rs`).
    ///
    /// The record answers what settles a paired device's first home, which its
    /// caller runs while the connection serves, since the runner resolves its
    /// directories (`crates/server/src/main.rs`).
    ///
    /// None once the core is closing, whose close ends every connection it
    /// published before.
    fn bind(
        self: &Rc<Self>,
        device: &DeviceId,
        runner: RunnerInfo,
        hello: Hello,
    ) -> Option<(Serving, impl Future<Output = Option<impl Future<Output = ()> + 'static>> + 'static)> {
        if self.is_closing() {
            return None;
        }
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
            policy: Rc::new(CorePolicy::new(self, device.clone())),
            ping: self.services().runners.ping,
            jobs: self.devices().jobs(device),
            session: self.devices().session(device),
            hello,
        });
        let seen = DeviceRecorder::new(
            self.store().clone(),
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
        // Only a runner bound ends an ephemeral device's expiry: one whose
        // hello failed leaves it armed.
        self.ephemeral_expiry().cancel(device);
        // What its conversations keep of its files is searched again on the
        // new connection, and it receives the plugins' directories.
        self.project_files().online(device);
        self.device_core().install_on(device);
        let access = Some(serving.device_access());
        let device = device.clone();
        let core = self.this();
        let reported = async move {
            let listed = match core.starter().directories_on(&device).await {
                Ok(listed) => listed,
                Err(error) => {
                    tracing::warn!(event = "runner_adoption.read_failed", device_id = %device, what = "listed_directories", error = &error as &dyn std::error::Error, "the directories the starter keeps on the device could not be read");
                    Vec::new()
                }
            };
            let first = seen
                .hello(
                    device.clone(),
                    runner.platform,
                    runner.os,
                    runner.hardware,
                    runner.version,
                    hello_instance,
                    home,
                    runner.autostart_unavailable,
                    runner.elevation,
                    listed,
                )
                .await?;
            Some(settle_first_home(core, access, seen, device, first))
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
        match self.store().running_jobs(device.clone()).await {
            Ok(recorded) => self.take_up(recorded.into_iter().map(|recorded| recorded.conversation)),
            Err(error) => {
                tracing::warn!(event = "runner_adoption.read_failed", device_id = %device, what = "stopped_cloud_jobs", error = &error as &dyn std::error::Error, "the stopped Cloud's running jobs could not be read");
            }
        }
    }

    /// Restores the tree of each of `conversations`, whose commands ran on a
    /// device whose runner just connected, as an `open` does.
    ///
    /// The agent that ran each command takes it up again and hears of its end
    /// (`crates/agent-session/src/reports.rs`). A tree that is live already is
    /// left as it is.
    fn take_up(self: &Rc<Self>, conversations: impl Iterator<Item = ConversationId>) {
        let conversations: std::collections::BTreeSet<ConversationId> = conversations.collect();
        for conversation in conversations {
            // Counted before the open, so the close waits for it before the
            // agent shuts down.
            let opening = self.tree_openers().token();
            let core = self.clone();
            self.tasks().spawn_local(async move {
                let _opening = opening;
                if core.is_closing() {
                    return;
                }
                if let Err(error) = core.restore_tree(&conversation).await {
                    tracing::warn!(event = "runner_adoption.tree_restore_failed", %conversation, %error, "the tree whose commands ran on the device was not restored");
                }
            });
        }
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
        let core = Rc::downgrade(self);
        let device = device.clone();
        AbortOnDropHandle::new(tokio::task::spawn_local(async move {
            loop {
                let Some(until) = core
                    .upgrade()
                    .and_then(|core| core.devices().update_until(&device))
                else {
                    return;
                };
                if tokio::time::Instant::now() >= until {
                    if let Some(core) = core.upgrade() {
                        core.devices().update_abandoned(&device);
                        core.mark(Part::Devices);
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
        let core = Rc::downgrade(self);
        // A closing core waits for its tasks, and the download may outlast it.
        let closing = self.closing.clone();
        self.tasks().spawn_local(async move {
            let started = std::time::Instant::now();
            loop {
                let changed = tokio::select! {
                    () = closing.cancelled() => return,
                    changed = served.changed() => changed,
                };
                let Some(core) = core.upgrade() else {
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
                    core.devices().download_ended(&device, request, ms);
                    core.mark(Part::Devices);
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
                let until = tokio::time::Instant::now() + core.services().runners.updating;
                core
                    .devices()
                    .download_moved(&device, request, download, until, || core.update_expiry(&device));
                core.mark(Part::Devices);
                drop(core);
                // What is served meanwhile waits for the next announcement.
                tokio::select! {
                    () = closing.cancelled() => return,
                    () = tokio::time::sleep(DOWNLOAD_ANNOUNCED_EVERY) => {}
                }
            }
        });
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
    /// Its row goes with its attachments, after what the starter keeps of it,
    /// whose names are answered; its conversations stay, and its runner hears
    /// that it was revoked and removes itself. The user's revocation and the
    /// runner's own request both come here.
    pub async fn revoke_device(self: &Rc<Self>, device: DeviceId) -> Result<Vec<String>, StorageError> {
        let _gate = self.device_gates().acquire(device.clone()).await;
        self.revoke_device_locked(device).await
    }

    /// [`Self::revoke_device`] for a caller that holds the device's gate.
    async fn revoke_device_locked(self: &Rc<Self>, device: DeviceId) -> Result<Vec<String>, StorageError> {
        self.ephemeral_expiry().cancel(&device);
        // Its token opens nothing from now on.
        let projects = self.starter().device_removed(&device).await?;
        let removal = self.store().delete_device(device.clone()).await?;
        self.mark(Part::Devices);
        for conversation in &removal.conversations {
            self.mark(Part::Conversation(conversation.clone()));
        }
        self.devices().revoke(&device, projects.clone());
        // The commands recorded on it that the backend no longer holds, as
        // after a restart, are taken up to be lost with it.
        self.take_up(removal.running.iter().cloned());
        // The forwards it was an end of went with it.
        self.forwards_changed().await;
        Ok(projects)
    }

    /// Ends the connection of every device of the user, the Cloud included:
    /// the account was disabled, and its runners are refused until it is
    /// enabled again. Their runners connect again by themselves and are turned
    /// away without a word.
    pub async fn disconnect_runners(&self, reason: &str) -> Result<(), StorageError> {
        let store = self.store();
        let mut devices = store.paired_devices().await?;
        devices.extend(store.managed_device().await?);
        for device in devices {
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
        let Some(changed) = self.store().change_device(device, change).await? else {
            return Ok(None);
        };
        self.mark(Part::Devices);
        for conversation in changed.conversations {
            self.mark(Part::Conversation(conversation));
        }
        // Its route decides whether its forwards' runners talk directly.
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
                self.store(),
                self.services().public_url.get(),
            )
            .await
    }
}

/// Has the runner of `access` resolve each directory `first` names, then
/// records the device's first home, the starter's directories first. A
/// directory gone is kept as it is; a runner that went away leaves the home
/// unrecorded, which its next hello settles again.
async fn settle_first_home(core: Rc<Core>, access: Option<RemoteDevice>, seen: DeviceRecorder, device: DeviceId, first: FirstHome) {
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
    if let Err(error) = core.starter().first_home(&device, &first.home, &resolved).await {
        tracing::warn!(event = "device_hello.record_failed", device_id = %device, what = "first_home", error = &error as &dyn std::error::Error, "first home not recorded");
        return;
    }
    seen.settle_first_home(device, first, resolved).await;
}

/// Revokes the ephemeral device `device` once it has been offline for
/// `delay`, and what is left of a returning runner's window after it, unless
/// it connected, its expiry was armed again or cancelled, or it is no longer
/// ephemeral. It checks under the device's gate, so no runner binds between
/// the check and the revocation, and tries again after a while when its
/// record cannot be read or changed.
async fn ephemeral_expiry(core: Weak<Core>, device: DeviceId, generation: u64, mut delay: Duration) {
    loop {
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        let Some(live) = core.upgrade() else {
            return;
        };
        if live.is_closing() || !live.ephemeral_expiry().current(&device, generation) {
            return;
        }
        let gate = live.device_gates().acquire(device.clone()).await;
        if live.is_closing() || !live.ephemeral_expiry().current(&device, generation) {
            return;
        }
        if live.devices().connected(&device) {
            live.ephemeral_expiry().release(&device, generation);
            return;
        }
        if let Some(rest) = live.devices().returning(&device) {
            drop(gate);
            delay = rest;
            continue;
        }
        let record = match live.store().device(device.clone()).await {
            Ok(Some(record)) => record,
            Ok(None) => {
                live.ephemeral_expiry().release(&device, generation);
                return;
            }
            Err(error) => {
                tracing::warn!(event = "device.ephemeral_check_failed", device_id = %device, error = &error as &dyn std::error::Error, "an ephemeral device could not be read before its expiry; trying again");
                drop(gate);
                delay = EPHEMERAL_RETRY_BACKOFF;
                continue;
            }
        };
        if record.kind != DeviceKind::User || !record.ephemeral {
            live.ephemeral_expiry().release(&device, generation);
            return;
        }
        if !live.ephemeral_expiry().release(&device, generation) {
            return;
        }
        tracing::info!(event = "device.ephemeral_expired", device_id = %device, "an ephemeral device offline for its grace window is revoked");
        if let Err(error) = live.revoke_device_locked(device.clone()).await {
            tracing::warn!(event = "device.ephemeral_revoke_failed", device_id = %device, error = &error as &dyn std::error::Error, "an expired ephemeral device could not be revoked; trying again");
            drop(gate);
            live.schedule_ephemeral_expiry(device, EPHEMERAL_RETRY_BACKOFF);
        }
        return;
    }
}
