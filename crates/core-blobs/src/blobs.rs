//! Attachment and transcript media: each core's bytes in its namespace,
//! named by their SHA-256 in lowercase hexadecimal. A server keeps its users'
//! namespaces under `blobs/<user>/` of its one object store; a program's
//! process keeps each core's under `blobs/` of the core's directory.
//!
//! A name identifies bytes only within its user's namespace, so knowing another
//! user's hash reaches nothing of theirs.
//!
//! A collection of the namespace lists it and deletes the blobs nothing names
//! (`crates/core-store/src/deletions.rs`). Every put of a blob the
//! namespace holds already is remembered for a day, since it writes nothing
//! that would show its age.
//!
//! A content a device holds is read into the namespace once
//! ([`UserBlobs::fetch_once`]): a read of the same content that comes while one
//! is under way waits for it, as Docker's transfer manager joins a transfer
//! already running for the same layer, and the day of grace keeps it for the
//! next read.
//!
//! A blob is published before any row or frame that names it:
//!
//! - An upload, before a message can name it.
//! - A fitted image, before its message reaches the session.
//! - A tool's medium, before its result enters the transcript.
//! - An edit copy, before the block that lists it.
//! - A command's output, before its record.
//!
//! No transaction spans SQLite and the object store, so a database failure can
//! leave an unreferenced blob, which the collection removes later. It never
//! leaves a committed row that names unpublished bytes.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use std::ops::Range;

use bytes::Bytes;
use jush_agent_store::StoreError;
use jush_agent_store::media::{BlobRead, BlobStore};
use jush_shared_types::{B64Bytes, BlobHasher, BlobRef, Clock, Timestamp};
use jush_web_api_protocol::attachments::{BlobPreview, UPLOAD_CHUNK_BYTES};
use jush_web_api_protocol::ids::UserId;
use futures_util::{StreamExt as _, TryStreamExt as _};
use futures_util::future::LocalBoxFuture;
use futures_util::stream::{self, BoxStream};
use object_store::path::Path;
use object_store::{
    GetOptions, GetRange, ObjectStore, ObjectStoreExt as _, PutMode, PutOptions, PutPayload,
    WriteMultipart,
};

use crate::ObjectError;
use crate::recordings;
use crate::thumbnails::{self, MAX_SOURCE_BYTES, Preview, PreviewOutcome};

const SOURCE_SIZE: object_store::Attribute = object_store::Attribute::Metadata(std::borrow::Cow::Borrowed("source-size"));

/// The most bytes of a blob read for what its opening tells.
///
/// The media type its bytes show and a text file's snippet both come from a
/// file's first bytes, and a blob may be far larger than they are.
pub const OPENING_BYTES: u64 = 64 * 1024;

/// A blob's first [`OPENING_BYTES`], or all of a smaller one, and its size.
#[derive(Debug, Clone)]
pub struct BlobOpening {
    pub bytes: Bytes,
    pub size: u64,
}

/// A streamed byte range of a stored blob, with the whole blob's size.
pub struct BlobStream {
    pub total_size: u64,
    pub range: Range<u64>,
    pub stream: BoxStream<'static, Result<Bytes, ObjectError>>,
}

/// How a streamed upload ended when [`BlobUpload::finish`] checked its digest.
#[derive(Debug, Clone)]
pub enum BlobUploadOutcome {
    /// Bytes matched the declared SHA-256 and are published under it.
    Stored { size: u64, opening: Bytes },
    /// No bytes were written; nothing was published.
    Empty,
    /// Written bytes did not match the declared SHA-256; the upload was aborted.
    Mismatch,
}

/// Maximum part count allowed by S3 and Cloudflare R2 multipart uploads.
const S3_MAX_MULTIPART_PARTS: u64 = 10_000;

/// Maximum single part size allowed by S3 and Cloudflare R2 (5 GiB).
const S3_MAX_PART_BYTES: u64 = 5 * 1024 * 1024 * 1024;

/// Size of each bounded range GET when streaming large downloads from storage
/// (8 MiB), preventing whole-request timeouts or slow-reader stalls on S3/R2.
const STREAM_READ_CHUNK_BYTES: u64 = UPLOAD_CHUNK_BYTES;

/// Chooses the storage multipart part size for an upload of `declared_size`
/// bytes: defaults to [`UPLOAD_CHUNK_BYTES`] (8 MiB, up to ~78 GiB), and scales
/// up in 8 MiB increments above 10,000 parts so multi-hundred-GiB and TiB
/// uploads stay within S3/R2's 10,000-part limit while HTTP chunks stay 8 MiB.
pub fn multipart_part_size(declared_size: Option<u64>) -> usize {
    let base = UPLOAD_CHUNK_BYTES;
    let part = match declared_size {
        Some(size) if size > S3_MAX_MULTIPART_PARTS.saturating_mul(base) => size
            .div_ceil(S3_MAX_MULTIPART_PARTS)
            .next_multiple_of(base)
            .min(S3_MAX_PART_BYTES),
        _ => base,
    };
    usize::try_from(part).unwrap_or(base as usize)
}

/// An in-flight streamed upload into a user's blob namespace, hashing every
/// byte and writing fixed-size storage parts directly to the target
/// content-addressed key so memory stays bounded regardless of file size.
///
/// Dropping a `BlobUpload` before [`BlobUpload::finish`] or [`BlobUpload::abort`]
/// spawns a detached abort task on the active Tokio runtime so cancelled HTTP
/// or CLI futures do not leak uncommitted multipart parts on S3/R2.
pub struct BlobUpload {
    blobs: UserBlobs,
    expected: BlobRef,
    multipart: Option<WriteMultipart>,
    max_in_flight: usize,
    hasher: BlobHasher,
    opening: Vec<u8>,
    size: u64,
}

