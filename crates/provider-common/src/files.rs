//! The media an entry's vendor holds as files, so that a request names one by
//! its ID where it would carry the bytes again.
//!
//! ```text
//! request 1   … picture (base64) …      answered: a copy goes to the Files API
//! request 2   … {"file_id": "…"} …
//! ```
//!
//! - **What is new in a request goes as bytes**, and once the vendor began to
//!   answer, a copy of it goes up. No request waits for that: one sent before
//!   the copy is there carries the bytes again.
//! - **What an earlier request carried** is named. Where no copy of it is there
//!   or on its way, such as after a restart, on another model's entry or when
//!   its file ended, it goes up before the request, so that a conversation with
//!   many pictures never has to cross in one request. A medium the vendor
//!   processes first, such as a video at Google, is the exception: it goes as a
//!   new one does.
//! - A vendor caches a prompt by the form its media have in it, so a medium
//!   that changes its form costs the cache from there on. A new one changes it
//!   once, with the next request, when little follows it.
//! - The vendor deletes each file when its time is over. An ID is written only
//!   while more than [`MARGIN`] is left of it, so a file outlives the request.
//! - A refused request that named a file goes again with the bytes
//!   (`crates/provider-common/src/sending.rs`). When that passes, a file was
//!   the reason, such as one deleted by hand, and what the request named goes
//!   as bytes for a while ([`RETRY_AFTER`]).
//!
//! The table is in memory alone: a transcript holds the bytes, and a restarted
//! server uploads them again. Each entry's provider has its own ([`Files`]),
//! with the key its uploads and its requests share, and gives it the upload of
//! its vendor's API ([`Upload`]).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures_util::future::BoxFuture;
use futures_util::{StreamExt as _, TryStreamExt as _};
use http::StatusCode;
use jush_shared_types::{Clock, Timestamp};
use serde::de::DeserializeOwned;
use sha2::{Digest as _, Sha256};
use tokio::task::JoinHandle;
use tracing::Instrument as _;

use crate::{InferenceItem, MediaBytes, ProviderHttp, RequestBuilder, refusal_words};

/// How much of a file's time must be left for a request to name it: more than
/// the longest answer takes.
const MARGIN: Duration = Duration::from_secs(60 * 60);

/// How long a medium whose upload failed, or whose file the vendor refused,
/// goes as bytes before a copy of it goes up again.
const RETRY_AFTER: Duration = Duration::from_secs(600);

/// How long an upload may take before its medium goes as bytes: a request may
/// wait for it, and a connection may die without a word.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);

/// How many uploads of an entry's request run at once: more would share the
/// same link, and meet the vendor's limit of requests.
const UPLOADS_AT_ONCE: usize = 8;

/// An upload to a vendor's Files API.
pub trait Upload: Send + Sync + 'static {
    /// Whether a request may name a file of `media_type`.
    fn takes(&self, media_type: &str) -> bool;

    /// Whether the vendor processes a file of `media_type` before a request may
    /// name it, for as long as it likes.
    fn processes(&self, _media_type: &str) -> bool {
        false
    }

    /// Uploads `medium`, and answers once a request may name its file; or why
    /// not, in words for the log.
    fn upload<'a>(&'a self, http: &'a ProviderHttp, medium: &'a MediaBytes) -> BoxFuture<'a, Result<UploadedFile, String>>;
}

/// A file the vendor holds.
#[derive(Debug, Clone)]
pub struct UploadedFile {
    /// What a request names it by: an ID, or an address at Google.
    pub id: String,
    /// How long a request may name it, from its upload on.
    pub lives: Duration,
}

/// What the Files API of the vendor `label` names answers `request` with; or
/// why not, in words.
pub async fn answer<T: DeserializeOwned>(request: RequestBuilder, label: &str) -> Result<T, String> {
    let response = request.send().await.map_err(|error| error.without_url().to_string())?;
    if !response.status().is_success() {
        return Err(refusal_words(response, label).await);
    }
    let body = response.bytes().await.map_err(|error| error.without_url().to_string())?;
    serde_json::from_slice(&body).map_err(|error| error.to_string())
}

/// The digest of a medium's type and bytes.
type Key = [u8; 32];

