//! Starting with the computer: the installation's registration with the service
//! manager the system offers its user.
//!
//! The managers are a LaunchAgent, a systemd user unit, a scheduled task or the
//! `Run` value on Windows, none needing administrator rights. The manager
//! starts the runner at the user's login and again after a crash, so a paired
//! device is back online by itself after a restart.
//!
//! On Windows the task and the `Run` value start `jush-start.exe`, which the
//! runner writes into its installation (`crates/runner/start/main.rs`), so no
//! console window opens. The task runs with the highest privileges once an
//! elevated runner registered it (`crate::elevation`), and a runner with
//! limited rights never registers it again with less.
//!
//! The files the managers read are written directly and the managers are asked
//! through their own commands, since none offers its user a library interface.
//!
//! - Every runner of an installer's installation makes sure of the registration
//!   as it starts, so a person who deleted it has it back at the next start. It
//!   runs the installation's launcher, never a release's binary, so it outlives
//!   every update.
//! - Exit status decides a restart. A runner exits 0 when nothing would come of
//!   starting it again (stopped, drained, removed, its device no longer paired,
//!   another runner holding the lock, a state no start can change), and
//!   non-zero only on a failure a new start may cure. A revoked device or a
//!   second copy therefore never loops.
//! - The manager's runner is the one that runs. A runner the manager did not
//!   start hands over once its registration works (it releases the lock, asks
//!   the manager to start the installation's runner, exits 0), so a runner is
//!   supervised from the first minute after an install or an update. The
//!   manager names its own with `JUSH_SUPERVISED`, so it never hands over.
//! - Removal removes the registration last, so the manager never starts a
//!   runner that is gone.
//! - Where no registration can be made (Linux without a systemd user manager, a
//!   Windows that refuses both, lingering the system refuses), the runner goes
//!   on and says so in its log and hello (`AutostartUnavailable`), so the user
//!   learns before a restart that the device will not come back.
//!
//! # Signing on macOS
//!
//! A grant of the protected folders is remembered per designated requirement,
//! so the build workflow signs the runner with Jush's own certificate, the
//! same in every release (`ai.jush.runner`). An ad hoc signature names the
//! build's hash, and the system would ask again after every update.
//!
//! The certificate is self-signed and not for Gatekeeper, which never checks a
//! runner that curl downloaded.

use std::{
    io,
    path::{Path, PathBuf},
    process::Stdio,
};

#[cfg(unix)]
use jush_shared_artifacts::{Mode, Permissions, Publication};
use jush_runner_protocol::{SUPERVISED, renamed, wire::AutostartUnavailable};

/// What a registration that is in place does for the runner.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Supervision {
    /// The manager starts it at login and again after a crash, and starts
    /// it when asked.
    Restarts,
    /// Windows starts it at logon from the `Run` value, which starts it
    /// again after a crash from then on but cannot be asked to start it.
    #[cfg(windows)]
    AtLogon,
}

/// The registration of one installation, named by its directory's name, so
/// that the runners of several backends on one computer are registered
/// apart.
#[derive(Clone)]
pub struct Registration {
    id: String,
    /// The installation's directory, absolute.
    directory: PathBuf,
    home: PathBuf,
    /// Whether this process is the runner the manager started.
    supervised: bool,
    /// Whether the registration has the names of before the rename
    /// (`crate::renamed`).
    before_rename: bool,
}

/// The name of a LaunchAgent and of a scheduled task, before the
/// installation's id.
#[cfg(any(target_os = "macos", windows))]
const LABEL_PREFIX: &str = "ai.jush.runner";

/// The name of a systemd user unit, before the installation's id.
#[cfg(target_os = "linux")]
const UNIT_PREFIX: &str = "jush-runner";

impl Registration {
    /// The registration of the installation in `directory` of the user whose
    /// home is `home`, as this process sees it.
    pub fn of(directory: &Path, home: &Path) -> io::Result<Self> {
        Self::named(directory, home, false)
    }

    /// The registration an installation from before the rename has, under
    /// the names of then (`crate::renamed`).
    pub fn before_rename(directory: &Path, home: &Path) -> io::Result<Self> {
        Self::named(directory, home, true)
    }

