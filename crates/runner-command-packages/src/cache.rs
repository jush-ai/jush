//! The verified artifact cache: an artifact is published into the cache only
//! once its size and hash match what the runner was given, and is reused
//! unread from then on.
//!
//! An entry is named by its key, the name of its hash
//! ([`jush_shared_artifacts::Hash::name`]): a SHA-256's hex, or
//! `sha512-<hex>` for an artifact its publisher hashes with SHA-512. It is one
//! of two kinds:
//!
//! - A `file`: one file per digest.
//! - An `archive` (a zip, `.tar.zst` or `.tar.gz`, told apart by its first
//!   bytes): unpacked into a directory per digest, with a receipt.
//!
//! Beside each entry a record names its line and version. A line is the package
//! and the name, the versions of one thing. The records let the cache answer
//! which artifacts of a line it has, and remove a line's older ones once a
//! newer one is installed, except those a running resident holds. A device
//! therefore keeps one Claude Code CLI, one Chrome and one executable of each
//! package, however often each is updated, beside what still runs.
//!
//! An install behaves as follows:
//!
//! - It reports how its download goes to whoever follows it, at each tenth of
//!   the artifact's size and as it unpacks an archive.
//! - Concurrent installs of one digest in this process share one download,
//!   which lives while any of them waits for it.
//! - Runners that share the cache publish one copy of each artifact.
//!
//! # Trust
//!
//! Every download checks the size and hash the runner was given over its
//! authenticated connection, so no URL's scheme or host changes what runs, and
//! no partial or mismatched file is ever executed.
//!
//! Only publication writes the cache, so an entry is verified once, as it is
//! published, and a later use does not read it again: hashing it per resident
//! start would read the whole executable. A damaged entry fails the install
//! rather than being repaired.
//!
//! # The image's copy
//!
//! The image's copy lies outside the runner's private cache. It is checked as a
//! download is, once per runner process, and never relied on:
//!
//! - A copy that does not match is logged and passed over. The backend locates
//!   every artifact it grants, so a damaged image costs a download, not a
//!   command.
//! - The runner does not ask what kind of device it runs on. A directory that
//!   does not exist (every paired device) is silently no copy.
//!
//! # Location and sharing
//!
//! The cache is `artifacts/` in a paired device's installation state. A Cloud's
//! is on its home image, which stops, wakes and resets keep, so a download made
//! once stays until a newer one replaces it.
//!
//! Runners of one user may share a directory:
//!
//! - Publication under a digest, and of an archive under a lock beside it, lets
//!   two installs of one artifact each download it but publish one copy.
//! - Each install removes only what its own residents do not hold. Runners of
//!   different releases that share a cache can therefore remove each other's
//!   older versions, which they then download again.

use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::SystemTime,
};

use jush_command_protocol::{
    ArtifactForm, ArtifactHash, ArtifactProgress, InstalledArtifact, PackageArtifact,
};
use jush_shared_artifacts::{
    Archive, ArchiveInstall, CONTENT_CODING, Digest, Download, Hash, Mode, Permissions,
    Publication, Staged,
};
use serde::{Deserialize, Serialize};
use jush_runner_process::backend::{Backend, BackendHttp};
use jush_runner_protocol::wire::{DeviceArtifact, DeviceDownload};
use tokio::io::AsyncWrite;
use futures_util::future::{BoxFuture, Shared, WeakShared};
use futures_util::{FutureExt, TryFutureExt};
use tokio::sync::{broadcast, watch};
use tokio_util::sync::CancellationToken;

use jush_runner_process::private_files::chmod;

use crate::{
    ArtifactResolver, ArtifactSource, RuntimeError,
    askers::{Askers, Asking},
};

/// What this process found when it checked the image's copy of each digest:
/// the file or the archive's entry, or none when the copy failed its check.
type Checked = HashMap<String, Option<PathBuf>>;

/// How many redirects an artifact's download follows, as GitHub's release
/// downloads need: two servers can redirect to each other without end.
const REDIRECTS: usize = 10;

/// The suffix of an entry's line record, beside the entry.
const LINE: &str = ".line.json";

/// The prefix of a download's staging file, `.download-<key>`, which
/// keeps its bytes for a resume, beside its coding record, the line it is
/// of and its lock (`crates/shared-artifacts/src/download.rs`).
const STAGING: &str = ".download-";

/// The suffix of the record of a staging file's line, beside it.
const STAGING_LINE: &str = ".of.json";

/// A line: its package and name.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Line {
    package: String,
    name: String,
}

/// Where an install reports how its download goes.
pub type Progress<'a> = &'a (dyn Fn(ArtifactProgress) + Send + Sync);

/// An install of one digest that its callers share, from its fetch to its
/// publication.
type Install = BoxFuture<'static, Result<PathBuf, RuntimeError>>;

/// A shared install's progress, which each caller forwards to its own.
type Report = Arc<dyn Fn(ArtifactProgress) + Send + Sync>;

/// How many progress events a caller may fall behind: an attempt reports
/// eleven at most, ten tenths and its unpacking. A broadcast channel holds its
/// backlog in memory, so it has a bound.
const PROGRESS_BACKLOG: usize = 64;

/// An install as its callers share it, whose error each of them reports.
type Sharing = BoxFuture<'static, Result<PathBuf, Arc<RuntimeError>>>;

/// An install in progress. The table holds it weakly, so the last caller
/// that leaves drops it.
struct InFlight {
    install: WeakShared<Sharing>,
    callers: Askers,
    progress: Arc<Mutex<Reported>>,
}

impl InFlight {
    /// Whether the install still runs; one that ended, as one that
    /// failed, is not joined but started again.
    fn running(&self) -> Option<Shared<Sharing>> {
        self.install
            .upgrade()
            .filter(|install| install.peek().is_none())
    }
}

/// How far a shared install got, which a caller that joins reports first,
/// and the channel of what it reports later. One lock orders both, so a
/// joiner misses no event and hears none twice.
struct Reported {
    last: Option<ArtifactProgress>,
    sender: broadcast::Sender<ArtifactProgress>,
}

