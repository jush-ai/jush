//! Prepares the helpers `jush-mobile` carries: the iOS one on Apple silicon
//! (`crates/plugin-mobile/command/src/ios/mod.rs`), and the Android one on
//! every target.
//!
//! # The iOS helper
//!
//! `jush-ios-sim` needs a Mac with Xcode to build, which no build of Jush waits
//! for: `jush-ai/jush-ios-sim` builds and releases it, and this build fetches a
//! release, pinned by its SHA-256. The release is a tar archive compressed with
//! zstd, which the program carries as it is, holding the helper, the stub
//! frameworks it loads from beside itself, idb's guest bridge and the licenses.
//! A release's third-party notices carry idb's too (`LICENSE-idb`).
//!
//! idb's libraries are built for macOS on arm64 only, so only an
//! `aarch64-apple-darwin` build carries the helper.
//!
//! The program and the helper it carries speak a protocol of their own
//! (`src/ios/helper.rs`), which changes on both sides together.
//! `JUSH_MOBILE_IOS_HELPER_ARCHIVE` names an archive built on this machine, by
//! its absolute path, to carry instead, to try such a change before the helper
//! is released.
//!
//! # The Android helper
//!
//! On every target the build also:
//!
//! - compiles the part of the Android Emulator's gRPC interface the Android
//!   driver uses (`android/`), with protox, so no `protoc` is needed;
//! - fetches the Android helper, openatx's `u2.jar` (MIT), pinned by its
//!   SHA-256, which the program carries as it is
//!   (`crates/plugin-mobile/command/src/android/mod.rs`);
//! - fetches scrcpy's server (Apache-2.0) the same way, which shows and
//!   operates a phone's screens
//!   (`crates/plugin-mobile/command/src/android/scrcpy.rs`).
//!
//! # Without a helper
//!
//! A build that cannot fetch a helper carries none and says why, and `jush
//! mobile list` says so. A release build sets `JUSH_MOBILE_IOS_HELPER=required`
//! and `JUSH_MOBILE_ANDROID_HELPER=required`, which make that an error, and an
//! iOS helper other than the pinned one too.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

use sha2::{Digest, Sha256};

/// The one target whose build carries the iOS helper.
const IOS_TARGET: &str = "aarch64-apple-darwin";
/// What a release build sets so a build without the pinned iOS helper fails.
const IOS_REQUIRED: &str = "JUSH_MOBILE_IOS_HELPER";
/// The archive to carry instead of the pinned one.
const IOS_ARCHIVE: &str = "JUSH_MOBILE_IOS_HELPER_ARCHIVE";
/// The iOS helper's release.
const IOS_HELPER: Pinned = Pinned {
    url: "https://github.com/jush-ai/jush-ios-sim/releases/download/2/jush-ios-sim.tar.zst",
    file: "jush-ios-sim-2.tar.zst",
    sha256: "f143353c66b19b114f97d1954204c4ef62f1597902cae5e91a6c99ad972cc227",
};

/// What a release build sets so a build without the Android helper fails.
const ANDROID_REQUIRED: &str = "JUSH_MOBILE_ANDROID_HELPER";
/// openatx's UI automation server, run inside an emulator with
/// `app_process`.
const U2_JAR: Pinned = Pinned {
    url: "https://github.com/openatx/android-uiautomator-server-jar/releases/download/0.4.0/u2.jar",
    file: "u2-0.4.0.jar",
    sha256: "0b74e83c55f443539a9f76f5ce023a51466b764b1100e4097a897053fdfc0eb6",
};

/// scrcpy's server, run on a phone with `app_process`. It takes no client of
/// another version, so `src/android/scrcpy.rs` names this one's.
const SCRCPY_SERVER: Pinned = Pinned {
    url: "https://github.com/Genymobile/scrcpy/releases/download/v5.2/scrcpy-server-v5.2",
    file: "scrcpy-server-v5.2",
    sha256: "24c077cb675b72adfa759e9d46a561585201a999fba172e196de85c71aae7e56",
};

/// A download the build trusts by its SHA-256.
struct Pinned {
    url: &'static str,
    file: &'static str,
    sha256: &'static str,
}

