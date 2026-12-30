//! `xtask native build`: a release build for each target and, within it, for
//! each group of executables that Cargo must not build together.
//!
//! The tools depend on the target's platform:
//!
//! - A target of the machine's own platform builds with that platform's
//!   toolchain, Apple's on a Mac and MSVC on Windows, checked against the pins.
//!   Linux keeps cargo-zigbuild, for its static musl builds and for the glibc
//!   ones, which must start on an older glibc than the machine's.
//! - A target of another platform builds with the cross tools, cargo-zigbuild
//!   for the Apple and Linux targets and cargo-xwin for Windows, here or inside
//!   the build container's image.
//!
//! With these tools a developer's machine, Linux or macOS, builds every target
//! a change needs. The build workflow runs on Linux alone: each Linux target on
//! a runner of its own architecture, and the Apple and Windows targets with the
//! cross tools.
//!
//! **Apple targets on Linux.** They need no Apple SDK. Zig carries the C headers
//! and `libSystem`, and the linker reads which other system library has which
//! symbol from the stubs in `scripts/native/apple-stubs/`, one `.tbd` file for
//! each library. A program that starts to use another symbol fails to link with
//! `undefined symbol: _Name`: add the name to its library's stub.
//!
//! Every Apple build is checked for what links and still does not start on a
//! user's Mac ([`check_apple`]). The check cannot see everything, so whoever
//! moves the pin of Zig, cargo-zigbuild or the Rust toolchain starts the
//! programs built on Linux on a Mac before merging.
//!
//! **Windows targets on Linux.** clang-cl and lld-link stand in for MSVC's
//! compiler and linker, and cargo-xwin downloads the pinned Windows SDK and C
//! runtime from Microsoft, once for a checkout. Nothing starts the programs on
//! Windows, so whoever moves the pin of cargo-xwin, the SDK or the Rust
//! toolchain does before merging.
//!
//! `--container` runs the same build inside the image of
//! `scripts/native/Dockerfile` for a machine without the tools. A bind-mounted
//! checkout is slow there and the container does not share the machine's Cargo
//! target directory, so prefer the machine's own tools.
//!
//! The cross tools are pinned in `scripts/native/Dockerfile`, and the release
//! workflow installs the same Zig and cargo-zigbuild. Install the same versions
//! on a build machine, on macOS with:
//!
//! ```sh
//! brew install zig@<zig version> llvm lld
//! cargo install --locked cargo-zigbuild --version <cargo-zigbuild version>
//! cargo install --locked cargo-xwin --version <cargo-xwin version>
//! export CARGO_ZIGBUILD_ZIG_PATH="$(brew --prefix zig@<zig version>)/bin/zig"
//! export PATH="$(brew --prefix llvm)/bin:$(brew --prefix lld)/bin:$PATH"
//! ```
//!
//! Homebrew does not link these formulae, so `bun xtask` takes Zig from
//! `CARGO_ZIGBUILD_ZIG_PATH` and the LLVM tools from `PATH`.
//!
//! The workspace's `Cargo.toml` holds the two profiles, and nothing else sets
//! compiler options: no `RUSTFLAGS`, no per-machine configuration.
//!
//! **Release profile.** The profile makes the executables small, because every
//! paired device downloads each one and every Cloud image carries them, without
//! making a release wait on one processor core: thin link-time optimization
//! with Cargo's default code-generation units, optimization for size and
//! stripped symbols.
//!
//! The measurements behind it: fat optimization with one unit made the runner
//! about a fifth smaller (24.1 MB against 30.9 MB for x86_64 Linux, 7.9 MB
//! against 8.7 MB compressed), but its final link runs on one core and took
//! about five of a release's eleven minutes with every dependency cached, where
//! thin takes about a sixth of that, and the two run the runner's work at about
//! the same speed. `opt-level = "z"` would save a quarter more but gives up the
//! speed optimizations `"s"` keeps, and the runner's utilities run searches and
//! sorts in process.
//!
//! The server's programs build without link-time optimization across crates
//! (`lto = false`, which still optimizes within each crate): only servers
//! download them, and the backend is the largest program by far. With every
//! dependency cached their build took 6m48s instead of 12m03s on GitHub's x64
//! Linux machine, and the backend grew from 108.3 to 113.2 MB. In six
//! interleaved runs of each on one machine it started and ran conversations as
//! fast, answered requests in 1 to 4% more time at the median, and used 2 to
//! 10% more processor time for them, most for the shortest, 0.01 ms each.
//!
//! **Debug symbols.** The symbols are kept beside the release instead, one
//! debug file per executable and target, published with the release's assets
//! and never shipped to a device, so a crash's addresses from a stripped runner
//! can be read afterwards.
//!
//! Cargo splits them for the Apple and Windows targets (`.dSYM`, `.pdb`). For
//! the Linux targets, where stripping removes what a packed debug file depends
//! on, this command builds unstripped and splits each executable itself with
//! the pinned toolchain's `llvm-objcopy`, the same tool on every machine
//! (`--only-keep-debug`, then `--strip-all` and `--add-gnu-debuglink`), so the
//! shipped executable keeps neither debug information nor a symbol table.
//!
//! **Panics.** Panics unwind in every profile: the runner contains a utility's
//! panic to its job, and a resident command fails one invocation, not
//! every conversation it holds, where `panic = "abort"` would end the whole
//! process. `shared-cli`'s hook records a panic that ends a program anyway.
//!
//! **Toolchain.** The pinned nightly (`rust-toolchain.toml`) is the toolchain
//! for development and releases alike. A compiler or Cargo option is adopted
//! when a measurement shows it faster or smaller, and the measurement goes
//! beside it:
//!
//! - On the pinned nightly the toolchain alone rebuilt 10 to 25% faster after
//!   an edit than 1.98.1 (4 x86-64 cores, seven edit scenarios).
//! - The parallel front end (`-Z threads=8`) was slower there, because Cargo
//!   already keeps every core busy, so it is not enabled.
//! - The Cranelift backend was no faster after an edit and does not catch
//!   panics, so it is not enabled.
//!
//! A crate uses an unstable feature where it makes the code clearly simpler or
//! faster, when the code it simplifies changes, not in a sweep, and the pin
//! moves as a change of its own that passes the checks.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use jush_shared_artifacts::{Mode, Permissions, Publication, publish_bytes_blocking};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};

