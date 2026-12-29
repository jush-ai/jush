//! `xtask native`: builds the workspace's executables for their targets with
//! this machine's toolchain and cross tools, and packages the built executables
//! into releases.
//!
//! Linux executables link musl statically, so one file runs on any distribution
//! and inside the Cloud guest, and Windows executables link the C runtime
//! statically. The browser, mobile and Skydive programs link the device's glibc
//! instead, 2.28 or newer: they load Cisco's OpenH264 as they run, and a static
//! program can load no library. A device without that glibc runs no Chrome
//! either. Their releases keep the name of the musl target, which is what a
//! Linux device asks for ([`Executable::cargo_target`]).
//!
//! On a musl target the programs that run on a device allocate with mimalloc
//! (`crates/shared-cli/src/lib.rs`), and the backend with jemalloc
//! (`crates/backend/src/main.rs`). Cargo merges the features of every package one
//! invocation builds, so the device programs and the server programs are built
//! in separate invocations, here and in the build workflow: built together, the
//! server's programs would take mimalloc too, and the backend two allocators,
//! which does not compile.

mod build;
mod package;

#[cfg(all(unix, feature = "developer"))]
pub use package::development_package;
pub use package::{Caches, Spec, Versioning, package, split};
#[cfg(unix)]
pub(crate) use package::{COMPRESSED, COMPRESSED_FAST};

use std::path::{Path, PathBuf};

use jush_command_protocol::TARGETS;

/// Where the builds go and the packaging reads them, unless `--artifacts`
/// names another Cargo target directory.
const ARTIFACTS: &str = ".cache/native-target";
/// A command package release's record.
pub const DESCRIPTOR: &str = "descriptor.json";
/// A runner release's record, and the pointer beside the releases.
pub const MANIFEST: &str = "manifest.json";

#[derive(clap::Subcommand)]
pub enum Command {
    /// Compiles executables for their targets into a Cargo target directory.
    Build(build::Options),
    /// Turns built executables into a release directory.
    Package(package::Options),
}

pub fn run(command: Command) -> Result<(), Error> {
    match command {
        Command::Build(options) => build::run(options),
        Command::Package(options) => package::run(options),
    }
}

/// Why a build or a packaging stopped.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{} is not built for {target}", executable.name())]
    NotItsTarget {
        executable: Executable,
        target: &'static str,
    },
    #[error(
        "a Mac builds the Apple targets against the Apple SDK {}: install the Command Line Tools, whose SDK xcrun --show-sdk-path names, or name it with --sdk or SDKROOT",
        build::APPLE_SDK_VERSION
    )]
    NoSdk,
    #[error("the Apple SDK at {} is {found}, not the pinned {}", path.display(), build::APPLE_SDK_VERSION)]
    SdkVersion { path: PathBuf, found: String },
    #[error("{}: {reason}", path.display())]
    SdkSettings { path: PathBuf, reason: String },
    #[error(
        "a Windows build runs in a Visual Studio developer environment: VCToolsVersion and WindowsSDKVersion are not set"
    )]
    NoMsvc,
    #[error("Visual Studio selects MSVC {toolset} and Windows SDK {sdk}, not the pinned {pinned}")]
    MsvcVersion {
        toolset: String,
        sdk: String,
        pinned: String,
    },
    #[error("the build for {target} failed: {status}")]
    Build {
        target: &'static str,
        status: std::process::ExitStatus,
    },
    #[error("{} could not run (rustup component add llvm-tools): {source}", tool.display())]
    LlvmTool {
        tool: PathBuf,
        source: std::io::Error,
    },
    #[error("splitting the debug information of {} failed: {status}", path.display())]
    Split {
        path: PathBuf,
        status: std::process::ExitStatus,
    },
    #[error("{} would not run on every Mac it is for: {reason}", path.display())]
    Apple { path: PathBuf, reason: String },
    #[error("no build of {} for {target} at {}: run bun xtask native build first", executable.name(), path.display())]
    NotBuilt {
        executable: Executable,
        target: &'static str,
        path: PathBuf,
    },
    #[error("the release record is invalid: {0}")]
    Record(String),
    #[error("{} holds another file of that name: the files directory belongs to another build", .0.display())]
    OtherFile(PathBuf),
    #[error(transparent)]
    Artifact(#[from] jush_shared_artifacts::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// An executable of the workspace, which `--package` names by its Cargo
/// package.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Executable {
    #[value(name = "jush-runner")]
    Runner,
    /// The process a program's cores run in, which the SDK's packages carry
    /// (`crates/core-api/src/main.rs`).
    #[value(name = "jush-core-api")]
    Core,
    #[value(name = "jush-file")]
    File,
    #[value(name = "jush-fetch")]
    Fetch,
    #[value(name = "jush-browser")]
    Browser,
    #[value(name = "jush-subscription-cli")]
    SubscriptionCli,
    #[value(name = "jush-mobile")]
    Mobile,
    #[value(name = "jush-skydive")]
    Skydive,
    #[value(name = "jush-backend")]
    Backend,
    #[value(name = "jush-machine-manager")]
    Machines,
    #[value(name = "jush-server")]
    Server,
}

impl Executable {
    /// The executables a build makes unless named: the runner and the
    /// command programs.
    pub const DEFAULT: [Self; 7] = [
        Self::Runner,
        Self::File,
        Self::Fetch,
        Self::Browser,
        Self::SubscriptionCli,
        Self::Mobile,
        Self::Skydive,
    ];
    /// The command programs, each the program of a command package.
    pub const COMMANDS: [Self; 6] = [
        Self::File,
        Self::Fetch,
        Self::Browser,
        Self::SubscriptionCli,
        Self::Mobile,
        Self::Skydive,
    ];

