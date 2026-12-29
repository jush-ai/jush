#![cfg_attr(windows, feature(windows_process_extensions_inherit_handles))]
//! The runner: the execution device's program.
//!
//! The runner turns a device into an execution target. It registers with the
//! backend, performs device filesystem and process operations, and owns shell
//! jobs. Under a root command's name it is the command alias that forwards one
//! command line to it.
//!
//! The backend keeps agent sessions, provider selection and conversation
//! history. This crate composes the `runner-*` crates and owns:
//!
//! - the installation (state, lock, pairing, removal, updates, starting with
//!   the computer);
//! - the backend connection;
//! - the device log.
//!
//! # Threads
//!
//! Control work is kept apart from the work it controls, so that a burst of
//! requests, a slow disk or a busy job never stops the runner from reading its
//! connection:
//!
//! ```text
//!   control thread: reads the backend connection, routes each message,
//!   drives pipes and streams; only waits on the network, never blocks
//!       |                      |                       |
//!   blocking threads       jobs' shell processes    peers thread
//!   (runner-device: files,   (runner-shell: one per   (runner-direct)
//!   git, hashing; a few    job, a thread per
//!   at a time)             interpreter unit)
//! ```
//!
//! The control runtime is single-threaded because its state belongs to one
//! registration and one connection:
//!
//! - Plain `&mut` ownership then needs no locks.
//! - Tests run deterministically on a paused clock.
//! - The byte paths wait on IO rather than CPU.
//!
//! CPU and blocking work leave the thread through `Admission`, whose semaphores
//! are the load limits.
//!
//! Shell work runs in a process per job, `jush-runner shell`, which outlives
//! the runner (`crates/runner-shell/src/remote/mod.rs`). There each interpreter
//! unit and utility has an OS thread: builtins and utilities do synchronous IO,
//! utilities keep state in thread-locals, and pipeline stages run at once. A
//! stage blocked writing a full pipe waits for a sibling, so in one bounded
//! pool a full pool would deadlock them.
//!
//! A command alias serves one invocation on a current-thread runtime.
//!
//! # Load
//!
//! The runner never refuses, drops or fails a request because others are in
//! flight:
//!
//! - Work that lasts as long as its caller wants is paced by its own
//!   backpressure.
//! - Bounded device work waits for a slot.
//! - A process that runs out of open files waits for one (`command-sdk`'s
//!   `descriptors`).
//!
//! Every job, stream and request shares one table of open files (a job's login
//! shell alone can hold a hundred while it loads nvm). So the runner raises its
//! own limit at its start, and every process it starts gets back the limit the
//! runner was started with, because some programs misbehave with a high one
//! (`runner-process`'s `process`).
//!
//! # On a Cloud
//!
//! On a Cloud the runner is an ordinary process under init in the sandbox:
//!
//! - It decodes the boot file the machine manager wrote, fails on missing or
//!   invalid credentials and never falls back to pairing.
//! - It starts as the image's release, and replaces itself in its own
//!   process when its backend runs another, as after a server upgrade that
//!   kept the Cloud running (`update`). The next boot starts the image's
//!   again.
//! - Boot, mounts and network are the manager's, and the runner never boots as
//!   PID 1, since init belongs to the image.
//!
//! # Crates
//!
//! The runner is one executable built from seven crates, so that a change to
//! one part recompiles only that part and what composes it, and a test of one
//! part links only that part's dependencies. The standard utilities are the
//! heaviest: only `runner-shell` links brush, the uutils, sed and findutils, and
//! nothing below the executable depends on it.
//!
//! ```text
//! jush-runner (connection, registration, device log, composition)
//!   |-- runner-jobs --> runner-command-packages --> runner-process
//!   |-- runner-device --------------------------------> runner-process
//!   |-- runner-shell -------------------------------> runner-process
//!   `-- runner-direct
//! ```
//!
//! The runner owns no conversations or provider implementations and links no
//! command's algorithms, which are separate programs.

mod autostart;
mod renamed;
mod connection;
mod console;
mod environment;
mod direct;
mod device_requests;
mod elevation;
mod forward;
#[cfg(windows)]
mod git;
mod device_log;
mod machine;
mod management;
mod pairs;
mod registration;
mod removal;
mod start;
mod state;
mod storage;
mod update;

use jush_command_protocol::{LocalInvocation, host_target};
use jush_runner_process::{
    command_client::{self, RAW, RawCommand, Stdio},
    stdio::{self, standard_file},
};
use jush_runner_process::backend::{Backend, CHANNEL_URL, Channel};
use jush_shared_local_socket as local_socket;
use jush_runner_protocol::{
    boot::{BACKEND_SOCKET, ManagedBoot, TEMPORARY_DIRECTORY},
    values::BackendUrl,
    wire::{self, RunnerPlatform},
};
use jush_runner_shell::remote::RemoteShell;
use management::Revocation;
use registration::{Ending, Options};
use state::RunnerState;
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio_util::sync::CancellationToken;
use tracing_subscriber::{
    Layer as _, filter::LevelFilter, layer::SubscriberExt as _, util::SubscriberInitExt as _,
};

