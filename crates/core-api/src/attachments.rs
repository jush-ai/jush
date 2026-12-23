//! Attachment uploads:
//!
//! - `POST /api/attachments?name=&sha256=`: deduplication probe (empty body) or
//!   single-request upload for small files and older pages (up to
//!   [`LEGACY_SINGLE_UPLOAD_MAX_BYTES`]).
//! - `POST /api/attachments/uploads?name=&sha256=`: starts a chunked, resumable
//!   upload of any size, backed by streaming multipart object writes.
//! - `PUT /api/attachments/uploads/{id}`: appends one chunk (at most
//!   [`UPLOAD_CHUNK_BYTES`]) with `Upload-Offset` and `Upload-Complete`
//!   (`?0` / `?1`), matching runner pipe uploads.
//! - `HEAD /api/attachments/uploads/{id}`: reports the accepted `Upload-Offset`
//!   so an interrupted chunk resumes cleanly.
//! - `DELETE /api/attachments/uploads/{id}`: cancels and aborts an in-flight
//!   upload.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::{Duration, Instant};

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Request, State};
use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse as _, Response};
use futures_util::StreamExt as _;
use garde::Validate as _;
use jush_core_blobs::blobs::{BlobUpload, BlobUploadOutcome};
use jush_core::services::CoreServices;
use jush_core::uploads::record_upload;
use jush_shared_types::BlobRef;
use jush_web_api_protocol::attachments::{
    AttachmentAnswer, AttachmentCheckAnswer, AttachmentDto, AttachmentUploadAnswer,
    AttachmentUploadQuery, LEGACY_SINGLE_UPLOAD_MAX_BYTES, UPLOAD_CHUNK_BYTES, UPLOAD_COMPLETE,
    UPLOAD_OFFSET, UploadQuery,
};
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::ids::UserId;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::body::{read_within, stall_bounded};
use crate::error::ApiError;
use crate::caller::Principal;
use crate::query::QueryParams;

/// How long an in-flight chunked upload stays open with no chunk arriving
/// before its multipart upload is aborted and freed.
const UPLOAD_IDLE_EXPIRY: Duration = Duration::from_secs(10 * 60);

/// How often the background reaper checks for idle chunked uploads.
const UPLOAD_REAP_INTERVAL: Duration = Duration::from_secs(60);

/// The route's body limit for single-shot `POST /api/attachments`.
pub(crate) const BODY_LIMIT: usize = LEGACY_SINGLE_UPLOAD_MAX_BYTES;

/// The route's body limit for one chunk of `PUT /api/attachments/uploads/{id}`.
pub(crate) const CHUNK_BODY_LIMIT: usize = UPLOAD_CHUNK_BYTES as usize;

#[derive(Default)]
struct UploadRegistry {
    closed: bool,
    sessions: HashMap<String, Arc<Mutex<Option<PendingUpload>>>>,
}

/// In-flight chunked uploads across all users, each locked individually so
/// chunks for different uploads run in parallel while retries on one serialize.
///
/// [`AttachmentUploads::abort_all`] closes admission before draining so a
/// concurrent `start_upload` finishing `begin_upload` during shutdown aborts
/// immediately instead of inserting an orphaned session.
#[derive(Default)]
pub struct AttachmentUploads {
    registry: StdMutex<UploadRegistry>,
}

struct PendingUpload {
    owner: UserId,
    name: String,
    sent_media_type: String,
    sha256: BlobRef,
    last_activity: Instant,
    upload: BlobUpload,
}

impl AttachmentUploads {
    fn is_closed(&self) -> bool {
        self.registry
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .closed
    }

    fn insert(&self, id: String, upload: PendingUpload) -> Result<(), PendingUpload> {
        let mut registry = self
            .registry
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if registry.closed {
            return Err(upload);
        }
        registry
            .sessions
            .insert(id, Arc::new(Mutex::new(Some(upload))));
        Ok(())
    }

    fn get(&self, id: &str) -> Option<Arc<Mutex<Option<PendingUpload>>>> {
        self.registry
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .sessions
            .get(id)
            .cloned()
    }

    fn remove(&self, id: &str) -> Option<Arc<Mutex<Option<PendingUpload>>>> {
        self.registry
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .sessions
            .remove(id)
    }

