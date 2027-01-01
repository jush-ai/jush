//! `POST /conversations/:id/choices/ignored`: the user ignores a question,
//! which the composer then counts no more.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use jush_backend_database::choices::ignore_choices;
use jush_backend_page_sync::Part;
use jush_backend_user_shard::services::Services;
use jush_web_api_protocol::conversations::IgnoredChoices;

use super::body::JsonBody;
use super::conversations::owned;
use super::error::ApiError;
use super::gate::AuthUser;

pub(super) async fn ignore(
    State(services): State<Arc<Services>>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
    body: Result<JsonBody<IgnoredChoices>, ApiError>,
) -> Result<StatusCode, ApiError> {
    let record = owned(&services, &user.id, &id).await?;
    let JsonBody(ignored) = body?;
    services
        .conversations
        .db(&record.id)
        .call(move |connection| ignore_choices(connection, &ignored))
        .await?;
    services.sync.mark(&user.id, Part::Metadata(record.id));
    Ok(StatusCode::NO_CONTENT)
}