impl Reported {
    fn lock(progress: &Mutex<Self>) -> MutexGuard<'_, Self> {
        progress.lock().expect("the install's progress is intact")
    }
}

/// One caller's share of an install. Dropping it, as the caller ends or is
/// dropped, takes the caller off the install's waiting callers, and the
/// install off the table once nobody waits for it or it ended.
struct Joined<'a> {
    installs: &'a Mutex<HashMap<String, InFlight>>,
    key: &'a str,
    asking: Option<Asking>,
    install: Option<Shared<Sharing>>,
}

impl Drop for Joined<'_> {
    fn drop(&mut self) {
        // The share goes first, so the table sees whether another remains.
        drop(self.install.take());
        drop(self.asking.take());
        let mut installs = self.installs.lock().expect("the installs in flight are intact");
        if installs
            .get(self.key)
            .is_some_and(|in_flight| in_flight.running().is_none())
        {
            installs.remove(self.key);
        }
    }
}

pub struct ArtifactCache {
    root: PathBuf,
    /// Where the device's image preinstalls command artifacts, each in a
    /// directory named by its key. Nothing is there on a paired device.
    image: Option<PathBuf>,
    checked: Mutex<Checked>,
    http: reqwest::Client,
    /// The backend that hands out the artifacts' URLs, with the client that
    /// reaches it.
    backend: Option<(Backend, BackendHttp)>,
    holds: Holds,
    /// The installs in progress, by digest, which concurrent callers share.
    installs: Mutex<HashMap<String, InFlight>>,
    // A download can serve two releases. Serialize just their record updates:
    // Windows cannot replace an open record and the running release wins.
    recording: tokio::sync::Mutex<()>,
    /// What the cache holds, which the connection reports to the backend.
    contents: watch::Sender<Vec<DeviceArtifact>>,
    /// The digests put here ahead of an update ([`Self::prefetch`]), which
    /// no install of the release running now removes. The runner of their
    /// release starts with none, and its installs remove the older.
    ahead: Mutex<std::collections::HashSet<String>>,
    /// The digests installed for the release running now, which a download
    /// ahead never removes.
    installed: Mutex<std::collections::HashSet<String>>,
    /// What the cache is downloading and how far each download came, which
    /// the connection reports to the backend for the views that wait.
    downloading: watch::Sender<Vec<Downloading>>,
}

/// A download in progress, by the digest it fetches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Downloading {
    pub key: String,
    pub download: DeviceDownload,
}

/// How often a download's progress is published at most: four times a
/// second moves a progress bar smoothly without flooding the connection.
const SHOWN_EVERY: std::time::Duration = std::time::Duration::from_millis(250);

/// A download the cache publishes while it lasts; dropping it ends it.
struct Shown<'a> {
    downloading: &'a watch::Sender<Vec<Downloading>>,
    key: String,
    at: Option<std::time::Instant>,
}

impl<'a> Shown<'a> {
    fn begin(
        downloading: &'a watch::Sender<Vec<Downloading>>,
        line: &Line,
        version: &str,
        artifact: &Digest,
    ) -> Self {
        let shown = Downloading {
            key: artifact.hash.name(),
            download: DeviceDownload {
                package: line.package.clone(),
                name: line.name.clone(),
                version: version.to_owned(),
                received: 0,
                size: artifact.size,
            },
        };
        downloading.send_modify(|downloads| downloads.push(shown));
        Self {
            downloading,
            key: artifact.hash.name(),
            at: None,
        }
    }

    /// `received` bytes arrived, published unless the last was too recent.
    /// Shows `received` of the `size` bytes that travel, which are fewer than
    /// the artifact's own size when they come compressed.
    fn received(&mut self, received: u64, size: u64) {
        let now = std::time::Instant::now();
        if self.at.is_some_and(|at| now < at + SHOWN_EVERY) {
            return;
        }
        self.at = Some(now);
        let size = size.max(1);
        self.downloading.send_modify(|downloads| {
            for shown in downloads.iter_mut().filter(|shown| shown.key == self.key) {
                shown.download.size = size;
                shown.download.received = received.min(size);
            }
        });
    }
}

impl Drop for Shown<'_> {
    fn drop(&mut self) {
        // Two installs of one digest share one download, so one entry goes.
        self.downloading.send_modify(|downloads| {
            if let Some(index) = downloads.iter().position(|shown| shown.key == self.key) {
                downloads.remove(index);
            }
        });
    }
}

/// An artifact to install: its line (its package and name) and version, its
/// bytes' size and hash, and its form.
pub struct Wanted<'a> {
    pub package: &'a str,
    pub name: &'a str,
    pub version: &'a str,
    pub digest: Digest,
    pub form: &'a ArtifactForm,
}

impl Wanted<'_> {
    /// The key of its entry.
    pub fn key(&self) -> String {
        self.digest.hash.name()
    }

    fn line(&self) -> Line {
        Line {
            package: self.package.to_owned(),
            name: self.name.to_owned(),
        }
    }
}

/// What the cache records of an entry, beside it: its line, its version,
/// the path of its file or entry, and when this cache installed it.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LineRecord {
    package: String,
    name: String,
    version: String,
    path: PathBuf,
    installed_at: u64,
}

/// The digests running residents hold, which no line's removal takes.
/// Cloning shares the counts.
#[derive(Clone, Default)]
pub struct Holds(Arc<Mutex<HashMap<String, usize>>>);

/// One hold of a digest, released when dropped.
pub struct Hold {
    holds: Holds,
    key: String,
}

impl Holds {
    /// Holds `key` until the returned hold is dropped.
    pub fn hold(&self, key: &str) -> Hold {
        *self.counts().entry(key.to_owned()).or_default() += 1;
        Hold {
            holds: self.clone(),
            key: key.to_owned(),
        }
    }

    fn held(&self, key: &str) -> bool {
        self.counts().contains_key(key)
    }

