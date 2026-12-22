//! What the calls of an agent's turns cost, as `jush history cost` prints it,
//! from the usage ledger (`crates/core-store/src/usage.rs` § A cost report):
//! one agent's rows of a page's turns, by turn or by call.
//!
//! Prices are the equivalent API price, the one the context card shows: what
//! the calls' tokens would cost on the vendors' APIs, a subscription's calls
//! included, which is no bill. A medium's call is priced at the vendor's own
//! cost when it is in dollars, as the card counts it.

use jush_conversation_lane_protocol::CacheMiss;
use jush_core_store::usage::{LedgerCall, turn_hit_rate};
use jush_shared_types::Timestamp;
use jush_shared_types::output::{Cell, Table, dollars, percent};
use jush_web_api_protocol::usage::{CallSum, CallTokens};
use schemars::JsonSchema;
use serde::Serialize;

use crate::usage::{EntryNames, sum_of};

/// What one turn's calls cost.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct TurnCost {
    /// The index of the turn's first block.
    index: usize,
    started_at: Timestamp,
    #[serde(flatten)]
    sum: CallSum,
    /// The prompt tokens of the turn's first turn call and of its last.
    context_first: Option<u64>,
    context_last: Option<u64>,
    hit_rate: Option<f64>,
    /// The turn calls that missed the cache, by why, in order.
    misses: Vec<CacheMiss>,
    /// A compaction ran in the turn.
    compacted: bool,
    /// How each call not answered ended, in order.
    not_answered: Vec<String>,
    /// The kind of each medium the turn made, in order.
    media: Vec<String>,
}

/// One call of a turn.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct CallCost {
    /// The index of its turn's first block.
    turn: usize,
    /// Its number among its agent's turn calls; null for every other call.
    number: Option<u64>,
    /// Null for a row written before the ledger kept purposes.
    purpose: Option<String>,
    model: String,
    /// `entry · account` of a subscription's call; null for an API key's.
    account: Option<String>,
    prompt_tokens: Option<u64>,
    #[serde(flatten)]
    tokens: CallTokens,
    outcome: String,
    miss: Option<CacheMiss>,
    after_compaction: bool,
    started_at: Option<Timestamp>,
    ended_at: Timestamp,
}

/// What each turn of `turns`, by its id, first block's index and start,
/// cost, from `calls`, its agent's rows of those turns.
pub(super) fn turn_costs(turns: &[(String, usize, Timestamp)], calls: &[LedgerCall]) -> Vec<TurnCost> {
    turns
        .iter()
        .map(|(id, index, started_at)| {
            let own: Vec<&LedgerCall> = calls.iter().filter(|call| call.turn.as_deref() == Some(id)).collect();
            let prompts: Vec<u64> = own
                .iter()
                .filter(|call| call.call_number.is_some())
                .filter_map(|call| call.prompt_tokens())
                .collect();
            TurnCost {
                index: *index,
                started_at: *started_at,
                sum: sum_of(own.iter().copied()),
                context_first: prompts.first().copied(),
                context_last: prompts.last().copied(),
                hit_rate: turn_hit_rate(own.iter().copied()),
                misses: own.iter().filter_map(|call| call.miss).collect(),
                compacted: own.iter().any(|call| call.purpose.as_deref() == Some("compaction")),
                not_answered: own
                    .iter()
                    .filter(|call| call.outcome != "answered")
                    .map(|call| call.outcome.clone())
                    .collect(),
                media: own.iter().filter_map(|call| call.media_kind().map(str::to_owned)).collect(),
            }
        })
        .collect()
}

/// Each call of `calls`, under the turn of `turns` it belongs to.
pub(super) fn call_costs(turns: &[(String, usize, Timestamp)], calls: &[LedgerCall], names: &EntryNames) -> Vec<CallCost> {
    turns
        .iter()
        .flat_map(|(id, index, _)| {
            calls.iter().filter(move |call| call.turn.as_deref() == Some(id)).map(move |call| CallCost {
                turn: *index,
                number: call.call_number,
                purpose: call.purpose.clone(),
                model: call.model.clone(),
                account: names.account_of(call),
                prompt_tokens: call.prompt_tokens(),
                tokens: sum_of([call]).tokens,
                outcome: call.outcome.clone(),
                miss: call.miss,
                after_compaction: call.after_compaction,
                started_at: call.started_at,
                ended_at: call.ended_at,
            })
        })
        .collect()
}

/// The turns as a table.
pub(super) fn render_turns(turns: &[TurnCost]) -> String {
    let mut table = Table::new([
        "turn",
        "started",
        "requests",
        "context first",
        "context last",
        "input",
        "cache write",
        "cache read",
        "output",
        "hit (%)",
        "price ($)",
        "notes",
    ]);
    for turn in turns {
        let mut notes = Vec::new();
        if !turn.misses.is_empty() {
            let misses: Vec<String> = turn.misses.iter().map(ToString::to_string).collect();
            notes.push(format!("missed: {}", misses.join(", ")));
        }
        if turn.compacted {
            notes.push("compacted".to_owned());
        }
        if !turn.not_answered.is_empty() {
            notes.push(format!("not answered: {}", turn.not_answered.join(", ")));
        }
        if !turn.media.is_empty() {
            notes.push(format!("made: {}", turn.media.join(", ")));
        }
        table.row::<Cell>([
            turn.index.into(),
            turn.started_at.into(),
            turn.sum.requests.into(),
            turn.context_first.into(),
            turn.context_last.into(),
            turn.sum.tokens.input_tokens.into(),
            turn.sum.tokens.cache_write_tokens.into(),
            turn.sum.tokens.cache_read_tokens.into(),
            turn.sum.tokens.output_tokens.into(),
            percent(turn.hit_rate),
            dollars(turn.sum.tokens.price),
            notes.join("; ").into(),
        ]);
    }
    table.render()
}

/// What `history cost` prints: one agent's turns, or with `--calls` their
/// calls.
#[derive(Serialize, JsonSchema)]
#[serde(untagged)]
pub(super) enum CostRows {
    Turns(Vec<TurnCost>),
    Calls(Vec<CallCost>),
}

/// The calls as a table.
pub(super) fn render_calls(calls: &[CallCost]) -> String {
    let mut table = Table::new([
        "turn",
        "call",
        "purpose",
        "model",
        "account",
        "prompt",
        "input",
        "cache write",
        "cache read",
        "output",
        "price ($)",
        "outcome",
        "miss",
        "ended",
    ]);
    for call in calls {
        let miss = match (call.miss, call.after_compaction) {
            (Some(miss), _) => Some(miss.to_string()),
            (None, true) => Some("after compaction".to_owned()),
            (None, false) => None,
        };
        table.row::<Cell>([
            call.turn.into(),
            call.number.into(),
            call.purpose.as_deref().into(),
            (&call.model).into(),
            call.account.as_deref().into(),
            call.prompt_tokens.into(),
            call.tokens.input_tokens.into(),
            call.tokens.cache_write_tokens.into(),
            call.tokens.cache_read_tokens.into(),
            call.tokens.output_tokens.into(),
            dollars(call.tokens.price),
            (&call.outcome).into(),
            miss.into(),
            call.ended_at.into(),
        ]);
    }
    table.render()
}
