//! `GET /api/blobs/:sha256` (`crates/backend-device-access/src/uploads.rs`): the
//! bytes a media reference names, from the caller's own namespace.
//!
//! - A name is a content hash, so the answer never changes and the user's
//!   browser keeps it for a year. The cache is private and varies by cookie,
//!   since the bytes are the caller's.
//! - A byte range is answered as `fs/raw` answers one: Safari plays a video
//!   only from a server that does.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, RawQuery, State};
use axum::http::header::{CACHE_CONTROL, RANGE, VARY};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::TryStreamExt as _;
use jush_backend_blobs::blobs::UserBlobs;
use jush_backend_blobs::thumbnails::ThumbnailOutcome;
use jush_backend_device_access::transfer::RangeAnswer;
use jush_backend_user_shard::services::Services;
use jush_shared_types::BlobRef;
use jush_web_api_protocol::attachments::ThumbnailSize;
use jush_web_api_protocol::error::ErrorCode;

use super::content::content_headers;
use super::error::ApiError;
use super::gate::AuthUser;

pub(super) async fn blob(
    State(services): State<Arc<Services>>,
    AuthUser(user): AuthUser,
    name: Result<Path<String>, PathRejection>,
    RawQuery(query): RawQuery,
    request: HeaderMap,
) -> Result<Response, ApiError> {
    // A name that is not a lowercase SHA-256 names no blob.
    let blob = name
        .ok()
        .and_then(|Path(name)| BlobRef::try_from(name).ok())
        .ok_or_else(no_such_blob)?;
    let blobs = services.blobs.for_user(&user.id);
    let mut answer = stream_blob_answer(&blobs, &blob, query.as_deref(), &request)
        .await?
        .ok_or_else(no_such_blob)?;
    let headers = answer.headers_mut();
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=31536000, immutable"),
    );
    headers.insert(VARY, HeaderValue::from_static("Cookie"));
    Ok(answer)
}

/// Streams a blob as a blob route answers it: as the media type the query's
/// `type` asks for (or as a cached WebP thumbnail when `thumb` names a preset),
/// and only the byte range the request asks for, without buffering the whole
/// original blob in memory.
pub(super) async fn stream_blob_answer(
    blobs: &UserBlobs,
    blob: &BlobRef,
    query: Option<&str>,
    request: &HeaderMap,
) -> Result<Option<Response>, ApiError> {
    // `type` asks to see the bytes as that media type, and is not validated:
    // one the page does not show in place leaves the blob a download.
    let mut requested: Option<String> = None;
    let mut thumb_raw: Option<String> = None;
    if let Some(query) = query {
        for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
            if key == "type" && requested.is_none() {
                requested = Some(value.into_owned());
            } else if key == "thumb" && thumb_raw.is_none() {
                thumb_raw = Some(value.into_owned());
            }
        }
    }
    let thumb = match thumb_raw.as_deref() {
        None => None,
        Some(raw) => Some(ThumbnailSize::parse(raw).ok_or_else(|| {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                ErrorCode::InvalidQuery,
                "Unknown thumbnail size",
            )
        })?),
    };
    let range = request.get(RANGE).and_then(|value| value.to_str().ok());

    if let Some(preset) = thumb
        && can_thumbnail_requested_type(requested.as_deref())
    {
        match blobs.thumbnail(blob, preset).await? {
            ThumbnailOutcome::Missing => return Ok(None),
            ThumbnailOutcome::Ready(bytes) => {
                let part = RangeAnswer::of(range, bytes.len() as u64);
                let mut headers = content_headers(Some("image/webp"), false, None);
                headers.extend(part.headers());
                return Ok(Some(match part.part_of(&bytes) {
                    Some(body) => (part.status(), headers, Body::from(body)).into_response(),
                    None => (part.status(), headers).into_response(),
                }));
            }
            ThumbnailOutcome::Fallback => {}
        }
    }

    let Some(size) = blobs.head_size(blob).await? else {
        return Ok(None);
    };
    let part = RangeAnswer::of(range, size);
    let mut headers = content_headers(requested.as_deref(), false, None);
    headers.extend(part.headers());
    let Some(byte_range) = part.range() else {
        return Ok(Some((part.status(), headers).into_response()));
    };
    let start = byte_range.offset;
    let end = byte_range
        .length
        .map_or(size, |length| start.saturating_add(length))
        .min(size);
    if start >= end {
        return Ok(Some((part.status(), headers).into_response()));
    }
    let Some(opened) = blobs.open_range(blob, start..end).await? else {
        return Ok(None);
    };
    let body = Body::from_stream(
        opened
            .stream
            .map_err(|error| std::io::Error::other(error.to_string())),
    );
    Ok(Some((part.status(), headers, body).into_response()))
}

fn can_thumbnail_requested_type(requested: Option<&str>) -> bool {
    match requested {
        None => true,
        Some(media_type) => {
            let bare = media_type.split(';').next().unwrap_or(media_type).trim();
            let lowered = bare.to_ascii_lowercase();
            lowered.starts_with("image/") && lowered != "image/svg+xml"
        }
    }
}

fn no_such_blob() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, ErrorCode::NotFound, "No such blob")
}
