//! `PUT /conversations/:id/board/sort`: the user sorts the task board the
//! conversation shows (`crates/backend-user-shard/src/conversation/board.rs`).

use axum::extract::{Path, State};
use axum::http::StatusCode;
use jush_web_api_protocol::conversations::BoardSortChange;

use super::AppState;
use super::body::JsonBody;
use super::conversations::owned;
use super::error::ApiError;
use super::gate::AuthUser;

pub(super) async fn sort(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
    JsonBody(change): JsonBody<BoardSortChange>,
) -> Result<StatusCode, ApiError> {
    let record = owned(&state.services, &user.id, &id).await?;
    state
        .shards
        .of(&user.id)
        .call(move |shard, _| async move { shard.sort_board(&record, change.sort).await })
        .await??;
    Ok(StatusCode::NO_CONTENT)
}