    fn named(directory: &Path, home: &Path, before_rename: bool) -> io::Result<Self> {
        let directory = std::path::absolute(directory)?;
        let id = directory
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| io::Error::other("the installation's directory has no name"))?
            .to_owned();
        // The registration of before the rename only goes, and never runs
        // this process: the runner that removes it is the new one's.
        let supervised = !before_rename && std::env::var_os(SUPERVISED).is_some_and(|value| !value.is_empty());
        Ok(Self {
            id,
            directory,
            home: home.to_owned(),
            supervised,
            before_rename,
        })
    }

    #[cfg(any(target_os = "macos", windows))]
    fn label_prefix(&self) -> &'static str {
        if self.before_rename { renamed::LABEL_PREFIX } else { LABEL_PREFIX }
    }

    #[cfg(target_os = "linux")]
    fn unit_prefix(&self) -> &'static str {
        if self.before_rename { renamed::UNIT_PREFIX } else { UNIT_PREFIX }
    }

    /// The home of the user whose installation this is.
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// The installation's directory, absolute.
    #[cfg(windows)]
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// Whether this process is the runner the manager started, which never
    /// hands over.
    pub fn supervised(&self) -> bool {
        self.supervised
    }

    /// Makes sure the registration exists and names this installation, and
    /// writes it when it does not: what it does for the runner, or why none
    /// can be made. What goes wrong while a registration stays in place,
    /// such as a manager that cannot load it now, is logged only.
    pub async fn ensure(&self) -> Result<Supervision, AutostartUnavailable> {
        // The managers' names allow these characters, and the installers
        // name an installation with them alone.
        let named = self
            .id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
        if !named {
            return Err(AutostartUnavailable::UnusableName {
                name: self.id.clone(),
            });
        }
        let ensured = manager::ensure(self).await;
        let mechanism = manager::MECHANISM;
        match &ensured {
            Ok(Supervision::Restarts) => tracing::info!(
                event = "autostart.ensured",
                mechanism,
                outcome = "in_place",
                "the runner's autostart is in place"
            ),
            #[cfg(windows)]
            Ok(Supervision::AtLogon) => tracing::warn!(
                event = "autostart.ensured",
                mechanism,
                outcome = "degraded",
                degraded_to = "run_value",
                "the runner starts at logon, and this one is not supervised: the registration cannot be asked to start it"
            ),
            Err(reason) => tracing::warn!(
                event = "autostart.ensured",
                mechanism,
                outcome = "unavailable",
                detail_code = reason.code(),
                reason = reason.sentence(crate::PLATFORM, &self.home.to_string_lossy()),
                "the runner has no autostart"
            ),
        }
        ensured
    }

    /// Whether the registration exists, so that the manager starts the
    /// runner.
    pub async fn exists(&self) -> bool {
        manager::exists(self).await
    }

    /// Whether the installation's scheduled task is this release's and runs
    /// with the highest privileges, so Windows starts its runner elevated.
    #[cfg(windows)]
    pub async fn elevated(&self) -> bool {
        manager::elevated(self).await
    }

    /// Registers the installation's scheduled task with the highest
    /// privileges, from an elevated process (`crate::elevation`).
    #[cfg(windows)]
    pub async fn register_elevated(&self) -> Result<(), String> {
        manager::register_elevated(self).await
    }

    /// Asks the manager to start the installation's runner, again when one
    /// of its own is on its way out.
    pub async fn start(&self) -> Result<(), String> {
        manager::start(self).await
    }

    /// Removes the registration, so the manager never starts a runner that
    /// is gone; what stays is said to the person at the console.
    pub async fn remove(&self) {
        Self::told(manager::remove(self).await);
    }

    /// Removes the registration as [`Self::remove`] does, for the person at
    /// the console, who answers the prompt that elevates the removal where
    /// only an elevated process may remove it.
    pub async fn remove_asking(&self) {
        #[cfg(windows)]
        let removed = manager::remove_asking(self).await;
        #[cfg(not(windows))]
        let removed = manager::remove(self).await;
        Self::told(removed);
    }

    fn told(removed: Result<(), String>) {
        if let Err(error) = removed {
            crate::console::line(crate::console::runner_line(format_args!(
                "the registration that starts this runner with the computer stays: {error}"
            )));
        }
    }

    /// The file `path` could not be written, for `error`.
    #[cfg(unix)]
    fn not_written(path: &Path, error: &io::Error) -> AutostartUnavailable {
        AutostartUnavailable::NotWritten {
            path: path.to_string_lossy().into_owned(),
            error: error.to_string(),
        }
    }
}

/// The account's name, as the user database names it.
#[cfg(target_os = "linux")]
fn user_name() -> Option<String> {
    let user = uzers::get_user_by_uid(uzers::get_current_uid())?;
    user.name().to_str().map(str::to_owned)
}

/// Runs `command`, named `program`: its standard output, or why it failed,
/// which its standard error says.
async fn run(program: &str, mut command: tokio::process::Command) -> Result<String, String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        // No console window of its own for a runner that has none.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = command
        .output()
        .await
        .map_err(|error| format!("{program} did not start: {error}"))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    let said = said.trim();
    Err(if said.is_empty() {
        format!("{program} ended with {}", output.status)
    } else {
        format!("{program}: {said}")
    })
}

