//! The page keeps the source. All it can replace on a retry is the
//! transport for one window. A missing result never starts a second write.

use axum::{
    Json, body::Body, extract::{ConnectInfo, FromRequestParts, Path},
    http::{HeaderMap, StatusCode, header::CACHE_CONTROL, request::Parts},
    response::{IntoResponse, Response},
};
use garde::Validate as _;
use jush_backend_database::accounts::TokenHash;
use jush_backend_device_access::upload::{UploadAction, UploadAnswer, UploadKey};
use jush_runner_protocol::direct::{ChannelErrorCode, UPLOAD_WINDOW_BYTES};
use jush_web_api_protocol::{
    error::ErrorCode, files::{StartUpload, UploadQuery, UploadState, UploadWindow}, ids::UserId,
};
use tokio::sync::watch;

use super::{
    AppState, body::JsonBody, device_writes::{WriteTicket, single}, error::ApiError,
    files::{conversation_id, signed_out}, gate::{AuthUser, CurrentSession}, listener::Peer,
    query::QueryParams, transfer::copy_upload,
};

pub(super) struct Upload {
    state: AppState,
    user: UserId,
    token: TokenHash,
    key: UploadKey,
}

impl FromRequestParts<AppState> for Upload {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let AuthUser(user) = AuthUser::from_request_parts(parts, state).await?;
        let session = CurrentSession::from_request_parts(parts, state).await?;
        let Path(id) = Path::<String>::from_request_parts(parts, state).await
            .map_err(|_| ApiError::invalid_body("Invalid conversation"))?;
        let WriteTicket { ticket, device } = WriteTicket::from_request_parts(parts, state).await?;
        let key = UploadKey {
            ticket, device, conversation: conversation_id(&id)?, session: session.id,
        };
        Ok(Self { state: state.clone(), user: user.id, token: session.token, key })
    }
}

impl Upload {
    async fn request(self, action: UploadAction) -> Result<UploadAnswer, ApiError> {
        let Self { state, user, token, key } = self;
        let sign_out = if matches!(action, UploadAction::Start(_)) {
            Some(signed_out(&state, &user, &token).await?)
        } else { None };
        let shard = state.shards.of(&user);
        // The shard, not the lifetime of this HTTP request, owns a claim
        // once it has been handed off. A duplicate can join a pending open.
        let claim = move |session: &_, ticket| state.writes.take(session, ticket, state.services.clock.now());
        Ok(shard.call(move |shard, _| async move {
            shard.device_shard().upload_request(key, action, claim, async move {
                if let Some(stop) = sign_out { stop.await; }
            }).await
        }).await??)
    }

    async fn control(self, action: UploadAction) -> Result<Response, ApiError> {
        let until: fn(&UploadState) -> bool = match action {
            UploadAction::Start(_) => |state| !matches!(state, UploadState::Opening),
            UploadAction::Finish | UploadAction::Cancel => UploadState::settled,
            _ => |_| true,
        };
        Ok(match self.request(action).await? {
            UploadAnswer::State(mut state) => answer(wait(&mut state, until).await, false),
            UploadAnswer::Conflict(state) => answer(state, true),
            UploadAnswer::Window(..) => unreachable!("only PATCH opens a pipe"),
        })
    }
}

async fn wait(state: &mut watch::Receiver<UploadState>, until: impl Fn(&UploadState) -> bool) -> UploadState {
    state.wait_for(until).await.map_or(UploadState::Unknown, |state| state.clone())
}

fn answer(state: UploadState, conflict: bool) -> Response {
    let status = if conflict { StatusCode::CONFLICT } else { StatusCode::OK };
    let mut response = (status, [(CACHE_CONTROL, "private, no-store")], Json(&state)).into_response();
    if let UploadState::Receiving { offset } = state {
        response.headers_mut().insert("upload-offset", offset.into());
    }
    response
}

/// A folder replacement deletes the old tree before opening its first
/// file. Let a new page check support before it takes that destructive
/// step. No ticket, admission, or information about a transfer or path.
pub(super) async fn available(_: AuthUser) -> impl IntoResponse {
    (StatusCode::NO_CONTENT, [(CACHE_CONTROL, "private, no-store")])
}