impl Drop for BlobUpload {
    fn drop(&mut self) {
        if let Some(multipart) = self.multipart.take()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            handle.spawn(async move {
                let _ = multipart.abort().await;
            });
        }
    }
}

impl BlobUpload {
    /// How many bytes have been accepted into this upload so far.
    pub fn written(&self) -> u64 {
        self.size
    }

    /// Feeds `bytes` into the digest, opening buffer, and multipart writer
    /// with bounded in-flight part concurrency.
    ///
    /// Uses [`WriteMultipart::write`] to coalesce arbitrarily fragmented input
    /// buffers into bounded contiguous blocks. If any background part upload
    /// fails, the multipart upload is aborted and invalidated immediately so
    /// no caller can resume past or commit missing bytes.
    pub async fn write(&mut self, bytes: Bytes) -> Result<(), ObjectError> {
        if bytes.is_empty() {
            return Ok(());
        }
        let Some(multipart) = self.multipart.as_mut() else {
            return Err(object_store::Error::Generic {
                store: "blobs",
                source: std::io::Error::other("upload has already failed or been aborted").into(),
            }
            .into());
        };
        // Await capacity before mutating digest/offset state so cancellation
        // leaves written() and the multipart stream in sync. If a background
        // part failed, `wait_for_capacity` consumes that error from its JoinSet,
        // so we must invalidate and abort the upload immediately.
        if let Err(error) = multipart.wait_for_capacity(self.max_in_flight).await {
            if let Some(failed) = self.multipart.take() {
                let _ = failed.abort().await;
            }
            return Err(error.into());
        }
        self.hasher.update(&bytes);
        let want = (OPENING_BYTES as usize).saturating_sub(self.opening.len());
        if want > 0 {
            let take = want.min(bytes.len());
            self.opening.extend_from_slice(&bytes[..take]);
        }
        self.size = self.size.saturating_add(bytes.len() as u64);
        multipart.write(&bytes);
        Ok(())
    }

    /// Verifies the digest and commits the upload, or aborts it cleanly on
    /// empty input, digest mismatch, or if another upload already published it.
    ///
    /// Completion runs in a spawned Tokio task so dropping the caller future
    /// mid-commit cannot orphan uncommitted parts on S3/R2.
    pub async fn finish(mut self) -> Result<BlobUploadOutcome, ObjectError> {
        let Some(multipart) = self.multipart.take() else {
            return Err(object_store::Error::Generic {
                store: "blobs",
                source: std::io::Error::other("upload has already failed or been aborted").into(),
            }
            .into());
        };
        let blobs = self.blobs.clone();
        let expected = self.expected.clone();
        let hasher = std::mem::replace(&mut self.hasher, BlobHasher::new());
        let opening = std::mem::take(&mut self.opening);
        let size = self.size;
        if size == 0 {
            let _ = tokio::spawn(async move { multipart.abort().await }).await;
            return Ok(BlobUploadOutcome::Empty);
        }
        let actual = hasher.finish();
        if actual != expected {
            let _ = tokio::spawn(async move { multipart.abort().await }).await;
            return Ok(BlobUploadOutcome::Mismatch);
        }
        let location = blobs.location(&expected);
        // The upload began in this namespace, so it was placed.
        let objects = blobs.objects.clone().expect("an upload begins only in a placed namespace");
        let already = {
            let mut puts = blobs.puts.lock().await;
            match objects.head(&location).await {
                Ok(_) => {
                    blobs.put_again(&mut puts, &expected);
                    true
                }
                Err(object_store::Error::NotFound { .. }) => false,
                Err(error) => {
                    drop(puts);
                    let _ = tokio::spawn(async move { multipart.abort().await }).await;
                    return Err(error.into());
                }
            }
        };
        if already {
            let _ = tokio::spawn(async move { multipart.abort().await }).await;
            return Ok(BlobUploadOutcome::Stored {
                size,
                opening: Bytes::from(opening),
            });
        }
        let finished = tokio::spawn(async move { multipart.finish().await }).await?;
        match finished {
            Ok(_) => {}
            Err(object_store::Error::AlreadyExists { .. }) => {
                let mut puts = blobs.puts.lock().await;
                blobs.put_again(&mut puts, &expected);
            }
            Err(error) => return Err(error.into()),
        }
        Ok(BlobUploadOutcome::Stored {
            size,
            opening: Bytes::from(opening),
        })
    }

    /// Aborts the underlying multipart upload and cleans up staged parts.
    pub async fn abort(mut self) -> Result<(), ObjectError> {
        if let Some(multipart) = self.multipart.take() {
            tokio::spawn(async move { multipart.abort().await }).await??;
        }
        Ok(())
    }
}

/// A blob of a namespace, as its listing finds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredBlob {
    pub blob: BlobRef,
    /// When its object was written. A put of a blob the namespace holds
    /// writes nothing, so this is when its bytes were first stored.
    pub written: Timestamp,
}

/// How long a blob stays whatever names it, in milliseconds: a day after its
/// object was written or it was put again
/// (`crates/core-store/src/deletions.rs`). A blob is stored before the
/// row that names it, and the day covers the wait.
pub const GRACE_MS: i64 = 24 * 60 * 60 * 1000;