    /// The executable's name, its Cargo package's but for the process's.
    pub fn name(self) -> &'static str {
        match self {
            Self::Runner => jush_runner_protocol::release::RUNNER,
            Self::Core => "jush-core",
            Self::File => "jush-file",
            Self::Fetch => "jush-fetch",
            Self::Browser => "jush-browser",
            Self::SubscriptionCli => "jush-subscription-cli",
            Self::Mobile => "jush-mobile",
            Self::Skydive => "jush-skydive",
            Self::Backend => "jush-backend",
            Self::Machines => "jush-machine-manager",
            Self::Server => "jush-server",
        }
    }

    /// The Cargo package that builds it.
    pub(crate) fn package(self) -> &'static str {
        match self {
            Self::Core => "jush-core-api",
            other => other.name(),
        }
    }

    /// Whether it runs on a device, as the runner and the command programs
    /// do, and so allocates with mimalloc on a musl target. The process
    /// runs cores as the backend does, and keeps the server's allocator.
    pub(crate) fn runs_on_device(self) -> bool {
        match self {
            Self::Runner
            | Self::File
            | Self::Fetch
            | Self::Browser
            | Self::SubscriptionCli
            | Self::Mobile
            | Self::Skydive => true,
            Self::Core | Self::Backend | Self::Machines | Self::Server => false,
        }
    }

    /// Whether it links the device's glibc on Linux rather than musl, because
    /// it loads a library as it runs.
    pub(crate) fn links_glibc(self) -> bool {
        match self {
            Self::Browser | Self::Mobile | Self::Skydive => true,
            Self::Runner
            | Self::File
            | Self::Fetch
            | Self::SubscriptionCli
            | Self::Core
            | Self::Backend
            | Self::Machines
            | Self::Server => false,
        }
    }

    /// The Rust target that makes its release for `target`, which also names
    /// its directory in the Cargo target directory.
    pub(crate) fn cargo_target(self, target: &'static str) -> &'static str {
        match target {
            "aarch64-unknown-linux-musl" if self.links_glibc() => "aarch64-unknown-linux-gnu",
            "x86_64-unknown-linux-musl" if self.links_glibc() => "x86_64-unknown-linux-gnu",
            _ => target,
        }
    }

    /// The targets it runs on, in the order of the release matrix.
    pub(crate) fn targets(self) -> &'static [&'static str] {
        match self {
            // A program runs its cores wherever the runner runs.
            Self::Runner
            | Self::Core
            | Self::File
            | Self::Fetch
            | Self::Browser
            | Self::SubscriptionCli
            | Self::Mobile
            | Self::Skydive => TARGETS,
            // Servers run Linux; a developer may also run the backend on a
            // Mac, with the Cloud in a Lima VM.
            Self::Backend => &[
                "aarch64-apple-darwin",
                "x86_64-apple-darwin",
                "aarch64-unknown-linux-musl",
                "x86_64-unknown-linux-musl",
            ],
            // gVisor, namespaces, cgroups, loop devices and nftables exist
            // only on Linux, and so do the servers jush-server installs.
            Self::Machines | Self::Server => {
                &["aarch64-unknown-linux-musl", "x86_64-unknown-linux-musl"]
            }
        }
    }

    /// The executable's file name on `target`.
    pub(crate) fn file_name(self, target: &str) -> String {
        let suffix = if windows(target) { ".exe" } else { "" };
        format!("{}{suffix}", self.name())
    }
}

/// Parses a `--target` option: one of the release matrix's targets.
pub fn target(value: &str) -> Result<&'static str, String> {
    TARGETS
        .iter()
        .copied()
        .find(|target| *target == value)
        .ok_or_else(|| format!("the targets are {}", TARGETS.join(", ")))
}

fn windows(target: &str) -> bool {
    target.contains("windows")
}

fn apple(target: &str) -> bool {
    target.contains("apple")
}

fn linux(target: &str) -> bool {
    target.contains("linux")
}

/// The targets `executables` are built or packaged for, in the release
/// matrix's order: the `named` ones, each of which every executable must
/// run on, or else every target of each executable.
pub fn targets(
    executables: &[Executable],
    named: &[&'static str],
) -> Result<Vec<&'static str>, Error> {
    for target in named {
        if let Some(executable) = executables
            .iter()
            .find(|executable| !executable.targets().contains(target))
        {
            return Err(Error::NotItsTarget {
                executable: *executable,
                target,
            });
        }
    }
    let selected = |target: &&str| {
        if named.is_empty() {
            executables
                .iter()
                .any(|executable| executable.targets().contains(target))
        } else {
            named.contains(target)
        }
    };
    Ok(TARGETS.iter().copied().filter(selected).collect())
}

/// Where a build of `executable` for `target` lies in the Cargo target
/// directory `artifacts`.
pub fn built(artifacts: &Path, executable: Executable, target: &'static str) -> PathBuf {
    artifacts
        .join(executable.cargo_target(target))
        .join("release")
        .join(executable.file_name(target))
}

/// The Cargo target directory `artifacts` names, or the default one.
pub fn artifacts(named: Option<&Path>) -> Result<PathBuf, Error> {
    let directory = match named {
        Some(directory) => std::path::absolute(directory)?,
        None => crate::repository().join(ARTIFACTS),
    };
    Ok(directory)
}