pub(super) async fn start(upload: Upload, JsonBody(start): JsonBody<StartUpload>) -> Result<Response, ApiError> {
    upload.control(UploadAction::Start(start)).await
}

pub(super) async fn status(upload: Upload) -> Result<Response, ApiError> {
    upload.control(UploadAction::Status).await
}

pub(super) async fn finish(upload: Upload) -> Result<Response, ApiError> {
    upload.control(UploadAction::Finish).await
}

pub(super) async fn cancel(upload: Upload) -> Result<Response, ApiError> {
    upload.control(UploadAction::Cancel).await
}

fn window_headers(headers: &HeaderMap) -> Result<UploadWindow, ApiError> {
    let invalid = || ApiError::invalid_body("Invalid upload window");
    let number = |name| single(headers, name)
        .filter(|text| text.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|text| text.parse::<u64>().ok()).ok_or_else(invalid);
    let window = UploadWindow {
        attempt: number("upload-attempt")?, offset: number("upload-offset")?,
        digest: single(headers, "upload-digest").and_then(|text| text.parse().ok()).ok_or_else(invalid)?,
    };
    window.validate().map_err(|_| invalid())?;
    Ok(window)
}

pub(super) async fn window(
    upload: Upload, ConnectInfo(peer): ConnectInfo<Peer>, headers: HeaderMap, body: Body,
) -> Result<Response, ApiError> {
    let window = window_headers(&headers)?;
    let through = (window.offset / UPLOAD_WINDOW_BYTES + 1) * UPLOAD_WINDOW_BYTES;
    Ok(match upload.request(UploadAction::Window(window)).await? {
        UploadAnswer::Window(pipe, mut state) => {
            let received = copy_upload(body, pipe, &peer.control).await?;
            // A replayed sink receipt can precede this connection's
            // confirmation that the final stage is ready. Never answer a
            // successful PATCH with the preceding window's position.
            if received {
                let reached = |state: &UploadState| !matches!(state, UploadState::Receiving { offset } if *offset < through);
                return Ok(answer(wait(&mut state, reached).await, false));
            }
            answer(state.borrow().clone(), true)
        }
        UploadAnswer::State(state) => answer(state.borrow().clone(), false),
        UploadAnswer::Conflict(state) => answer(state, true),
    })
}

/// Old pages supply one unrepeatable body. Its runner lane can resume;
/// the browser side cannot. Only that body's clean end requests a rename.
pub(super) async fn legacy(
    upload: Upload, ConnectInfo(peer): ConnectInfo<Peer>,
    QueryParams(UploadQuery { path, replace }): QueryParams<UploadQuery>, body: Body,
) -> Result<StatusCode, ApiError> {
    let Upload { state, user, token, key } = upload;
    if !state.writes.take(&key.session, key.ticket, state.services.clock.now()) {
        return Err(ApiError::new(StatusCode::CONFLICT, ErrorCode::DeviceOperationFailed, "The upload ticket has been used"));
    }
    let ended = signed_out(&state, &user, &token).await?;
    let mut open = state.shards.of(&user).call(move |shard, cancel| async move {
        shard.device_shard().legacy_upload(key, path.as_str().to_owned(), replace.0, &cancel, ended).await
    }).await??;
    if let Some(pipe) = open.input {
        if copy_upload(body, pipe, &peer.control).await? {
            let _ = open.finish.send(());
        } else { drop(open.finish); }
    }
    match wait(&mut open.state, UploadState::settled).await {
        UploadState::Published => Ok(StatusCode::NO_CONTENT),
        UploadState::Failed { error } => {
            let code = match error.code {
                ChannelErrorCode::FileExists => ErrorCode::FileExists,
                ChannelErrorCode::IsDirectory => ErrorCode::IsDirectory,
                ChannelErrorCode::FsError => ErrorCode::FsError,
                _ => ErrorCode::DeviceOperationFailed,
            };
            Err(ApiError::new(StatusCode::from_u16(error.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), code, error.message))
        }
        UploadState::Cancelled => Err(ApiError::new(StatusCode::CONFLICT, ErrorCode::ConversationBusy,
            "The conversation changed under the upload")),
        _ => Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, ErrorCode::DeviceOperationFailed,
            "The device may have saved the file, but its result is unknown")),
    }
}