/// Writes `contents` to `path` unless it holds them already, as the owner's
/// alone; whether it wrote.
#[cfg(unix)]
async fn write(path: &Path, contents: &str) -> io::Result<bool> {
    match tokio::fs::read(path).await {
        Ok(found) if found == contents.as_bytes() => return Ok(false),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    jush_shared_artifacts::publish_bytes(
        path,
        contents.as_bytes(),
        Publication {
            mode: Mode::Replace,
            permissions: Permissions::Private,
            durable: true,
        },
    )
    .await
    .map_err(io::Error::other)?;
    Ok(true)
}

/// Removes the file at `path`; one that is not there is removed already.
#[cfg(unix)]
async fn remove_file(path: &Path) -> io::Result<()> {
    match tokio::fs::remove_file(path).await {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// `text` with the five characters XML gives a meaning escaped.
#[cfg(any(target_os = "macos", windows))]
fn xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// The agent's definition: the launcher with `run --log`, named the
/// manager's runner by [`SUPERVISED`], at the user's login, again after a
/// crash or a non-zero exit at most every 10 s, as a process the system
/// does not throttle; its output goes nowhere, which is launchd's default.
#[cfg(target_os = "macos")]
fn plist(label: &str, launcher: &str, home: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{label}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{launcher}</string>
		<string>run</string>
		<string>--log</string>
	</array>
	<key>EnvironmentVariables</key>
	<dict>
		<key>{SUPERVISED}</key>
		<string>1</string>
	</dict>
	<key>WorkingDirectory</key>
	<string>{home}</string>
	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<dict>
		<key>SuccessfulExit</key>
		<false/>
	</dict>
	<key>ThrottleInterval</key>
	<integer>10</integer>
	<key>ProcessType</key>
	<string>Interactive</string>
</dict>
</plist>
"#,
        label = xml(label),
        launcher = xml(launcher),
        home = xml(home),
    )
}

/// `value` as one word of a systemd command line, and with nothing of
/// its own expanded.
#[cfg(target_os = "linux")]
fn word(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('$', "$$");
    format!("\"{escaped}\"")
}

/// `value` as a unit setting's path, which systemd takes whole: unquoted,
/// since an older systemd, such as Debian 10's 241, refuses a quoted
/// `WorkingDirectory` as not absolute; only its specifiers' `%` is escaped.
#[cfg(target_os = "linux")]
fn path(value: &str) -> String {
    value.replace('%', "%%")
}

/// The unit: the launcher with `run --log`, named the manager's runner by
/// [`SUPERVISED`], at boot with lingering or at the user's first login,
/// again 10 s after a failure; its output goes nowhere, since the runner
/// writes its own log. A stop or a restart ends the runner's process alone:
/// what a command left running, detached from it, goes on, as it does when
/// the runner replaces itself.
///
/// `OOMPolicy=continue` keeps the runner when the kernel kills a command's
/// process for memory: every process a command starts is in the unit's
/// control group, and systemd's default stops the whole unit when any of
/// them is killed so. A systemd older than 243 ignores the setting.
#[cfg(target_os = "linux")]
fn unit(launcher: &str, home: &str, directory: &str) -> String {
    format!(
        "[Unit]\n\
         Description=Jush runner of {directory}\n\
         \n\
         [Service]\n\
         ExecStart={launcher} run --log\n\
         Environment={SUPERVISED}=1\n\
         WorkingDirectory={home}\n\
         Restart=on-failure\n\
         RestartSec=10\n\
         KillMode=process\n\
         OOMPolicy=continue\n\
         StandardOutput=null\n\
         StandardError=null\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        directory = directory.replace('%', "%%"),
        launcher = word(launcher),
        home = path(home),
    )
}

/// The Windows task:
///
/// - It starts at the user's logon, hidden, with the highest privileges when
///   `elevated`, else with the user's limited rights.
/// - It has no `RestartOnFailure`: it did not restart a task whose action
///   ended with a non-zero exit code, so a runner that was killed stayed down
///   until someone started the task. The action's own loop restarts the
///   runner (`Registration::arguments`).
/// - A start while an instance runs waits for it to end, so the manager's
///   runner a successor hands over to starts once the task's earlier instance,
///   ending, let go.
/// - It is never stopped for its running time, a battery or idleness.
/// - It runs at normal priority, where a task's default is below it.
#[cfg(windows)]
fn task(user: &str, description: &str, program: &str, arguments: &str, home: &str, elevated: bool) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>{description}</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user}</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>{run_level}</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>Queue</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>true</Hidden>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>5</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{program}</Command>
      <Arguments>{arguments}</Arguments>
      <WorkingDirectory>{home}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>
"#,
        description = xml(description),
        user = xml(user),
        run_level = if elevated { "HighestAvailable" } else { "LeastPrivilege" },
        program = xml(program),
        arguments = xml(arguments),
        home = xml(home),
    )
}

