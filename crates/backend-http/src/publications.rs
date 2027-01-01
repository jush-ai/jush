//! The user's publications (`crates/backend-user-shard/src/shard/publications.rs`).
//!
//! - `GET /p/<name>-<key>/<path>` serves a published file to whoever has the
//!   address: no session gate, the key its only key. Every miss is the same
//!   404, so an answer tells nothing of what exists.
//! - The routes under `/api/publications` are Settings › Published's, each in
//!   the caller's shard. A change reaches the caller's pages as the
//!   `publications` part.
//!
//! A published file is served from the product's own origin, and anyone may
//! have written it. [`sandboxed`] stands over the whole public route so that
//! nothing of it, an SVG opened by itself or an error included, runs with that
//! origin.

use axum::Json;
use axum::extract::{Path, RawQuery, State};
use axum::http::header::{
    ACCESS_CONTROL_ALLOW_ORIGIN, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_SECURITY_POLICY, CONTENT_TYPE, IF_RANGE,
    LOCATION, RANGE, REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum_extra::headers::{ETag, HeaderMapExt as _, IfNoneMatch};
use jush_backend_database::publications::{PublicationRecord, PublishedFile};
use jush_backend_user_shard::shard::publications::{INDEX, KEY_CHARS, PublicationError, entry};
use jush_shared_types::HTML_SANDBOX;
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::ids::{PublicationId, PublicationKey};
use jush_web_api_protocol::publications::{
    PublicationAnswer, PublicationList, PublicationRestore, PublicationVersions,
};
use percent_encoding::utf8_percent_encode;
use sha2::{Digest as _, Sha256};

use super::AppState;
use super::blobs::stream_blob_answer;
use super::body::JsonBody;
use super::error::ApiError;
use super::gate::AuthUser;
use super::html_view::NAME;

/// What a browser sends with its request for a service worker's script.
const SERVICE_WORKER: HeaderName = HeaderName::from_static("service-worker");

/// A PDF's policy: Safari shows none in a sandbox, and a PDF's scripts never
/// leave its viewer.
const PDF_POLICY: &str = "default-src 'none'; style-src 'unsafe-inline'";

/// `GET /p/:site` and `GET /p/:site/`: on to what the address leads to.
pub(super) async fn serve_root(
    State(state): State<AppState>,
    Path(site): Path<String>,
    query: RawQuery,
    request: HeaderMap,
) -> Result<Response, ApiError> {
    serve(State(state), Path((site, String::new())), query, request).await
}

/// `GET /p/:site/*path`.
pub(super) async fn serve(
    State(state): State<AppState>,
    Path((site, path)): Path<(String, String)>,
    RawQuery(query): RawQuery,
    request: HeaderMap,
) -> Result<Response, ApiError> {
    // A worker of the product's origin would answer for the product's pages.
    if request.contains_key(SERVICE_WORKER) {
        return Err(no_such_file());
    }
    let publication = publication(&state, &site).await?;
    let files = &publication.current.files;
    if let Some(file) = files.iter().find(|file| file.path == path) {
        return answer(&state, &publication, file, request).await;
    }
    // A directory's address goes on to its page's, whose name has an
    // extension: the service worker of a page opened before publications were
    // known takes HTML at an address without one for the app's own page.
    let leads_to = match path.trim_end_matches('/') {
        "" => entry(files).map(str::to_owned),
        directory => Some(format!("{directory}/{INDEX}")).filter(|index| files.iter().any(|file| file.path == *index)),
    };
    let leads_to = leads_to.ok_or_else(no_such_file)?;
    let encoded: Vec<String> = leads_to.split('/').map(|name| utf8_percent_encode(name, NAME).to_string()).collect();
    let query = query.map(|query| format!("?{query}")).unwrap_or_default();
    let location = format!("/p/{}/{}{query}", utf8_percent_encode(&site, NAME), encoded.join("/"));
    let location = HeaderValue::from_str(&location).expect("an encoded path and a request's query are a header value");
    Ok((StatusCode::TEMPORARY_REDIRECT, [(LOCATION, location)]).into_response())
}

/// The publication whose address holds `site`, its name and its key.
async fn publication(state: &AppState, site: &str) -> Result<PublicationRecord, ApiError> {
    let split = site.len().checked_sub(KEY_CHARS).filter(|at| site.is_char_boundary(*at)).ok_or_else(no_such_file)?;
    let (name, key) = site.split_at(split);
    let key = PublicationKey::try_from(key.to_owned()).map_err(|_| no_such_file())?;
    let found = state.services.control.publication(key).await?;
    found.filter(|found| name.strip_suffix('-') == Some(&found.name)).ok_or_else(no_such_file)
}

/// Serves `file` as it is, or says that the reader has it already.
async fn answer(
    state: &AppState,
    publication: &PublicationRecord,
    file: &PublishedFile,
    mut request: HeaderMap,
) -> Result<Response, ApiError> {
    // Of the type too, which may change while the bytes stay.
    let digest = Sha256::digest(format!("{} {}", file.blob, file.media_type));
    let etag: ETag = format!("\"{digest:x}\"").parse().expect("a quoted hex digest is an entity tag");
    let held = request.typed_get::<IfNoneMatch>().is_some_and(|held| !held.precondition_passes(&etag));
    let mut response = if held {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        // A part of another version would be joined to this one's.
        if request.get(IF_RANGE).is_some_and(|known| known.as_bytes() != format!("\"{digest:x}\"").as_bytes()) {
            request.remove(RANGE);
        }
        let blobs = state.services.blobs.for_user(&publication.owner);
        stream_blob_answer(&blobs, &file.blob, None, &request).await?.ok_or_else(no_such_file)?
    };
    let headers = response.headers_mut();
    headers.remove(CONTENT_DISPOSITION);
    if !held {
        let media_type = HeaderValue::from_str(&file.media_type).map_err(|_| no_such_file())?;
        headers.insert(CONTENT_TYPE, media_type);
    }
    headers.typed_insert(etag);
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    // Of the 304 too, whose headers a browser puts in place of those it kept.
    let essence = file.media_type.split(';').next().unwrap_or_default().trim();
    if essence.eq_ignore_ascii_case("application/pdf") {
        response.extensions_mut().insert(Pdf);
    }
    Ok(response)
}

/// Marks the answer about a PDF, for [`sandboxed`].
#[derive(Clone)]
struct Pdf;

/// What every answer of the public route carries, a refusal and a redirect
/// too: the sandbox; any origin, which a page in the sandbox and another
/// site's are; no referrer, which would carry the key; no index of it; and
/// `nosniff`.
pub(super) async fn sandboxed(mut response: Response) -> Response {
    let pdf = response.extensions().get::<Pdf>().is_some();
    let headers = response.headers_mut();
    let policy = if pdf { PDF_POLICY.to_owned() } else { format!("sandbox {HTML_SANDBOX}") };
    let policy = HeaderValue::from_str(&policy).expect("the policy is a header value");
    headers.insert(CONTENT_SECURITY_POLICY, policy);
    headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    headers.insert(HeaderName::from_static("x-robots-tag"), HeaderValue::from_static("noindex"));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
}

fn no_such_file() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, ErrorCode::NotFound, "No such file")
}