/// Names the token of the device this runner serves, which a program gave
/// whoever starts the runner; no program the runner starts reads it.
const DEVICE_TOKEN_ENV: &str = "JUSH_DEVICE_TOKEN";

/// The system this runner was built for, as it reports it.
const PLATFORM: RunnerPlatform = if cfg!(target_os = "macos") {
    RunnerPlatform::Darwin
} else if cfg!(windows) {
    RunnerPlatform::Win32
} else {
    RunnerPlatform::Linux
};

async fn command(root: String, argv: Vec<String>) -> io::Result<u8> {
    // Without the `=C:` entries cmd.exe adds on Windows for each drive's
    // current directory, which are no variables: a command run from
    // `cmd /c` would otherwise be refused for its environment.
    let env: BTreeMap<_, _> = std::env::vars()
        .filter(|(name, _)| !name.starts_with('='))
        .collect();
    let endpoint = env
        .get(command_client::ENDPOINT_ENV)
        .ok_or_else(|| io::Error::other("command requires a runner execution context"))?
        .clone();
    let context = env
        .get(command_client::CONTEXT_ENV)
        .ok_or_else(|| io::Error::other("missing command context"))?
        .clone();
    let stdin = standard_file(0)?;
    let request = RawCommand::new(context, root, argv, !stdio::is_null_device(&stdin)?)?;
    let invocation = LocalInvocation {
        operation: RAW.into(),
        invocation_id: uuid::Uuid::new_v4().simple().to_string(),
        args: serde_json::to_value(request).map_err(io::Error::other)?,
        cwd: std::env::current_dir()?.to_string_lossy().into_owned(),
        env,
    };
    let stop = CancellationToken::new();
    tokio::select! {
        result = command_client::forward(&endpoint, &invocation, Stdio {
            stdin: tokio::fs::File::from_std(stdin),
            stdout: tokio::fs::File::from_std(standard_file(1)?),
            stderr: tokio::fs::File::from_std(standard_file(2)?),
        }, stop.clone(), local_socket::RUNNER_RETURN) => result.map(|result| result.exit_code),
        result = signal() => {
            result?;
            stop.cancel();
            Ok(130)
        },
    }
}

/// Asks the installation's active runner for its status, to drain, or to
/// remove itself; the status it answers goes to `stdout`.
async fn manage(
    state: &RunnerState,
    action: management::Action,
    release: Option<&str>,
    stdout: impl tokio::io::AsyncWrite + Unpin,
) -> io::Result<u8> {
    let active = state.active().await?;
    let request = LocalInvocation {
        operation: management::MANAGE.into(),
        invocation_id: uuid::Uuid::new_v4().simple().to_string(),
        args: serde_json::to_value(management::Request {
            secret: active.secret.clone(),
            action,
        })
        .map_err(io::Error::other)?,
        cwd: std::env::current_dir()?.to_string_lossy().into_owned(),
        env: BTreeMap::new(),
    };
    let completion = command_client::forward(
        &active.endpoint,
        &request,
        Stdio {
            stdin: tokio::io::empty(),
            stdout,
            stderr: tokio::fs::File::from_std(standard_file(2)?),
        },
        CancellationToken::new(),
        // An installer asks whether a runner runs, which one that is gone
        // answers at once.
        std::time::Duration::ZERO,
    )
    .await?;
    if completion.exit_code != 0 {
        return Ok(completion.exit_code);
    }
    match action {
        // The drained runner releases the installation lock as it ends.
        management::Action::Drain | management::Action::Uninstall => loop {
            match state.try_lock()? {
                Some(lease) => {
                    lease.release()?;
                    return Ok(0);
                }
                None => tokio::time::sleep(std::time::Duration::from_millis(50)).await,
            }
        },
        management::Action::Status if release.is_some_and(|release| release != active.release) => {
            Ok(3)
        }
        management::Action::Status | management::Action::Announce => Ok(0),
    }
}

/// The installation directory: a managed guest's temporary state, the one
/// `JUSH_HOME` names, or the backend's under the user's home.
fn directory(installation: &Installation, boot: Option<&ManagedBoot>) -> io::Result<PathBuf> {
    if boot.is_some() {
        return Ok(PathBuf::from("/run/jush"));
    }
    if let Some(directory) = &installation.home {
        return Ok(directory.clone());
    }
    let backend = installation
        .backend
        .as_ref()
        .ok_or_else(|| io::Error::other("pass --backend <url> to select an installation"))?;
    // One component at a time, so that on Windows the path the runner
    // prints, such as its removal command, has the system's separators.
    let mut directory = home()?;
    directory.extend(jush_runner_protocol::installation::ROOT);
    directory.push(jush_runner_protocol::installation::installation_name(backend.url()));
    Ok(directory)
}

fn home() -> io::Result<PathBuf> {
    std::env::home_dir()
        .filter(|home| !home.as_os_str().is_empty())
        .ok_or_else(|| io::Error::other("user home is not configured"))
}

/// The runner's own name, under which it runs as the runner rather than as a
/// command alias.
const PROGRAM: &str = "jush-runner";