    /// Aborts any chunked upload that has seen no chunk for [`UPLOAD_IDLE_EXPIRY`].
    async fn reap_idle(&self) {
        let now = Instant::now();
        let entries: Vec<(String, Arc<Mutex<Option<PendingUpload>>>)> = self
            .registry
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .sessions
            .iter()
            .map(|(id, slot)| (id.clone(), slot.clone()))
            .collect();
        for (id, slot) in entries {
            let Ok(mut guard) = slot.try_lock() else {
                continue;
            };
            let expired = guard
                .as_ref()
                .is_some_and(|pending| now.saturating_duration_since(pending.last_activity) >= UPLOAD_IDLE_EXPIRY);
            if expired {
                let taken = guard.take();
                drop(guard);
                self.remove(&id);
                if let Some(pending) = taken {
                    if let Err(error) = pending.upload.abort().await {
                        tracing::warn!(
                            event = "attachment_upload.abort_failed",
                            upload = id,
                            error = %error,
                            "aborting an idle chunked upload failed"
                        );
                    }
                }
            }
        }
    }

    /// Closes admission and aborts every remaining chunked upload during
    /// graceful shutdown.
    async fn abort_all(&self) {
        let entries: Vec<(String, Arc<Mutex<Option<PendingUpload>>>)> = {
            let mut registry = self
                .registry
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            registry.closed = true;
            registry.sessions.drain().collect()
        };
        for (id, slot) in entries {
            let taken = slot.lock().await.take();
            if let Some(pending) = taken {
                if let Err(error) = pending.upload.abort().await {
                    tracing::warn!(
                        event = "attachment_upload.abort_failed",
                        upload = id,
                        error = %error,
                        "aborting a chunked upload on shutdown failed"
                    );
                }
            }
        }
    }
}

/// Aborts each chunked upload of `uploads` that goes idle, until `stop`,
/// and then every one left.
pub async fn reap_uploads(uploads: Arc<AttachmentUploads>, stop: CancellationToken) {
    let mut interval = tokio::time::interval(UPLOAD_REAP_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    interval.tick().await;
    loop {
        tokio::select! {
            () = stop.cancelled() => {
                uploads.abort_all().await;
                break;
            }
            _ = interval.tick() => uploads.reap_idle().await,
        }
    }
}

fn too_large() -> ApiError {
    ApiError::new(
        StatusCode::PAYLOAD_TOO_LARGE,
        ErrorCode::TooLarge,
        format!("A single-request upload is at most {LEGACY_SINGLE_UPLOAD_MAX_BYTES} bytes"),
    )
    .with_param("limitBytes", LEGACY_SINGLE_UPLOAD_MAX_BYTES)
}

fn chunk_too_large() -> ApiError {
    ApiError::new(
        StatusCode::PAYLOAD_TOO_LARGE,
        ErrorCode::TooLarge,
        format!("One upload chunk is at most {CHUNK_BODY_LIMIT} bytes"),
    )
    .with_param("limitBytes", CHUNK_BODY_LIMIT)
}

fn no_such_upload() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, ErrorCode::NotFound, "No such upload")
}

fn upload_offset_header(offset: u64) -> (HeaderName, HeaderValue) {
    (
        HeaderName::from_static(UPLOAD_OFFSET),
        HeaderValue::from(offset),
    )
}

/// The media type `headers` send the upload's bytes as: one `type/subtype`,
/// with its parameters. A `multipart/*` form is an envelope, not a file's
/// bytes.
fn sent_media_type(headers: &HeaderMap) -> Result<String, ApiError> {
    let refused =
        || ApiError::invalid_body("Send the file's bytes with its media type as Content-Type");
    let value = headers.get(CONTENT_TYPE).ok_or_else(refused)?;
    let media_type: mime::Mime = value
        .to_str()
        .map_err(|_| refused())?
        .parse()
        .map_err(|_| refused())?;
    if media_type.type_() == mime::MULTIPART {
        return Err(refused());
    }
    Ok(media_type.to_string())
}

pub(crate) async fn upload(
    State(services): State<Arc<CoreServices>>,
    Principal(user): Principal,
    QueryParams(query): QueryParams<UploadQuery>,
    request: Request,
) -> Result<Response, ApiError> {
    query
        .validate()
        .map_err(|report| ApiError::invalid_query(format!("name: {report}")))?;
    let sent = sent_media_type(request.headers())?;
    // The body is read only after the checks above, so a refusal of the
    // query or the media type, or of a declared length over the limit,
    // comes before a byte of it.
    let bytes = read_within(request, &services, BODY_LIMIT, too_large).await?;
    let blobs = services.blobs.for_user(&user);
    let uploaded = async |opening: Bytes, size_bytes: u64, sha256, deduplicated: bool| {
        record(&services, &user, &query.name, &sent, &opening, size_bytes, sha256, deduplicated).await
    };
    match (bytes.is_empty(), query.sha256.clone()) {
        (true, None) => Err(ApiError::invalid_body("An upload holds at least one byte")),
        // No bytes travel for a blob the caller holds already; only the
        // caller's own namespace is asked, and only its opening is read.
        // A blob it does not hold is an answer too, with no upload.
        (true, Some(sha256)) => Ok(match blobs.claim_opening(&sha256).await? {
            Some(held) => {
                let attachment = uploaded(held.bytes, held.size, sha256, true).await?;
                let answer = AttachmentCheckAnswer { attachment: Some(attachment) };
                (StatusCode::CREATED, Json(answer)).into_response()
            }
            None => {
                let answer = AttachmentCheckAnswer { attachment: None };
                (StatusCode::OK, Json(answer)).into_response()
            }
        }),
        (false, Some(sha256)) => {
            if !blobs.put_named(bytes.clone(), &sha256).await? {
                return Err(ApiError::invalid_body(
                    "The bytes do not have the SHA-256 the request named",
                ));
            }
            let size = bytes.len() as u64;
            let attachment = uploaded(bytes, size, sha256, false).await?;
            Ok((StatusCode::CREATED, Json(AttachmentAnswer { attachment })).into_response())
        }
        (false, None) => {
            let sha256 = blobs.put(bytes.clone()).await?;
            let size = bytes.len() as u64;
            let attachment = uploaded(bytes, size, sha256, false).await?;
            Ok((StatusCode::CREATED, Json(AttachmentAnswer { attachment })).into_response())
        }
    }
}