/// Every user's blob namespace, with the puts of blobs that existed already,
/// the contents being read in, and the thumbnails being generated.
#[derive(Clone)]
pub struct BlobStores {
    places: Arc<Places>,
    again: Arc<PutAgain>,
    fetching: Arc<Mutex<HashMap<UserId, Arc<Fetching>>>>,
    thumbnailing: Arc<Mutex<HashMap<UserId, Arc<Thumbnailing>>>>,
    /// Caps concurrent thumbnail decodes across all users so opening a
    /// media-heavy conversation does not exhaust memory on small servers.
    thumbnail_permits: Arc<tokio::sync::Semaphore>,
}

/// Where the namespaces are.
enum Places {
    /// Every user's under `blobs/<user>` of one store.
    Shared(Arc<dyn ObjectStore>),
    /// Each core's under `blobs` of a store of its own, placed as the core
    /// opens. A place stays until the process ends, so a request that found
    /// its core open finds its blobs even while the core closes.
    Own(Mutex<HashMap<UserId, Arc<dyn ObjectStore>>>),
}

/// A user's contents being read into the namespace, each with how its read
/// ended once it has: none while it goes on, or why it failed.
type Fetching = Mutex<HashMap<BlobRef, tokio::sync::watch::Receiver<Option<Result<(), String>>>>>;

/// A user's thumbnails currently being generated, deduplicated by blob and preset.
type Thumbnailing = Mutex<
    HashMap<
        (BlobRef, BlobPreview),
        tokio::sync::watch::Receiver<Option<Result<PreviewOutcome, String>>>,
    >,
>;

/// Why a content was not read into the namespace.
#[derive(Debug, thiserror::Error)]
pub enum FetchError<E> {
    #[error(transparent)]
    Store(#[from] ObjectError),
    /// The caller's own read failed.
    #[error("{0}")]
    Read(E),
    /// The read the caller waited for failed, for this reason.
    #[error("{0}")]
    Waited(String),
    /// The bytes read are not the content's: the file changed since it was
    /// hashed.
    #[error("the file changed while it was read")]
    Changed,
}

impl BlobStores {
    /// The bytes each user's blob and derived thumbnail namespaces hold, by the
    /// user's id: one listing per prefix, which on S3 is one request per 1,000
    /// objects. Only a shared store has one listing; cores with stores of
    /// their own answer none.
    pub async fn bytes_by_user(&self) -> Result<HashMap<String, u64>, ObjectError> {
        let mut bytes: HashMap<String, u64> = HashMap::new();
        let Places::Shared(objects) = self.places.as_ref() else {
            return Ok(bytes);
        };
        for prefix in ["blobs", "thumbnails"] {
            let mut listing = objects.list(Some(&Path::from(prefix)));
            while let Some(object) = listing.next().await {
                let object = object?;
                let Some(user) = object.location.parts().nth(1) else {
                    continue;
                };
                *bytes.entry(user.as_ref().to_owned()).or_default() += object.size;
            }
        }
        Ok(bytes)
    }

    /// Every user's namespace in `objects`, whose puts are timed by `clock`.
    pub fn new(objects: Arc<dyn ObjectStore>, clock: Arc<dyn Clock>) -> Self {
        Self::with(Places::Shared(objects), clock)
    }

    /// Each core's namespace in a store of its own, which [`BlobStores::place`]
    /// gives as the core opens; puts are timed by `clock`.
    pub fn own(clock: Arc<dyn Clock>) -> Self {
        Self::with(Places::Own(Mutex::default()), clock)
    }

    fn with(places: Places, clock: Arc<dyn Clock>) -> Self {
        // Bound concurrent thumbnail decodes to at most 4 (and at least 1) so
        // bursts of uncached screenshots do not spike memory on small hosts.
        let permits = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(2)
            .clamp(1, thumbnails::MAX_DECODERS);
        Self {
            places: Arc::new(places),
            again: Arc::new(PutAgain {
                clock,
                users: Mutex::new(HashMap::new()),
            }),
            fetching: Arc::default(),
            thumbnailing: Arc::default(),
            thumbnail_permits: Arc::new(tokio::sync::Semaphore::new(permits)),
        }
    }

    /// Keeps `user`'s namespace in `objects` from now on, in place of where
    /// an earlier open of it kept it. Stores that share one store for every
    /// user keep it there.
    pub fn place(&self, user: &UserId, objects: Arc<dyn ObjectStore>) {
        if let Places::Own(own) = &*self.places {
            own.lock().unwrap_or_else(PoisonError::into_inner).insert(user.clone(), objects);
        }
    }

