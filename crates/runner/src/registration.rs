//! One registration: the installation state and its lock, the device token, the
//! local command endpoint, the resident registry and the reconnect loop.
//!
//! Each backend connection in turn is served by its own owner
//! ([`crate::connection::serve`]).
//!
//! Each registration has its own credentials, artifact cache, local endpoint
//! and selected runner release, keyed by the normalized backend URL under an OS
//! lock, so separate registrations share no authorization context
//! (`JUSH_ARTIFACTS` can name a cache they share).
//!
//! # Reconnecting
//!
//! - A lost connection is retried after 250 ms, doubling up to 10 s.
//! - A connection that went online starts that over when it ends, so a device
//!   that was online for hours reconnects at once after a drop rather than
//!   after the wait an earlier outage grew to.
//! - The device log keeps one line per distinct failure while it repeats, and one
//!   again after a connection that went online, so each drop leaves its reason
//!   before the next *online* line.

use crate::autostart::Supervision;
use crate::connection::{self, Connected, End, Kept, Registered, Transport};
use jush_runner_protocol::console::HANDED_OVER;
use crate::update::{Installed, Managed, Successor};
use crate::{
    device_log::DeviceLogFollower,
    management::{Endpoint, Management, Phase, Revocation},
    state::{ActiveRunner, RunnerConfig, RunnerState},
};
use jush_runner_command_packages::ResidentRegistry;
use futures_util::FutureExt as _;
use jush_runner_jobs::scratch::Scratch;
use jush_runner_jobs::commands::{
    contexts::{ContextPaths, Contexts},
    dispatch::Dispatcher,
    local::Server,
};
use jush_runner_process::{backend::Backend, job_shell::JobShell, pipes::PipeClient};
use jush_runner_protocol::{
    image::ARTIFACTS_PATH,
    values::DeviceToken,
    wire,
};
use std::{
    collections::BTreeMap,
    convert::Infallible,
    io,
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

pub struct Options {
    pub backend: Backend,
    pub directory: PathBuf,
    /// The artifact cache (`crates/runner-command-packages/src/cache.rs`).
    pub artifacts: PathBuf,
    /// The device's log, which `main` opened (`crates/runner/src/device_log.rs`).
    pub log: DeviceLogFollower,
    /// The job root, where each shell job keeps its output under its
    /// conversation (`crates/runner-jobs/src/job_directories.rs`).
    pub jobs: PathBuf,
    /// The scratch root (`crates/runner-jobs/src/scratch.rs`).
    pub scratch: PathBuf,
    pub executable: PathBuf,
    pub cwd: PathBuf,
    /// The device environment, which jobs, raw processes and resident
    /// residents start from (`crates/runner/src/environment.rs`).
    pub env: BTreeMap<String, String>,
    pub runner: wire::RunnerInfo,
    pub token: Option<DeviceToken>,
    /// A managed guest's writable filesystems, which a `sync` flushes;
    /// none on a paired device.
    pub volumes: Vec<PathBuf>,
    /// Runs the jobs' scripts.
    pub shell: Arc<dyn JobShell>,
    /// The installation an installer made, which updates itself to its
    /// backend's runner release; none for a runner started otherwise.
    pub installed: Option<Installed>,
    /// A managed guest's runner, which replaces itself with its backend's
    /// runner release for the rest of the boot; none on a paired device.
    pub managed: Option<Managed>,
    /// The command that removes this runner, which it tells its console once
    /// paired; none for a managed guest's, and for one that `uninstall` runs.
    pub removal: Option<String>,
    /// Whether this registration runs only to ask the backend to revoke the
    /// device, for an `uninstall` that found no active runner.
    pub removing: bool,
    /// The registration with the system's service manager that this runner
    /// keeps, for an installation an installer made (`crates/runner/src/autostart.rs`).
    pub autostart: Option<crate::autostart::Registration>,
    /// Cancelled before the stop by a `TERM` that terminates the runner,
    /// whose jobs go on for the runner that starts next
    /// (`crates/runner/src/main.rs`).
    pub terminated: CancellationToken,
}

/// How a registration ended.
pub enum Ending {
    /// The runner was stopped, and its jobs with it.
    Stopped,
    /// A `TERM` ended a runner that is neither an installation's nor a
    /// backend's, such as a program's that a service manager restarts for an
    /// update: its jobs go on for the runner that starts next in the
    /// installation to take over, as after its channel's end.
    Terminated,
    /// The backend runs another runner release, which is in place: the
    /// successor starts once this registration has let everything go
    /// (`crates/runner/src/update.rs`).
    Replaced(Successor),
    /// The backend revoked the device, with the projects of these names:
    /// the installation goes once this registration has let everything go
    /// (`crates/runner/src/removal.rs`).
    Removed(Vec<String>),
    /// The runner was asked to remove itself, and asked its backend to
    /// revoke the device: the `uninstall` that asked removes the
    /// installation.
    Uninstalled(Revocation),
    /// Another runner of the installation holds its lock, so this one
    /// never started (`crates/runner/src/autostart.rs`).
    Held,
    /// The backend refused the runner's hello, for the reason its code
    /// says.
    Refused(wire::HelloErrorCode),
    /// The service manager runs the installation's runner from here on,
    /// which this one, which the manager did not start, handed it to
    /// (`crates/runner/src/autostart.rs`).
    HandedOver,
    /// A prompt granted elevation: the scheduled task, which runs with the
    /// highest privileges now, starts the installation's runner elevated
    /// once this one ended, and that runner keeps the jobs
    /// (`crates/runner/src/elevation.rs`).
    Elevated,
    /// The installation's state is one no start can change, which the log
    /// says.
    Unstartable,
    /// The channel the runner was given ended: its jobs go on for the
    /// runner that starts next in the installation to take over.
    ChannelEnded,
}

pub async fn run(options: Options, stop: CancellationToken) -> io::Result<Ending> {
    let terminated = options.terminated.clone();
    let state = RunnerState::open(options.directory.clone()).await?;
    let Some(mut lease) = state.try_lock()? else {
        crate::console::line(crate::console::runner_line(
            "another runner of this installation is running; this one ends",
        ));
        return Ok(Ending::Held);
    };
    // Kept while this runner holds the lock, so a runner that writing it
    // starts finds the lock held.
    let mut runner = options.runner;
    let supervision = match &options.autostart {
        Some(registration) => Some(registration.ensure().await),
        None => None,
    };
    if let (Some(registration), Some(Ok(Supervision::Restarts))) = (&options.autostart, &supervision)
        && !registration.supervised()
    {
        lease.release()?;
        match registration.start().await {
            Ok(()) => {
                crate::console::line(HANDED_OVER);
                return Ok(Ending::HandedOver);
            }
            Err(error) => {
                tracing::warn!(event = "runner.unsupervised", cause = "service_manager_did_not_start", %error, "the runner goes on unsupervised: the service manager did not start the installation's runner");
                lease = match state.try_lock()? {
                    Some(lease) => lease,
                    // The manager started it all the same.
                    None => {
                        crate::console::line(HANDED_OVER);
                        return Ok(Ending::HandedOver);
                    }
                };
            }
        }
    }
    // Only the task's runner may ask: the `Run` value starts nothing
    // elevated (`crates/runner/src/elevation.rs`).
    #[cfg(windows)]
    let elevating = match (&options.autostart, &supervision) {
        (Some(registration), Some(Ok(Supervision::Restarts))) => Some(registration.clone()),
        _ => None,
    };
    runner.autostart_unavailable = supervision.and_then(Result::err);
    // The runner that keeps the installation ends a move from the names of
    // before the rename (`crates/runner/src/renamed.rs`).
    if let Some(registration) = &options.autostart {
        crate::renamed::finish(&options.directory, registration.home()).await;
    }
    let unstartable = |reason: &'static str, error: Option<String>| {
        tracing::error!(
            event = "runner.start_blocked",
            reason,
            error,
            "the installation's state is one no start can change"
        );
        Ok(Ending::Unstartable)
    };
    let saved = match state.config().await {
        Ok(saved) => saved,
        Err(error) => return unstartable("config_unreadable", Some(error.to_string())),
    };
    if let Some(saved) = &saved
        && saved.backend_url != *options.backend.url()
    {
        return unstartable("registered_to_another_backend", Some(saved.backend_url.to_string()));
    }
    let token = match &options.token {
        Some(token) => Some(token.clone()),
        None => match state.token().await {
            Ok(token) => token,
            Err(error) => return unstartable("token_unreadable", Some(error.to_string())),
        },
    };
    if runner.managed == Some(true) && token.is_none() {
        return unstartable("managed_without_token", None);
    }
    state
        .write_config(&RunnerConfig {
            backend_url: options.backend.url().clone(),
            device_id: saved.and_then(|config| config.device_id),
        })
        .await?;
    // Every pipe request reads the token; only a claim changes it.
    let token = watch::Sender::new(token);
    tracing::info!(event = "runner.started", version = runner.version.as_str(), pid = std::process::id(), "the runner started");
    let started = std::time::Instant::now();
    // A Cloud image preinstalls the command artifacts there. The runner
    // looks on every device, and a paired device has nothing there; Cloud
    // images are Linux only, so a Windows runner does not look.
    let image = cfg!(unix).then(|| PathBuf::from(ARTIFACTS_PATH));
    // A resident finds the installation, as a job does, by JUSH_HOME and
    // JUSH_SCRATCH_ROOT (`crates/runner/src/environment.rs`), whoever called
    // it.
    let scratch = Scratch::new(options.scratch.clone());
    let mut residents_env = options.env.clone();
    residents_env.extend(crate::connection::installation_env(&state.root, &scratch));
    let registry = ResidentRegistry::new(
        options.artifacts.clone(),
        image,
        Some(options.backend.clone()),
        options.cwd.clone(),
        residents_env,
    )
    .await
    .map_err(io::Error::other)?;
    let paths = ContextPaths::new(state.root.join("commands"), options.executable.clone()).await?;
    let index = watch::Sender::new(Arc::default());
    let pipes = PipeClient::new(&options.backend, token.subscribe())?;
    let secret = uuid::Uuid::new_v4().simple().to_string();
    let management = Management::new(secret.clone(), runner.version.clone(), stop.clone());
    #[cfg(windows)]
    let elevator = elevating.and_then(|registration| {
        crate::elevation::Elevator::new(
            &registration,
            management.elevation_prompt.clone(),
            management.elevated.clone(),
        )
    });
    if options.removing {
        management.removing.cancel();
    }
    if let Some(reason) = &runner.autostart_unavailable {
        let sentence = reason.sentence(runner.platform, &runner.identity.home_dir);
        management.tell_no_autostart(&sentence);
    }
    let dispatcher = Arc::new(Dispatcher {
        contexts: Contexts::new(index.subscribe()),
        residents: registry.handle(),
        pipes: pipes.clone(),
    });
    let server = Server::start(
        Arc::new(Endpoint {
            dispatcher: dispatcher.clone(),
            management: management.clone(),
        }),
        &state.root,
    )
    .await?;
    // A root command of the runner's name would run the runner, and one of a
    // builtin's name the builtin.
    let mut reserved = options.shell.builtin_names();
    reserved.insert(crate::PROGRAM.into());
    lease
        .publish(
            &state,
            &ActiveRunner {
                endpoint: server.endpoint().into(),
                secret,
                release: runner.version.clone(),
            },
        )
        .await?;
    let usage = crate::machine::report_usage(runner.identity.home_dir.clone().into());
    let storage = crate::storage::Storage::start(
        crate::storage::Places {
            scratch: options.scratch.clone(),
            directory: state.root.clone(),
            artifacts: options.artifacts.clone(),
            home: runner.identity.home_dir.clone().into(),
            disk: runner.hardware.disk,
        },
        registry.handle(),
        usage.clone(),
    );
    let registered = Registered {
        installed: options.installed.map(Arc::new),
        managed: options.managed,
        scratch,
        backend: options.backend,
        runner,
        state: Arc::new(state),
        token,
        management,
        residents: registry.handle(),
        cached: registry.installed(),
        downloading: registry.downloading(),
        usage,
        storage,
        dispatcher,
        index,
        paths,
        pipes,
        log: options.log,
        jobs: options.jobs,
        shell: options.shell,
        reserved,
        endpoint: server.endpoint().into(),
        cwd: options.cwd,
        env: options.env,
        volumes: options.volumes,
        removal: options.removal,
        instance: uuid::Uuid::new_v4().as_u64_pair().0,
        #[cfg(windows)]
        elevator,
    };
    let mut kept = Kept::open(&registered).await;
    let outcome = tokio::select! {
        outcome = reconnect(&registered, &mut kept) => outcome,
        never = revocation_window(&registered) => match never {},
    };
    let outcome = match outcome {
        Ok(Ending::Stopped) if terminated.is_cancelled() => Ok(Ending::Terminated),
        outcome => outcome,
    };
    // A runner that updates leaves its jobs to its successor, as one that
    // hands over to its elevated self does, and one whose channel ended or
    // that was terminated to the next runner; one that ends otherwise stops
    // them (`crates/runner/src/connection/kept.rs`).
    if matches!(
        outcome,
        Ok(Ending::Replaced(_) | Ending::Elevated | Ending::ChannelEnded | Ending::Terminated)
    ) {
        kept.leave().await;
    } else {
        kept.close().await;
    }
    let management = &registered.management;
    // A drain, and a removal's answer to its `uninstall`, end before the
    // local endpoint does.
    if (management.draining.is_cancelled() || management.removing.is_cancelled())
        && !management.stop.is_cancelled()
    {
        server.wait_idle().await;
    }
    let outcome = match outcome {
        Ok(Ending::Stopped) if management.removing.is_cancelled() && !management.stop.is_cancelled() => {
            Ok(Ending::Uninstalled(
                management.revocation().unwrap_or(Revocation::Unreached),
            ))
        }
        outcome => outcome,
    };
    registry.close().await;
    let closed = server.close().await;
    tracing::info!(
        event = "runner.stopped",
        cause = match &outcome {
            Ok(Ending::Stopped) => "stopped",
            Ok(Ending::Terminated) => "terminated",
            Ok(Ending::Replaced(_)) => "replaced",
            Ok(Ending::Removed(_)) => "removed",
            Ok(Ending::Uninstalled(_)) => "uninstalled",
            Ok(Ending::Held) => "held",
            Ok(Ending::Refused(_)) => "refused",
            Ok(Ending::HandedOver) => "handed_over",
            Ok(Ending::Elevated) => "elevated",
            Ok(Ending::Unstartable) => "unstartable",
            Ok(Ending::ChannelEnded) => "channel_ended",
            Err(_) => "failed",
        },
        ms = started.elapsed().as_millis() as u64,
        "the runner stopped"
    );
    // An elevated runner removes its task before it lets go of the
    // installation: the `uninstall` that asked, which removes the rest once
    // it may, can run with limited rights, which Windows refuses a task an
    // elevated process made.
    #[cfg(windows)]
    if matches!(outcome, Ok(Ending::Uninstalled(_)))
        && crate::elevation::current() == Some(jush_runner_protocol::wire::Elevation::Elevated)
        && let Some(registration) = &options.autostart
    {
        registration.remove().await;
    }
    let released = lease.release();
    let ending = outcome?;
    closed.and(released)?;
    Ok(ending)
}

