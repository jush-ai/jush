//! Runner adoption (`crates/runner-protocol/src/wire/mod.rs`).
//!
//! The core of a device's principal:
//!
//! - takes the socket the edge accepted, binds it to the device with the
//!   connection's policy, and serves it until either end closes it;
//! - takes the socket of a runner that whoever runs the core just gave its
//!   token, as a server pairs a computer, on a new device or in the place of
//!   another runner ([`Core::adopt_paired`]);
//! - removes a device, which ends its connection for good;
//! - changes what a program says of a device.
//!
//! One gate per device orders what changes whose runner a device is: a
//! runner's reconnection, a replacement and a removal. Whoever pairs runners
//! or removes devices by a rule of its own takes it too
//! ([`Core::device_gate`]).

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use axum::extract::ws::Message;
use jush_core_store::StorageError;
use jush_core_store::running_jobs::RecordedJob;
use jush_core_store::devices::{DeviceChange, DeviceRecord, NewDevice, RunnerReport};
use jush_core_store::tokens::TokenHash;
use jush_core_sync::Part;
use jush_plugin_host::Lost;
use jush_runner_client::{Beginning, Hello, Link, LinkOptions, device_identity};
use jush_core_devices::devices::{DeviceRecorder, Reported, RunnerSocket, Serving, send};
use jush_core_devices::tokens::{PresentedToken, new_device_token};
use jush_runner_protocol::values::DeviceToken;
use jush_runner_protocol::wire::{HelloErrorCode, Inbound, KeptJob, Resume, RunnerInfo, RunnerPlatform};
use jush_shared_gates::KeyedPermit;
use jush_web_api_protocol::ids::ConversationId;
use jush_web_api_protocol::devices::DeviceDto;
use jush_web_api_protocol::ids::DeviceId;

use tokio::sync::oneshot;

use super::Core;
use super::policy::CorePolicy;

pub(super) type JobOpenings = RefCell<HashMap<ConversationId, HashMap<String, RecordedJob>>>;

/// Why a connection that did not answer its ping ended when a new one of
/// its device arrived.
const REPLACED: &str = "replaced by a new connection of the device's runner";

/// Why a runner's connection ended when its device's token was made anew.
const TOKEN_REPLACED: &str = "the device has a new token";

/// Why the calls of a device's commands ended when it was restricted.
const RESTRICTED: &str = "the device was restricted";

/// What a runner's hello says of the jobs it keeps (`crates/runner/src/connection/kept.rs`).
pub struct KeptJobs {
    /// The number this start of the runner drew.
    pub instance: u64,
    pub jobs: Vec<KeptJob>,
    /// The session the runner carries on, if it had one.
    pub resume: Option<Resume>,
}

/// The conversations a runner's welcome names, by their ids
/// (`crates/runner-protocol/src/wire/mod.rs`).
struct NamedConversations {
    /// Those whose scratch directories the runner keeps, released ones
    /// included (`crates/runner-jobs/src/scratch.rs`).
    conversations: Vec<String>,
    /// The released ones among them, whose scratch directories it removes.
    over: Vec<String>,
    /// Those the runner holds services for: it lets go of every other at
    /// once.
    held: Vec<String>,
}

/// A runner that whoever runs the core gave its device's token over the
/// connection it holds.
pub struct PairedRunner {
    pub device: DeviceRecord,
    /// Whether another runner served the device before
    /// ([`Core::replace_runner`]).
    pub replaces: bool,
    pub runner: RunnerInfo,
    /// The number this start of the runner drew.
    pub instance: u64,
    /// The number of the link's session, which came with its token.
    pub session: u64,
    pub socket: RunnerSocket,
}

impl Core {
    /// The device `id`, whose record is made on its first use: to a program,
    /// an id it names is a device.
    pub async fn ensure_device(&self, id: DeviceId, new: NewDevice) -> Result<DeviceRecord, StorageError> {
        if let Some(device) = self.store().device(id.clone()).await? {
            return Ok(device);
        }
        let device = self.store().add_device(id, new).await?;
        self.mark(Part::Devices);
        Ok(device)
    }