fn key(medium: &MediaBytes) -> Key {
    Sha256::new()
        .chain_update(medium.media_type.as_bytes())
        .chain_update([0])
        .chain_update(&medium.data)
        .finalize()
        .into()
}

enum State {
    Uploading,
    Held { id: String, until: Timestamp },
    /// It goes as bytes until then.
    Refused { until: Timestamp },
}

/// The files of an entry, shared by its sessions.
pub struct Files {
    upload: Box<dyn Upload>,
    clock: Arc<dyn Clock>,
    states: Mutex<HashMap<Key, State>>,
}

impl Files {
    pub fn new(upload: impl Upload, clock: Arc<dyn Clock>) -> Arc<Self> {
        Arc::new(Self {
            upload: Box::new(upload),
            clock,
            states: Mutex::default(),
        })
    }

    /// Uploads what the vendor does not hold of `media`, and waits for it.
    /// Answers whether a request may name more of them now. The uploads go on
    /// by themselves when it is dropped.
    pub(crate) async fn hold(self: &Arc<Self>, media: HashMap<Key, MediaBytes>, http: &ProviderHttp) -> bool {
        let keys: Vec<Key> = media.keys().copied().collect();
        let Some(uploads) = self.copy(media, http) else {
            return false;
        };
        // A panicked one left its media to the request, as bytes.
        let _ = uploads.await;
        let states = self.states();
        keys.iter().any(|key| matches!(states.get(key), Some(State::Held { .. })))
    }

    /// Uploads what the vendor does not hold of `media`, on a task of its own,
    /// which outlives the session; none when there is nothing to upload.
    fn copy(self: &Arc<Self>, media: HashMap<Key, MediaBytes>, http: &ProviderHttp) -> Option<JoinHandle<()>> {
        let waiting: Vec<_> = {
            let now = self.clock.now();
            let mut states = self.states();
            states.retain(|_, state| match state {
                State::Uploading => true,
                State::Held { until, .. } | State::Refused { until } => now < *until,
            });
            let waiting: Vec<_> = media
                .into_iter()
                .filter(|(key, _)| match states.get(key) {
                    None => true,
                    Some(State::Held { until, .. }) => !self.outlives(*until),
                    Some(State::Uploading | State::Refused { .. }) => false,
                })
                .collect();
            states.extend(waiting.iter().map(|(key, _)| (*key, State::Uploading)));
            waiting
        };
        if waiting.is_empty() {
            return None;
        }
        let batch = Batch {
            files: self.clone(),
            keys: waiting.iter().map(|(key, _)| *key).collect(),
        };
        let http = http.clone();
        let uploads = async move {
            // The first that fails ends the batch: the vendor may refuse the
            // others for the same reason.
            let _ = futures_util::stream::iter(waiting)
                .map(Ok)
                .try_for_each_concurrent(UPLOADS_AT_ONCE, |(key, medium)| batch.files.copy_one(&http, key, medium))
                .await;
        };
        // Its lines name the entry and the conversation, as the request's do.
        Some(tokio::spawn(uploads.in_current_span()))
    }

    async fn copy_one(&self, http: &ProviderHttp, key: Key, medium: MediaBytes) -> Result<(), ()> {
        let started = self.clock.now();
        let uploading = tokio::time::timeout(UPLOAD_TIMEOUT, self.upload.upload(http, &medium));
        match uploading.await.unwrap_or_else(|_| Err("it took too long".to_owned())) {
            Ok(file) => {
                let until = later(started, file.lives);
                self.states().insert(key, State::Held { id: file.id, until });
                Ok(())
            }
            Err(error) => {
                tracing::info!(
                    event = "file.upload_failed",
                    bytes = medium.data.len(),
                    media_type = medium.media_type,
                    error,
                    "a request's media stay in it as bytes"
                );
                Err(())
            }
        }
    }

    /// Whether a file that ends at `until` outlives a request sent now.
    fn outlives(&self, until: Timestamp) -> bool {
        self.after(MARGIN) < until
    }

    fn after(&self, wait: Duration) -> Timestamp {
        later(self.clock.now(), wait)
    }