async fn reconnect(registered: &Registered, kept: &mut Kept) -> io::Result<Ending> {
    let management = &registered.management;
    let mut delay = Duration::from_millis(250);
    // A backend that stays away fails the same way every few seconds. The
    // console hears each attempt; the log keeps one line per change.
    let mut failure: Option<String> = None;
    let mut attempt = 0u32;
    loop {
        // Draining waits for the jobs, which run on without a connection.
        if management.stop.is_cancelled()
            || (management.draining.is_cancelled() && kept.jobs.is_empty())
        {
            return Ok(Ending::Stopped);
        }
        // A channel that ended is never reached again.
        if registered.backend.ended().now_or_never().is_some() {
            return Ok(Ending::ChannelEnded);
        }
        management.set_phase(Phase::Connecting);
        attempt += 1;
        if failure.is_none() {
            tracing::info!(
                event = "runner.connecting",
                backend = registered.backend.url().as_str(),
                attempt,
                "the runner is connecting to its backend"
            );
        }
        let began = std::time::Instant::now();
        let result = connection(registered, kept).await;
        let attempt_ms = began.elapsed().as_millis() as u64;
        // A connection that went online starts the retries over: its failure
        // is a new one, logged and retried after the first delay, however
        // long ago the last failure was (`crates/runner/src/device_log.rs`).
        let was_online = management.phase() == Phase::Online;
        if was_online {
            failure = None;
            delay = Duration::from_millis(250);
            attempt = 0;
        }
        let result = match result {
            Ok(Attempt::Update(update)) => {
                if registered.installed.is_none() && registered.managed.is_none() {
                    return Err(io::Error::other(format!(
                        "this runner is release {}, and its backend runs release {}: install the backend's runner",
                        registered.runner.version, update.release
                    )));
                }
                tracing::info!(event = "runner.updating", release = update.release.as_str(), "the runner is updating to its backend's release");
                let updating = std::time::Instant::now();
                let _placing = jush_runner_process::steps::step("update_place", update.release.as_str());
                let token = registered.token.borrow().clone();
                let placed = match (&registered.installed, &registered.managed) {
                    (Some(installed), _) => {
                        installed
                            .update(registered.backend.url(), token.as_ref(), &update, &management.stop)
                            .await
                    }
                    (None, Some(managed)) => {
                        managed
                            .update(&registered.backend, token.as_ref(), &update, &management.stop)
                            .await
                    }
                    (None, None) => unreachable!("checked above"),
                };
                match placed {
                    // The new runner takes the jobs over, which run on
                    // meanwhile (`crates/runner/src/update.rs`).
                    Ok(successor) => {
                        tracing::info!(
                            event = "runner_update.ended",
                            release = update.release.as_str(),
                            outcome = "replaced",
                            bytes = update.executable.as_ref().map(|executable| executable.size),
                            ms = updating.elapsed().as_millis() as u64,
                            "the runner's update is in place"
                        );
                        return Ok(Ending::Replaced(successor));
                    }
                    Err(error) => {
                        tracing::warn!(
                            event = "runner_update.ended",
                            release = update.release.as_str(),
                            outcome = "failed",
                            ms = updating.elapsed().as_millis() as u64,
                            %error,
                            "the runner's update failed"
                        );
                        Err(io::Error::other(format!(
                            "the update to runner release {} failed: {error}",
                            update.release
                        )))
                    }
                }
            }
            Ok(Attempt::Ended(end)) => Ok(end),
            Err(error) => Err(error),
        };
        match result {
            Ok(End::Rejected(code)) => return Ok(Ending::Refused(code)),
            Ok(End::Stopped) => return Ok(Ending::Stopped),
            Ok(End::Elevated) => return Ok(Ending::Elevated),
            // An `uninstall` asked for the revocation, and removes the
            // installation once this runner has ended.
            Ok(End::Revoked(_)) if management.removing.is_cancelled() => {
                return Ok(Ending::Stopped);
            }
            Ok(End::Revoked(projects)) => return Ok(Ending::Removed(projects)),
            Ok(End::Disconnected) => {
                tracing::warn!(
                    event = "link.closed",
                    reason = "the backend ended it",
                    was_online,
                    attempt_ms,
                    retry_ms = delay.as_millis() as u64,
                    "backend connection lost"
                )
            }
            Err(error) => {
                let text = format!("connection ended: {error}");
                if failure.as_ref() == Some(&text) {
                    crate::console::line(crate::console::runner_line(&text));
                } else {
                    tracing::warn!(
                        event = "link.closed",
                        reason = %error,
                        was_online,
                        attempt,
                        attempt_ms,
                        retry_ms = delay.as_millis() as u64,
                        "{text}"
                    );
                }
                management.failed(crate::console::runner_line(&text));
                failure = Some(text);
            }
        }
        let waited = tokio::time::sleep(delay);
        tokio::pin!(waited);
        loop {
            let idle = kept.jobs.is_empty();
            tokio::select! {
                _ = management.stop.cancelled() => return Ok(Ending::Stopped),
                _ = management.draining.cancelled(), if idle => return Ok(Ending::Stopped),
                _ = management.elevated.cancelled() => return Ok(Ending::Elevated),
                () = registered.backend.ended() => return Ok(Ending::ChannelEnded),
                () = &mut waited => break,
                event = kept.next() => kept.handle(event, None, registered).await,
            }
        }
        delay = (delay * 2).min(Duration::from_secs(10));
    }
}