    fn counts(&self) -> MutexGuard<'_, HashMap<String, usize>> {
        self.0.lock().expect("the holds are intact")
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut counts = self.holds.counts();
        if let Some(count) = counts.get_mut(&self.key) {
            *count -= 1;
            if *count == 0 {
                counts.remove(&self.key);
            }
        }
    }
}

impl ArtifactCache {
    /// A cache in `root` that takes the artifacts preinstalled in `image`,
    /// when given, before it downloads one.
    pub async fn new(
        root: PathBuf,
        image: Option<PathBuf>,
        backend: Option<Backend>,
    ) -> Result<Self, RuntimeError> {
        let backend = match backend {
            Some(backend) => {
                let http =
                    jush_shared_artifacts::download_client_through(|builder| backend.http(builder))?;
                let http = backend.client(http);
                Some((backend, http))
            }
            None => None,
        };
        tokio::fs::create_dir_all(&root).await?;
        chmod(&root, 0o700).await?;
        let cache = Self {
            root,
            image,
            checked: Mutex::default(),
            http: jush_shared_artifacts::download_client_allowing_http()?,
            backend,
            holds: Holds::default(),
            installs: Mutex::default(),
            recording: tokio::sync::Mutex::default(),
            contents: watch::Sender::new(Vec::new()),
            ahead: Mutex::default(),
            installed: Mutex::default(),
            downloading: watch::Sender::new(Vec::new()),
        };
        cache.publish_contents().await;
        Ok(cache)
    }

    /// What the cache holds now, and each later list: every artifact it
    /// recorded, by package, line and version.
    pub fn contents(&self) -> watch::Receiver<Vec<DeviceArtifact>> {
        self.contents.subscribe()
    }

    /// What the cache is downloading, and each later list.
    pub fn downloading(&self) -> watch::Receiver<Vec<Downloading>> {
        self.downloading.subscribe()
    }

    /// The digests running residents hold.
    pub fn holds(&self) -> &Holds {
        &self.holds
    }

    /// The path of `wanted`'s file or of its archive's entry: the cached one,
    /// else the image's copy that matches it, else one downloaded into the
    /// cache.
    ///
    /// - Once the artifact is there, the cache records it in its line and
    ///   removes the line's other artifacts that no running resident holds.
    /// - A cached entry whose metadata shows damage fails the install.
    /// - A download reports to `progress` at each tenth of the artifact's size,
    ///   and an archive once more as it is unpacked.
    /// - Concurrent installs of one digest share one download, located by the
    ///   resolver of the install that started it.
    pub async fn install(
        self: &Arc<Self>,
        wanted: &Wanted<'_>,
        resolver: Arc<dyn ArtifactResolver>,
        progress: Progress<'_>,
        cancel: &CancellationToken,
    ) -> Result<PathBuf, RuntimeError> {
        let path = self.place(wanted, resolver, progress, cancel).await?;
        self.record(wanted, &path, false).await?;
        self.remove_older(wanted).await;
        self.publish_contents().await;
        Ok(path)
    }

    /// [`Self::install`] ahead of its use: the line's other artifacts stay,
    /// since the runner still runs them until it moves to the release that
    /// `wanted` is of, whose own install removes them.
    pub async fn prefetch(
        self: &Arc<Self>,
        wanted: &Wanted<'_>,
        resolver: Arc<dyn ArtifactResolver>,
        cancel: &CancellationToken,
    ) -> Result<PathBuf, RuntimeError> {
        let path = self.place(wanted, resolver, &|_| {}, cancel).await?;
        self.record(wanted, &path, true).await?;
        self.publish_contents().await;
        Ok(path)
    }

    /// Keeps ahead of an update only the artifacts `release` names, those of
    /// the release downloaded ahead last: what was put here ahead of an
    /// earlier one goes, in every line, unless the running release installed
    /// it or a running resident holds it. One release waits ahead at most.
    pub async fn keep_ahead(&self, release: &std::collections::HashSet<String>) {
        let earlier: Vec<String> = {
            let mut ahead = self.ahead.lock().expect("the digests put here ahead are intact");
            let installed = self.installed.lock().expect("the digests installed are intact");
            let earlier = ahead
                .iter()
                .filter(|key| !release.contains(*key) && !installed.contains(*key))
                .cloned()
                .collect();
            ahead.retain(|key| release.contains(key));
            earlier
        };
        if earlier.is_empty() {
            return;
        }
        let records = match self.records().await {
            Ok(records) => records,
            Err(error) => {
                tracing::warn!(event = "artifact_cache.list_failed", step = "keep_ahead", %error, "the artifact cache could not be listed");
                return;
            }
        };
        for (key, record) in records {
            if earlier.contains(&key) && !self.holds.held(&key) {
                self.remove_entry(&key, &record).await;
            }
        }
        self.publish_contents().await;
    }

    /// Puts `wanted` in the cache, without recording it or removing anything.
    async fn place(
        self: &Arc<Self>,
        wanted: &Wanted<'_>,
        resolver: Arc<dyn ArtifactResolver>,
        progress: Progress<'_>,
        cancel: &CancellationToken,
    ) -> Result<PathBuf, RuntimeError> {
        match wanted.form {
            ArtifactForm::File => self.install_file(wanted, resolver, progress, cancel).await,
            ArtifactForm::Archive { entry } => {
                self.install_archive(wanted, entry, resolver, progress, cancel)
                    .await
            }
        }
    }

    /// Publishes what the cache's records name, when it changed. A cache
    /// that cannot be listed keeps its last list, which the next install
    /// publishes again.
    async fn publish_contents(&self) {
        let records = match self.records().await {
            Ok(records) => records,
            Err(error) => {
                tracing::warn!(event = "artifact_cache.list_failed", step = "publish", %error, "the artifact cache could not be listed");
                return;
            }
        };
        let mut contents: Vec<DeviceArtifact> = records
            .into_iter()
            .map(|(_, record)| DeviceArtifact {
                package: record.package,
                name: record.name,
                version: record.version,
            })
            .collect();
        contents.sort();
        contents.dedup();
        self.contents.send_if_modified(|published| {
            if *published == contents {
                return false;
            }
            *published = contents;
            true
        });
    }