/// Runs this device as a Jush execution target.
#[derive(clap::Parser)]
#[command(name = PROGRAM, version = own_release())]
struct Cli {
    #[command(subcommand)]
    action: Action,
}

/// The release this runner was installed from: the one its launcher names, else
/// the one its installation records beside it. A runner has no version: the
/// release is the SHA-256 of what it consists of
/// (`crates/runner-protocol/src/release.rs`). A developer's build has none.
fn own_release() -> &'static str {
    static RELEASE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    RELEASE.get_or_init(|| {
        let recorded = || {
            let release = std::fs::read_to_string(std::env::current_exe().ok()?.with_file_name("release-id")).ok()?;
            Some(release.trim().to_owned())
        };
        std::env::var(jush_runner_protocol::release::RELEASE_ENV)
            .ok()
            .or_else(recorded)
            .unwrap_or_else(|| "development".into())
    })
}

#[derive(clap::Subcommand)]
enum Action {
    /// Connects to the backend and serves its work.
    Run {
        #[command(flatten)]
        installation: Installation,
        /// A managed guest's boot record, which names the backend.
        #[arg(long, conflicts_with = "backend")]
        managed_boot: Option<PathBuf>,
        /// How the device appears to the backend; the hostname by default.
        #[arg(long, env = "JUSH_RUNNER_NAME", hide = true)]
        name: Option<String>,
        /// Marks a runner the backend manages, when set and not empty.
        #[arg(long, env = "JUSH_RUNNER_MANAGED", hide = true)]
        managed: Option<String>,
        /// The artifact cache, which runners of one user may share;
        /// `artifacts` in the installation's directory by default.
        #[arg(long, env = "JUSH_ARTIFACTS", hide = true)]
        artifacts: Option<PathBuf>,
        /// Writes the runner's output to its installation's log, as a
        /// runner the installer or `start` starts in the background does.
        #[arg(long, hide = true)]
        log: bool,
        /// Speaks to the backend over the standard input and output, which
        /// whoever started the runner carries to its core; the runner ends
        /// once they do. Its installation is the directory `--home` names,
        /// one for each device, since nothing on the stream tells one device's
        /// runner from another's.
        #[arg(long, conflicts_with_all = ["backend", "managed_boot", "log"], requires = "home")]
        stdio: bool,
    },
    /// Reports whether the installation's runner is active; exits with 3
    /// when it runs another release.
    Status {
        #[command(flatten)]
        installation: Installation,
    },
    /// Asks the installation's runner to write its pairing state to its log
    /// again: its code, the device it is paired as, or why it cannot
    /// connect. An installer that finds the runner running reads them there.
    #[command(hide = true)]
    Announce {
        #[command(flatten)]
        installation: Installation,
    },
    /// Stops admitting work, waits for the running jobs, and releases the
    /// installation.
    Drain {
        #[command(flatten)]
        installation: Installation,
    },
    /// Starts the installation's runner in the background and returns once
    /// it is connected or has said why it cannot connect; a running one is
    /// left as it is.
    Start {
        #[command(flatten)]
        installation: Installation,
    },
    /// Removes the runner from this device: asks the backend to revoke the
    /// device, drains the runner, and removes the installation.
    Uninstall {
        #[command(flatten)]
        installation: Installation,
    },
    /// Prints the folder Git for Windows is installed in, and exits with 1 when
    /// the runner finds none; the installer asks before it installs one.
    #[cfg(windows)]
    #[command(hide = true)]
    Git,
    /// Registers the installation's scheduled task with the highest
    /// privileges, in the elevated process a prompt started
    /// (`crates/runner/src/elevation.rs`); exits with 1 when it could not.
    #[cfg(windows)]
    #[command(hide = true)]
    Elevate {
        #[command(flatten)]
        installation: Installation,
    },
    /// Prints this process's environment as JSON between two `mark`s, for
    /// the login shell a starting runner reads the device environment from.
    #[command(name = environment::PRINT, hide = true)]
    Environment { mark: String },
    /// Runs one job's shell, which the runner starts for each job and which
    /// outlives it (`crates/runner-shell/src/remote/mod.rs`).
    #[command(hide = true)]
    Shell {
        /// The job's id, which the shell's log lines name.
        #[arg(long)]
        job: String,
    },
}

/// Which installation a command acts on.
#[derive(clap::Args)]
struct Installation {
    /// The backend the installation belongs to.
    #[arg(long)]
    backend: Option<BackendUrl>,
    /// The installation's directory; one per backend under
    /// `~/.jush/runner` by default.
    #[arg(long = "home", env = jush_runner_protocol::installation::HOME_ENV)]
    home: Option<PathBuf>,
    /// This runner's release, which `status` compares with the active one.
    #[arg(long, env = jush_runner_protocol::release::RELEASE_ENV, hide = true)]
    release: Option<String>,
}