    /// The core's record of `device`, which a plugin named as a device to
    /// work on. One the core has none of is made when whoever runs the core
    /// starts it, since a program names its devices before they are there.
    pub(crate) async fn device_named(&self, device: &DeviceId) -> Result<Option<DeviceRecord>, StorageError> {
        let record = match self.starts(device) {
            true => Some(self.ensure_device(device.clone(), NewDevice::default()).await?),
            false => self.store().device(device.clone()).await?,
        };
        Ok(record.filter(DeviceRecord::is_device))
    }

    /// A new token for the runner of `device`, which dials the core with it.
    /// The one before reaches nothing from now on, and a runner that serves
    /// the device is disconnected.
    pub async fn device_token(&self, device: DeviceId) -> Result<DeviceToken, StorageError> {
        let _gate = self.device_gate(&device).await;
        self.ensure_device(device.clone(), NewDevice::default()).await?;
        let token = new_device_token();
        self.store().set_device_token(device.clone(), TokenHash::of(token.expose())).await?;
        self.devices().disconnect(&device, TOKEN_REPLACED);
        Ok(token)
    }

    /// Orders what changes whose runner `device` is, with the core's own such
    /// work: it is held while a runner takes the device, and while the
    /// device's rows change.
    pub async fn device_gate(&self, device: &DeviceId) -> KeyedPermit<DeviceId> {
        self.device_gates.acquire(device.clone()).await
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
        let gate = self.device_gate(&device.id).await;
        // The device was found before the gate: a removal or a replacement
        // since then leaves this runner no device. Its token is looked up
        // again, since a record read after the lookup may already be the
        // replacement's; a device a channel names is the one it was as long
        // as its record was not made anew.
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
                .map(|now| now.filter(|now| now.added_at == device.added_at)),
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
        // A directory named from a home the device had not told yet has its
        // place before the work that waits for the runner starts there.
        self.settle_first_home(&device, &runner).await;
        // The jobs the backend recorded on the device, which a backend that
        // started again takes up (`crates/runner-client/src/device_jobs.rs`).
        let recorded = match self.store().running_jobs(device.id.clone()).await {
            Ok(recorded) => recorded,
            Err(error) => {
                // Without them a restarted backend stops the device's jobs
                // as ones it has no command for, and their commands stay
                // running in their conversations' records.
                tracing::warn!(event = "runner_adoption.read_failed", device_id = %device.id, what = "running_jobs", error = &error as &dyn std::error::Error, "the device's running jobs could not be read; the runner reconnects");
                return;
            }
        };
        let named = match self.conversations_named(&device).await {
            Ok(named) => named,
            Err((what, error)) => {
                tracing::warn!(event = "runner_adoption.read_failed", device_id = %device.id, what, outcome = "runner_reconnects", error = &error as &dyn std::error::Error, "the conversations a runner's welcome names could not be read");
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
        // Read last, after the wait for an earlier connection: rules set from
        // here on reach the link, which serves the device next.
        let storage = match self.storage_rules().await {
            Ok(rules) => crate::storage::wire_rules(rules),
            Err(error) => {
                tracing::warn!(event = "runner_adoption.read_failed", device_id = %device.id, what = "storage_rules", outcome = "runner_reconnects", error = &error as &dyn std::error::Error, "the user's storage rules could not be read");
                return;
            }
        };
        let welcome = Inbound::HelloOk {
            device_id: device.id.to_string(),
            device_name: device.name.clone(),
            conversations: named.conversations,
            over: named.over,
            held: named.held,
            stopped,
            session: session.number(),
            received: beginning.received(),
            storage,
        };
        // A runner that started anew kept nothing of its packages' state
        // (`crates/command-protocol/src/messages.rs`).
        let (last_release, last_instance) = device
            .report
            .as_ref()
            .map(|report| (report.version.clone(), report.instance))
            .unzip();
        let last_instance = last_instance.flatten();
        let started_anew = last_instance.is_some_and(|last| last != kept.instance);
        let hello = Hello {
            instance: kept.instance,
            release: runner.version.clone(),
            jobs: kept.jobs,
            last_release,
            last_instance,
            started_here: self.starts(&device.id),
            // A job whose start waits for the device was never sent: its
            // agent sends it once it takes it up.
            recorded: recorded
                .iter()
                .filter(|recorded| recorded.dispatch.sent())
                .map(|recorded| recorded.job.clone())
                .collect(),
        };
        // A closing core takes no runner; dropping the socket closes it.
        let Some((serving, reported)) = self.bind(&device, runner, hello) else {
            return;
        };
        let jobs = self.devices().jobs(&device.id);
        for job in recorded {
            if job.dispatch.sent() {
                let core = Rc::downgrade(&self);
                let unclaimed = job.clone();
                jobs.on_unclaimed_end(&job.job, move || {
                    if let Some(core) = core.upgrade() {
                        core.take_up(unclaimed.conversation.clone(), Some(unclaimed));
                    }
                });
            }
            self.take_up(job.conversation.clone(), Some(job));
        }
        if started_anew {
            self.spawn_package_lost(device.id.clone());
        }
        // The report is recorded before the welcome: the work the
        // connection queued runs after it, so no answer of that work reaches
        // an agent whose next context block still names what the runner no
        // longer reports.
        reported.await;
        self.starter().device_connected(&device.id).await;
        // A runner that went away before its welcome ends its connection at
        // once, as the connection reads its socket. What the connection
        // queued meanwhile leaves after the welcome.
        let _ = send(&mut socket, &welcome).await;
        self.serve_bound(device.id, serving, socket, gate).await;
    }

    /// The conversations the welcome of `device`'s runner names; else what
    /// could not be read. Without them the runner would remove every scratch
    /// directory and release what is in use, so one whose welcome cannot name
    /// them is dropped and connects again.
    async fn conversations_named(&self, device: &DeviceRecord) -> Result<NamedConversations, (&'static str, StorageError)> {
        let idle = self.idle_released();
        let on_device = self
            .store()
            .conversations_on(device.id.clone())
            .await
            .map_err(|error| ("held_conversations", error))?;
        // Whoever runs a restricted device learns of the conversations that
        // reach it now, and of no other.
        if device.restricted {
            let with_agents = self.conversations_with_agents_on(&device.id);
            let reaching: BTreeSet<ConversationId> = on_device.into_iter().chain(with_agents).collect();
            return Ok(NamedConversations {
                conversations: reaching.iter().map(ToString::to_string).collect(),
                over: Vec::new(),
                held: reaching.iter().filter(|id| !idle.contains(*id)).map(ToString::to_string).collect(),
            });
        }
        let records = self.store().conversations().await.map_err(|error| ("conversations", error))?;
        // Beside the conversations whose records name the device: those a
        // restart is resuming, whose trees are not open yet, first those
        // still marked, then those whose mark was taken; and last those whose
        // open tree has a live subagent there, which a move of the
        // conversation left on it. Read in that order, a conversation that
        // goes from one to the next meanwhile is named by one of them.
        let marked = self.store().interrupted_turns().await.map_err(|error| ("interrupted_turns", error))?;
        let resuming = self.restart_resumes().all();
        let with_agents = self.conversations_with_agents_on(&device.id);
        let held: BTreeSet<ConversationId> = on_device
            .into_iter()
            .chain(marked.into_iter().map(|mark| mark.conversation))
            .chain(resuming)
            .chain(with_agents)
            .filter(|id| !idle.contains(id))
            .collect();
        Ok(NamedConversations {
            conversations: records.iter().map(|record| record.id.to_string()).collect(),
            over: records.iter().filter(|record| record.released).map(|record| record.id.to_string()).collect(),
            held: held.iter().map(ToString::to_string).collect(),
        })
    }

    /// Has a new runner, on `platform`, take the place of the one that served
    /// `device`, once it holds its token: the one before removes itself and
    /// loses its commands, and once its connection settled, what it reported
    /// goes. The caller holds the device's gate, and hands the new runner to
    /// [`Self::adopt_paired`].
    pub async fn replace_runner(self: &Rc<Self>, device: &DeviceId, platform: RunnerPlatform) {
        self.devices().revoke_for_replacement(device);
        self.devices().settled(device).await;
        match self.store().clear_device_report(device.clone(), platform).await {
            Ok(running) => {
                for conversation in running { self.take_up(conversation, None); }
            }
            Err(error) => {
                tracing::warn!(event = "runner_adoption.clear_failed", device_id = %device, what = "report", error = &error as &dyn std::error::Error, "what the replaced runner left on its device could not be cleared");
            }
        }
    }

    /// Takes the socket of a runner that holds its device's token since a
    /// message on this connection, and serves it. `bound` is told once its
    /// report is recorded, and dropped when the core closes, which takes no
    /// runner: this one connects again by its token.
    ///
    /// `gate` is the device's ([`Self::device_gate`]), held since before the
    /// device's rows and token were written.
    pub async fn adopt_paired(self: Rc<Self>, paired: PairedRunner, gate: KeyedPermit<DeviceId>, bound: oneshot::Sender<()>) {
        let PairedRunner {
            device,
            replaces,
            runner,
            instance,
            session,
            socket,
        } = paired;
        self.settle_first_home(&device, &runner).await;
        // The runner's next hello resumes the session it begins now.
        self.devices().session(&device.id).begin_numbered(instance, session);
        let hello = Hello {
            instance,
            release: runner.version.clone(),
            jobs: Vec::new(),
            last_release: None,
            last_instance: None,
            started_here: self.starts(&device.id),
            recorded: Default::default(),
        };
        let Some((serving, reported)) = self.bind(&device, runner, hello) else {
            return;
        };
        if replaces {
            // The plugins let go of what they kept for the machine it
            // replaced, as for a runner that started anew.
            self.spawn_package_lost(device.id.clone());
        }
        reported.await;
        self.starter().device_connected(&device.id).await;
        // Whoever paired it may have gone; the runner is paired all the same.
        let _ = bound.send(());
        self.serve_bound(device.id, serving, socket, gate).await;
    }

    /// Whether whoever runs the core starts and stops `device`.
    pub(crate) fn starts(&self, device: &DeviceId) -> bool {
        self.starter().keeper().is_some_and(|keeper| keeper.keeps(device))
    }

    fn spawn_package_lost(self: &Rc<Self>, device: DeviceId) {
        let core = self.clone();
        self.tasks().spawn_local(async move {
            core.package_lost(&device, Lost::Every).await;
        });
    }

    /// Records the home `runner` reports, when it is the first of `device`.
    async fn settle_first_home(&self, device: &DeviceRecord, runner: &RunnerInfo) {
        if device.report.is_some() {
            return;
        }
        let home = runner.identity.home_dir.clone();
        match self.store().settle_first_home(device.id.clone(), runner.platform, home).await {
            Ok(moved) => self.device_core().directory_named(moved),
            Err(error) => {
                // A shell then starts in a directory the runner resolves from
                // `~` by itself, until the next hello records the home.
                tracing::warn!(event = "device_hello.record_failed", device_id = %device.id, what = "first_home", error = &error as &dyn std::error::Error, "the device's first home was not recorded");
            }
        }
    }

    /// Serves the bound runner of `device` until its connection ends. `gate`
    /// is let go once the user's forwards and followed directories know it.
    async fn serve_bound(self: Rc<Self>, device: DeviceId, serving: Serving, socket: RunnerSocket, gate: KeyedPermit<DeviceId>) {
        self.forwards_presence(&device, true).await;
        self.directories_presence(&device).await;
        self.tasks().spawn_local(self.clone().clean_accounts(device.clone()));
        drop(gate);
        serving.serve(socket).await;
        self.forwards_presence(&device, false).await;
        self.starter().device_left(&device);
    }

    /// Publishes a new connection of the device under the core's policy, with
    /// what records its runner's hello: its system and release, and the advance
    /// of each execution context the report changes
    /// (`crates/core-store/src/selection.rs`).
    ///
    /// None once the core is closing, whose close ends every connection it
    /// published before.
    fn bind(
        self: &Rc<Self>,
        record: &DeviceRecord,
        runner: RunnerInfo,
        hello: Hello,
    ) -> Option<(Serving, impl Future<Output = ()> + 'static)> {
        if self.is_closing() {
            return None;
        }
        let device = &record.id;
        let jobs = self.devices().jobs(device);
        jobs.set_restricted(record.restricted);
        let instance = hello.instance;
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
            jobs,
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
        // What its conversations keep of its files is searched again on the
        // new connection, and it receives the plugins' directories.
        self.project_files().online(device);
        self.device_core().install_on(device);
        let device = device.clone();
        let report = RunnerReport {
            os: runner.os,
            version: runner.version,
            instance: Some(instance),
            hardware: Some(runner.hardware),
            autostart_unavailable: runner.autostart_unavailable,
            elevation: runner.elevation,
        };
        let reported = async move { seen.hello(device, runner.platform, report, home).await };
        Some((serving, reported))
    }

    /// Restores the trees of the conversations whose commands ran on `device`,
    /// which whoever runs the core stopped before the core opened.
    ///
    /// Each tree's agent takes its commands up as last recorded, without
    /// starting the device: they stay recorded running until its runner's
    /// next hello says they were lost, to the upgrade when the release changed
    /// (`crates/runner-client/src/device_jobs.rs`).
    pub async fn take_up_stopped_device(self: Rc<Self>, device: DeviceId) {
        let jobs = self.retry_handoff("read stopped device jobs", &device, || {
            self.store().running_jobs(device.clone())
        }).await;
        for job in jobs.into_iter().flatten() {
            self.take_up(job.conversation.clone(), Some(job));
        }
    }

    /// The tree takes up its own commands. Only the entries seen at
    /// hello need reconciliation. Revocation already removed its entries.
    fn take_up(self: &Rc<Self>, conversation: ConversationId, job: Option<RecordedJob>) {
        if self.is_closing() { return }
        let mut openings = self.job_openings.borrow_mut();
        let opening = openings.contains_key(&conversation);
        let pending = openings.entry(conversation.clone()).or_default();
        if let Some(job) = job { pending.insert(job.job.clone(), job); }
        if opening { return }
        let permit = self.tree_openers().token();
        let core = self.clone();
        self.tasks().spawn_local(async move {
            let _permit = permit;
            while !core.is_closing() {
                let jobs: Vec<_> = core.job_openings.borrow_mut().get_mut(&conversation)
                    .expect("the opener owns the entry").drain().map(|(_, job)| job).collect();
                if let Err(error) = core.restore_for_work(&conversation, "open job owner").await {
                    tracing::warn!(event = "runner_adoption.tree_restore_failed", %conversation, %error);
                }
                if !jobs.is_empty() {
                    core.retry_handoff("check job records", &conversation, || {
                        core.device_core().reconcile_jobs(&conversation, &jobs)
                    }).await;
                }
                if core.job_openings.borrow()[&conversation].is_empty() { break }
            }
            core.job_openings.borrow_mut().remove(&conversation);
        });
    }

    /// Removes a device, which nothing refuses.
    ///
    /// Its row goes with its attachments, after what the starter keeps of it,
    /// whose names are answered; its conversations stay, and its runner hears
    /// that it was removed and removes itself. The program's removal and the
    /// runner's own request both come here.
    pub async fn remove_device(self: &Rc<Self>, device: DeviceId) -> Result<Vec<String>, StorageError> {
        let gate = self.device_gate(&device).await;
        self.remove_device_held(device, &gate).await
    }

    /// [`Self::remove_device`] for a caller that holds the device's gate.
    pub async fn remove_device_held(
        self: &Rc<Self>,
        device: DeviceId,
        _gate: &KeyedPermit<DeviceId>,
    ) -> Result<Vec<String>, StorageError> {
        // Its token opens nothing from now on.
        let left = self.starter().device_removed(&device).await?;
        let removal = self.store().delete_device(device.clone()).await?;
        self.mark(Part::Devices);
        for conversation in &removal.conversations {
            self.mark(Part::Conversation(conversation.clone()));
        }
        self.devices().revoke(&device, left.clone());
        // The commands recorded on it that the backend no longer holds, as
        // after a restart, are taken up to be lost with it.
        for conversation in &removal.running { self.take_up(conversation.clone(), None); }
        // The forwards it was an end of went with it.
        self.forwards_changed().await;
        Ok(left)
    }

    /// Ends the connection of every device a conversation may run on, as when
    /// a server disables its user's account. Their runners connect again by
    /// themselves, to be refused by whoever ended them.
    pub async fn disconnect_runners(&self, reason: &str) -> Result<(), StorageError> {
        for device in self.store().devices().await? {
            self.devices().disconnect(&device.id, reason);
        }
        Ok(())
    }

    /// Changes what the program says of `device`; none when there is no such
    /// device. The conversations that reach it go by its new name, which
    /// their pages and their agents' next context block see.
    ///
    /// The device's gate orders it with a runner's adoption, so the runner
    /// that serves the device next is as restricted as the record says.
    pub async fn change_device(&self, device: DeviceId, change: DeviceChange) -> Result<Option<DeviceDto>, StorageError> {
        let gate = self.device_gate(&device).await;
        self.change_device_held(device, change, &gate).await
    }

    /// [`Self::change_device`] for a caller that holds the device's gate.
    ///
    /// A device restricted from now on loses at once what it had: the calls
    /// its commands made end, its commands reach no command of the core's,
    /// what was read of its files for the agents goes, and the plugins'
    /// directories are removed from it. One no longer restricted gets them
    /// back.
    pub async fn change_device_held(
        &self,
        device: DeviceId,
        change: DeviceChange,
        _gate: &KeyedPermit<DeviceId>,
    ) -> Result<Option<DeviceDto>, StorageError> {
        let Some(changed) = self.store().change_device(device.clone(), change).await? else {
            return Ok(None);
        };
        let jobs = self.devices().jobs(&device);
        let restricted = changed.device.restricted;
        if jobs.is_restricted() != restricted {
            jobs.set_restricted(restricted);
            if restricted {
                self.devices().session(&device).stop_all_calls(RESTRICTED);
                self.project_files().clear_device(&device);
            } else {
                self.project_files().online(&device);
            }
            self.device_core().install_on(&device);
        }
        self.mark(Part::Devices);
        for conversation in changed.conversations {
            self.mark(Part::Conversation(conversation));
        }
        // Its route decides whether its forwards' runners talk directly, and
        // a restricted device listens for none.
        self.forwards_changed().await;
        Ok(Some(self.devices().dto(changed.device)))
    }

    /// Tells the agents of each conversation that reaches `device` `text`,
    /// once, before their next request (`conversation/announcement.rs`). `id`
    /// names the notice: telling it again, as a program that is not sure it
    /// was told does, tells nobody.
    pub async fn announce_device(&self, device: DeviceId, id: String, text: String) -> Result<(), StorageError> {
        for conversation in self.store().announce_device(device, id, text).await? {
            self.mark(Part::Conversation(conversation));
        }
        Ok(())
    }

    /// The devices a conversation may run on, the first added first.
    pub async fn device_list(&self) -> Result<Vec<DeviceDto>, StorageError> {
        let records = self.store().devices().await?;
        Ok(records.into_iter().map(|record| self.devices().dto(record)).collect())
    }
}