    /// The artifacts of the line `name` of `package` this cache installed,
    /// from a download or the image, the newest install first.
    pub async fn installed(
        &self,
        package: &str,
        name: &str,
    ) -> Result<Vec<InstalledArtifact>, RuntimeError> {
        let mut found: Vec<(u64, InstalledArtifact)> = self
            .records()
            .await?
            .into_iter()
            .filter(|(_, record)| record.package == package && record.name == name)
            .map(|(key, record)| {
                let installed = InstalledArtifact {
                    version: record.version,
                    hash: artifact_hash(Hash::named(&key)),
                    path: record.path.to_string_lossy().into_owned(),
                };
                (record.installed_at, installed)
            })
            .collect();
        found.sort_by(|(left, _), (right, _)| right.cmp(left));
        Ok(found.into_iter().map(|(_, installed)| installed).collect())
    }

    async fn install_file(
        self: &Arc<Self>,
        wanted: &Wanted<'_>,
        resolver: Arc<dyn ArtifactResolver>,
        progress: Progress<'_>,
        cancel: &CancellationToken,
    ) -> Result<PathBuf, RuntimeError> {
        let cache = self.clone();
        let artifact = wanted.digest.clone();
        let line = wanted.line();
        let version = wanted.version.to_owned();
        self.shared(wanted, resolver, progress, cancel, move |report, resolver, cancel| {
            Box::pin(async move {
                let destination = cache.root.join(artifact.hash.name());
                if let Some(cached) = cached(&destination, &artifact).await? {
                    return Ok(cached);
                }
                let expected = artifact.clone();
                attempts(&cancel, || async {
                    if let Some(file) = cache
                        .preinstalled(ImageCopy::File(&expected), &cancel)
                        .await?
                    {
                        return Ok(file);
                    }
                    cache
                        .download(&line, &version, &artifact, &destination, resolver.as_ref(), &*report, &cancel)
                        .await?;
                    Ok(destination.clone())
                })
                .await
            })
        })
        .await
    }

    async fn install_archive(
        self: &Arc<Self>,
        wanted: &Wanted<'_>,
        entry: &str,
        resolver: Arc<dyn ArtifactResolver>,
        progress: Progress<'_>,
        cancel: &CancellationToken,
    ) -> Result<PathBuf, RuntimeError> {
        let cache = self.clone();
        let artifact = wanted.digest.clone();
        let line = wanted.line();
        let version = wanted.version.to_owned();
        let archive = Archive {
            digest: wanted.digest.clone(),
            entry: entry.to_owned(),
        };
        self.shared(wanted, resolver, progress, cancel, move |report, resolver, cancel| {
            Box::pin(async move {
                let directory = cache.root.join(artifact.hash.name());
                if let Some(entry) = jush_shared_artifacts::recorded(&directory, &archive).await? {
                    return Ok(entry);
                }
                attempts(&cancel, || async {
                    if let Some(entry) = cache
                        .preinstalled(ImageCopy::Archive(&archive), &cancel)
                        .await?
                    {
                        return Ok(entry);
                    }
                    let unpacking =
                        match jush_shared_artifacts::install_archive(&cache.root, &archive, &cancel)
                            .await?
                        {
                            // Another runner sharing the cache installed it meanwhile.
                            ArchiveInstall::Installed(entry) => return Ok(entry),
                            ArchiveInstall::Unpack(unpacking) => unpacking,
                        };
                    let mut output = tokio::fs::File::create(unpacking.archive()).await?;
                    cache
                        .fetch(&line, &version, &artifact, &mut output, resolver.as_ref(), &*report, &cancel)
                        .await?;
                    drop(output);
                    (*report)(ArtifactProgress::Unpack);
                    Ok(unpacking.finish(&cancel).await?)
                })
                .await
            })
        })
        .await
    }