fn main() {
    println!("cargo::rustc-check-cfg=cfg(jush_ios_helper)");
    println!("cargo::rustc-check-cfg=cfg(jush_android_helper)");
    println!("cargo::rustc-check-cfg=cfg(jush_scrcpy_server)");
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=android");
    for variable in [IOS_REQUIRED, IOS_ARCHIVE, ANDROID_REQUIRED] {
        println!("cargo::rerun-if-env-changed={variable}");
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    android(&out);
    if env::var("TARGET").ok().as_deref() == Some(IOS_TARGET) {
        ios(&out);
    }
}

/// The iOS helper.
fn ios(out: &Path) {
    let required = required(IOS_REQUIRED);
    let archive = match env::var_os(IOS_ARCHIVE).map(PathBuf::from) {
        Some(_) if required => panic!("a release carries the pinned iOS helper: unset {IOS_ARCHIVE}"),
        Some(archive) => {
            println!("cargo::rerun-if-changed={}", archive.display());
            archive
        }
        None => match fetch(&target_directory(out).join("ios-helper"), &IOS_HELPER, required) {
            Ok(archive) => archive,
            Err(error) if required => panic!("the iOS helper was not fetched: {error}"),
            Err(error) => {
                println!("cargo::warning=jush-mobile carries no iOS helper: {error}");
                return;
            }
        },
    };
    let bytes = fs::read(&archive).unwrap_or_else(|error| panic!("{}: {error}", archive.display()));
    fs::write(out.join("jush-ios-sim.tar.zst"), &bytes).expect("the iOS helper is copied");
    println!("cargo::rustc-env=JUSH_IOS_SIM_SHA256={}", sha256(&bytes));
    println!("cargo::rustc-cfg=jush_ios_helper");
}

/// Whether `variable` says that a release is built, which goes out only with
/// the helper it names.
fn required(variable: &str) -> bool {
    env::var(variable).is_ok_and(|value| value == "required")
}

/// The emulator's gRPC client and server, the Android helper, and scrcpy's
/// server.
fn android(out: &Path) {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"));
    let proto = manifest.join("android");
    let descriptors = protox::compile([proto.join("emulator_controller.proto")], [&proto])
        .unwrap_or_else(|error| panic!("the emulator's interface does not compile: {error}"));
    tonic_prost_build::configure()
        .build_client(true)
        // Pictures arrive as `Bytes`, which the encoder and the
        // screenshot take without a copy.
        .bytes(".")
        .build_server(false)
        .compile_fds(descriptors)
        .unwrap_or_else(|error| panic!("the emulator's interface was not generated: {error}"));
    let required = required(ANDROID_REQUIRED);
    match fetch(&target_directory(out).join("android-helper"), &U2_JAR, required) {
        Ok(jar) => {
            fs::copy(&jar, out.join("u2.jar")).expect("the Android helper is copied");
            println!("cargo::rustc-env=JUSH_U2_JAR_SHA256={}", U2_JAR.sha256);
            println!("cargo::rustc-cfg=jush_android_helper");
        }
        Err(error) if required => panic!("the Android helper was not fetched: {error}"),
        Err(error) => println!("cargo::warning=jush-mobile carries no Android helper: {error}"),
    }
    match fetch(&target_directory(out).join("android-helper"), &SCRCPY_SERVER, required) {
        Ok(server) => {
            fs::copy(&server, out.join("scrcpy-server")).expect("scrcpy's server is copied");
            println!("cargo::rustc-env=JUSH_SCRCPY_SERVER_SHA256={}", SCRCPY_SERVER.sha256);
            println!("cargo::rustc-cfg=jush_scrcpy_server");
        }
        Err(error) if required => panic!("scrcpy's server was not fetched: {error}"),
        Err(error) => println!("cargo::warning=jush-mobile carries no scrcpy server: {error}"),
    }
}

/// The target directory `out` is in: the one with Cargo's cache tag.
fn target_directory(out: &Path) -> PathBuf {
    out.ancestors()
        .find(|directory| directory.join("CACHEDIR.TAG").exists())
        .unwrap_or(out)
        .to_path_buf()
}

type Failure = Box<dyn std::error::Error>;

/// The pinned download in `cache`, fetched when it is not there or is not
/// the pinned file. A build that can go on without it tries once, so it stays
/// quick without a network, and the next build tries again.
fn fetch(cache: &Path, pinned: &Pinned, required: bool) -> Result<PathBuf, Failure> {
    let path = cache.join(pinned.file);
    if fs::read(&path).is_ok_and(|bytes| sha256(&bytes) == pinned.sha256) {
        return Ok(path);
    }
    if let Err(error) = download(cache, &path, pinned, required) {
        // Cargo runs this script again as long as a file it watches is
        // missing. A file that did arrive is not watched: it is newer than the
        // script's start, so the next build would run the script again.
        println!("cargo::rerun-if-changed={}", path.display());
        return Err(error);
    }
    Ok(path)
}

/// Downloads `pinned` to `path` in `cache` with curl, which macOS, Windows 10
/// and later and every Linux build machine have.
fn download(cache: &Path, path: &Path, pinned: &Pinned, required: bool) -> Result<(), Failure> {
    fs::create_dir_all(cache)?;
    let partial = cache.join(format!("{}.part", pinned.file));
    let curl = if cfg!(target_os = "macos") { "/usr/bin/curl" } else { "curl" };
    let retries: &[&str] = if required { &["--retry", "5", "--retry-all-errors"] } else { &[] };
    run(Command::new(curl)
        .args(["--fail", "--location", "--silent", "--show-error"])
        .args(retries)
        .arg("--output")
        .arg(&partial)
        .arg(pinned.url))?;
    let digest = sha256(&fs::read(&partial)?);
    if digest != pinned.sha256 {
        fs::remove_file(&partial)?;
        return Err(format!("{} has SHA-256 {digest}, not the pinned {}", pinned.url, pinned.sha256).into());
    }
    fs::rename(&partial, path)?;
    Ok(())
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn run(command: &mut Command) -> Result<(), Failure> {
    let status = command.status()?;
    if !status.success() {
        return Err(format!("{command:?} ended with {status}").into());
    }
    Ok(())
}