async fn runner(cli: Cli) -> io::Result<u8> {
    let (mut installation, boot_path, name, managed, artifacts, log, channel, removing) = match cli.action {
        Action::Run {
            installation,
            managed_boot,
            name,
            managed,
            artifacts,
            log,
            stdio,
        } => {
            // First of all: until it leaves, the terminal reaches it, and
            // until it takes them, its standard input and output are open
            // to anything.
            #[cfg(unix)]
            if log && let console::Departure::Restarted = console::leave_terminal()? {
                return Ok(0);
            }
            let channel = stdio.then(console::take_channel).transpose()?;
            (installation, managed_boot, name, managed, artifacts, log, channel, false)
        }
        Action::Status { installation } => {
            let state = RunnerState::open(directory(&installation, None)?).await?;
            let release = installation.release.as_deref();
            let stdout = tokio::fs::File::from_std(standard_file(1)?);
            return manage(&state, management::Action::Status, release, stdout).await;
        }
        Action::Announce { installation } => {
            let state = RunnerState::open(directory(&installation, None)?).await?;
            // The answer is the status, which the asker does not need.
            return manage(&state, management::Action::Announce, None, tokio::io::sink()).await;
        }
        Action::Drain { installation } => {
            let state = RunnerState::open(directory(&installation, None)?).await?;
            let release = installation.release.as_deref();
            let stdout = tokio::fs::File::from_std(standard_file(1)?);
            return manage(&state, management::Action::Drain, release, stdout).await;
        }
        Action::Start { installation } => {
            let directory = directory(&installation, None)?;
            // The started runner serves the installation this one names,
            // and writes its log.
            let mut arguments = vec!["run".to_owned(), "--log".to_owned()];
            if let Some(backend) = &installation.backend {
                arguments.extend(["--backend".to_owned(), backend.to_string()]);
            }
            if let Some(home) = &installation.home {
                arguments.extend(["--home".to_owned(), home.to_string_lossy().into_owned()]);
            }
            return start::start(&directory, arguments).await;
        }
        Action::Environment { mark } => {
            environment::print(&mark)?;
            return Ok(0);
        }
        // `main` serves a shell before it builds the runner's runtimes.
        Action::Shell { .. } => return Err(io::Error::other("a shell runs on its own runtime")),
        #[cfg(windows)]
        Action::Elevate { installation } => {
            let directory = directory(&installation, None)?;
            let home = home()?;
            if elevation::current() != Some(wire::Elevation::Elevated) {
                eprintln!("jush-runner: this process does not run elevated");
                return Ok(1);
            }
            // The task of before the rename goes too, which only an
            // elevated process may delete.
            let earlier = autostart::Registration::before_rename(&directory, &home)?;
            if earlier.exists().await {
                earlier.remove().await;
            }
            let registration = autostart::Registration::of(&directory, &home)?;
            return Ok(match registration.register_elevated().await {
                Ok(()) => 0,
                Err(error) => {
                    eprintln!("jush-runner: the task could not be registered with the highest privileges: {error}");
                    1
                }
            });
        }
        #[cfg(windows)]
        Action::Git => {
            return Ok(match git::find() {
                Some(folder) => {
                    println!("{}", folder.display());
                    0
                }
                None => 1,
            });
        }
        Action::Uninstall { installation } => {
            let directory = directory(&installation, None)?;
            // Checked before anything writes there: opening the state would
            // make the directory and its lock.
            removal::installation(&directory)?;
            let state = RunnerState::open(directory.clone()).await?;
            match state.try_lock()? {
                // The active runner asks its backend to revoke the device,
                // drains and ends; then its installation goes.
                None => {
                    let action = management::Action::Uninstall;
                    let mut answer = Vec::new();
                    let code = manage(&state, action, None, &mut answer).await?;
                    if code != 0 {
                        return Ok(code);
                    }
                    let revocation = serde_json::from_slice(&answer)
                        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
                    return uninstalled(&directory, &revocation).await;
                }
                // No runner is active: this process runs one that asks the
                // backend, then removes the installation.
                Some(lease) => {
                    lease.release()?;
                    (installation, None, None, None, None, false, None, true)
                }
            }
        }
    };
    let boot = match boot_path {
        Some(path) => {
            let bytes = tokio::fs::read(path).await?;
            let boot = ManagedBoot::decode(&bytes)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            Some(boot)
        }
        None => None,
    };
    // Whoever starts a runner in a container of its own gives it its device's
    // token there, which the installation then keeps none of.
    let given_token = match std::env::var(DEVICE_TOKEN_ENV) {
        Ok(token) if channel.is_none() && !removing => {
            let read = jush_runner_protocol::values::DeviceToken::try_from(token.trim().to_owned());
            Some(read.map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, format!("{DEVICE_TOKEN_ENV}: {error}")))?)
        }
        _ => None,
    };
    // A runner on a channel belongs to the backend at the channel's URL,
    // whose installation it runs in.
    if channel.is_some() {
        installation.backend = Some(CHANNEL_URL.parse().map_err(io::Error::other)?);
    }
    let mut directory = directory(&installation, boot.as_ref())?;
    let backend = boot
        .as_ref()
        .map(|boot| boot.backend_url.clone())
        .or(installation.backend);
    let home = home()?;
    // An installation under the names of before the rename moves before the
    // runner opens anything in it, which on Windows would hold the directory.
    let mut moved = None;
    let renaming = match boot.is_none() && !removing {
        true => renamed::move_installation(&directory, &home).await,
        false => None,
    };
    if let Some(to) = renaming.as_ref().and_then(renamed::Move::moved_to) {
        moved = std::env::current_exe()?.file_name().map(|name| to.join(name));
        directory = to.to_owned();
    }
    let state = RunnerState::open(directory.clone()).await?;
    if log {
        console::to_log(&directory)?;
    }
    let own: BTreeMap<String, String> = jush_runner_shell::device_environment().collect();
    // A paired device's is the user's login environment, whoever started
    // the runner; a managed guest's is its image's
    // (`crates/machine-manager/src/storage/mod.rs`), and one that
    // `uninstall` runs starts nothing.
    #[cfg(unix)]
    let (resolved, unresolved) = if boot.is_none() && !removing {
        match environment::login_environment(&own).await {
            Ok(resolved) => (resolved, None),
            Err(reason) => (own, Some(reason)),
        }
    } else {
        (own, None)
    };
    #[cfg(windows)]
    let (resolved, unresolved): (_, Option<String>) = (own, None);
    // The device environment (`crates/runner/src/environment.rs`), without two
    // kinds of names:
    //
    // - The names that configure the runner or belong to whatever started it,
    //   which no program it starts is meant to read.
    // - The entries Windows names `=C:` and the like, which are no variables
    //   but the current directory cmd.exe keeps for each drive. A runner whose
    //   starter passed them on handed them to every command, which refuses a
    //   name with `=` ("invalid environment variable name \"=C:\"").
    let mut env: BTreeMap<_, _> = resolved
        .into_iter()
        .filter(|(name, _)| !name.starts_with("JUSH_") && !name.starts_with('='))
        .collect();
    environment::complete(&mut env);
    let backend = match backend {
        Some(backend) => backend,
        None => {
            state
                .config()
                .await?
                .ok_or_else(|| io::Error::other("pass --backend <url> on first start"))?
                .backend_url
        }
    };
    // The system may name this process's executable by the path it started
    // from, which a move left.
    let executable = match moved {
        Some(executable) => executable,
        None => std::env::current_exe()?,
    };
    // A managed guest's runner comes with its image, and one on a channel
    // with whoever started it, never from an installer
    // (`crates/runner/src/update.rs`).
    let installed = match &boot {
        _ if channel.is_some() => None,
        Some(_) => None,
        None => update::Installed::of(
            &directory,
            installation.release.as_deref(),
            &executable,
        ),
    };
    // An installation from before runs its runner from its release's
    // directory: the runner links itself to the installation's one path and
    // starts from there (`crates/runner/src/update.rs`). One that cannot, such
    // as while an installer holds the installation, runs where it is and
    // tries again at its next start.
    let mut unsettled = None;
    if let Some(installed) = installed.as_ref().filter(|_| !removing) {
        match installed.settle().await {
            Ok(Some(successor)) => {
                successor.start()?;
                return Ok(0);
            }
            Ok(None) => {}
            Err(error) => unsettled = Some(error),
        }
    }
    // A managed guest is never paired, so nobody removes its runner, and
    // whoever started one on a channel ends it; one that `uninstall` runs is
    // being removed.
    let removal = (boot.is_none() && channel.is_none() && !removing)
        .then(|| removal::command(&directory, installed.is_some(), &executable));
    // An installer's installation has the launcher its registration runs.
    let autostart = match &installed {
        Some(_) if !removing => Some(autostart::Registration::of(&directory, &home)?),
        _ => None,
    };
    // A Cloud's installation directory is in memory, which each stop
    // empties; its conversations' files go to its home, which stops and
    // resets keep, as its artifacts do.
    let scratch = match &boot {
        Some(_) => home.join(".jush").join("scratch"),
        None => directory.join("scratch"),
    };
    let scratch_root = scratch.to_string_lossy().into_owned();
    // The home as its device names it, so the backend tells a directory that
    // is the home from another (`crates/core-store/src/selection.rs`); one that cannot be resolved is reported as it is set.
    let canonical_home = dunce::canonicalize(&home).unwrap_or_else(|_| home.clone());
    let identity = identity(canonical_home.to_string_lossy().into_owned(), scratch_root)?;
    let login_shell = env.get("SHELL").filter(|path| !path.is_empty()).cloned();
    let kernel = kernel();
    let runner = wire::RunnerInfo {
        native_target: Some(host_target().into()),
        name: name.unwrap_or_else(|| identity.hostname.clone()),
        platform: PLATFORM,
        os: machine::operating_system(kernel.as_ref()),
        version: installation
            .release
            .unwrap_or_else(|| own_release().into()),
        hardware: machine::hardware(&canonical_home),
        booted_at: machine::booted_at(),
        identity,
        kernel,
        shell: login_shell,
        managed: boot
            .as_ref()
            .map(|_| true)
            .or_else(|| managed.map(|value| !value.is_empty())),
        // A managed guest's state is temporary; nobody starts its runner.
        // Named as the home is, so the backend tells the installation's place
        // under the home.
        installation: boot.is_none().then(|| {
            dunce::canonicalize(&directory)
                .or_else(|_| std::path::absolute(&directory))
                .unwrap_or_else(|_| directory.clone())
                .to_string_lossy()
                .into_owned()
        }),
        // The registration says, once this runner holds its installation.
        autostart_unavailable: None,
        elevation: elevation::current(),
    };
    // A managed guest's state is temporary; its log and its job output stay
    // on the system layer, which a stop keeps (`crates/runner/src/device_log.rs`, `crates/runner-jobs/src/job_directories.rs`).
    let (log_directory, jobs) = if boot.is_some() {
        (
            PathBuf::from("/var/log/jush"),
            PathBuf::from("/var/lib/jush/jobs"),
        )
    } else {
        (directory.join("log"), directory.join("jobs"))
    };
    // The records of the jobs' shells lie beside the job root, which a Cloud
    // keeps on its system layer too.
    let shell = Arc::new(RemoteShell::new(executable.clone(), jobs.with_file_name("shells")));
    let (log, layer) = device_log::open(log_directory).await?;
    tracing_subscriber::registry()
        .with(layer.with_filter(LevelFilter::INFO))
        .with(device_log::Console.with_filter(LevelFilter::WARN))
        .init();
    // Kept until the runner ends: it says when this thread did not run.
    let _control_watch = jush_runner_process::steps::watch_control_loop();
    if let Some(reason) = unresolved {
        tracing::warn!(event = "runner.environment_own", %reason, "the device environment is the runner's own");
    }
    if let Some(renaming) = &renaming {
        renaming.log();
    }
    if let Some(error) = unsettled {
        tracing::warn!(event = "runner.unsettled", %error, "the runner runs from its release's directory");
    }
    // Every job and stream shares this process's open files; without the raise the runner still works, waiting sooner.
    #[cfg(unix)]
    match jush_shared_cli::raise_open_file_limit() {
        Ok(limit) => {
            jush_runner_process::process::keep_started_open_file_limit(
                limit.started_soft,
                limit.started_hard,
                limit.raised,
            );
            tracing::info!(
                event = "open_files.limit_raised",
                raised = limit.raised,
                started_soft = limit.started_soft,
                "the open-file limit was raised"
            )
        }
        Err(error) => tracing::warn!(event = "open_files.limit_raise_failed", %error, "the open-file limit could not be raised"),
    }
    // Read once before any job runs, since reading it may briefly set a
    // stricter one (`process::umask`).
    #[cfg(unix)]
    let _umask = jush_runner_process::process::umask();
    // A Cloud's temporary directory, which its runner's `TMPDIR` names,
    // starts each boot empty
    // (`crates/machine-manager/src/storage/mod.rs`).
    // A runner that replaced itself in this boot runs beside the jobs its
    // predecessor started, which keep their temporary files.
    let managed = boot
        .as_ref()
        .map(|_| update::Managed::new(Path::new(update::MANAGED_ROOT), &executable));
    if let Some(managed) = &managed {
        if !managed.replaced() {
            prepare_temporary(Path::new(TEMPORARY_DIRECTORY)).await;
        }
        managed.prune().await;
    }
    // A `TERM` terminates a runner that is neither an installation's nor a
    // backend's, such as a program's in a container that a service manager
    // restarts for an update: its jobs go on for the runner that starts next,
    // as after the end of its channel. Ctrl-C stops them, and so does a `TERM`
    // to an installation's runner, which its user stops, to one a backend
    // manages, whose machine ends with it, and to one that `uninstall` runs.
    let terminates = runner.managed != Some(true) && installed.is_none() && !removing;
    let installation_directory = directory.clone();
    // A Cloud's runner reaches its backend through the socket the machine
    // manager mounted, or the abstract socket its boot names
    // (`crates/backend-http/src/lib.rs`); one on a channel, through the
    // channel.
    let backend = match (&boot, channel) {
        (_, Some((input, output))) => Backend::over(Channel::open(tokio::io::join(input, output)).await?),
        #[cfg(target_os = "linux")]
        (
            Some(ManagedBoot {
                abstract_socket: Some(name),
                ..
            }),
            None,
        ) => Backend::through(backend, jush_runner_protocol::boot::abstract_socket_path(name)),
        (Some(_), None) => Backend::through(backend, PathBuf::from(BACKEND_SOCKET)),
        (None, None) => Backend::at(backend),
    };
    let stop = CancellationToken::new();
    let terminated = CancellationToken::new();
    let options = Options {
        backend,
        log: log.follower(),
        // A Cloud keeps its artifacts on its home image, which its stops,
        // wakes and resets keep (`crates/runner-command-packages/src/cache.rs`).
        artifacts: artifacts.unwrap_or_else(|| match &boot {
            Some(_) => home.join(".jush").join("artifacts"),
            None => directory.join("artifacts"),
        }),
        directory,
        jobs,
        scratch,
        executable: executable.clone(),
        cwd: std::env::current_dir()?,
        env,
        runner,
        token: boot.as_ref().map(|boot| boot.device_token.clone()).or(given_token),
        volumes: if boot.is_some() {
            vec!["/".into(), "/home".into()]
        } else {
            vec![]
        },
        shell,
        // One that `uninstall` runs only asks for the revocation, and never
        // updates itself.
        installed: installed.filter(|_| !removing),
        managed,
        removal,
        removing,
        autostart,
        terminated: terminated.clone(),
    };
    let running = registration::run(options, stop.clone());
    tokio::pin!(running);
    let outcome = tokio::select! {
        result = &mut running => result,
        result = signal() => match result {
            Ok(received) => {
                if received == Signal::Terminate && terminates {
                    terminated.cancel();
                }
                stop.cancel();
                running.await
            }
            Err(error) => Err(error),
        },
    };
    // Past this point the log holds what went wrong, and the console hears it.
    if let Err(error) = &outcome {
        tracing::error!(event = "runner.exited", %error, "the runner ended with an error");
    }
    log.close().await;
    match outcome {
        // Whatever the backend answered, or when it could not be reached,
        // the installation goes.
        Ok(Ending::Uninstalled(revocation)) if removing => {
            uninstalled(&installation_directory, &revocation).await
        }
        // A backend that no longer knows the device has none to revoke.
        Ok(Ending::Refused(wire::HelloErrorCode::UnknownDevice)) if removing => {
            uninstalled(&installation_directory, &Revocation::Unpaired).await
        }
        Err(_) | Ok(Ending::Refused(_) | Ending::Unstartable) if removing => {
            uninstalled(&installation_directory, &Revocation::Unreached).await
        }
        // An interrupted `uninstall` removes nothing.
        Ok(Ending::Stopped) if removing => Ok(130),
        Ok(Ending::Held) if removing => {
            println!("A runner of this installation started meanwhile; nothing was removed.");
            Ok(1)
        }
        // The `uninstall` that asked removes the installation. Nothing
        // would come of starting again a runner that stopped, handed over to
        // the service manager's, or whose installation another runner
        // holds, or whose state no start can change, or whose backend no
        // longer knows its device or protocol: only a backend's own failure
        // may pass (`crates/runner/src/autostart.rs`). A runner that was
        // terminated or whose channel ended is started again by whoever
        // ended it.
        Ok(
            Ending::Stopped
            | Ending::Terminated
            | Ending::Uninstalled(_)
            | Ending::Held
            | Ending::HandedOver
            | Ending::Unstartable
            | Ending::ChannelEnded,
        ) => Ok(0),
        // The task waits for this runner's end to start the elevated one;
        // a task that cannot be started leaves the restart to the loop.
        Ok(Ending::Elevated) => match autostart::Registration::of(&installation_directory, &home)?.start().await {
            Ok(()) => Ok(0),
            Err(error) => {
                console::line(format_args!("jush-runner: the elevated runner's task did not start: {error}"));
                Ok(1)
            }
        },
        Ok(Ending::Refused(wire::HelloErrorCode::Internal)) => Ok(1),
        Ok(Ending::Refused(_)) => Ok(0),
        Ok(Ending::Replaced(successor)) => {
            successor.start()?;
            Ok(0)
        }
        Ok(Ending::Removed(projects)) => {
            console::line("jush-runner: this device was revoked; removing this runner");
            if !projects.is_empty() {
                console::line(format_args!(
                    "jush-runner: its projects went with it, their files stay: {}",
                    projects.join(", ")
                ));
            }
            let removed = removal::remove(&installation_directory)?;
            console::line(format_args!("jush-runner: {}", removed.told(&installation_directory)));
            autostart::Registration::of(&installation_directory, &home)?
                .remove()
                .await;
            Ok(0)
        }
        Err(_) => Ok(1),
    }
}

