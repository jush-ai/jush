//! `GET /api/blobs/:sha256` (`crates/core-device-access/src/uploads.rs`): the
//! bytes a media reference names, from the caller's own namespace.
//!
//! - A name is a content hash, so the answer never changes and the user's
//!   browser keeps it for a year. The cache is private and varies by cookie,
//!   since the bytes are the caller's.
//! - A byte range is answered as `fs/raw` answers one: Safari plays a video
//!   only from a server that does.

use axum::body::Body;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, RawQuery, State};
use axum::http::header::{CACHE_CONTROL, RANGE, VARY};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::TryStreamExt as _;
use jush_core_blobs::blobs::UserBlobs;
use jush_core_device_access::transfer::RangeAnswer;
use jush_shared_types::BlobRef;
use jush_web_api_protocol::error::ErrorCode;

use crate::content::content_headers;
use crate::error::ApiError;
use crate::api::Api;
use crate::caller::CallerOf;

pub(crate) async fn blob(
    State(state): State<Api>,
    CallerOf(caller): CallerOf,
    name: Result<Path<String>, PathRejection>,
    RawQuery(query): RawQuery,
    request: HeaderMap,
) -> Result<Response, ApiError> {
    let user = caller.principal();
    // A name that is not a lowercase SHA-256 names no blob.
    let blob = name
        .ok()
        .and_then(|Path(name)| BlobRef::try_from(name).ok())
        .ok_or_else(no_such_blob)?;
    // A program's page reads the blobs its conversation names and those it
    // uploaded.
    if let Some(scope) = caller.scope() {
        let conversation = scope.conversation();
        let uploaded = state.page_uploads.holds(user, conversation, &blob);
        if !uploaded && !state.store(user).await?.conversation_names_blob(conversation.clone(), blob.clone()).await? {
            return Err(no_such_blob());
        }
    }
    let blobs = state.services.blobs.for_user(&user);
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
/// `type` asks for, and only the byte range the request asks for, without
/// buffering the whole blob in memory.
pub async fn stream_blob_answer(
    blobs: &UserBlobs,
    blob: &BlobRef,
    query: Option<&str>,
    request: &HeaderMap,
) -> Result<Option<Response>, ApiError> {
    let Some(size) = blobs.head_size(blob).await? else {
        return Ok(None);
    };
    // `type` asks to see the bytes as that media type, and is not validated:
    // one the page does not show in place leaves the blob a download.
    let requested = query.and_then(|query| {
        url::form_urlencoded::parse(query.as_bytes())
            .find(|(key, _)| key == "type")
            .map(|(_, media_type)| media_type.into_owned())
    });
    let range = request.get(RANGE).and_then(|value| value.to_str().ok());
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

fn no_such_blob() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, ErrorCode::NotFound, "No such blob")
}