/// `POST /api/attachments/uploads?name=&sha256=`: starts a chunked resumable
/// upload targeting `blobs/<user>/<sha256>`, or records it at once if the
/// user's blobs already hold `sha256`.
pub(crate) async fn start_upload(
    State(services): State<Arc<CoreServices>>,
    State(uploads): State<Arc<AttachmentUploads>>,
    Principal(user): Principal,
    QueryParams(query): QueryParams<AttachmentUploadQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    query
        .validate()
        .map_err(|report| ApiError::invalid_query(format!("{report}")))?;
    let sent = sent_media_type(&headers)?;
    let blobs = services.blobs.for_user(&user);
    if let Some(held) = blobs.claim_opening(&query.sha256).await? {
        let attachment = record(
            &services,
            &user,
            &query.name,
            &sent,
            &held.bytes,
            held.size,
            query.sha256,
            true,
        )
        .await?;
        let answer = AttachmentUploadAnswer::Done { attachment };
        return Ok((StatusCode::CREATED, Json(answer)).into_response());
    }
    if uploads.is_closed() {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::BackendClosing,
            "The server is shutting down",
        ));
    }
    let upload = blobs.begin_upload(&query.sha256, query.size).await?;
    let id = uuid::Uuid::new_v4().simple().to_string();
    if let Err(pending) = uploads.insert(
        id.clone(),
        PendingUpload {
            owner: user,
            name: query.name,
            sent_media_type: sent,
            sha256: query.sha256,
            last_activity: Instant::now(),
            upload,
        },
    ) {
        let _ = pending.upload.abort().await;
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::BackendClosing,
            "The server is shutting down",
        ));
    }
    let answer = AttachmentUploadAnswer::Pending {
        id,
        chunk_bytes: UPLOAD_CHUNK_BYTES,
    };
    Ok((StatusCode::CREATED, [upload_offset_header(0)], Json(answer)).into_response())
}