/// `GET /publications`.
pub(super) async fn list(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> Result<Json<PublicationList>, ApiError> {
    let shard = state.shards.of(&user.id);
    let publications = shard.call(move |shard, _| async move { shard.publication_list().await }).await??;
    Ok(Json(PublicationList { publications }))
}

/// `GET /publications/:id/versions`.
pub(super) async fn versions(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
) -> Result<Json<PublicationVersions>, ApiError> {
    let id = publication_id(id)?;
    let shard = state.shards.of(&user.id);
    let versions = shard.call(move |shard, _| async move { shard.publication_versions(id).await }).await?.map_err(refused)?;
    Ok(Json(PublicationVersions { versions }))
}

/// `POST /publications/:id/restore { version }`.
pub(super) async fn restore(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
    JsonBody(PublicationRestore { version }): JsonBody<PublicationRestore>,
) -> Result<Json<PublicationAnswer>, ApiError> {
    let id = publication_id(id)?;
    let shard = state.shards.of(&user.id);
    let publication =
        shard.call(move |shard, _| async move { shard.restore_publication(id, version).await }).await?.map_err(refused)?;
    Ok(Json(PublicationAnswer { publication }))
}

/// `POST /publications/:id/reset`: a new address.
pub(super) async fn reset(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
) -> Result<Json<PublicationAnswer>, ApiError> {
    let id = publication_id(id)?;
    let shard = state.shards.of(&user.id);
    let publication = shard.call(move |shard, _| async move { shard.reset_publication(id).await }).await?.map_err(refused)?;
    Ok(Json(PublicationAnswer { publication }))
}

/// `DELETE /publications/:id`.
pub(super) async fn delete(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let id = publication_id(id)?;
    let shard = state.shards.of(&user.id);
    shard.call(move |shard, _| async move { shard.remove_publication(id).await }).await?.map_err(refused)?;
    Ok(StatusCode::NO_CONTENT)
}

fn publication_id(id: String) -> Result<PublicationId, ApiError> {
    PublicationId::try_from(id).map_err(|_| refused(PublicationError::NotFound))
}

fn refused(error: PublicationError) -> ApiError {
    match error {
        PublicationError::Storage(error) => error.into(),
        error => ApiError::new(StatusCode::NOT_FOUND, ErrorCode::PublicationNotFound, error.to_string()),
    }
}
