//! The usage ledger's totals of the caller's core
//! (`crates/core-store/src/usage.rs`), its report by period
//! (`crates/core-store/src/usage_report.rs`), and a conversation's calls.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use jiff::tz::TimeZone;
use jush_core_store::usage::UsageScope;
use jush_core_store::usage_report::{Grouping, Kept, ReportAsk};
use jush_shared_types::check_label_key;
use jush_web_api_protocol::ids::ConversationId;
use jush_web_api_protocol::usage::{
    UsageBuckets, UsageBucketsQuery, UsageCall, UsageCalls, UsageCallsQuery, UsageDimension, UsageTotals,
};

use crate::Api;
use crate::error::ApiError;
use crate::caller::Principal;
use crate::query::{QueryParams, comma_list};
use jush_core::services::CoreServices;

pub(crate) async fn totals(
    State(services): State<Arc<CoreServices>>,
    Principal(user): Principal,
) -> Result<Json<UsageTotals>, ApiError> {
    let totals = services.vault.stores().store_of(&user).await?.usage_totals().await?;
    Ok(Json(UsageTotals { totals }))
}

/// A host can expose additional ledgers under the numbers of a named
/// conversation. The core never needs to walk a delegation tree.
pub(crate) async fn scope(
    core: &jush_core::Core, ids: Vec<ConversationId>,
) -> Result<UsageScope, jush_core_store::StorageError> {
    let mut scope = UsageScope::default();
    for id in ids {
        let numbered = match jush_plugin_subagents::Runtime::of(core) {
            Some(plugin) => plugin.numbered(&id).await?,
            None => Vec::new(),
        };
        scope.include(id, numbered);
    }
    Ok(scope)
}

/// `GET /usage/calls`: a page of a conversation's calls, one by one.
pub(crate) async fn calls(
    State(state): State<Api>,
    Principal(user): Principal,
    QueryParams(query): QueryParams<UsageCallsQuery>,
) -> Result<Json<UsageCalls>, ApiError> {
    let page = state.shards.of(&user).call(move |core, _| async move {
        let scope = scope(&core, vec![query.conversation]).await?;
        core.store().conversation_calls_after(scope, query.after).await
    }).await??;
    let (calls, more) = page.ok_or_else(|| ApiError::invalid_query("after: names no call of the conversation"))?;
    // An account of an entry another user shares is that user's to know.
    let shared = state.shards.of(&user).call(|core, _| async move { jush_core::usage::shared_entries(&core).await }).await?;
    let next = more.then(|| calls.last().map(|(id, _)| id.clone())).flatten();
    let calls = calls
        .into_iter()
        .map(|(id, call)| UsageCall {
            id,
            agent: call.agent,
            turn: call.turn,
            purpose: call.purpose,
            account: call.account.filter(|_| !shared.contains(&call.provider)).map(|account| account.to_string()),
            provider: call.provider.to_string(),
            model: call.model,
            tokens: call.usage,
            outcome: call.outcome,
            started_at: call.started_at,
            ended_at: call.ended_at,
            cost: call.cost,
            api_price: call.price.map(|price| price.total()),
            cache_miss: call.miss,
        })
        .collect();
    Ok(Json(UsageCalls { calls, next }))
}

/// `GET /usage/report`: the calls of a period, of the conversations and
/// agents the query names, by bucket and by what the query groups them by.
pub(crate) async fn report(
    State(state): State<Api>,
    Principal(user): Principal,
    QueryParams(query): QueryParams<UsageBucketsQuery>,
) -> Result<Json<UsageBuckets>, ApiError> {
    if query.to <= query.from {
        return Err(ApiError::invalid_query("to: comes after from"));
    }
    let zone = match &query.time_zone {
        Some(name) => TimeZone::get(name)
            .map_err(|_| ApiError::invalid_query(format!("timeZone: {name} is no time zone this build knows")))?,
        None => TimeZone::UTC,
    };
    let mut group_by = Vec::new();
    for name in comma_list(query.group_by.as_deref()) {
        let grouping = match name.strip_prefix("label:") {
            Some(key) => {
                check_label_key(key).map_err(|reason| ApiError::invalid_query(format!("groupBy: {reason}")))?;
                Grouping::Label(key.to_owned())
            }
            None => serde_plain::from_str::<UsageDimension>(name).map(Grouping::Dimension).map_err(|_| {
                ApiError::invalid_query(format!("groupBy: {name} is not a dimension of the report, nor label:<key>"))
            })?,
        };
        if !group_by.contains(&grouping) {
            group_by.push(grouping);
        }
    }
    // A list that is there and empty keeps no call.
    let named = |names: &str| names.split(',').filter(|name| !name.is_empty()).map(str::to_owned).collect::<Vec<_>>();
    let agents = query
        .agents
        .as_deref()
        .map(|numbers| {
            named(numbers)
                .into_iter()
                .map(|number| {
                    number.parse::<u64>().map_err(|_| ApiError::invalid_query(format!("agents: {number} is no agent's number")))
                })
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?;
    let kept = match (query.conversations.as_deref(), agents) {
        (None, None) => Kept::Every,
        // A number names an agent of its conversation alone.
        (None, Some(_)) => return Err(ApiError::invalid_query("agents: names agents of the conversations `conversations` names")),
        (Some(ids), agents) => {
            let conversations = named(ids)
                .into_iter()
                .map(|id| {
                    ConversationId::try_from(id.clone())
                        .map_err(|_| ApiError::invalid_query(format!("conversations: {id} is no conversation's id")))
                })
                .collect::<Result<Vec<_>, _>>()?;
            let conversations = state.shards.of(&user).call(move |core, _| async move { scope(&core, conversations).await }).await??;
            Kept::Of { conversations, agents }
        }
    };
    let ask = ReportAsk { from: query.from, to: query.to, bucket: query.bucket, zone, group_by, kept };
    let report = state.services.vault.stores().store_of(&user).await?.usage_report(ask).await?;
    Ok(Json(report))
}