/// Makes `directory` when it is missing and removes everything in it, which
/// stays.
///
/// A Cloud pinned to a base from before the image made the directory has only
/// its parent, `/var/lib/jush`, which is the `jush` user's and private to it,
/// so the directory made in it is private too.
///
/// What cannot go is logged, since a file left behind only takes space. A
/// directory that cannot be made is logged too, and the first temporary file
/// fails with its reason.
async fn prepare_temporary(directory: &Path) {
    let directory = directory.to_owned();
    let emptied = tokio::task::spawn_blocking(move || {
        if let Err(error) = std::fs::create_dir_all(&directory) {
            tracing::warn!(event = "temporary_directory.make_failed", directory = %directory.display(), %error, "the temporary directory could not be made");
            return;
        }
        let entries = match std::fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) => {
                tracing::warn!(event = "temporary_directory.list_failed", directory = %directory.display(), %error, "the temporary directory could not be listed");
                return;
            }
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let removed = match entry.file_type() {
                Ok(kind) if kind.is_dir() => std::fs::remove_dir_all(&path),
                _ => std::fs::remove_file(&path),
            };
            if let Err(error) = removed {
                tracing::warn!(event = "temporary_file.remove_failed", file = %path.display(), %error, "a temporary file was not removed");
            }
        }
    })
    .await;
    if let Err(error) = emptied {
        tracing::warn!(event = "temporary_directory.clear_failed", step = "empty", %error, "the temporary directory was not emptied");
    }
}