/// A LaunchAgent in the user's `gui` domain.
#[cfg(target_os = "macos")]
mod macos {
    use super::{AutostartUnavailable, Registration, Supervision, plist, run, write};
    use std::path::PathBuf;

    /// What the log calls this manager.
    pub const MECHANISM: &str = "launch_agent";

    impl Registration {
        fn label(&self) -> String {
            format!("{}.{}", self.label_prefix(), self.id)
        }

        fn plist(&self) -> PathBuf {
            self.home
                .join("Library")
                .join("LaunchAgents")
                .join(format!("{}.plist", self.label()))
        }

        fn domain() -> String {
            format!("gui/{}", rustix::process::getuid().as_raw())
        }

        fn service(&self) -> String {
            format!("{}/{}", Self::domain(), self.label())
        }
    }

    async fn launchctl(arguments: &[&str]) -> Result<String, String> {
        let mut command = tokio::process::Command::new("launchctl");
        command.args(arguments);
        run("launchctl", command).await
    }

    pub async fn ensure(registration: &Registration) -> Result<Supervision, AutostartUnavailable> {
        let path = registration.plist();
        let contents = plist(
            &registration.label(),
            &registration.directory.join("run").to_string_lossy(),
            &registration.home.to_string_lossy(),
        );
        let written = write(&path, &contents)
            .await
            .map_err(|error| Registration::not_written(&path, &error))?;
        let service = registration.service();
        let loaded = launchctl(&["print", &service]).await.is_ok();
        if loaded && !written {
            return Ok(Supervision::Restarts);
        }
        // The agent runs this process: launchd reads the new definition at
        // the next login, and a reload now would stop this runner.
        if loaded && registration.supervised {
            return Ok(Supervision::Restarts);
        }
        // An agent loaded with another definition, such as one naming
        // another installation of this name, is loaded again.
        if loaded && let Err(error) = launchctl(&["bootout", &service]).await {
            tracing::warn!(event = "autostart.step_failed", mechanism = MECHANISM, step = "launch_agent_unload", %error, "the runner's LaunchAgent could not be unloaded to load its new definition");
            return Ok(Supervision::Restarts);
        }
        // Loading it starts the manager's runner at once, which finds the
        // lock held and exits until this runner hands over. A domain that
        // cannot load it now, as without the user's login session, loads it
        // at the next login.
        if let Err(error) = launchctl(&["bootstrap", &Registration::domain(), &path.to_string_lossy()]).await {
            tracing::warn!(event = "autostart.step_failed", mechanism = MECHANISM, step = "launch_agent_load", %error, "the runner's LaunchAgent is in place and loads at the next login; it could not be loaded now");
        }
        Ok(Supervision::Restarts)
    }

    pub async fn exists(registration: &Registration) -> bool {
        tokio::fs::try_exists(registration.plist()).await.unwrap_or(false)
    }

    pub async fn start(registration: &Registration) -> Result<(), String> {
        // `-k` starts the agent's runner again when one is on its way out,
        // as the one loading the agent started, which found the lock held.
        // An agent that is not loaded starts as it loads.
        if launchctl(&["kickstart", "-k", &registration.service()]).await.is_ok() {
            return Ok(());
        }
        launchctl(&[
            "bootstrap",
            &Registration::domain(),
            &registration.plist().to_string_lossy(),
        ])
        .await
        .map(drop)
    }

    pub async fn remove(registration: &Registration) -> Result<(), String> {
        let path = registration.plist();
        if !tokio::fs::try_exists(&path).await.unwrap_or(false) {
            return Ok(());
        }
        super::remove_file(&path)
            .await
            .map_err(|error| format!("{}: {error}", path.display()))?;
        let mut bootout = tokio::process::Command::new("launchctl");
        bootout.args(["bootout", &registration.service()]);
        // Unloading the agent ends the process it runs, after waiting for
        // it: when that is this one, which ends next, nobody waits. The
        // command runs in a process group of its own, since launchd ends
        // the rest of the job's group as this process exits.
        if registration.supervised {
            bootout
                .process_group(0)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            return bootout.spawn().map(drop).map_err(|error| format!("launchctl did not start: {error}"));
        }
        // An agent that is not loaded leaves nothing to unload.
        let _ = run("launchctl", bootout).await;
        Ok(())
    }
}

