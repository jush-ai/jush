//! The sing-box release a machine behind a proxy reaches the network with
//! (`network::egress`): the version `runtime/sing-box.json` pins, fetched on
//! first need into `<sing-box>/<version>/sing-box` and checked against the
//! pinned SHA-512. Only the program is unpacked from upstream's archive.
//!
//! A pin without a digest for the server's architecture fetches nothing: the
//! release isn't downloaded until a digest is pinned. A program an operator
//! put at the version's path is used as it is.

use std::{
    io,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
};

use serde::Deserialize;
use sha2::{Digest as _, Sha512};
use tokio_util::sync::CancellationToken;

use crate::{
    blocking::{self, OffLoop},
    storage::durable::{remove_tree, sync},
};

/// The directory of a server's sing-box versions, one directory each.
pub const SING_BOX_PATH: &str = "/opt/jush/sing-box";

/// Upstream's archive is about 30 MB; a download is written to the disk,
/// which a wrong or hostile source would otherwise fill.
const LARGEST: u64 = 256 << 20;

/// What a download's stage in the sing-box directory is named after, before
/// a UUID of its own.
const STAGE: &str = ".staging-";

/// The sing-box release the manager is built with (`runtime/sing-box.json`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SingBoxRelease {
    /// Upstream's version, such as `1.14.9`.
    pub version: String,
    pub amd64_archive_sha512: String,
    pub arm64_archive_sha512: String,
}

impl SingBoxRelease {
    const MANIFEST: &str = include_str!("../runtime/sing-box.json");

    pub fn pinned() -> Self {
        serde_json::from_str(Self::MANIFEST).expect("the pinned sing-box release is valid")
    }

    /// The server's architecture as upstream names its archives.
    fn architecture() -> &'static str {
        if cfg!(target_arch = "aarch64") { "arm64" } else { "amd64" }
    }

    /// Upstream's archive for this architecture.
    pub fn archive_url(&self) -> String {
        format!(
            "https://github.com/SagerNet/sing-box/releases/download/v{0}/sing-box-{0}-linux-{1}.tar.gz",
            self.version,
            Self::architecture()
        )
    }

    /// The program's path in the archive.
    fn member(&self) -> String {
        format!("sing-box-{}-linux-{}/sing-box", self.version, Self::architecture())
    }

    /// The SHA-512 of `archive_url`'s archive, in lowercase hex; empty when
    /// none is pinned.
    pub fn archive_sha512(&self) -> &str {
        if cfg!(target_arch = "aarch64") {
            &self.arm64_archive_sha512
        } else {
            &self.amd64_archive_sha512
        }
    }

    /// The directory of this version on a server.
    pub fn directory(&self) -> PathBuf {
        Path::new(SING_BOX_PATH).join(&self.version)
    }

    /// The program on a server.
    pub fn program(&self) -> PathBuf {
        self.directory().join("sing-box")
    }
}

/// Fetches the version this manager pins, unless it is there, and returns
/// its program. A pin without a digest is refused before anything is
/// downloaded.
pub async fn fetch(cancel: &CancellationToken) -> io::Result<PathBuf> {
    let pinned = SingBoxRelease::pinned();
    let program = pinned.program();
    let directory = Path::new(SING_BOX_PATH).to_owned();
    let destination = pinned.directory();
    let stage = directory.join(format!("{STAGE}{}", uuid::Uuid::new_v4()));
    let present = blocking::run({
        let program = program.clone();
        move |_: &OffLoop| program.try_exists()
    })
    .await?;
    if present {
        return Ok(program);
    }
    if pinned.archive_sha512().is_empty() {
        return Err(io::Error::other(format!(
            "sing-box {} isn't downloaded: this release of Jush pins no digest of it for {}, so it can't check a download",
            pinned.version,
            SingBoxRelease::architecture()
        )));
    }
    blocking::run({
        let (stage, directory) = (stage.clone(), directory.clone());
        move |_: &OffLoop| -> io::Result<()> {
            fs_err::create_dir_all(&directory)?;
            // A killed run leaves its stage behind; the next download
            // removes it.
            for entry in fs_err::read_dir(&directory)? {
                let entry = entry?;
                if entry.file_name().to_string_lossy().starts_with(STAGE) {
                    fs_err::remove_dir_all(entry.path())?;
                }
            }
            fs_err::create_dir(&stage)
        }
    })
    .await?;
    let fetched = fetch_into(&pinned, &stage, &destination, cancel).await;
    blocking::run(move |off| -> io::Result<()> {
        let removed = remove_tree(off, &stage);
        fetched?;
        removed?;
        sync(off, &directory)
    })
    .await?;
    Ok(program)
}

async fn fetch_into(pinned: &SingBoxRelease, stage: &Path, destination: &Path, cancel: &CancellationToken) -> io::Result<()> {
    let archive = stage.join("sing-box.tar.gz");
    let url = pinned.archive_url();
    let client = jush_shared_artifacts::download_client().map_err(io::Error::other)?;
    let request = jush_shared_artifacts::Download {
        limit: LARGEST,
        redirects: 10,
        ..jush_shared_artifacts::Download::new(&url)
    };
    jush_shared_artifacts::download(&client, request, &archive, cancel, |_, _| {})
        .await
        .and_then(|received| received.plain())
        .map_err(|error| io::Error::other(format!("{url}: {error}")))?;
    let root = stage.join("root");
    let (expected, version, member) = (pinned.archive_sha512().to_owned(), pinned.version.clone(), pinned.member());
    let destination = destination.to_owned();
    blocking::run(move |_| {
        let found = sha512(&archive)?;
        if found != expected {
            return Err(io::Error::other(format!("{url} does not match the pinned SHA-512 of sing-box {version}")));
        }
        unpack(&archive, &member, &root)?;
        match fs_err::rename(&root, &destination) {
            Ok(()) => Ok(()),
            // Another run fetched the same version first.
            Err(_) if destination.exists() => Ok(()),
            Err(error) => Err(error),
        }
    })
    .await
}

/// The SHA-512 of the file at `path`, in lowercase hex.
fn sha512(path: &Path) -> io::Result<String> {
    let mut hasher = Sha512::new();
    io::copy(&mut fs_err::File::open(path)?, &mut hasher)?;
    Ok(format!("{:x}", hasher.finalize()))
}

/// Unpacks the program at `member` of the archive into the new directory
/// `into`; the archive's other files stay out.
fn unpack(archive: &Path, member: &str, into: &Path) -> io::Result<()> {
    let decoder = flate2::read::GzDecoder::new(io::BufReader::new(fs_err::File::open(archive)?));
    let mut entries = tar::Archive::new(decoder);
    for entry in entries.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        if path.to_string_lossy().trim_start_matches("./") != member {
            continue;
        }
        if !entry.header().entry_type().is_file() {
            return Err(io::Error::other(format!("{member} in the sing-box archive is no file")));
        }
        fs_err::create_dir_all(into)?;
        let target = into.join("sing-box");
        entry.unpack(&target)?;
        fs_err::set_permissions(&target, std::fs::Permissions::from_mode(0o755))?;
        // Whole before the version's directory is renamed into place.
        fs_err::File::open(&target)?.sync_all()?;
        return Ok(());
    }
    Err(io::Error::other(format!("the sing-box archive holds no {member}")))
}