/// `PUT /api/attachments/uploads/{id}`: streams one chunk into the in-flight
/// multipart upload and finalizes it when `Upload-Complete: ?1`.
pub(crate) async fn upload_chunk(
    State(services): State<Arc<CoreServices>>,
    State(uploads): State<Arc<AttachmentUploads>>,
    Principal(user): Principal,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, ApiError> {
    let offset = headers
        .get(UPLOAD_OFFSET)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .ok_or_else(|| ApiError::invalid_body("Missing or invalid Upload-Offset header"))?;
    let complete = match headers.get(UPLOAD_COMPLETE).and_then(|v| v.to_str().ok()) {
        Some("?1") => true,
        Some("?0") | None => false,
        Some(_) => return Err(ApiError::invalid_body("Upload-Complete must be ?0 or ?1")),
    };
    let declared = headers
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    if declared.is_some_and(|length| length > CHUNK_BODY_LIMIT as u64) {
        return Err(chunk_too_large());
    }

    let slot = uploads.get(&id).ok_or_else(no_such_upload)?;
    let mut guard = slot.lock().await;
    let Some(pending) = guard.as_mut() else {
        return Err(no_such_upload());
    };
    if pending.owner != user {
        return Err(no_such_upload());
    }
    let taken = pending.upload.written();
    if offset != taken {
        return Ok((StatusCode::CONFLICT, [upload_offset_header(taken)]).into_response());
    }
    pending.last_activity = Instant::now();

    let stalled = Arc::new(AtomicBool::new(false));
    let mut stream = stall_bounded(body, stalled.clone()).into_data_stream();
    let mut chunk_bytes = 0_usize;
    while let Some(next) = stream.next().await {
        let bytes = match next {
            Ok(bytes) => bytes,
            Err(_) if stalled.load(Ordering::Relaxed) => {
                return Err(ApiError::new(
                    StatusCode::REQUEST_TIMEOUT,
                    ErrorCode::TransferStalled,
                    "Nothing of the request body arrived for a minute",
                ));
            }
            Err(error) => {
                return Err(ApiError::invalid_body(format!(
                    "Reading upload chunk failed: {error}"
                )));
            }
        };
        let next_total = chunk_bytes.saturating_add(bytes.len());
        if next_total > CHUNK_BODY_LIMIT {
            return Err(chunk_too_large());
        }
        chunk_bytes = next_total;
        if let Err(error) = pending.upload.write(bytes).await {
            // A failed async multipart write invalidates the underlying
            // WriteMultipart; remove and abort the session so a retry starts
            // fresh instead of resuming past a missing part.
            let failed = guard.take();
            drop(guard);
            uploads.remove(&id);
            if let Some(failed) = failed {
                let _ = failed.upload.abort().await;
            }
            return Err(error.into());
        }
        pending.last_activity = Instant::now();
    }

    if !complete {
        if chunk_bytes == 0 {
            return Err(ApiError::invalid_body("A chunk holds at least one byte"));
        }
        let next_offset = pending.upload.written();
        return Ok((StatusCode::NO_CONTENT, [upload_offset_header(next_offset)]).into_response());
    }

    // Final chunk received intact: remove session and commit multipart upload.
    let pending = guard.take().expect("checked present above");
    drop(guard);
    uploads.remove(&id);

    match pending.upload.finish().await? {
        BlobUploadOutcome::Empty => {
            Err(ApiError::invalid_body("An upload holds at least one byte"))
        }
        BlobUploadOutcome::Mismatch => Err(ApiError::invalid_body(
            "The bytes do not have the SHA-256 the request named",
        )),
        BlobUploadOutcome::Stored { size, opening } => {
            let attachment = record(
                &services,
                &pending.owner,
                &pending.name,
                &pending.sent_media_type,
                &opening,
                size,
                pending.sha256,
                false,
            )
            .await?;
            Ok((StatusCode::CREATED, Json(AttachmentAnswer { attachment })).into_response())
        }
    }
}

/// `HEAD /api/attachments/uploads/{id}`: answers the byte offset accepted so far
/// so a browser resumes after a dropped connection.
pub(crate) async fn upload_status(
    State(uploads): State<Arc<AttachmentUploads>>,
    Principal(user): Principal,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let slot = uploads.get(&id).ok_or_else(no_such_upload)?;
    let mut guard = slot.lock().await;
    let Some(pending) = guard.as_mut() else {
        return Err(no_such_upload());
    };
    if pending.owner != user {
        return Err(no_such_upload());
    }
    pending.last_activity = Instant::now();
    let offset = pending.upload.written();
    Ok((StatusCode::NO_CONTENT, [upload_offset_header(offset)]).into_response())
}

/// `DELETE /api/attachments/uploads/{id}`: aborts an in-flight chunked upload
/// and cleans up staged parts.
pub(crate) async fn cancel_upload(
    State(uploads): State<Arc<AttachmentUploads>>,
    Principal(user): Principal,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let Some(slot) = uploads.get(&id) else {
        return Ok(StatusCode::NO_CONTENT.into_response());
    };
    let mut guard = slot.lock().await;
    let Some(pending) = guard.as_ref() else {
        return Ok(StatusCode::NO_CONTENT.into_response());
    };
    if pending.owner != user {
        return Err(no_such_upload());
    }
    let taken = guard.take();
    drop(guard);
    uploads.remove(&id);
    if let Some(pending) = taken {
        let _ = pending.upload.abort().await;
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Records an upload of the page's (`record_upload`) and answers it.
async fn record(
    services: &CoreServices,
    user: &UserId,
    name: &str,
    sent: &str,
    opening: &[u8],
    size_bytes: u64,
    sha256: BlobRef,
    deduplicated: bool,
) -> Result<AttachmentDto, ApiError> {
    let store = services.vault.stores().store_of(user).await?;
    let record = record_upload(&store, name, sent, opening, size_bytes, sha256).await?;
    // The request's span names the user; no conversation holds the upload
    // until a message sends it.
    tracing::info!(
        event = "attachment.stored",
        attachment = %record.id,
        bytes = size_bytes,
        deduplicated,
        by = "page",
        "an upload of the page was stored"
    );
    Ok(AttachmentDto {
        id: record.id,
        media_type: record.media_type,
        size_bytes: record.size_bytes,
        sha256: record.sha256,
        created_at: record.created_at,
        snippet: record.snippet,
    })
}