#[cfg(target_os = "macos")]
use macos as manager;

/// A systemd user unit, with lingering for the user.
#[cfg(target_os = "linux")]
mod linux {
    use super::{AutostartUnavailable, Registration, Supervision, run, unit, write};
    use std::path::{Path, PathBuf};

    /// What the log calls this manager.
    pub const MECHANISM: &str = "systemd_user";

    impl Registration {
        fn unit_name(&self) -> String {
            format!("{}-{}.service", self.unit_prefix(), self.id)
        }

        /// In the user's configuration, where the user manager reads it.
        fn unit(&self) -> PathBuf {
            self.home
                .join(".config")
                .join("systemd")
                .join("user")
                .join(self.unit_name())
        }
    }

    /// `systemctl --user` with `arguments`: the user's manager answers at
    /// the private socket in the user's runtime directory, which a process
    /// started without a login session may not name.
    async fn systemctl(arguments: &[&str]) -> Result<String, String> {
        let mut command = tokio::process::Command::new("systemctl");
        command.arg("--user").args(arguments);
        if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
            let runtime = PathBuf::from(format!("/run/user/{}", rustix::process::getuid().as_raw()));
            if runtime.is_dir() {
                command.env("XDG_RUNTIME_DIR", runtime);
            }
        }
        run("systemctl", command).await
    }

    /// Whether systemd runs the system, as `sd_booted` tells.
    fn booted() -> bool {
        Path::new("/run/systemd/system").is_dir()
    }

    pub async fn ensure(registration: &Registration) -> Result<Supervision, AutostartUnavailable> {
        if !booted() {
            return Err(AutostartUnavailable::NoSystemd);
        }
        let path = registration.unit();
        let contents = unit(
            &registration.directory.join("run").to_string_lossy(),
            &registration.home.to_string_lossy(),
            &registration.directory.to_string_lossy(),
        );
        let written = write(&path, &contents)
            .await
            .map_err(|error| Registration::not_written(&path, &error))?;
        let unanswered = |error: String| AutostartUnavailable::NoUserManager { error };
        if written {
            systemctl(&["daemon-reload"]).await.map_err(unanswered)?;
        }
        systemctl(&["enable", &registration.unit_name()])
            .await
            .map_err(unanswered)?;
        let Some(user) = super::user_name() else {
            return Err(AutostartUnavailable::UnknownAccount);
        };
        if Path::new("/var/lib/systemd/linger").join(&user).exists() {
            return Ok(Supervision::Restarts);
        }
        let mut linger = tokio::process::Command::new("loginctl");
        linger.arg("enable-linger");
        match run("loginctl", linger).await {
            Ok(_) => Ok(Supervision::Restarts),
            Err(error) => {
                tracing::warn!(event = "autostart.step_failed", mechanism = MECHANISM, step = "linger", %error, "lingering could not be turned on");
                Err(AutostartUnavailable::LingerOff { user })
            }
        }
    }

    pub async fn exists(registration: &Registration) -> bool {
        tokio::fs::try_exists(registration.unit()).await.unwrap_or(false)
    }

    pub async fn start(registration: &Registration) -> Result<(), String> {
        // `restart` starts the unit's runner again when one is on its way
        // out, and starts it when none runs.
        systemctl(&["restart", &registration.unit_name()]).await.map(drop)
    }

    pub async fn remove(registration: &Registration) -> Result<(), String> {
        let path = registration.unit();
        if !tokio::fs::try_exists(&path).await.unwrap_or(false) {
            return Ok(());
        }
        // Disabling stops nothing: the runner ends next, and with 0 its unit
        // is not started again. A manager that does not answer has no link
        // to remove, and forgets the unit once its file is gone.
        let _ = systemctl(&["disable", &registration.unit_name()]).await;
        super::remove_file(&path)
            .await
            .map_err(|error| format!("{}: {error}", path.display()))?;
        let _ = systemctl(&["daemon-reload"]).await;
        Ok(())
    }
}

#[cfg(target_os = "linux")]
use linux as manager;

/// A scheduled task with a logon trigger for the user, else the `Run`
/// value of the user's registry.
#[cfg(windows)]
mod windows {
    use super::{AutostartUnavailable, Registration, SUPERVISED, Supervision, run, task};
    use std::path::PathBuf;

    /// What the log calls this manager.
    pub const MECHANISM: &str = "scheduled_task";

    /// The key whose values Windows starts at the user's logon.
    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