use super::{Error, Executable, apple, linux, windows};

/// The Apple SDK a Mac builds the Apple targets against: the one the Command
/// Line Tools and Xcode 26.6 install.
pub(super) const APPLE_SDK_VERSION: &str = "26.5";
/// The Windows SDK and C runtime: what cargo-xwin downloads from another
/// platform, and what a Windows build's Visual Studio environment must
/// select.
const WINDOWS_SDK_VERSION: &str = "10.0.26100";
const WINDOWS_CRT_VERSION: &str = "14.44.17.14";
/// The pinned cargo-xwin, which `scripts/native/Dockerfile` and
/// `.github/actions/native-tools` install. Each version keeps its download
/// apart: which files it takes for the same SDK changes between versions, and
/// it accepts an earlier version's as its own.
const CARGO_XWIN_VERSION: &str = "0.25.0";
/// The MSVC toolset of that C runtime, as `VCToolsVersion` begins.
const MSVC_TOOLSET: &str = "14.44.";
/// The oldest macOS the Apple builds run on.
const MACOS_MINIMUM: &str = "13.0";
/// The oldest glibc the Linux executables that link it run on, as
/// cargo-zigbuild's target names it: Chrome's own on Linux.
const GLIBC_MINIMUM: &str = "2.28";
/// What the linker reads of macOS's system libraries where no Apple SDK is.
const APPLE_STUBS: &str = "scripts/native/apple-stubs";
/// The build container's paths: the checkout, and the Cargo target directory
/// (not `/output`, which clang-cl reads as an output flag).
const CONTAINER_CHECKOUT: &str = "/work";
const CONTAINER_ARTIFACTS: &str = "/build";
/// The release profile of a Linux executable's build: unstripped and with
/// its line tables in the executable, since stripping leaves a packed debug
/// file unusable there; [`split`] moves them into a debug file instead.
const LINUX_PROFILE: [(&str, &str); 2] = [
    ("CARGO_PROFILE_RELEASE_STRIP", "false"),
    ("CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO", "off"),
];
/// The release profile of the server's programs, which build apart from the
/// device programs.
const SERVER_PROFILE: [(&str, &str); 1] = [("CARGO_PROFILE_RELEASE_LTO", "false")];

