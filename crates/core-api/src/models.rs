//! The model routes (`crates/provider-registry/src/catalog.rs`): the
//! search of models.dev, the user's Refresh of the catalog, which the
//! product state carries, and one question to the user's small model.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use jush_core_sync::Part;
use jush_core::conversation::small_requests::SmallRequestFailure;
use jush_core::provider_settings::CatalogError;
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::ids::ConversationId;
use jush_web_api_protocol::providers::ModelSearchResults;
use jush_web_api_protocol::query::ModelSearch;
use jush_web_api_protocol::small_requests::{SmallAnswer, SmallAsk};

use crate::api::Api;
use crate::body::JsonBody;
use crate::conversations::not_found;
use crate::error::ApiError;
use crate::caller::Principal;
use crate::query::QueryParams;
use jush_core::services::CoreServices;

/// `GET /api/models/search?q=&entry=`: the models.dev models the query
/// matches, filled from the entry's vendor where it lists them, from the
/// backend's kept copy of the document.
pub(crate) async fn search(
    State(services): State<Arc<CoreServices>>,
    Principal(user): Principal,
    QueryParams(ModelSearch { q, entry }): QueryParams<ModelSearch>,
) -> Result<Json<ModelSearchResults>, ApiError> {
    let results = services
        .search_models(&user, &q, entry.as_ref().map(|entry| entry.as_str()))
        .await
        .map_err(crate::providers::refused)?;
    Ok(Json(ModelSearchResults { results }))
}

/// `POST /conversations/:id/small-requests { purpose, instructions, input }`:
/// what the user's small model writes to it, picked beside the conversation's
/// own model, without tools or history. The request ends with its caller.
pub(crate) async fn ask(
    State(state): State<Api>,
    Principal(user): Principal,
    Path(id): Path<String>,
    JsonBody(ask): JsonBody<SmallAsk>,
) -> Result<Json<SmallAnswer>, ApiError> {
    let id = ConversationId::try_from(id).map_err(|_| not_found())?;
    let answered = state
        .shards
        .of(&user)
        .call(move |core, cancel| async move { core.ask_model(&id, ask, cancel).await })
        .await?;
    let text = answered.map_err(|failure| match failure {
        SmallRequestFailure::ConversationNotFound => not_found(),
        SmallRequestFailure::Storage(error) => error.into(),
        failure @ SmallRequestFailure::ModelNotSelected => {
            ApiError::new(StatusCode::CONFLICT, ErrorCode::ModelNotSelected, failure.to_string())
        }
        failure => ApiError::new(StatusCode::BAD_GATEWAY, ErrorCode::SmallRequestFailed, failure.to_string()),
    })?;
    Ok(Json(SmallAnswer { text }))
}

/// `POST /api/models/refresh`: refreshes the source of every entry the
/// caller infers with, as the user's Refresh asks, and announces the catalog
/// on the caller's channels once it answered, whether it changed or not, so
/// a page shows what the refresh found.
pub(crate) async fn refresh(
    State(services): State<Arc<CoreServices>>,
    Principal(user): Principal,
) -> Result<StatusCode, ApiError> {
    services.model_catalog(&user, true).await.map_err(|error| match error {
        CatalogError::Storage(error) => ApiError::from(error),
        CatalogError::Registry(error) => ApiError::from(error),
    })?;
    services.sync.mark(&user, Part::Models);
    Ok(StatusCode::NO_CONTENT)
}
