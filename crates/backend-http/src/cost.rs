//! `GET /conversations/:id/cost/recent?window=hour|day`: what the
//! conversation's calls of the last 60 minutes or 24 hours cost, summed from
//! the usage ledger when asked.

use axum::Json;
use axum::extract::{Path, Query, State};
use jush_web_api_protocol::conversations::{CostWindow, RecentCost};
use serde::Deserialize;

use super::AppState;
use super::conversations::owned;
use super::error::ApiError;
use super::gate::AuthUser;

/// The query of `GET /conversations/:id/cost/recent`.
#[derive(Debug, Deserialize)]
pub(super) struct RecentQuery {
    window: CostWindow,
}

/// `GET /conversations/:id/cost/recent`.
pub(super) async fn recent(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
    Query(query): Query<RecentQuery>,
) -> Result<Json<RecentCost>, ApiError> {
    let record = owned(&state.services, &user.id, &id).await?;
    let subagents = state
        .services
        .control
        .subagents_of_root(record.id.clone())
        .await?
        .into_iter()
        .map(|row| (row.subagent.conversation_id, row.subagent.number))
        .collect();
    let agents = state
        .services
        .control
        .conversation_recent_with_subagents(record.id, subagents, query.window)
        .await?;
    Ok(Json(RecentCost { agents }))
}
