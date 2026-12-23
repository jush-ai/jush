//! The preferences of the user's pages, whose fields the core and the server
//! keep (`jush_backend_user_shard::page_preferences`).

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use jush_backend_user_shard::page_preferences::{PreferencesError, page_preferences, patch_page_preferences};
use jush_backend_user_shard::services::Services;
use jush_core_api::api::Api;
use jush_core_api::body::JsonBody;
use jush_core_api::caller::Principal;
use jush_core_api::error::ApiError;
use jush_web_api_protocol::web_preferences::{PagePreferencesPatch, UserPagePreferences};

pub(crate) async fn read(
    State(services): State<Arc<Services>>,
    Principal(user): Principal,
) -> Result<Json<UserPagePreferences>, ApiError> {
    let product = services.product_stores.of(&user).await?;
    let preferences = page_preferences(product.core(), &product).await?;
    Ok(Json(UserPagePreferences { preferences }))
}

/// Merges the patch into the caller's preferences; a reported locale must
/// name a known time zone and well-formed language tags.
pub(crate) async fn change(
    State(api): State<Api>,
    Principal(user): Principal,
    JsonBody(patch): JsonBody<PagePreferencesPatch>,
) -> Result<Json<UserPagePreferences>, ApiError> {
    let preferences = api
        .shards
        .of(&user)
        .call(move |core, _| async move { patch_page_preferences(&core, patch).await })
        .await?
        .map_err(|error| match error {
            PreferencesError::Locale(error) => ApiError::invalid_body(error.to_string()),
            PreferencesError::Storage(error) => error.into(),
        })?;
    Ok(Json(UserPagePreferences { preferences }))
}
