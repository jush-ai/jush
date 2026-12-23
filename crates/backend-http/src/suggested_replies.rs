//! `POST /conversations/:id/suggested-replies/used`: the user took a suggested
//! reply, which the backend keeps to measure the replies by.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use jush_backend_user_shard::services::Services;
use jush_web_api_protocol::listed::SuggestedReplyUsed;

use jush_core_api::body::JsonBody;
use jush_core_api::conversations::owned;
use jush_core_api::error::ApiError;
use jush_core_api::caller::Principal;

pub(crate) async fn used(
    State(services): State<Arc<Services>>,
    Principal(user): Principal,
    Path(id): Path<String>,
    body: Result<JsonBody<SuggestedReplyUsed>, ApiError>,
) -> Result<StatusCode, ApiError> {
    let record = owned(&services, &user, &id).await?;
    let JsonBody(used) = body?;
    services.product_stores.of(&user).await?.suggested_reply_used(record.id, used).await?;
    Ok(StatusCode::NO_CONTENT)
}