#[derive(clap::Args)]
pub struct Options {
    /// An executable to build; repeat for several [default: the runner and
    /// the command programs].
    #[arg(long = "package", value_name = "CRATE")]
    pub(crate) packages: Vec<Executable>,
    /// A target to build for; repeat for several [default: every target of
    /// each executable].
    #[arg(long = "target", value_name = "TRIPLE", value_parser = super::target)]
    pub(crate) targets: Vec<&'static str>,
    /// The Cargo target directory the builds write [default:
    /// .cache/native-target in the repository].
    #[arg(long, value_name = "DIRECTORY")]
    pub(crate) artifacts: Option<PathBuf>,
    /// The Apple SDK a Mac builds the Apple targets against [default: the
    /// one xcrun --show-sdk-path names].
    #[arg(long, env = "SDKROOT", value_name = "DIRECTORY")]
    pub(crate) sdk: Option<PathBuf>,
    /// Builds inside this image of scripts/native/Dockerfile, for a machine
    /// without the cross tools.
    #[arg(long, value_name = "IMAGE")]
    pub(crate) container: Option<String>,
}

pub fn run(options: Options) -> Result<(), Error> {
    let repository = crate::repository();
    let named = if options.packages.is_empty() {
        Executable::DEFAULT.to_vec()
    } else {
        options.packages
    };
    let mut executables: Vec<Executable> = Vec::new();
    for executable in named {
        if !executables.contains(&executable) {
            executables.push(executable);
        }
    }
    let targets = super::targets(&executables, &options.targets)?;
    // The container is a Linux machine, whatever this one is.
    let host = match &options.container {
        Some(_) => Platform::Linux,
        None => Platform::HOST,
    };
    let sdk = if host == Platform::Mac && targets.iter().any(|target| apple(target)) {
        Some(apple_sdk(options.sdk.as_deref(), xcrun_sdk)?)
    } else {
        None
    };
    if host == Platform::Windows && targets.iter().any(|target| windows(target)) {
        check_msvc(|name| std::env::var(name).ok())?;
    }
    let artifacts = super::artifacts(options.artifacts.as_deref())?;
    std::fs::create_dir_all(&artifacts)?;
    let build = Build {
        repository: &repository,
        artifacts: &artifacts,
        sdk: sdk.as_deref(),
        host,
    };
    for target in targets {
        println!("Native build: {target}");
        // Cargo unifies the features of the packages one build selects, so
        // the device programs, which turn on shared-cli's `device-allocator`,
        // build apart from the server's, which must not get it. One build also
        // has one Rust target, so those that link glibc build apart from those
        // that link musl.
        let mut groups: Vec<(bool, &'static str, Vec<Executable>)> = Vec::new();
        for &executable in executables.iter().filter(|executable| executable.targets().contains(&target)) {
            let on_device = executable.runs_on_device();
            let cargo_target = executable.cargo_target(target);
            match groups.iter_mut().find(|group| (group.0, group.1) == (on_device, cargo_target)) {
                Some((_, _, group)) => group.push(executable),
                None => groups.push((on_device, cargo_target, vec![executable])),
            }
        }
        for (_, cargo_target, built) in groups {
            let mut command = match &options.container {
                Some(image) => build.in_container(image, cargo_target, &built)?,
                None => build.here(cargo_target, &built)?,
            };
            let status = command.status()?;
            if !status.success() {
                return Err(Error::Build { target, status });
            }
            for executable in &built {
                let executable = super::built(&artifacts, *executable, target);
                if linux(target) {
                    split(&executable)?;
                } else if apple(target) {
                    check_apple(&executable)?;
                }
            }
        }
    }
    println!("Native artifacts: {}", artifacts.display());
    Ok(())
}

/// Moves the line tables and symbols of the Linux executable at `executable`
/// into `<executable>.debug` beside it, which the executable then names, so
/// that a crash's addresses can be read without shipping them.
///
/// Cargo copies the unstripped executable there again at each build, so the
/// split starts from it every time. The stripped one replaces it by a rename,
/// which leaves Cargo's own copy, the file it links there, unstripped.
fn split(executable: &Path) -> Result<(), Error> {
    let tool = llvm_tool("llvm-objcopy")?;
    let suffixed = |suffix: &str| {
        let mut path = executable.as_os_str().to_owned();
        path.push(suffix);
        PathBuf::from(path)
    };
    let debug = suffixed(".debug");
    let stripped = suffixed(".stripped");
    let mut link = OsString::from("--add-gnu-debuglink=");
    link.push(&debug);
    let steps: [&[&std::ffi::OsStr]; 2] = [
        &["--only-keep-debug".as_ref(), executable.as_ref(), debug.as_ref()],
        // All symbols, not only the debug sections: the symbol table and its
        // names, which the debug file keeps, made the x86_64 runner 54.6 MB
        // rather than 35.5 MB (12.3 MB rather than 10.5 MB compressed).
        &["--strip-all".as_ref(), &link, executable.as_ref(), stripped.as_ref()],
    ];
    for arguments in steps {
        let status = Command::new(&tool)
            .args(arguments)
            .status()
            .map_err(|source| Error::LlvmTool {
                tool: tool.clone(),
                source,
            })?;
        if !status.success() {
            return Err(Error::Split {
                path: executable.to_owned(),
                status,
            });
        }
    }
    std::fs::rename(&stripped, executable)?;
    Ok(())
}

/// Checks the Mac executable at `executable` for what macOS refuses or a user
/// would miss, though it linked: a library it names twice, which macOS 27 does
/// not start, and an oldest macOS other than [`MACOS_MINIMUM`].
fn check_apple(executable: &Path) -> Result<(), Error> {
    let tool = llvm_tool("llvm-objdump")?;
    let output = Command::new(&tool)
        .args(["--macho", "--private-headers"])
        .arg(executable)
        .output()
        .map_err(|source| Error::LlvmTool {
            tool: tool.clone(),
            source,
        })?;
    let refused = |reason: String| Error::Apple {
        path: executable.to_owned(),
        reason,
    };
    if !output.status.success() {
        return Err(refused(format!("llvm-objdump could not read it: {}", output.status)));
    }
    // One field a line, each load command's after its `cmd`.
    let headers = String::from_utf8_lossy(&output.stdout);
    let mut command = "";
    let mut libraries = Vec::new();
    let mut minimum = None;
    for line in headers.lines() {
        match line.trim().split_once(' ') {
            Some(("cmd", name)) => command = name,
            Some(("name", library)) if command.ends_with("_DYLIB") => {
                if libraries.contains(&library) {
                    return Err(refused(format!("it names {library} twice")));
                }
                libraries.push(library);
            }
            Some(("minos", version)) => minimum = Some(version),
            _ => {}
        }
    }
    if minimum != Some(MACOS_MINIMUM) {
        return Err(refused(format!(
            "its oldest macOS is {}, not {MACOS_MINIMUM}",
            minimum.unwrap_or("not named")
        )));
    }
    Ok(())
}

/// The pinned toolchain's LLVM tool `name`, from its `llvm-tools` component
/// (`rust-toolchain.toml`), beside the host's target libraries, so every
/// machine uses the same one whatever its own toolchains are.
fn llvm_tool(name: &str) -> Result<PathBuf, Error> {
    let tool = PathBuf::from(name);
    let output = Command::new("rustc")
        .args(["--print", "target-libdir"])
        .output()
        .map_err(|source| Error::LlvmTool {
            tool: tool.clone(),
            source,
        })?;
    let libdir = String::from_utf8_lossy(&output.stdout);
    Ok(Path::new(libdir.trim()).with_file_name("bin").join(tool))
}

/// The Apple SDK at `named` (`--sdk` or `SDKROOT`), or else the one
/// `found` names, as Apple's own tools find it; checked against the pin
/// either way.
fn apple_sdk(
    named: Option<&Path>,
    found: impl FnOnce() -> Option<PathBuf>,
) -> Result<PathBuf, Error> {
    /// What the check reads of the SDK's settings.
    #[derive(Deserialize)]
    struct Settings {
        #[serde(rename = "Version")]
        version: String,
    }
    let sdk = match named {
        Some(named) => named.to_path_buf(),
        None => found().ok_or(Error::NoSdk)?,
    };
    let sdk = std::path::absolute(sdk)?;
    let path = sdk.join("SDKSettings.json");
    let unreadable = |reason: String| Error::SdkSettings {
        path: path.clone(),
        reason,
    };
    let bytes = std::fs::read(&path).map_err(|error| unreadable(error.to_string()))?;
    let settings: Settings =
        serde_json::from_slice(&bytes).map_err(|error| unreadable(error.to_string()))?;
    if settings.version != APPLE_SDK_VERSION {
        return Err(Error::SdkVersion {
            path: sdk,
            found: settings.version,
        });
    }
    Ok(sdk)
}

/// The SDK `xcrun --show-sdk-path` names, or none when it cannot name one. Its
/// failure is not an error of its own: the build then stops with
/// [`Error::NoSdk`], which says how to name the SDK.
fn xcrun_sdk() -> Option<PathBuf> {
    let output = Command::new("xcrun")
        .arg("--show-sdk-path")
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let path = String::from_utf8(output.stdout).ok()?;
    let path = path.trim_end();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// Checks that the Visual Studio environment a Windows build runs in,
/// whose variables `variable` reads, selects the pinned MSVC toolset and
/// Windows SDK.
fn check_msvc(variable: impl Fn(&str) -> Option<String>) -> Result<(), Error> {
    let toolset = variable("VCToolsVersion").ok_or(Error::NoMsvc)?;
    let sdk = variable("WindowsSDKVersion").ok_or(Error::NoMsvc)?;
    if !toolset.starts_with(MSVC_TOOLSET) || !sdk.starts_with(WINDOWS_SDK_VERSION) {
        return Err(Error::MsvcVersion {
            toolset,
            sdk,
            pinned: format!("{MSVC_TOOLSET}x and {WINDOWS_SDK_VERSION}"),
        });
    }
    Ok(())
}

/// The platform a build runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Platform {
    Mac,
    Linux,
    Windows,
}

impl Platform {
    /// This machine's platform.
    const HOST: Self = if cfg!(target_os = "macos") {
        Self::Mac
    } else if cfg!(windows) {
        Self::Windows
    } else {
        Self::Linux
    };
}

/// What compiles and links a target's build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tool {
    /// Cargo with the platform's own toolchain: Apple's on a Mac, MSVC on
    /// Windows.
    Cargo,
    /// cargo-zigbuild: the Linux targets everywhere, since Zig carries the
    /// musl that `aws-lc-sys` builds against and every glibc's symbols, and
    /// the Apple targets from another platform.
    Zig,
    /// cargo-xwin: the Windows targets from another platform.
    Xwin,
}