    /// `user`'s namespace: the signed-in user's for uploads and downloads,
    /// the conversation owner's for transcript media.
    pub fn for_user(&self, user: &UserId) -> UserBlobs {
        let (objects, namespace, thumbnails_namespace) = match &*self.places {
            Places::Shared(objects) => (
                Some(objects.clone()),
                Path::from_iter(["blobs", user.as_str()]),
                Path::from_iter(["thumbnails", user.as_str()]),
            ),
            Places::Own(own) => (
                own.lock().unwrap_or_else(PoisonError::into_inner).get(user).cloned(),
                Path::from("blobs"),
                Path::from("thumbnails"),
            ),
        };
        UserBlobs {
            objects,
            namespace,
            thumbnails_namespace,
            clock: self.again.clock.clone(),
            puts: self.again.of(user),
            fetching: self
                .fetching
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(user.clone())
                .or_default()
                .clone(),
            thumbnailing: self
                .thumbnailing
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(user.clone())
                .or_default()
                .clone(),
            thumbnail_permits: self.thumbnail_permits.clone(),
        }
    }
}

/// Each user's puts of blobs that existed already, behind one lock per user.
/// It lives with the process: a restart forgets it, and with it only
/// references the stopped process had not written and never will.
struct PutAgain {
    clock: Arc<dyn Clock>,
    /// A `std` mutex: uploads at the edge and the shard threads share it, and
    /// each section only looks up or inserts a user's entry. An entry stays
    /// while the process runs, one per user who put a blob.
    users: Mutex<HashMap<UserId, Arc<UserPuts>>>,
}

/// When each of a user's blobs that existed already was last put again, or
/// kept for another record ([`UserBlobs::keep`]), within the grace.
///
/// Its lock is held across two pairs of steps:
///
/// - A put's question whether the blob exists, and the record of its answer.
/// - A collection's last check of a blob, and its deletion.
///
/// So a put again comes either before that check, which then keeps the blob, or
/// after the deletion, and then finds no blob and writes its bytes again. The
/// lock is held for those steps alone, never across a collection's listing or
/// its reading of the records.
type UserPuts = tokio::sync::Mutex<HashMap<BlobRef, Timestamp>>;

impl PutAgain {
    /// `user`'s puts, made on the first use.
    fn of(&self, user: &UserId) -> Arc<UserPuts> {
        // No section panics while it holds the lock, so a poisoned one still
        // holds a whole map.
        self.users
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(user.clone())
            .or_default()
            .clone()
    }
}

/// Forgets the puts in `puts` past the grace at `now`.
fn forget_old(puts: &mut HashMap<BlobRef, Timestamp>, now: Timestamp) {
    let cutoff = now.as_millisecond() - GRACE_MS;
    puts.retain(|_, at| at.as_millisecond() >= cutoff);
}

/// One user's blobs.
#[derive(Clone)]
pub struct UserBlobs {
    /// None for a core whose blobs were never placed.
    objects: Option<Arc<dyn ObjectStore>>,
    namespace: Path,
    thumbnails_namespace: Path,
    clock: Arc<dyn Clock>,
    puts: Arc<UserPuts>,
    fetching: Arc<Fetching>,
    thumbnailing: Arc<Thumbnailing>,
    thumbnail_permits: Arc<tokio::sync::Semaphore>,
}

impl UserBlobs {
    fn objects(&self) -> Result<&Arc<dyn ObjectStore>, ObjectError> {
        self.objects.as_ref().ok_or(ObjectError::Unplaced)
    }

    /// The bytes `blob` names: the namespace's, or once another caller's read
    /// of them ended, or `read`'s, stored under `blob`. Only one read of a
    /// content goes at a time; one that ends without its bytes, such as a
    /// read that was cancelled, leaves the next caller to read them.
    ///
    /// Bytes `read` answers that are not `blob`'s fail: the file changed
    /// since it was hashed.
    pub async fn fetch_once<F, Fut, E>(&self, blob: &BlobRef, read: F) -> Result<Bytes, FetchError<E>>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<Bytes, E>>,
        E: std::fmt::Display,
    {
        let mut read = Some(read);
        loop {
            if let Some(bytes) = self.get(blob).await? {
                return Ok(bytes);
            }
            let (ended, waiting) = {
                let mut fetching = self.fetching.lock().unwrap_or_else(PoisonError::into_inner);
                match fetching.get(blob) {
                    Some(ended) => (None, Some(ended.clone())),
                    None => {
                        let (ended, waiting) = tokio::sync::watch::channel(None);
                        fetching.insert(blob.clone(), waiting);
                        (Some(ended), None)
                    }
                }
            };
            if let Some(mut waiting) = waiting {
                // A read that went away without an outcome lets this one try.
                if let Ok(outcome) = waiting.wait_for(Option::is_some).await
                    && let Some(Err(reason)) = &*outcome
                {
                    return Err(FetchError::Waited(reason.clone()));
                }
                continue;
            }
            let ended = ended.expect("a read that does not wait reads");
            let _reading = Reading {
                fetching: &self.fetching,
                blob,
            };
            let Some(read) = read.take() else {
                unreachable!("a caller reads at most once, and only when it does not wait");
            };
            let fetched = async {
                let bytes = read().await.map_err(FetchError::Read)?;
                if !self.put_named(bytes.clone(), blob).await? {
                    return Err(FetchError::Changed);
                }
                Ok(bytes)
            }
            .await;
            ended.send_replace(Some(fetched.as_ref().map(|_| ()).map_err(ToString::to_string)));
            return fetched;
        }
    }

    /// Starts a streamed multipart upload targeting `expected`. `declared_size`
    /// lets the part size scale above 8 MiB for objects exceeding S3/R2's
    /// 10,000-part limit (~78 GiB).
    pub async fn begin_upload(
        &self,
        expected: &BlobRef,
        declared_size: Option<u64>,
    ) -> Result<BlobUpload, ObjectError> {
        let part_size = multipart_part_size(declared_size);
        // Keep peak buffered memory near ~24 MiB for 8 MiB parts (2 in flight),
        // and drop concurrency to 1 when larger parts are needed for huge files.
        let max_in_flight = if part_size <= UPLOAD_CHUNK_BYTES as usize {
            2
        } else {
            1
        };
        let upload = self.objects()?.put_multipart(&self.location(expected)).await?;
        let multipart = WriteMultipart::new_with_chunk_size(upload, part_size);
        Ok(BlobUpload {
            blobs: self.clone(),
            expected: expected.clone(),
            multipart: Some(multipart),
            max_in_flight,
            hasher: BlobHasher::new(),
            opening: Vec::new(),
            size: 0,
        })
    }