    /// Waits for the install of `wanted` in progress, or starts it with
    /// `start` when none is, so concurrent callers share one download per
    /// digest, even when two releases use the same program.
    ///
    /// The install lives while any caller waits for it: one caller's
    /// cancellation only leaves it, and the last one's drops it, which cancels
    /// the token it was started with and so removes what it staged.
    ///
    /// - It locates the artifact by the resolver of a caller still waiting.
    /// - A caller that joins reports where the install already is, then what it
    ///   reports later.
    /// - The caller joins before its first await, so a caller polled once
    ///   shares the install.
    async fn shared(
        self: &Arc<Self>,
        wanted: &Wanted<'_>,
        resolver: Arc<dyn ArtifactResolver>,
        progress: Progress<'_>,
        cancel: &CancellationToken,
        start: impl FnOnce(Report, Arc<dyn ArtifactResolver>, CancellationToken) -> Install,
    ) -> Result<PathBuf, RuntimeError> {
        let key = &wanted.key();
        let (mut joined, mut events, last) = {
            let mut installs = self.installs();
            let running = installs
                .get(key)
                .and_then(|in_flight| Some((in_flight.running()?, in_flight)));
            let (install, callers, reported) = match running {
                Some((install, in_flight)) => {
                    (install, in_flight.callers.clone(), in_flight.progress.clone())
                }
                None => {
                    let (sender, _) = broadcast::channel(PROGRESS_BACKLOG);
                    let reported = Arc::new(Mutex::new(Reported { last: None, sender }));
                    let report: Report = Arc::new({
                        let reported = reported.clone();
                        move |event| {
                            let mut reported = Reported::lock(&reported);
                            reported.last = Some(event);
                            // Nobody follows the install when no caller hears it.
                            let _heard = reported.sender.send(event);
                        }
                    });
                    let callers = Askers::default();
                    let token = CancellationToken::new();
                    let guard = token.clone().drop_guard();
                    let started = start(report, Arc::new(callers.clone()), token);
                    let install = async move {
                        let _cancel_when_dropped = guard;
                        started.await
                    }
                    .map_err(Arc::new)
                    .boxed()
                    .shared();
                    let weak = install
                        .downgrade()
                        .expect("an install that was never polled has not finished");
                    installs.insert(
                        key.to_owned(),
                        InFlight {
                            install: weak,
                            callers: callers.clone(),
                            progress: reported.clone(),
                        },
                    );
                    (install, callers, reported)
                }
            };
            let asking = callers.join(resolver, cancel);
            let (events, last) = {
                let reported = Reported::lock(&reported);
                (reported.sender.subscribe(), reported.last)
            };
            let joined = Joined {
                installs: &self.installs,
                key,
                asking: Some(asking),
                install: Some(install),
            };
            (joined, events, last)
        };
        if let Some(last) = last {
            progress(last);
        }
        let install = joined.install.as_mut().expect("the share is held until the caller ends");
        let result = loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(RuntimeError::Cancelled),
                Ok(event) = events.recv() => progress(event),
                result = &mut *install => break result,
            }
        };
        // What the install reported in the poll that finished it.
        while let Ok(event) = events.try_recv() {
            progress(event);
        }
        result.map_err(|error| Arc::try_unwrap(error).unwrap_or_else(RuntimeError::Shared))
    }

    fn installs(&self) -> MutexGuard<'_, HashMap<String, InFlight>> {
        self.installs.lock().expect("the installs in flight are intact")
    }

    /// What the cache records of the entry `key`, if it does.
    async fn recorded(&self, key: &str) -> Result<Option<LineRecord>, RuntimeError> {
        match tokio::fs::read(self.line_record(key)).await {
            // A record that does not decode is written anew.
            Ok(bytes) => Ok(serde_json::from_slice(&bytes).ok()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Records `wanted`, installed at `path`, in its line. The same artifact
    /// under another version, as of a program a new release did not change,
    /// takes that version and keeps when it was installed.
    async fn record(&self, wanted: &Wanted<'_>, path: &Path, ahead: bool) -> Result<(), RuntimeError> {
        let _writing = self.recording.lock().await;
        let key = wanted.key();
        if ahead && self.installed.lock().expect("the digests installed are intact").contains(&key) {
            return Ok(());
        }
        self.write_record(wanted, path).await?;
        let mut prefetched = self.ahead.lock().expect("the digests put here ahead are intact");
        if ahead {
            prefetched.insert(key);
        } else {
            prefetched.remove(&key);
            self.installed.lock().expect("the digests installed are intact").insert(key);
        }
        Ok(())
    }

    async fn write_record(&self, wanted: &Wanted<'_>, path: &Path) -> Result<(), RuntimeError> {
        let file = self.line_record(&wanted.key());
        let earlier = self.recorded(&wanted.key()).await?;
        if earlier.as_ref().is_some_and(|earlier| earlier.version == wanted.version) {
            return Ok(());
        }
        let installed_at = earlier.map_or_else(
            || {
                SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .map_or(0, |since| {
                        u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
                    })
            },
            |earlier| earlier.installed_at,
        );
        let record = LineRecord {
            package: wanted.package.to_owned(),
            name: wanted.name.to_owned(),
            version: wanted.version.to_owned(),
            path: path.to_owned(),
            installed_at,
        };
        let bytes = serde_json::to_vec(&record).map_err(io::Error::other)?;
        let publication = Publication {
            mode: Mode::Replace,
            permissions: Permissions::Private,
            durable: true,
        };
        jush_shared_artifacts::publish_bytes(&file, &bytes, publication).await?;
        Ok(())
    }

    /// Removes the other artifacts of `wanted`'s line that no running
    /// resident holds, and the staging files of its other versions that no
    /// install of this cache is downloading (`crates/shared-artifacts/src/download.rs`). A removal that fails, as of a file in use on Windows, is
    /// left for a later install; an image's copy is only forgotten.
    async fn remove_older(&self, wanted: &Wanted<'_>) {
        self.remove_older_staging(wanted).await;
        let records = match self.records().await {
            Ok(records) => records,
            Err(error) => {
                tracing::warn!(event = "artifact_cache.list_failed", step = "remove_older", %error, "the artifact cache could not be listed");
                return;
            }
        };
        for (key, record) in records {
            let older = record.package == wanted.package
                && record.name == wanted.name
                && key != wanted.key();
            if !older || self.holds.held(&key) || self.ahead.lock().expect("the digests put here ahead are intact").contains(&key) {
                continue;
            }
            self.remove_entry(&key, &record).await;
        }
    }

    /// Removes every artifact no running resident holds and no update put
    /// here ahead, as the user asked: each is downloaded again when a resident
    /// needs it.
    pub async fn remove_unheld(&self) {
        let records = match self.records().await {
            Ok(records) => records,
            Err(error) => {
                tracing::warn!(event = "artifact_cache.list_failed", step = "remove_unheld", %error, "the artifact cache could not be listed");
                return;
            }
        };
        for (key, record) in records {
            if self.holds.held(&key) || self.ahead.lock().expect("the digests put here ahead are intact").contains(&key) {
                continue;
            }
            self.remove_entry(&key, &record).await;
        }
        self.publish_contents().await;
    }

    /// Removes the artifact `key` and its record from the cache, or says
    /// why it stays.
    async fn remove_entry(&self, key: &str, record: &LineRecord) {
        let entry = self.root.join(key);
        let removed = match tokio::fs::symlink_metadata(&entry).await {
            Ok(metadata) if metadata.is_dir() => tokio::fs::remove_dir_all(&entry).await,
            Ok(_) => tokio::fs::remove_file(&entry).await,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        };
        let removed = match removed {
            Ok(()) => tokio::fs::remove_file(self.line_record(key)).await,
            Err(error) => Err(error),
        };
        if removed.is_ok() {
            self.installed.lock().expect("the digests installed are intact").remove(key);
        }
        if let Err(error) = removed {
            tracing::info!(
                event = "artifact_cache.kept",
                name = record.name.as_str(),
                version = record.version.as_str(),
                reason = "removal_failed",
                %error,
                "an older artifact stays in the artifact cache for now"
            );
        }
    }

    /// Removes the staging files of `wanted`'s line but its own that no
    /// install in progress downloads.
    async fn remove_older_staging(&self, wanted: &Wanted<'_>) {
        let line = wanted.line();
        let mut entries = match tokio::fs::read_dir(&self.root).await {
            Ok(entries) => entries,
            Err(error) => {
                tracing::warn!(event = "artifact_cache.list_failed", step = "remove_older_staging", %error, "the artifact cache could not be listed");
                return;
            }
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name();
            let Some(key) = name
                .to_str()
                .and_then(|name| name.strip_prefix(STAGING)?.strip_suffix(STAGING_LINE))
            else {
                continue;
            };
            if key == wanted.key() || self.installs().contains_key(key) {
                continue;
            }
            // A record that cannot be read names no line; its staging file
            // stays for its own install.
            let of = tokio::fs::read(entry.path()).await.ok();
            if of.and_then(|bytes| serde_json::from_slice::<Line>(&bytes).ok()) != Some(line.clone()) {
                continue;
            }
            jush_shared_artifacts::discard(&self.root.join(format!("{STAGING}{key}"))).await;
            // Each goes when it can; one left is pruned at a later install.
            let _removed = tokio::fs::remove_file(self.root.join(format!("{STAGING}{key}.lock"))).await;
            let _removed = tokio::fs::remove_file(entry.path()).await;
        }
    }

    /// Every line record of the cache, by digest. A record that cannot be
    /// read is skipped: its entry is still a verified artifact, which a
    /// later install of it records again.
    async fn records(&self) -> Result<Vec<(String, LineRecord)>, RuntimeError> {
        let mut records = Vec::new();
        let mut entries = tokio::fs::read_dir(&self.root).await?;
        while let Some(entry) = entries.next_entry().await? {
            let name = entry.file_name();
            let Some(key) = name.to_str().and_then(|name| name.strip_suffix(LINE)) else {
                continue;
            };
            let read = tokio::fs::read(entry.path()).await;
            match read.map(|bytes| serde_json::from_slice::<LineRecord>(&bytes)) {
                Ok(Ok(record)) => {
                    let record = self.renamed(&entry.path(), key, record).await;
                    records.push((key.to_owned(), record));
                }
                Ok(Err(error)) => tracing::warn!(
                    event = "artifact_cache.record_failed",
                    entry = %entry.path().display(),
                    cause = "unreadable_json",
                    %error,
                    "an artifact's record did not parse"
                ),
                Err(error) => tracing::warn!(
                    event = "artifact_cache.record_failed",
                    entry = %entry.path().display(),
                    cause = "unreadable_file",
                    %error,
                    "an artifact's record could not be read"
                ),
            }
        }
        Ok(records)
    }

    /// `record` as the product's names now say it, written back once:
    ///
    /// - A record from before the product took the name Jush names its
    ///   package `demi.<name>`, and its path where the installation was,
    ///   which a move to `~/.jush` or a Cloud's home of `/home/jush` changed.
    ///   The path is taken from the entry's digest on, under this cache's
    ///   root.
    /// - A record from before one package installed every subscription's CLI
    ///   names that package `jush.claude-code`, so the CLI it holds is found
    ///   in its line as `jush.subscription-cli` lists it.
    ///
    /// It goes with the other migrations when the history starts again at the
    /// first formal release.
    async fn renamed(&self, file: &Path, key: &str, mut record: LineRecord) -> LineRecord {
        let moved = record.package.strip_prefix("demi.").map(str::to_owned);
        if moved.is_none() && record.package != "jush.claude-code" {
            return record;
        }
        if let Some(name) = moved {
            record.package = format!("jush.{name}");
            let mut parts = record.path.components();
            if parts.by_ref().any(|part| part.as_os_str() == key) {
                // A file's entry ends at its digest, and joining an empty rest
                // would end its path with a separator.
                let rest = parts.as_path();
                record.path = match rest.as_os_str().is_empty() {
                    true => self.root.join(key),
                    false => self.root.join(key).join(rest),
                };
            }
        }
        if record.package == "jush.claude-code" {
            record.package = "jush.subscription-cli".into();
        }
        let publication = Publication {
            mode: Mode::Replace,
            permissions: Permissions::Private,
            durable: true,
        };
        let written = match serde_json::to_vec(&record) {
            Ok(bytes) => jush_shared_artifacts::publish_bytes(file, &bytes, publication)
                .await
                .map_err(|error| error.to_string()),
            Err(error) => Err(error.to_string()),
        };
        if let Err(error) = written {
            tracing::warn!(event = "artifact_cache.record_failed", entry = %file.display(), cause = "unwritable", %error, "an artifact's record keeps its earlier names on disk");
        }
        record
    }

    fn line_record(&self, key: &str) -> PathBuf {
        self.root.join(format!("{key}{LINE}"))
    }

    /// The image's `copy`, when it matches.
    ///
    /// The process checks each copy once, the first time it needs it. One that
    /// matched is used unread from then on, and one that did not is written to
    /// the device log and passed over. A check that was cancelled or ran out of
    /// open files decides nothing.
    async fn preinstalled(
        &self,
        copy: ImageCopy<'_>,
        cancel: &CancellationToken,
    ) -> Result<Option<PathBuf>, RuntimeError> {
        let Some(image) = &self.image else {
            return Ok(None);
        };
        let key = match copy {
            ImageCopy::File(expected) => expected.hash.name(),
            ImageCopy::Archive(archive) => archive.digest.hash.name(),
        };
        if let Some(checked) = self.checked().get(&key) {
            return Ok(checked.clone());
        }
        let directory = image.join(&key);
        let found = match copy {
            ImageCopy::File(expected) => check(&directory, expected, cancel).await,
            ImageCopy::Archive(archive) => image_archive(&directory, archive, cancel).await,
        };
        let checked = match found {
            Ok(found) => Some(found),
            Err(_) if cancel.is_cancelled() => return Err(RuntimeError::Cancelled),
            Err(error) if out_of_files(&error) => return Err(error),
            // The image holds no copy, as on every paired device.
            Err(RuntimeError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(error) => {
                tracing::warn!(
                    event = "artifact_cache.preinstalled_unused",
                    directory = %directory.display(),
                    fallback = "download",
                    %error,
                    "a preinstalled artifact was not used, so it is downloaded"
                );
                None
            }
        };
        self.checked().insert(key, checked.clone());
        Ok(checked)
    }

    fn checked(&self) -> MutexGuard<'_, Checked> {
        self.checked.lock().expect("the checked copies are intact")
    }

    /// Fetches a `file` into a staged file beside `destination` and
    /// publishes it there once verified; any failure removes the staged
    /// file. One that another runner sharing the cache published first is
    /// the one installed.
    async fn download(
        &self,
        line: &Line,
        version: &str,
        artifact: &Digest,
        destination: &Path,
        resolver: &dyn ArtifactResolver,
        progress: Progress<'_>,
        cancel: &CancellationToken,
    ) -> Result<(), RuntimeError> {
        let mut staged = Staged::new(
            destination,
            Publication {
                mode: Mode::CreateNew,
                permissions: Permissions::Executable,
                durable: true,
            },
        )
        .await?;
        self.fetch(line, version, artifact, staged.file(), resolver, progress, cancel)
            .await?;
        match staged.publish().await {
            Err(jush_shared_artifacts::Error::Io(error))
                if error.kind() == io::ErrorKind::AlreadyExists =>
            {
                cached(destination, artifact).await?;
                Ok(())
            }
            published => Ok(published?),
        }
    }

    /// Writes the verified bytes of `artifact`, from where the backend says it
    /// is, into `output`, reporting to `progress` each time they pass another
    /// tenth of its size.
    ///
    /// A URL's bytes arrive as they are served, in their content coding, into a
    /// staging file beside the cache. The staging file keeps them across broken
    /// connections and attempts. The bytes are decoded and checked once
    /// complete, and bytes that fail the check are removed.
    async fn fetch(
        &self,
        line: &Line,
        version: &str,
        artifact: &Digest,
        output: &mut (impl AsyncWrite + Unpin),
        resolver: &dyn ArtifactResolver,
        progress: Progress<'_>,
        cancel: &CancellationToken,
    ) -> Result<(), RuntimeError> {
        let mut shown = Shown::begin(&self.downloading, line, version, artifact);
        // Each tenth of `total` that `done` passes is reported once.
        let mut reported = 0;
        let mut report = |done: u64, total: u64| {
            shown.received(done, total);
            let tenth = done.saturating_mul(10) / total.max(1);
            if tenth > reported {
                reported = tenth;
                progress(ArtifactProgress::Download {
                    done: done.min(total),
                    total,
                });
            }
        };
        let (mut url, mut expires_at) = match located(resolver, artifact, cancel).await? {
            ArtifactSource::Local(path) => {
                let mut written = 0u64;
                let mut output = tokio_util::io::InspectWriter::new(&mut *output, |bytes: &[u8]| {
                    written += bytes.len() as u64;
                    report(written, artifact.size);
                });
                let mut input = tokio::fs::File::open(path).await?;
                jush_shared_artifacts::copy(&mut input, artifact, &mut output, cancel).await?;
                return Ok(());
            }
            ArtifactSource::Url { url, expires_at } => (url, expires_at),
        };
        let key = artifact.hash.name();
        // Runners sharing the cache keep one staging file for each artifact.
        let _lock = jush_shared_artifacts::InstallLock::acquire(
            &self.root.join(format!("{STAGING}{key}.lock")),
            cancel,
        )
        .await?;
        let staging = self.root.join(format!("{STAGING}{key}"));
        // The line the staging file is of, so a newer version of the line
        // prunes it.
        let bytes = serde_json::to_vec(line).map_err(io::Error::other)?;
        tokio::fs::write(self.root.join(format!("{STAGING}{key}{STAGING_LINE}")), bytes).await?;
        // Stored bytes are asked for as they are, in the coding the check
        // decodes, so a range counts them.
        let headers = |_: &reqwest::Url| {
            reqwest::header::HeaderMap::from_iter([(
                reqwest::header::ACCEPT_ENCODING,
                reqwest::header::HeaderValue::from_static(CONTENT_CODING),
            )])
        };
        let received = loop {
            // The backend's own store, at a path from its root, is fetched
            // the way the runner reaches the backend, which no redirect may
            // leave.
            let place = match &self.backend {
                Some((backend, http)) => backend.place(&url)?.map(|place| (http, place)),
                None => None,
            };
            let (http, location, redirects): (&dyn jush_shared_artifacts::Fetch, _, _) = match place {
                Some((http, place)) => (http, place.to_string(), 0),
                None => (&self.http, url.clone(), REDIRECTS),
            };
            // The runner was given each artifact's digest over its
            // authenticated connection, so plain HTTP cannot change what it
            // keeps, nor can the host a redirect names.
            // No form of the artifact's bytes is larger than this, so more
            // fail as they arrive.
            let request = Download {
                limit: jush_shared_artifacts::encoded_bound(artifact.size),
                redirects,
                headers: &headers,
                // A signed URL that expires is asked for again below, and
                // the download continues from the renewed one.
                renewable: expires_at.is_some(),
                ..Download::new(&location)
            };
            let downloaded = jush_shared_artifacts::download(
                http,
                request,
                &staging,
                cancel,
                |held, total| report(held, total.unwrap_or(artifact.size)),
            )
            .await;
            match downloaded {
                // A URL that expired while the bytes arrived is asked for
                // again, and the download resumes from the new one.
                Err(jush_shared_artifacts::Error::Rejected { status: 403 })
                    if expires_at.is_some_and(|expires| expires <= SystemTime::now()) =>
                {
                    let ArtifactSource::Url {
                        url: renewed,
                        expires_at: renewed_expiry,
                    } = located(resolver, artifact, cancel).await?
                    else {
                        return Err(RuntimeError::Location(
                            "the backend moved the artifact from a URL to a local path".into(),
                        ));
                    };
                    url = renewed;
                    expires_at = renewed_expiry;
                }
                // A refusal of an address not renewed ends the staging file
                // the download kept for a renewal.
                Err(refused @ jush_shared_artifacts::Error::Rejected { .. }) => {
                    jush_shared_artifacts::discard(&staging).await;
                    return Err(refused.into());
                }
                downloaded => break downloaded?,
            }
        };
        received.verify(&staging, artifact, output, cancel).await?;
        // The staging file has gone with its check.
        let _removed =
            tokio::fs::remove_file(self.root.join(format!("{STAGING}{key}{STAGING_LINE}"))).await;
        Ok(())
    }
}

/// Where `resolver` says `artifact` is: a URL that has expired by the time
/// it arrives is asked for once more, and a second expired one fails.
async fn located(
    resolver: &dyn ArtifactResolver,
    artifact: &Digest,
    cancel: &CancellationToken,
) -> Result<ArtifactSource, RuntimeError> {
    let expired = |source: &ArtifactSource| {
        matches!(source, ArtifactSource::Url { expires_at: Some(expires), .. } if *expires <= SystemTime::now())
    };
    let source = resolver.resolve(artifact, cancel).await?;
    if !expired(&source) {
        return Ok(source);
    }
    let source = resolver.resolve(artifact, cancel).await?;
    if expired(&source) {
        return Err(RuntimeError::Location(
            "the backend returned an expired URL".into(),
        ));
    }
    Ok(source)
}

/// The digest of a package's executable, which Jush hashes with SHA-256.
pub fn digest_of(artifact: &PackageArtifact) -> Digest {
    Digest::sha256(artifact.size, artifact.sha256.clone())
}

/// The hash an install request names.
pub(crate) fn hash_of(hash: &ArtifactHash) -> Hash {
    match hash {
        ArtifactHash::Sha256(hex) => Hash::Sha256(hex.clone()),
        ArtifactHash::Sha512(hex) => Hash::Sha512(hex.clone()),
    }
}

/// `hash` as the artifacts protocol writes it.
fn artifact_hash(hash: Hash) -> ArtifactHash {
    match hash {
        Hash::Sha256(hex) => ArtifactHash::Sha256(hex),
        Hash::Sha512(hex) => ArtifactHash::Sha512(hex),
    }
}

/// An artifact the image may hold: a file of a size and hash, or an
/// archive unpacked.
#[derive(Clone, Copy)]
enum ImageCopy<'a> {
    File(&'a Digest),
    Archive(&'a Archive),
}

/// The cached file at `destination`, when there is one.
///
/// The entry was verified as it was published, and only publication writes the
/// cache, so a hit is not read again: every resident start would otherwise hash
/// the whole executable. Damage its metadata shows fails the install; it is not
/// repaired.
async fn cached(
    destination: &Path,
    artifact: &Digest,
) -> Result<Option<PathBuf>, RuntimeError> {
    let metadata = match tokio::fs::symlink_metadata(destination).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_file() {
        return Err(jush_shared_artifacts::Error::Digest.into());
    }
    if metadata.len() != artifact.size {
        return Err(jush_shared_artifacts::Error::Size {
            declared: artifact.size,
            actual: metadata.len(),
        }
        .into());
    }
    Ok(Some(destination.to_owned()))
}

/// Runs `attempt` until it does not fail for want of an open file, waiting
/// for one between attempts (`crates/command-sdk/src/descriptors.rs`). A download has no
/// overall deadline: its client fails a connection that makes no progress.
async fn attempts<T, F>(
    cancel: &CancellationToken,
    mut attempt: impl FnMut() -> F,
) -> Result<T, RuntimeError>
where
    F: Future<Output = Result<T, RuntimeError>>,
{
    let mut backoff = jush_command_sdk::descriptors::Backoff::default();
    loop {
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(RuntimeError::Cancelled),
            result = attempt() => result,
        };
        match result {
            Err(error) if out_of_files(&error) => tokio::select! {
                _ = cancel.cancelled() => return Err(error),
                _ = backoff.wait() => {}
            },
            result => return result,
        }
    }
}

/// The image's installation of `archive` in `directory`, checked whole: the
/// receipt and the entry's SHA-256.
async fn image_archive(
    directory: &Path,
    archive: &Archive,
    cancel: &CancellationToken,
) -> Result<PathBuf, RuntimeError> {
    jush_shared_artifacts::installed(directory, archive, cancel)
        .await?
        .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound).into())
}