    impl Registration {
        /// The name of the task's installation, which each PowerShell
        /// script below follows with the user's SID: Windows keeps every
        /// user's tasks in one folder. The `Run` value is the user's own.
        fn name(&self) -> String {
            format!("{}.{}", self.label_prefix(), self.id)
        }

        /// The installation's `jush-start.exe`, which the task and the `Run`
        /// value start (`crates/runner/start/main.rs`).
        pub(crate) fn starter(&self) -> PathBuf {
            self.directory.join(crate::elevation::STARTER)
        }

        /// What `jush-start.exe` starts: PowerShell, which runs the launcher
        /// with `run --log` as the manager's runner, and runs it again 10 s
        /// after it ends with anything but 0. The Task Scheduler's
        /// `RestartOnFailure` did not restart a task whose action ended with
        /// an exit code, so this loop is the supervisor, as launchd's
        /// `KeepAlive` and systemd's `Restart=on-failure` are on the other
        /// systems. A launcher that throws counts as a failure.
        fn arguments(&self) -> String {
            let launcher = self.directory.join("run.ps1").to_string_lossy().replace('\'', "''");
            format!(
                "\"{}\" -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command \"$env:{SUPERVISED} = '1'; \
                 while ($true) {{ $code = 1; try {{ & '{launcher}' run --log; $code = $LASTEXITCODE }} catch {{ }}; \
                 if ($code -eq 0) {{ exit 0 }}; Start-Sleep -Seconds 10 }}\"",
                powershell_path().display()
            )
        }

        fn description(&self) -> String {
            format!("Starts the Jush runner of {} at logon.", self.directory.display())
        }
    }

    /// What the task's XML says in place of the user, which [`REGISTER`]
    /// replaces with the security identifier of the user this process runs
    /// as: the environment's `USERDOMAIN` and `USERNAME` may name no
    /// account, as `WORKGROUP\alex` named none on a Windows 11 that a
    /// runner served.
    const USER: &str = "JUSH-TASK-USER";

    /// What every script begins with: the task's name, the installation's
    /// followed by the user's SID.
    const NAMED: &str = "$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value; \
        $name = $env:JUSH_TASK_NAME + '.' + $sid; ";

    /// Whether the task of this script's name is the one `JUSH_TASK_*`
    /// describe, at whichever run level, in `$same`; whether it runs with the
    /// highest privileges in `$highest`.
    const COMPARE: &str = "$task = Get-ScheduledTask -TaskPath '\\' -TaskName $name -ErrorAction SilentlyContinue; \
        $same = [bool]($task -and $task.Description -eq $env:JUSH_TASK_DESCRIPTION -and @($task.Actions).Count -eq 1 -and \
          $task.Actions[0].Execute -eq $env:JUSH_TASK_PROGRAM -and $task.Actions[0].Arguments -eq $env:JUSH_TASK_ARGUMENTS -and \
          $task.Settings.MultipleInstances -eq 'Queue'); \
        $highest = [bool]($task -and $task.Principal.RunLevel -eq 'Highest'); ";

    /// Registers the task `JUSH_TASK_XML` describes, for this process's
    /// user, unless the task of its name is that one at the run level this
    /// process can give. A process with limited rights leaves a task with
    /// the highest privileges as it is, whatever it runs: registering it
    /// again would take them away, and Windows refuses such a process the
    /// highest.
    ///
    /// Windows refuses a process with limited rights a task an elevated
    /// process made, as an installer run from an administrator's terminal
    /// did, at any run level. A task that a process with limited rights
    /// cannot register again stays as it was, which the script says with
    /// `kept`: it still starts the runner, and an elevated runner registers
    /// it anew.
    const REGISTER: &str = "$ErrorActionPreference = 'Stop'; $elevated = $env:JUSH_TASK_ELEVATED -eq '1'; \
        if (($elevated -and $same -and $highest) -or (-not $elevated -and ($same -or $highest))) { exit 0 }; \
        try { Register-ScheduledTask -TaskName $name -Xml $env:JUSH_TASK_XML.Replace($env:JUSH_TASK_USER, $sid) -Force | Out-Null } \
        catch { if ($task -and -not $elevated) { 'kept'; exit 0 }; throw }";

    /// Exits 0 when the task is the one `JUSH_TASK_*` describe and runs
    /// with the highest privileges.
    const ELEVATED: &str = "if ($same -and $highest) { exit 0 }; exit 1";

    /// Windows PowerShell, by its full path: a runner that may run elevated
    /// must not run a `powershell.exe` the search finds first, which looks
    /// beside the program that searches before the system's folders.
    pub(crate) fn powershell_path() -> PathBuf {
        let system = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        PathBuf::from(system).join(r"System32\WindowsPowerShell\v1.0\powershell.exe")
    }