    /// Single-flight streaming counterpart of [`UserBlobs::fetch_once`]: hands
    /// an open [`BlobUpload`] to `write`, which streams chunks into it without
    /// buffering the whole file in memory, then verifies the digest and returns
    /// the blob's opening and size.
    pub async fn fetch_once_stream<E>(
        &self,
        blob: &BlobRef,
        declared_size: Option<u64>,
        write: impl AsyncFnOnce(&mut BlobUpload) -> Result<(), E>,
    ) -> Result<BlobOpening, FetchError<E>>
    where
        E: std::fmt::Display,
    {
        let mut write = Some(write);
        loop {
            if let Some(opening) = self.claim_opening(blob).await? {
                return Ok(opening);
            }
            let (ended, waiting) = {
                let mut fetching = self.fetching.lock().unwrap_or_else(PoisonError::into_inner);
                match fetching.get(blob) {
                    Some(ended) => (None, Some(ended.clone())),
                    None => {
                        let (ended, waiting) = tokio::sync::watch::channel(None);
                        fetching.insert(blob.clone(), waiting);
                        (Some(ended), None)
                    }
                }
            };
            if let Some(mut waiting) = waiting {
                if let Ok(outcome) = waiting.wait_for(Option::is_some).await
                    && let Some(Err(reason)) = &*outcome
                {
                    return Err(FetchError::Waited(reason.clone()));
                }
                continue;
            }
            let ended = ended.expect("a read that does not wait reads");
            let _reading = Reading {
                fetching: &self.fetching,
                blob,
            };
            let Some(write) = write.take() else {
                unreachable!("a caller reads at most once, and only when it does not wait");
            };
            let fetched = async {
                let mut upload = self.begin_upload(blob, declared_size).await?;
                if let Err(error) = write(&mut upload).await {
                    let _ = upload.abort().await;
                    return Err(FetchError::Read(error));
                }
                match upload.finish().await? {
                    BlobUploadOutcome::Stored { size, opening } => {
                        Ok(BlobOpening { bytes: opening, size })
                    }
                    BlobUploadOutcome::Empty | BlobUploadOutcome::Mismatch => {
                        Err(FetchError::Changed)
                    }
                }
            }
            .await;
            ended.send_replace(Some(fetched.as_ref().map(|_| ()).map_err(ToString::to_string)));
            return fetched;
        }
    }

    /// Stores `bytes` and answers their name.
    ///
    /// A name always names the same bytes, so a blob the namespace holds
    /// already is success. The put asks first whether the blob exists, and
    /// sends its bytes only when it does not, so repeated uploads of one file
    /// store it once and send it once.
    ///
    /// On S3 a new blob costs a HEAD and a PUT, one round trip more than the
    /// PUT alone. A blob that exists costs the HEAD alone, where a conditional
    /// PUT would send the whole body, up to the upload cap, before S3 refused
    /// it.
    pub async fn put(&self, bytes: Bytes) -> Result<BlobRef, ObjectError> {
        let (bytes, blob) = with_name(bytes).await?;
        self.store(&blob, bytes).await?;
        Ok(blob)
    }

    /// [`UserBlobs::put`] of bytes the caller names by their SHA-256: false,
    /// and nothing stored, when they do not have it.
    pub async fn put_named(&self, bytes: Bytes, named: &BlobRef) -> Result<bool, ObjectError> {
        let (bytes, blob) = with_name(bytes).await?;
        if blob != *named {
            return Ok(false);
        }
        self.store(&blob, bytes).await?;
        Ok(true)
    }

    /// Stores `bytes` under `blob`, their name.
    async fn store(&self, blob: &BlobRef, bytes: Bytes) -> Result<(), ObjectError> {
        let location = self.location(blob);
        {
            let mut puts = self.puts.lock().await;
            match self.objects()?.head(&location).await {
                Ok(_) => {
                    self.put_again(&mut puts, blob);
                    return Ok(());
                }
                Err(object_store::Error::NotFound { .. }) => {}
                Err(error) => return Err(error.into()),
            }
        }
        let create = PutOptions {
            mode: PutMode::Create,
            ..PutOptions::default()
        };
        match self
            .objects()?
            .put_opts(&location, PutPayload::from_bytes(bytes), create)
            .await
        {
            Ok(_) => Ok(()),
            // A put of the same bytes created it since the HEAD.
            Err(object_store::Error::AlreadyExists { .. }) => {
                let mut puts = self.puts.lock().await;
                self.put_again(&mut puts, blob);
                Ok(())
            }
            Err(error) => Err(error.into()),
        }
    }