/// The image's copy in `directory`: the directory's one entry, a regular
/// file whose size and hash are the `expected` ones. A request names no
/// file, so the copy is whatever the directory holds.
async fn check(
    directory: &Path,
    expected: &Digest,
    cancel: &CancellationToken,
) -> Result<PathBuf, RuntimeError> {
    let mut entries = tokio::fs::read_dir(directory).await?;
    let first = entries.next_entry().await?;
    let second = entries.next_entry().await?;
    let (Some(entry), None) = (first, second) else {
        return Err(io::Error::other("the directory does not hold exactly one file").into());
    };
    if !entry.file_type().await?.is_file() {
        return Err(io::Error::other("the directory's entry is not a regular file").into());
    }
    let executable = entry.path();
    let mut input = tokio::fs::File::open(&executable).await?;
    // Checked as a download is, with nowhere to write the bytes to.
    jush_shared_artifacts::copy(&mut input, expected, &mut tokio::io::sink(), cancel).await?;
    Ok(executable)
}

/// Whether the attempt failed for want of an open file.
fn out_of_files(error: &RuntimeError) -> bool {
    match error {
        RuntimeError::Io(error)
        | RuntimeError::Artifact(jush_shared_artifacts::Error::Io(error)) => {
            jush_command_sdk::descriptors::exhausted(error)
        }
        _ => false,
    }
}
