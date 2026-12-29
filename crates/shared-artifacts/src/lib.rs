//! Verified bytes.
//!
//! The crate holds:
//!
//! - downloads over HTTPS (plain HTTP too for a caller whose digest came over a
//!   connection it trusts) with a declared size and hash, and measured ones
//!   for a release being prepared;
//! - digests, and durable atomic publication;
//! - release publication, and Jush's releases on GitHub;
//! - the install lock between processes, install receipts and archive
//!   installation;
//! - the content coding a command executable is served in.
//!
//! Callers name the location, size and digest they expect; nothing here chooses
//! what to install.
//!
//! Every download-and-verify path and every atomic publication of a file,
//! durable or not, goes through this crate: the runner's artifact cache, the
//! Claude Code installer, the machine manager's image store, the edit
//! recorder's snapshots and journal in `command-sdk`, and `xtask`'s release
//! packaging.
//!
//! The crate also owns the build version ([`build_version`]), which the server's
//! programs and every package report.

mod archive;
mod coding;
mod digest;
mod download;
mod lock;
mod publish;
pub mod receipt;
mod release;
pub mod releases;

pub use archive::{
    Archive, ArchiveInstall, Unpacking, holds, install_archive, installed, recorded,
};
pub use coding::{
    CONTENT_CODING, Effort, check_encoded_blocking, encoded_bound, decode_blocking, decode_file, decode_stream,
    encode_blocking,
};
pub use digest::{Digest, Hash, Verifier, digest};
pub use download::{
    Download, Fetch, Headers, NO_HEADERS, Patience, Received, Unsent, client, copy, discard, download,
    download_bytes,
    download_client, download_client_allowing_http, download_client_through,
};
pub use lock::InstallLock;
pub use publish::{
    Mode, Permissions, Publication, Staged, publish, publish_bytes, publish_bytes_blocking,
    publish_directory, sync_directory,
};
pub use release::{ReleaseFile, ReleaseRecord, publish_release};
/// The version the program's `main` gave with [`stamp!`].
static STAMPED: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

/// The build version, which the server's programs report and a server release is
/// named by: the one the program is stamped with, else, as in a developer's
/// build, the committed workspace version.
///
/// It is no constant, which would compile every crate that depends on this one
/// again at each build: only the programs themselves hold it.
pub fn build_version() -> &'static str {
    STAMPED.get().copied().unwrap_or(env!("CARGO_PKG_VERSION"))
}

/// Makes `version` this process's build version; the first call holds.
pub fn set_build_version(version: &'static str) {
    let _ = STAMPED.set(version);
}

/// Stamps the program with the build version `JUSH_BUILD_VERSION` held as the
/// program's own crate compiled, if it was set, as the build workflow does. Each
/// program of the server calls it first in `main`.
///
/// The runner and the command programs have no version: they are known by their
/// content, so one that did not change is the same file in the next release, and
/// no device replaces it.
#[macro_export]
macro_rules! stamp {
    () => {
        if let Some(version) = option_env!("JUSH_BUILD_VERSION") {
            $crate::set_build_version(version);
        }
    };
}

/// The HTTP client the downloads take, so a caller names it without a
/// dependency of its own; `client` makes the one every download uses.
pub use reqwest::Client;

/// Why verified bytes could not be had.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The IO error is the source, so a caller that waits out a lack of open
    /// files finds it.
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// The request failed; the message leaves out the URL, which may carry
    /// a signature.
    #[error("{0}")]
    Download(String),
    /// The server answered with a status other than success.
    #[error("the server answered {status}")]
    Rejected { status: u16 },
    #[error("the artifact has more than its declared {declared} bytes")]
    TooLarge { declared: u64 },
    #[error("the artifact has {actual} bytes, not the declared {declared}")]
    Size { declared: u64, actual: u64 },
    #[error("the artifact does not match its declared hash")]
    Digest,
    /// The server sent the bytes in a content coding the download does not
    /// decode: only [`CONTENT_CODING`] and none are.
    #[error("the artifact arrived in the content coding {0}, which downloads do not decode")]
    Coding(String),
    /// Bytes kept in their coding are not compressed with zstd, as when a
    /// proxy decoded them on the way.
    #[error(
        "the download is not compressed with zstd: a proxy between this device and its backend may have decompressed it"
    )]
    Uncompressed,
    /// The archive is not what its installation needs, such as one that
    /// does not extract or lacks its executable.
    #[error("the archive {0}")]
    Archive(String),
    /// An installation in place is not the one its receipt and archive name.
    #[error("the installation at {} {reason}", .directory.display())]
    Installation {
        directory: std::path::PathBuf,
        reason: String,
    },
    /// A release already at its directory differs from the one being
    /// published: a published release is immutable.
    #[error("{} is already published with other contents", .0.display())]
    Conflict(std::path::PathBuf),
    #[error("cancelled")]
    Cancelled,
}
