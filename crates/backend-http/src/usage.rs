//! `GET /usage?edges=…&split=account|model|user`: Settings › Usage's report
//! of a period (`crates/backend-user-shard/src/usage.rs`), read in the
//! user's core, or in every user's for the User split.
//!
//! A user reads their own calls. The User split, every user's calls, is a
//! shared instance's administrators' alone.

use axum::Json;
use axum::extract::{Query, State};
use jush_shared_types::Timestamp;
use jush_web_api_protocol::auth::Role;
use jush_web_api_protocol::settings::InstanceMode;
use jush_web_api_protocol::usage::{UsageReport, UsageSplit};
use serde::Deserialize;

use jush_core_api::error::ApiError;

use super::AppState;
use super::gate::AuthUser;
use jush_backend_user_shard::usage::{report, users_report};

/// The most edges a report takes: a leap year's days and one more, the
/// most bars a period of the page draws, so a query and its answer stay
/// small.
const MAX_EDGES: usize = 367;

/// Every zone's offset from UTC is a whole number of quarter hours, so an
/// edge the page computes in its own zone falls on one.
const QUARTER_HOUR_MS: i64 = 15 * 60 * 1000;

/// The query of `GET /usage`.
#[derive(Debug, Deserialize)]
pub(super) struct UsageQuery {
    /// The bars' bounds as milliseconds since the epoch, comma-separated,
    /// ascending: n + 1 for n bars.
    edges: String,
    split: UsageSplit,
}

pub(super) async fn usage(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Query(query): Query<UsageQuery>,
) -> Result<Json<UsageReport>, ApiError> {
    let edges = edges(&query.edges)?;
    let services = &state.services;
    if query.split == UsageSplit::User {
        if services.core.vault.mode() != InstanceMode::Shared {
            return Err(ApiError::forbidden("Usage by user is a shared instance's view"));
        }
        if user.role == Role::User {
            return Err(ApiError::forbidden("Usage by user is for administrators"));
        }
        return Ok(Json(users_report(services, edges).await?));
    }
    let split = query.split;
    let report = state
        .api
        .shards
        .of(&user.id)
        .call(move |core, _| async move { report(&core, edges, split).await })
        .await??;
    Ok(Json(report))
}

fn edges(text: &str) -> Result<Vec<Timestamp>, ApiError> {
    let invalid = |why: &str| ApiError::invalid_query(format!("edges: {why}"));
    let millis = text
        .split(',')
        .map(|edge| edge.trim().parse::<i64>().map_err(|_| invalid("not a number of milliseconds")))
        .collect::<Result<Vec<_>, _>>()?;
    if millis.len() < 2 || millis.len() > MAX_EDGES {
        return Err(invalid(&format!("from 2 to {MAX_EDGES} edges")));
    }
    if millis.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(invalid("not ascending"));
    }
    if millis.iter().any(|edge| edge.rem_euclid(QUARTER_HOUR_MS) != 0) {
        return Err(invalid("not on a quarter hour"));
    }
    millis
        .into_iter()
        .map(|edge| Timestamp::from_millisecond(edge).map_err(|_| invalid("out of range")))
        .collect()
}