/// Says what came of the revocation, then removes the installation in
/// `directory` once its runner ended, and last its registration with the
/// service manager.
async fn uninstalled(directory: &Path, revocation: &Revocation) -> io::Result<u8> {
    match revocation {
        Revocation::Revoked { projects } if projects.is_empty() => {
            println!("The backend removed this device.");
        }
        Revocation::Revoked { projects } => {
            println!(
                "The backend removed this device and its projects, whose files stay: {}",
                projects.join(", ")
            );
        }
        Revocation::Unpaired => {}
        Revocation::Unreached => {
            println!(
                "The backend could not be reached; it lists this device until you revoke it in Settings."
            );
        }
    }
    let removed = removal::remove(directory)?;
    println!("{}", removed.told(directory));
    autostart::Registration::of(directory, &home()?)?.remove_asking().await;
    Ok(0)
}

/// The kernel as `uname -s` and `uname -r` print it, read natively, which
/// the hello names (`crates/provider-claude-code/src/session.rs`).
#[cfg(unix)]
fn kernel() -> Option<wire::Kernel> {
    let named = rustix::system::uname();
    Some(wire::Kernel {
        name: named.sysname().to_string_lossy().into_owned(),
        release: named.release().to_string_lossy().into_owned(),
    })
}

/// Windows as Node's `os.type()` and `os.release()` name it, such as
/// `Windows_NT` and `10.0.26100`; none when it does not tell its build.
#[cfg(windows)]
fn kernel() -> Option<wire::Kernel> {
    sysinfo::System::kernel_version().map(|build| wire::Kernel {
        name: "Windows_NT".into(),
        release: format!("10.0.{build}"),
    })
}