    async fn powershell(script: &str, registration: &Registration, extra: &[(&str, String)]) -> Result<String, String> {
        let mut command = tokio::process::Command::new(powershell_path());
        command
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &format!("{NAMED}{script}")])
            .env("JUSH_TASK_NAME", registration.name());
        for (name, value) in extra {
            command.env(name, value);
        }
        run("PowerShell", command).await
    }

    /// What the scripts read of the task this installation should have.
    fn described(registration: &Registration, elevated: bool) -> Vec<(&'static str, String)> {
        let description = registration.description();
        let program = registration.starter().to_string_lossy().into_owned();
        let arguments = registration.arguments();
        let task = task(
            USER,
            &description,
            &program,
            &arguments,
            &registration.home.to_string_lossy(),
            elevated,
        );
        vec![
            ("JUSH_TASK_USER", USER.to_owned()),
            ("JUSH_TASK_XML", task),
            ("JUSH_TASK_DESCRIPTION", description),
            ("JUSH_TASK_PROGRAM", program),
            ("JUSH_TASK_ARGUMENTS", arguments),
            ("JUSH_TASK_ELEVATED", if elevated { "1" } else { "0" }.to_owned()),
        ]
    }

    pub async fn ensure(registration: &Registration) -> Result<Supervision, AutostartUnavailable> {
        let elevated = crate::elevation::current() == Some(jush_runner_protocol::wire::Elevation::Elevated);
        if let Err(error) = crate::elevation::place_starter(&registration.directory).await {
            return Err(AutostartUnavailable::NotWritten {
                path: registration.starter().to_string_lossy().into_owned(),
                error: error.to_string(),
            });
        }
        let extra = described(registration, elevated);
        match powershell(&format!("{COMPARE}{REGISTER}"), registration, &extra).await {
            Ok(said) => {
                if said.trim() == "kept" {
                    tracing::warn!(event = "autostart.step_failed", mechanism = MECHANISM, step = "scheduled_task", outcome = "kept", "the runner's scheduled task stays as an elevated process made it: this one may not change it");
                }
                // The task starts the runner; a `Run` value of before would
                // start a second one.
                if let Err(error) = run_value::remove(&registration.name()) {
                    tracing::warn!(event = "autostart.step_failed", mechanism = MECHANISM, step = "run_value", %error, "the runner's Run value stays beside its scheduled task");
                }
                Ok(Supervision::Restarts)
            }
            Err(refused) => {
                let command = format!("\"{}\" {}", registration.starter().display(), registration.arguments());
                run_value::set(&registration.name(), &command).map_err(|error| {
                    AutostartUnavailable::Refused {
                        error: format!("{refused}; {error}"),
                    }
                })?;
                tracing::warn!(event = "autostart.step_failed", mechanism = MECHANISM, step = "scheduled_task", error = %refused, "Windows refused the runner's scheduled task");
                Ok(Supervision::AtLogon)
            }
        }
    }

    pub async fn exists(registration: &Registration) -> bool {
        const FIND: &str = "Get-ScheduledTask -TaskPath '\\' -TaskName $name -ErrorAction Stop | Out-Null";
        powershell(FIND, registration, &[]).await.is_ok()
    }

    /// Registers the installation's task with the highest privileges, from
    /// an elevated process, with no `Run` value in its place when Windows
    /// refuses it.
    pub async fn register_elevated(registration: &Registration) -> Result<(), String> {
        crate::elevation::place_starter(&registration.directory)
            .await
            .map_err(|error| error.to_string())?;
        let extra = described(registration, true);
        powershell(&format!("{COMPARE}{REGISTER}"), registration, &extra).await?;
        if let Err(error) = run_value::remove(&registration.name()) {
            tracing::warn!(event = "autostart.step_failed", mechanism = MECHANISM, step = "run_value", %error, "the runner's Run value stays beside its scheduled task");
        }
        Ok(())
    }

    /// Whether the installation's task is this release's and runs with the
    /// highest privileges, so Windows starts its runner elevated.
    pub async fn elevated(registration: &Registration) -> bool {
        let extra = described(registration, true);
        powershell(&format!("{COMPARE}{ELEVATED}"), registration, &extra).await.is_ok()
    }

    /// Asks for the task's start and sees that it runs. Windows takes the
    /// request for a task whose user is not signed in, as when a runner is
    /// installed over SSH on a computer no one uses, and neither runs the
    /// task nor says so: the task stays `Ready`.
    pub async fn start(registration: &Registration) -> Result<(), String> {
        // A start while the task's instance runs waits for it to end. A task
        // that runs says so at the first look; the 5 s, which nothing else
        // ends for one that does not, are for a computer busy with its start.
        const START: &str = "Start-ScheduledTask -TaskPath '\\' -TaskName $name -ErrorAction Stop; \
            $asked = [Diagnostics.Stopwatch]::StartNew(); \
            while ((Get-ScheduledTask -TaskPath '\\' -TaskName $name -ErrorAction Stop).State -notin 'Running', 'Queued') { \
              if ($asked.Elapsed.TotalSeconds -ge 5) { 'idle'; exit 0 }; Start-Sleep -Milliseconds 100 }";
        match powershell(START, registration, &[]).await?.trim() {
            "idle" => Err("Windows did not run the scheduled task, which it runs only while its user is signed in".to_owned()),
            _ => Ok(()),
        }
    }

    pub async fn remove(registration: &Registration) -> Result<(), String> {
        const UNREGISTER: &str = "$task = Get-ScheduledTask -TaskPath '\\' -TaskName $name -ErrorAction SilentlyContinue; \
            if ($task) { Unregister-ScheduledTask -TaskPath '\\' -TaskName $name -Confirm:$false -ErrorAction Stop }; \
            exit 0";
        let task = powershell(UNREGISTER, registration, &[]).await.map(drop);
        let value = run_value::remove(&registration.name()).map_err(|error| error.to_string());
        task.and(value)
    }

    /// Removes the task as [`remove`] does; a task that stays, as one an
    /// elevated process made stays for a process with limited rights, is
    /// removed by an elevated PowerShell, which the prompt asks the person
    /// at the console for.
    pub async fn remove_asking(registration: &Registration) -> Result<(), String> {
        let refused = match remove(registration).await {
            Ok(()) => return Ok(()),
            Err(refused) => refused,
        };
        let elevatable = crate::elevation::current() == Some(jush_runner_protocol::wire::Elevation::Elevatable);
        if !elevatable || !exists(registration).await {
            return Err(refused);
        }
        let name = powershell("$name", registration, &[]).await?.trim().to_owned();
        let removal = format!(
            "Unregister-ScheduledTask -TaskPath '\\' -TaskName '{}' -Confirm:$false",
            name.replace('\'', "''")
        );
        crate::console::line(crate::console::runner_line(
            "an elevated runner made the scheduled task that starts it; Windows asks for administrator rights to remove it",
        ));
        // An elevated process inherits nothing of this one, so the script
        // names the task itself; a task's name holds no double quote.
        let program = powershell_path();
        let parameters = format!("-NoProfile -NonInteractive -Command \"{removal}\"");
        let elevated = tokio::task::spawn_blocking(move || {
            crate::elevation::run_elevated(&program, &parameters, None)
        })
        .await
        .map_err(|error| error.to_string())?;
        match elevated {
            Ok(0) if !exists(registration).await => Ok(()),
            Ok(_) | Err(_) => Err(format!(
                "Windows allows only an elevated process to remove it; run in an administrator's PowerShell: {removal}"
            )),
        }
    }

    /// The value of the user's `Run` key that starts the runner at logon.
    mod run_value {
        use super::RUN_KEY;
        use std::io;
        use windows_sys::Win32::{
            Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
            System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW},
        };

        fn wide(text: &str) -> Vec<u16> {
            text.encode_utf16().chain([0]).collect()
        }

        pub fn set(name: &str, command: &str) -> io::Result<()> {
            let (key, name, data) = (wide(RUN_KEY), wide(name), wide(command));
            let size = u32::try_from(data.len() * 2).map_err(io::Error::other)?;
            // SAFETY: the key, the name and the data are NUL-terminated
            // UTF-16 strings that outlive the call, and `size` is the
            // data's size in bytes with its NUL.
            let status = unsafe {
                RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_SZ, data.as_ptr().cast(), size)
            };
            match status {
                ERROR_SUCCESS => Ok(()),
                status => Err(io::Error::from_raw_os_error(status as i32)),
            }
        }

        pub fn remove(name: &str) -> io::Result<()> {
            let (key, name) = (wide(RUN_KEY), wide(name));
            // SAFETY: the key and the name are NUL-terminated UTF-16
            // strings that outlive the call.
            let status = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) };
            match status {
                ERROR_SUCCESS | ERROR_FILE_NOT_FOUND => Ok(()),
                status => Err(io::Error::from_raw_os_error(status as i32)),
            }
        }
    }
}

#[cfg(windows)]
use windows as manager;
#[cfg(windows)]
pub(crate) use windows::powershell_path;