    /// The bytes `blob` names, or `None` when this namespace does not hold
    /// them.
    pub async fn get(&self, blob: &BlobRef) -> Result<Option<Bytes>, ObjectError> {
        match self.objects()?.get(&self.location(blob)).await {
            Ok(object) => Ok(Some(object.bytes().await?)),
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// The size of `blob` in bytes without reading its body, or `None` when
    /// this namespace does not hold it.
    pub async fn head_size(&self, blob: &BlobRef) -> Result<Option<u64>, ObjectError> {
        match self.objects()?.head(&self.location(blob)).await {
            Ok(meta) => Ok(Some(meta.size)),
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Streams `range` of `blob` directly from the object store in bounded
    /// [`STREAM_READ_CHUNK_BYTES`] windows without buffering the whole blob in
    /// memory, or `None` when it is absent.
    pub async fn open_range(
        &self,
        blob: &BlobRef,
        range: Range<u64>,
    ) -> Result<Option<BlobStream>, ObjectError> {
        self.open_windowed(blob, range.start, Some(range.end)).await
    }

    /// Streams `blob` from byte offset `from` to its end in bounded
    /// [`STREAM_READ_CHUNK_BYTES`] windows, or `None` when it is absent.
    pub async fn open_from(&self, blob: &BlobRef, from: u64) -> Result<Option<BlobStream>, ObjectError> {
        self.open_windowed(blob, from, None).await
    }

    /// Streams `[start, end)` lazily in successive [`STREAM_READ_CHUNK_BYTES`]
    /// storage range requests so small reads incur one GET while multi-GB
    /// downloads stay resilient to slow clients and S3/R2 request windows.
    async fn open_windowed(
        &self,
        blob: &BlobRef,
        start: u64,
        requested_end: Option<u64>,
    ) -> Result<Option<BlobStream>, ObjectError> {
        let location = self.location(blob);
        let first_end = requested_end
            .map_or(start.saturating_add(STREAM_READ_CHUNK_BYTES), |end| {
                end.min(start.saturating_add(STREAM_READ_CHUNK_BYTES))
            });
        if requested_end.is_some_and(|end| start >= end) {
            let Some(total_size) = self.head_size(blob).await? else {
                return Ok(None);
            };
            let clamped = start.min(total_size);
            return Ok(Some(BlobStream {
                total_size,
                range: clamped..clamped,
                stream: stream::empty().boxed(),
            }));
        }
        let first_opts = GetOptions::new().with_range(Some(GetRange::Bounded(start..first_end)));
        let first = match self.objects()?.get_opts(&location, first_opts).await {
            Ok(object) => object,
            Err(object_store::Error::NotFound { .. }) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let total_size = first.meta.size;
        let final_end = requested_end.map_or(total_size, |end| end.min(total_size));
        let first_range = first.range.clone();
        let next_start = first_range.end;
        let first_stream: BoxStream<'static, Result<Bytes, ObjectError>> = first
            .into_stream()
            .map(|chunk| chunk.map_err(ObjectError::from))
            .boxed();
        if next_start >= final_end {
            return Ok(Some(BlobStream {
                total_size,
                range: first_range,
                stream: first_stream,
            }));
        }
        let objects = self.objects()?.clone();
        let loc = location.clone();
        let rest = stream::try_unfold(next_start, move |cursor| {
            let objects = objects.clone();
            let loc = loc.clone();
            async move {
                if cursor >= final_end {
                    return Ok::<_, ObjectError>(None);
                }
                let window_end = cursor
                    .saturating_add(STREAM_READ_CHUNK_BYTES)
                    .min(final_end);
                let opts = GetOptions::new().with_range(Some(GetRange::Bounded(cursor..window_end)));
                let object = objects.get_opts(&loc, opts).await.map_err(ObjectError::from)?;
                let next_cursor = object.range.end;
                let window_stream = object
                    .into_stream()
                    .map(|chunk| chunk.map_err(ObjectError::from))
                    .boxed();
                Ok(Some((window_stream, next_cursor)))
            }
        })
        .try_flatten();
        let combined = first_stream.chain(rest).boxed();
        Ok(Some(BlobStream {
            total_size,
            range: first_range.start..final_end,
            stream: combined,
        }))
    }

    /// The opening of `blob`, read as one range of the stored object, or
    /// `None` when this namespace does not hold it.
    pub async fn opening(&self, blob: &BlobRef) -> Result<Option<BlobOpening>, ObjectError> {
        let options = GetOptions::new().with_range(Some(0..OPENING_BYTES));
        match self.objects()?.get_opts(&self.location(blob), options).await {
            Ok(object) => {
                let size = object.meta.size;
                let bytes = object.bytes().await?;
                Ok(Some(BlobOpening { bytes, size }))
            }
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Claims an existing `blob` for deduplication and reads its opening while
    /// holding the collection lock long enough to record `put_again`, so a
    /// concurrent garbage collection cannot delete the blob after the probe.
    pub async fn claim_opening(&self, blob: &BlobRef) -> Result<Option<BlobOpening>, ObjectError> {
        let options = GetOptions::new().with_range(Some(0..OPENING_BYTES));
        let object = {
            let mut puts = self.puts.lock().await;
            match self.objects()?.get_opts(&self.location(blob), options).await {
                Ok(object) => {
                    self.put_again(&mut puts, blob);
                    object
                }
                Err(object_store::Error::NotFound { .. }) => return Ok(None),
                Err(error) => return Err(error.into()),
            }
        };
        let size = object.meta.size;
        let bytes = object.bytes().await?;
        Ok(Some(BlobOpening { bytes, size }))
    }

    /// Keeps `blob`, which a record of the user names, for the grace, as a put
    /// of it again does, while another record that names it is written: the
    /// first one may go meanwhile. It asks the store nothing.
    pub async fn keep(&self, blob: &BlobRef) {
        let mut puts = self.puts.lock().await;
        self.put_again(&mut puts, blob);
    }

    /// Every blob the namespace holds, with when its object was written.
    ///
    /// It is one listing, which on S3 is one request per 1,000 objects. An
    /// object whose name is no blob's is left out: no record can name it, and a
    /// collection never deletes what it does not know.
    pub async fn list(&self) -> Result<Vec<StoredBlob>, ObjectError> {
        let mut listing = self.objects()?.list(Some(&self.namespace));
        let mut blobs = Vec::new();
        while let Some(object) = listing.next().await {
            let object = object?;
            let Some(name) = object.location.filename() else {
                continue;
            };
            let Ok(blob) = BlobRef::try_from(name.to_owned()) else {
                continue;
            };
            let written = Timestamp::from_millisecond(object.last_modified.timestamp_millis())
                .map_err(|error| ObjectError::Corrupt {
                    location: object.location.to_string(),
                    field: "last modified time",
                    reason: error.to_string(),
                })?;
            blobs.push(StoredBlob { blob, written });
        }
        Ok(blobs)
    }

    /// Records that `blob`, which the namespace held already, was put
    /// again now.
    fn put_again(&self, puts: &mut HashMap<BlobRef, Timestamp>, blob: &BlobRef) {
        let now = self.clock.now();
        forget_old(puts, now);
        puts.insert(blob.clone(), now);
    }

    /// The cached still or waveform of `blob`, generated on demand.
    ///
    /// Generation runs in a detached task that owns both the singleflight entry
    /// and its concurrency permit, so cancelling an HTTP request never drops a
    /// permit while a blocking decode is still running.
    pub async fn preview(
        &self,
        blob: &BlobRef,
        size: BlobPreview,
    ) -> Result<PreviewOutcome, ObjectError> {
        let thumb_path = self.thumbnail_location(blob, size);
        loop {
            if let Some(bytes) = self.read_cached_thumbnail(&thumb_path, blob, size).await {
                return Ok(PreviewOutcome::Ready(bytes));
            }

            let key = (blob.clone(), size);
            let mut waiting = {
                let mut thumbnailing = self
                    .thumbnailing
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if let Some(existing) = thumbnailing.get(&key) {
                    existing.clone()
                } else {
                    let (ended, waiting) = tokio::sync::watch::channel(None);
                    thumbnailing.insert(key.clone(), waiting.clone());
                    let task_blobs = self.clone();
                    let task_blob = blob.clone();
                    let task_path = thumb_path.clone();
                    tokio::spawn(async move {
                        let _guard = ThumbnailingGuard {
                            thumbnailing: task_blobs.thumbnailing.clone(),
                            key: (task_blob.clone(), size),
                        };
                        let result = task_blobs
                            .generate_and_cache(&task_blob, size, &task_path)
                            .await
                            .map_err(|error| error.to_string());
                        ended.send_replace(Some(result));
                    });
                    waiting
                }
            };

            match waiting.wait_for(Option::is_some).await {
                Ok(outcome) => match outcome.as_ref() {
                    Some(Ok(result)) => return Ok(result.clone()),
                    Some(Err(reason)) => {
                        return Err(ObjectError::Store(object_store::Error::Generic {
                            store: "blobs",
                            source: std::io::Error::other(reason.clone()).into(),
                        }));
                    }
                    None => continue,
                },
                Err(_) => continue,
            }
        }
    }

    /// Reads a cached thumbnail object, treating read errors other than
    /// `NotFound` as a cache miss so a readable original still serves.
    async fn read_cached_thumbnail(
        &self,
        thumb_path: &Path,
        blob: &BlobRef,
        size: BlobPreview,
    ) -> Option<Preview> {
        let found = match self.objects().ok()?.get(thumb_path).await {
            Ok(found) => found,
            Err(object_store::Error::NotFound { .. }) => return None,
            Err(error) => {
                tracing::warn!(
                    event = "blobs.thumbnail_cache_read_failed",
                    blob = %blob,
                    preset = size.as_str(),
                    %error,
                    "failed to open derived thumbnail from object store; regenerating"
                );
                return None;
            }
        };
        let source_size = found.attributes.get(&SOURCE_SIZE).map(|value| value.as_ref().to_owned());
        match found.bytes().await {
            Ok(bytes) => Some(Preview { bytes, source_size }),
            Err(error) => {
                tracing::warn!(
                    event = "blobs.thumbnail_cache_read_failed",
                    blob = %blob,
                    preset = size.as_str(),
                    %error,
                    "failed to read derived thumbnail body from object store; regenerating"
                );
                None
            }
        }
    }

    /// Generates a thumbnail once singleflight ownership has been claimed and
    /// publishes it only if the original blob has not been collected.
    async fn generate_and_cache(
        &self,
        blob: &BlobRef,
        size: BlobPreview,
        thumb_path: &Path,
    ) -> Result<PreviewOutcome, ObjectError> {
        // Another task may have published between our miss and taking ownership.
        if let Some(bytes) = self.read_cached_thumbnail(thumb_path, blob, size).await {
            return Ok(PreviewOutcome::Ready(bytes));
        }
        let permit = self.thumbnail_permits.clone().acquire_owned().await
            .expect("thumbnail semaphore is never closed");
        let Some(opening) = self.opening(blob).await? else {
            return Ok(PreviewOutcome::Missing);
        };
        // Only the bytes decide what a cache key contains, never the type
        // a caller happened to ask for on the first read.
        let kind = jush_agent_store::attachments::upload_media_type("", &opening.bytes);
        let preview = if size == BlobPreview::Waveform || kind.starts_with("video/") || kind == "image/avif" {
            let result = recordings::generate(self.objects()?.as_ref(), &self.location(blob), size).await;
            drop(permit);
            result?
        } else {
            if opening.size > MAX_SOURCE_BYTES {
                return Ok(PreviewOutcome::Fallback);
            }
            let source = if opening.size == opening.bytes.len() as u64 {
                opening.bytes
            } else if let Some(source) = self.get(blob).await? {
                source
            } else {
                return Ok(PreviewOutcome::Missing);
            };
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                thumbnails::generate(&source, size).map(Preview::from)
            }).await.unwrap_or_else(|error| {
                tracing::warn!(event = "blobs.thumbnail_generate_panicked", %blob, %error, "could not make a still");
                None
            })
        };
        let Some(preview) = preview else {
            return Ok(PreviewOutcome::Fallback);
        };

        // Serialize publication with `delete_unless_put_again` via `self.puts`
        // so collection can never delete the original and then have an
        // in-flight generation recreate an orphaned thumbnail.
        {
            let _puts = self.puts.lock().await;
            if self.head_size(blob).await?.is_none() {
                return Ok(PreviewOutcome::Missing);
            }
            let mut options = PutOptions::from(PutMode::Create);
            if let Some(size) = &preview.source_size {
                options.attributes.insert(SOURCE_SIZE, size.clone().into());
            }
            match self.objects()?.put_opts(thumb_path, PutPayload::from(preview.bytes.clone()), options).await {
                Ok(_) | Err(object_store::Error::AlreadyExists { .. }) => {}
                Err(error) => {
                    tracing::warn!(
                        event = "blobs.thumbnail_cache_write_failed",
                        blob = %blob,
                        preset = size.as_str(),
                        %error,
                        "failed to write derived thumbnail to object store"
                    );
                }
            }
        }

        Ok(PreviewOutcome::Ready(preview))
    }

    /// A collection's last step for `blob`, which the listing found older than
    /// the grace and no record names.
    ///
    /// It deletes any derived thumbnails before deleting the blob unless it was
    /// put again within the grace, and answers whether it did. Deleting the
    /// thumbnails first avoids leaving an orphaned thumbnail reachable if a
    /// crash interrupts collection. The blob's age needs no second look: a put
    /// of a blob that exists writes nothing, and only a collection, one at a
    /// time per user, deletes one. A blob the namespace no longer holds is
    /// deleted already.
    pub async fn delete_unless_put_again(&self, blob: &BlobRef) -> Result<bool, ObjectError> {
        let mut puts = self.puts.lock().await;
        forget_old(&mut puts, self.clock.now());
        if puts.contains_key(blob) {
            return Ok(false);
        }
        for size in BlobPreview::ALL {
            match self.objects()?.delete(&self.thumbnail_location(blob, size)).await {
                Ok(()) | Err(object_store::Error::NotFound { .. }) => {}
                Err(error) => return Err(error.into()),
            }
        }
        match self.objects()?.delete(&self.location(blob)).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(true),
            Err(error) => Err(error.into()),
        }
    }

    fn location(&self, blob: &BlobRef) -> Path {
        self.namespace.clone().join(blob.as_str())
    }

    fn thumbnail_location(&self, blob: &BlobRef, size: BlobPreview) -> Path {
        let extension = if size == BlobPreview::Waveform { "json" } else { "webp" };
        self.thumbnails_namespace
            .clone()
            .join(format!("{}-{}.{extension}", blob.as_str(), size.as_str()))
    }
}

/// A read into the namespace under way: its entry goes once it ended, also
/// when its caller went away.
struct Reading<'a> {
    fetching: &'a Fetching,
    blob: &'a BlobRef,
}

impl Drop for Reading<'_> {
    fn drop(&mut self) {
        self.fetching
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(self.blob);
    }
}

/// A thumbnail generation under way: its entry goes once the detached task
/// finishes or unwinds.
struct ThumbnailingGuard {
    thumbnailing: Arc<Thumbnailing>,
    key: (BlobRef, BlobPreview),
}

impl Drop for ThumbnailingGuard {
    fn drop(&mut self) {
        self.thumbnailing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.key);
    }
}

/// `bytes` with their name. Hashing an upload of 25 MiB takes tens of
/// milliseconds, which would hold an async thread that long.
async fn with_name(bytes: Bytes) -> Result<(Bytes, BlobRef), ObjectError> {
    let named = tokio::task::spawn_blocking(move || {
        let blob = BlobRef::of(&bytes);
        (bytes, blob)
    })
    .await?;
    Ok(named)
}

/// The namespace as a session reaches it through its tree store: the
/// conversation owner's, where a tool's medium is stored as its result enters
/// the transcript and the replayed media are read back.
impl BlobStore for UserBlobs {
    fn put(&self, bytes: B64Bytes) -> LocalBoxFuture<'_, Result<BlobRef, StoreError>> {
        Box::pin(async move {
            UserBlobs::put(self, bytes.into_bytes())
                .await
                .map_err(|error| StoreError::Failed(error.to_string()))
        })
    }