fn identity(home_dir: String, scratch_root: String) -> io::Result<wire::DeviceIdentity> {
    let hostname = hostname::get()?
        .into_string()
        .map_err(|_| io::Error::other("the hostname is not UTF-8"))?;
    #[cfg(unix)]
    let (uid, gid) = (
        rustix::process::getuid().as_raw(),
        rustix::process::getgid().as_raw(),
    );
    // Windows has no numeric user and group for the runner to report.
    #[cfg(windows)]
    let (uid, gid) = (0, 0);
    Ok(wire::DeviceIdentity {
        uid,
        gid,
        hostname,
        home_dir,
        scratch_root,
    })
}

/// A signal that asks the process to end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Signal {
    /// Ctrl-C.
    Interrupt,
    /// What a service manager or a container's runtime sends to stop or
    /// restart a process.
    Terminate,
}

async fn signal() -> io::Result<Signal> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut terminate = signal(SignalKind::terminate())?;
        Ok(tokio::select! {
            _ = interrupt.recv() => Signal::Interrupt,
            _ = terminate.recv() => Signal::Terminate,
        })
    }
    #[cfg(windows)]
    {
        tokio::signal::ctrl_c().await.map(|()| Signal::Interrupt)
    }
}

fn main() {
    // A panic leaves its report on standard error
    // (`crates/xtask/src/native/build.rs`).
    jush_shared_cli::install_panic_hook();
    let args: Vec<_> = std::env::args().collect();
    let name = Path::new(&args[0])
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    // A launcher from before the rename starts the runner under its earlier
    // name (`renamed.rs`).
    let program = name == PROGRAM || name == jush_runner_protocol::renamed::RUNNER;
    if program {
        // SAFETY: no other thread runs yet.
        unsafe { renamed::adopt_environment() };
    }
    // A root command's alias passes its arguments through untouched.
    let cli = program.then(<Cli as clap::Parser>::parse);
    // Shutdown leaves the runtimes' remaining threads to the process exit
    // below; runner shutdown has joined its owned jobs and residents already.
    let result = if let Some(Cli {
        action: Action::Shell { job },
    }) = cli
    {
        jush_runner_shell::remote::serve(job, own_release().to_owned())
    } else if let Some(cli) = cli {
        // The control thread's state belongs to one registration, so it runs
        // alone; each job's shell runs in a process of its own.
        let control = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build_local(tokio::runtime::LocalOptions::default())
            .expect("control runtime");
        let result = control.block_on(runner(cli));
        control.shutdown_background();
        result
    } else {
        // A command alias serves one invocation
        // and has no log of its own; the runner it calls logs.
        tracing_subscriber::registry()
            .with(device_log::Console.with_filter(LevelFilter::WARN))
            .init();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("command runtime");
        let result = runtime.block_on(command(name.into(), args[1..].to_vec()));
        runtime.shutdown_background();
        result
    };
    let code = match result {
        Ok(code) => code,
        // The reader of a command's output went away, as `head` does once it
        // has read its lines: the command ends as a program that writes into
        // a closed pipe ends in a shell, with 141 and nothing on stderr
        // (`crates/device-interface/src/rpc.rs`).
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => 141,
        Err(error) => {
            console::line(format_args!("jush-runner: {error}"));
            1
        }
    };
    std::process::exit(i32::from(code));
}