/// How long a runner asked to remove itself waits for its backend to revoke
/// the device before it drains all the same.
const REVOCATION_WAIT: Duration = Duration::from_secs(10);

/// Once the runner is asked to remove itself, gives its backend a bounded
/// time to revoke the device, then drains; a backend it cannot reach keeps
/// listing the device until the user revokes it (`crates/runner/src/removal.rs`). It never ends: the registration ends instead.
async fn revocation_window(registered: &Registered) -> Infallible {
    let management = &registered.management;
    management.removing.cancelled().await;
    // A runner that was never paired has no device to revoke.
    if registered.token.borrow().is_some() {
        tokio::time::sleep(REVOCATION_WAIT).await;
        tracing::warn!(event = "runner_revocation.unreachable", wait_ms = REVOCATION_WAIT.as_millis() as u64, "the backend could not be asked to revoke this device; it lists the device until the user revokes it");
        management.settle(Revocation::Unreached);
    } else {
        management.settle(Revocation::Unpaired);
    }
    management.draining.cancel();
    std::future::pending().await
}

/// What one connection attempt came to.
enum Attempt {
    Ended(End),
    /// The backend opens no socket for this runner's release.
    Update(jush_runner_protocol::release::RunnerUpdate),
}

/// Opens one backend connection and serves it until it ends; the kept jobs
/// are served while it opens.
async fn connection(registered: &Registered, kept: &mut Kept) -> io::Result<Attempt> {
    let management = &registered.management;
    let token = registered.token.borrow().clone();
    let connecting = Transport::connect(
        &registered.backend,
        &registered.runner.version,
        token.as_ref(),
        kept.link.clone(),
        management.stop.clone(),
    );
    tokio::pin!(connecting);
    let connected = loop {
        let idle = kept.jobs.is_empty();
        tokio::select! {
            _ = management.draining.cancelled(), if idle => return Ok(Attempt::Ended(End::Stopped)),
            _ = management.elevated.cancelled() => return Ok(Attempt::Ended(End::Elevated)),
            result = &mut connecting => break result?,
            event = kept.next() => kept.handle(event, None, registered).await,
        }
    };
    match connected {
        Connected::Open(transport) => connection::serve(registered, kept, transport)
            .await
            .map(Attempt::Ended),
        Connected::Update(update) => Ok(Attempt::Update(update)),
    }
}