impl Tool {
    /// The tool that builds `target` on `host`.
    fn of(host: Platform, target: &str) -> Self {
        match (host, apple(target), windows(target)) {
            (Platform::Mac, true, _) | (Platform::Windows, _, true) => Self::Cargo,
            (_, _, true) => Self::Xwin,
            _ => Self::Zig,
        }
    }
}

/// What every target's build shares.
struct Build<'a> {
    repository: &'a Path,
    artifacts: &'a Path,
    sdk: Option<&'a Path>,
    host: Platform,
}

impl Build<'_> {
    /// Cargo's arguments for `target`'s release build of `executables`.
    fn arguments(&self, target: &str, executables: &[Executable]) -> Vec<OsString> {
        let mut arguments: Vec<OsString> = match Tool::of(self.host, target) {
            Tool::Cargo => vec!["build".into()],
            Tool::Zig => vec!["zigbuild".into()],
            Tool::Xwin => vec!["xwin".into(), "build".into()],
        };
        for argument in ["--release", "--locked", "--target"] {
            arguments.push(argument.into());
        }
        // cargo-zigbuild takes the glibc to link against after the target.
        arguments.push(if target.ends_with("linux-gnu") {
            format!("{target}.{GLIBC_MINIMUM}").into()
        } else {
            target.into()
        });
        for executable in executables {
            arguments.push("-p".into());
            arguments.push(executable.name().into());
        }
        arguments
    }

    /// The settings of the pinned inputs, the same here and in the
    /// container.
    fn pins(&self, target: &str, executables: &[Executable]) -> Vec<(&'static str, &'static str)> {
        let mut pins = vec![
            ("XWIN_SDK_VERSION", WINDOWS_SDK_VERSION),
            ("XWIN_CRT_VERSION", WINDOWS_CRT_VERSION),
            ("MACOSX_DEPLOYMENT_TARGET", MACOS_MINIMUM),
        ];
        // jush-mobile carries the Android helper on every target and the iOS
        // one on Apple silicon, and a release never ships without them
        // (`crates/plugin-mobile/command/build.rs`): a fetch that fails fails
        // the build.
        if executables.contains(&Executable::Mobile) {
            pins.push(("JUSH_MOBILE_ANDROID_HELPER", "required"));
            pins.push(("JUSH_MOBILE_IOS_HELPER", "required"));
        }
        if windows(target) {
            match Tool::of(self.host, target) {
                // aws-lc-sys, rustls's provider, compiles C with
                // cargo-xwin's clang: keep its MSVC driver dialect, with its
                // SDK include flags, and optimization.
                Tool::Xwin => pins.push(("CFLAGS", "--driver-mode=cl /O2")),
                // On Windows arm64 the crate requires clang-cl, which the
                // Visual Studio installation carries.
                Tool::Cargo if target.starts_with("aarch64") => {
                    pins.push(("CC_aarch64_pc_windows_msvc", "clang-cl"));
                    pins.push(("CXX_aarch64_pc_windows_msvc", "clang-cl"));
                }
                Tool::Cargo | Tool::Zig => {}
            }
            // Its x86-64 assembly needs NASM, which neither the cross tools
            // nor Visual Studio carry; the crate's prebuilt NASM objects
            // take its place.
            pins.push(("AWS_LC_SYS_PREBUILT_NASM", "1"));
        }
        pins
    }

    /// A path for a cross tool. A Windows host must still pass Linux paths
    /// to the container, so don't join them with the host's separator.
    fn tool_path(root: &Path, relative: &str) -> OsString {
        let mut path = root.as_os_str().to_owned();
        path.push("/");
        path.push(relative);
        path
    }

    /// Cargo tracks the value of CC, not the contents of the file it names.
    /// A change to the script must recompile libwebp even in a warm build.
    fn webp_compiler(&self, artifacts: &Path) -> Result<OsString, Error> {
        let script = std::fs::read(self.repository.join("scripts/native/webp-clang-cl"))?;
        let name = format!("webp-{:x}-clang-cl", Sha256::digest(&script));
        let publication = Publication {
            mode: Mode::Replace,
            permissions: Permissions::Executable,
            durable: false,
        };
        publish_bytes_blocking(&self.artifacts.join(&name), &script, publication)?;
        Ok(Self::tool_path(artifacts, &name))
    }

    /// The linker flags of `target`'s build in `checkout`: Windows links its C
    /// runtime statically, and Zig finds macOS's system libraries in the stubs,
    /// as Apple's linker does in `SDKROOT`.
    fn rustflags(&self, target: &str, checkout: &Path) -> Option<OsString> {
        if windows(target) {
            return Some("-C target-feature=+crt-static".into());
        }
        if !apple(target) || Tool::of(self.host, target) != Tool::Zig {
            return None;
        }
        let stubs = checkout.join(APPLE_STUBS);
        let mut flags = OsString::from("-L framework=");
        flags.push(stubs.join("frameworks"));
        flags.push(" -L native=");
        flags.push(stubs.join("lib"));
        Some(flags)
    }

    /// The settings of `target`'s build of `executables` that change Cargo's
    /// release profile: [`LINUX_PROFILE`] for Linux executables, and
    /// [`SERVER_PROFILE`] for the server's.
    fn profile(
        target: &str,
        executables: &[Executable],
    ) -> impl Iterator<Item = (&'static str, &'static str)> {
        let server = !executables.iter().any(|executable| executable.runs_on_device());
        let linux = linux(target).then_some(LINUX_PROFILE);
        let server = server.then_some(SERVER_PROFILE);
        linux.into_iter().flatten().chain(server.into_iter().flatten())
    }

    fn environment(
        &self,
        target: &str,
        executables: &[Executable],
        checkout: &Path,
        artifacts: &Path,
    ) -> Result<Vec<(&'static str, OsString)>, Error> {
        let mut environment: Vec<(&str, OsString)> = self
            .pins(target, executables)
            .into_iter()
            .chain(Self::profile(target, executables))
            .map(|(name, value)| (name, value.into()))
            .collect();
        environment.push(("CARGO_TARGET_DIR", artifacts.into()));
        let cache = format!(".cache/native-xwin-{CARGO_XWIN_VERSION}-{WINDOWS_CRT_VERSION}-{WINDOWS_SDK_VERSION}");
        environment.push(("XWIN_CACHE_DIR", Self::tool_path(checkout, &cache)));
        if target == "x86_64-pc-windows-msvc"
            && Tool::of(self.host, target) == Tool::Xwin
            && executables.contains(&Executable::Runner)
        {
            // cc-rs prefers the literal triple to cargo-xwin's underscored
            // CC variable. Keep the SDK and all other flags from cargo-xwin.
            environment.push(("CC_x86_64-pc-windows-msvc", self.webp_compiler(artifacts)?));
        }
        Ok(environment)
    }

    /// The build with this machine's cross tools.
    fn here(&self, target: &str, executables: &[Executable]) -> Result<Command, Error> {
        // `cargo run` names the toolchain's cargo; `bun xtask` takes the one
        // on PATH.
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let mut command = Command::new(cargo);
        command
            .args(self.arguments(target, executables))
            .current_dir(self.repository)
            .envs(self.environment(target, executables, self.repository, self.artifacts)?);
        match self.rustflags(target, self.repository) {
            Some(flags) => command.env("RUSTFLAGS", flags),
            None => command.env_remove("RUSTFLAGS"),
        };
        match self.sdk.filter(|_| apple(target)) {
            Some(sdk) => command.env("SDKROOT", sdk),
            None => command.env_remove("SDKROOT"),
        };
        Ok(command)
    }

    /// The same build inside `image`, with the checkout, the target
    /// directory and Cargo's download caches mounted.
    fn in_container(
        &self,
        image: &str,
        target: &str,
        executables: &[Executable],
    ) -> Result<Command, Error> {
        let cache = self.repository.join(".cache");
        let registry = cache.join("native-registry");
        let git = cache.join("native-git");
        std::fs::create_dir_all(&registry)?;
        std::fs::create_dir_all(&git)?;
        let checkout = Path::new(CONTAINER_CHECKOUT);
        let mut environment = self.environment(target, executables, checkout, Path::new(CONTAINER_ARTIFACTS))?;
        environment.push(("CARGO_BUILD_JOBS", "4".into()));
        environment.push((
            "ZIG_GLOBAL_CACHE_DIR",
            Self::tool_path(checkout, ".cache/native-zig"),
        ));
        if let Some(flags) = self.rustflags(target, checkout) {
            environment.push(("RUSTFLAGS", flags));
        }
        let mount = |source: &Path, destination: &str| {
            let mut volume = source.as_os_str().to_owned();
            volume.push(":");
            volume.push(destination);
            volume
        };
        let mut command = Command::new("docker");
        command
            .args(["run", "--rm", "-v"])
            .arg(mount(self.repository, CONTAINER_CHECKOUT))
            .arg("-v")
            .arg(mount(self.artifacts, CONTAINER_ARTIFACTS))
            .arg("-v")
            .arg(mount(&registry, "/usr/local/cargo/registry"))
            .arg("-v")
            .arg(mount(&git, "/usr/local/cargo/git"));
        for (name, value) in environment {
            let mut setting = OsString::from(name);
            setting.push("=");
            setting.push(value);
            command.arg("-e").arg(setting);
        }
        command
            .arg(image)
            .arg("cargo")
            .args(self.arguments(target, executables));
        Ok(command)
    }
}