    fn get<'a>(
        &'a self,
        blob: &'a BlobRef,
    ) -> LocalBoxFuture<'a, Result<Option<B64Bytes>, StoreError>> {
        Box::pin(async move {
            let bytes = UserBlobs::get(self, blob)
                .await
                .map_err(|error| StoreError::Failed(error.to_string()))?;
            Ok(bytes.map(B64Bytes::from))
        })
    }

    fn get_within<'a>(
        &'a self,
        blob: &'a BlobRef,
        limit: u64,
    ) -> LocalBoxFuture<'a, Result<BlobRead, StoreError>> {
        Box::pin(async move {
            let Some(size) = UserBlobs::head_size(self, blob)
                .await
                .map_err(|error| StoreError::Failed(error.to_string()))?
            else {
                return Ok(BlobRead::Missing);
            };
            if size > limit {
                return Ok(BlobRead::TooLarge);
            }
            let Some(bytes) = UserBlobs::get(self, blob)
                .await
                .map_err(|error| StoreError::Failed(error.to_string()))?
            else {
                return Ok(BlobRead::Missing);
            };
            if bytes.len() as u64 > limit {
                return Ok(BlobRead::TooLarge);
            }
            Ok(BlobRead::Bytes(B64Bytes::from(bytes)))
        })
    }
}