    fn states(&self) -> MutexGuard<'_, HashMap<Key, State>> {
        self.states.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The uploads of one request. What none of them brought to an end goes as
/// bytes for a while, so that no request waits for it for good.
struct Batch {
    files: Arc<Files>,
    keys: Vec<Key>,
}

impl Drop for Batch {
    fn drop(&mut self) {
        let until = self.files.after(RETRY_AFTER);
        let mut states = self.files.states();
        for key in &self.keys {
            if let Some(state @ State::Uploading) = states.get_mut(key) {
                *state = State::Refused { until };
            }
        }
    }
}

/// Where a medium's bytes lie: copies of one share them.
fn address(medium: &MediaBytes) -> usize {
    medium.data.as_bytes().as_ptr().addr()
}

fn later(time: Timestamp, by: Duration) -> Timestamp {
    time.to_jiff().checked_add(by).map_or(time, Timestamp::truncate)
}

/// What the encoding of one request named, and what it had to carry: the
/// encoder alone knows, which leaves out some media, such as those of another
/// vendor's calls.
pub struct Named {
    files: Option<Arc<Files>>,
    /// Where the bytes lie of what an earlier request carried.
    old: HashSet<usize>,
    named: RefCell<Vec<Key>>,
    carried: RefCell<HashMap<Key, Carried>>,
}

struct Carried {
    medium: MediaBytes,
    old: bool,
}

impl Named {
    /// For a request that names the files of `files`, and whose first items,
    /// `old`, an earlier one carried. Without files, every medium goes as
    /// bytes.
    pub(crate) fn new(files: Option<Arc<Files>>, old: &[InferenceItem]) -> Self {
        let old = if files.is_some() { old } else { &[] };
        Self {
            files,
            old: old.iter().flat_map(InferenceItem::media).map(address).collect(),
            named: RefCell::default(),
            carried: RefCell::default(),
        }
    }

    /// The ID the request names `medium` by, one of its items'; none when it
    /// carries the bytes.
    pub fn id(&self, medium: &MediaBytes) -> Option<String> {
        let files = self.files.as_ref().filter(|files| files.upload.takes(&medium.media_type))?;
        let key = key(medium);
        let held = match files.states().get(&key) {
            Some(State::Held { id, until }) if files.outlives(*until) => Some(id.clone()),
            _ => None,
        };
        match &held {
            Some(_) => self.named.borrow_mut().push(key),
            None => {
                let old = self.old.contains(&address(medium));
                self.carried
                    .borrow_mut()
                    .entry(key)
                    .and_modify(|carried| carried.old |= old)
                    .or_insert_with(|| Carried { medium: medium.clone(), old });
            }
        }
        held
    }

    /// What the request carries though an earlier one did, and which goes up
    /// before it.
    pub(crate) fn late(&self) -> HashMap<Key, MediaBytes> {
        let Some(files) = &self.files else {
            return HashMap::new();
        };
        let carried = self.carried.borrow();
        let late = carried.iter().filter(|(_, carried)| carried.old && !files.upload.processes(&carried.medium.media_type));
        late.map(|(key, carried)| (*key, carried.medium.clone())).collect()
    }

    /// Whether a file the request named may be why the vendor refused it with
    /// `status`: a vendor answers a file it does not have, or does not take
    /// there, with one of these.
    pub(crate) fn may_be_why(&self, status: StatusCode) -> bool {
        !self.named.borrow().is_empty()
            && matches!(
                status,
                StatusCode::BAD_REQUEST
                    | StatusCode::FORBIDDEN
                    | StatusCode::NOT_FOUND
                    | StatusCode::UNPROCESSABLE_ENTITY
            )
    }

    /// The request passed with the bytes of what it named here: these go as
    /// bytes for a while.
    pub(crate) fn refused(self) {
        let Some(files) = self.files else { return };
        let named = self.named.take();
        tracing::info!(
            event = "file.refused",
            files = named.len(),
            "a request that named files was refused, and passed with their bytes"
        );
        let until = files.after(RETRY_AFTER);
        files.states().extend(named.into_iter().map(|key| (key, State::Refused { until })));
    }

    /// The vendor began to answer the request, one of a conversation that goes
    /// on: a copy of each medium it carried goes up.
    pub(crate) fn answered(self, http: &ProviderHttp) {
        if let Some(files) = self.files {
            let carried = self.carried.take().into_iter();
            files.copy(carried.map(|(key, carried)| (key, carried.medium)).collect(), http);
        }
    }
}
