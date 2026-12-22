//! `/push/key` and `/push/subscription`.
//!
//! They serve the backend's VAPID public key, and the caller's session's
//! subscription, which the backend keeps and removes. Neither reaches another
//! session's.
//!
//! A subscription that takes the agent's notifications is told to the
//! notifications plugin (`jush_plugin_notifications`), which takes the card
//! that asks for one from every conversation.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use jush_backend_accounts::push::PushError;
use jush_core_sync::Part;
use jush_plugin_notifications::{FromServer, PLUGIN};
use jush_backend_user_shard::services::Services;
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::push::{PushKey, PushSubscriptionBody};

use jush_core_api::body::JsonBody;
use jush_core_api::error::ApiError;
use super::AppState;
use super::gate::{AuthUser, CurrentSession};

/// `GET /push/key`.
pub(super) async fn key(State(services): State<Arc<Services>>, AuthUser(_): AuthUser) -> Json<PushKey> {
    Json(PushKey {
        public_key: services.push.public_key(),
    })
}

/// `PUT /push/subscription`: kept for the caller's session, whose end
/// removes it.
pub(super) async fn subscribe(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    session: CurrentSession,
    JsonBody(body): JsonBody<PushSubscriptionBody>,
) -> Result<StatusCode, ApiError> {
    let agent_notifies = body.events.agent_notifies;
    let services = &state.services;
    services
        .push
        .subscribe(user.id.clone(), session.id, body)
        .await
        .map_err(|error| match error {
            PushError::Storage(error) => ApiError::from(error),
            PushError::Taken => ApiError::new(StatusCode::CONFLICT, ErrorCode::PushEndpointTaken, error.to_string()),
            PushError::NotPublic(_) => ApiError::invalid_body(error.to_string()),
        })?;
    // Each session says whether its browser has notifications on.
    services.sync.mark(&user.id, Part::Sessions);
    if agent_notifies {
        let taken = serde_json::to_value(FromServer::Taken {}).expect("a message encodes as JSON");
        let told = state
            .api
            .shards
            .of(&user.id)
            .call(move |core, _| async move { core.plugins().starter_message(PLUGIN, taken).await.map_err(|error| error.to_string()) })
            .await?;
        // The browser is subscribed all the same; its card can be dismissed.
        if let Err(error) = told {
            tracing::warn!(event = "notifications_cards.not_cleared", user = %user.id, %error, "the cards that ask for notifications stayed");
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /push/subscription`: the caller's session's, if it has one.
pub(super) async fn unsubscribe(
    State(services): State<Arc<Services>>,
    AuthUser(user): AuthUser,
    session: CurrentSession,
) -> Result<StatusCode, ApiError> {
    services.push.unsubscribe(session.id).await?;
    services.sync.mark(&user.id, Part::Sessions);
    Ok(StatusCode::NO_CONTENT)
}
