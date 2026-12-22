//! What the user's calls used: the usage ledger's totals, one group per
//! provider entry and model, in the order each pair was first used; over a
//! period, as Settings › Usage shows it, the period's totals and one row per
//! account, model or user with the period's bars; a program's buckets of a
//! period, grouped by what it names; and a conversation's calls one by one.
//! All are read from the usage ledger (`crates/core-store/src/usage.rs`).

use std::collections::BTreeMap;

use jush_conversation_lane_protocol::{CacheMiss, CostTotals};
use jush_shared_types::{Cost, MAX_SAFE_INTEGER, Nullable, Timestamp, TokenUsage};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::rust::double_option;

use crate::ids::{ConversationId, ProviderId, UserId};
use crate::text::EmailAddress;

/// `GET /usage/totals`: the caller's totals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UsageTotals {
    pub totals: Vec<UsageGroup>,
}

/// The requests of one provider entry and model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UsageGroup {
    pub provider_id: String,
    pub model_id: String,
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub requests: u64,
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub input_tokens: u64,
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub output_tokens: u64,
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub cache_read_tokens: u64,
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub cache_write_tokens: u64,
}

/// What some calls to model vendors add up to, as the commands that report
/// a cost print it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CallSum {
    /// Every call to a vendor, answered or not, as Settings' usage counts
    /// requests; the context card's calls are the turn calls alone.
    pub requests: u64,
    #[serde(flatten)]
    pub tokens: CallTokens,
}

/// What some calls' tokens add up to, and their price.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CallTokens {
    pub input_tokens: u64,
    pub cache_write_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    /// In dollars at API prices; null when no call had a price.
    pub price: Option<f64>,
}

/// `?from=&to=&bucket=&timeZone=&groupBy=&conversations=&agents=` of
/// `GET /usage/report`: the calls that ended from `from` until `to`, in
/// buckets of a minute, an hour or a day of `time_zone`, UTC unless named,
/// grouped by what `group_by` names, a dimension or a label as
/// `label:<key>`; of the conversations `conversations` names and the agents
/// of the numbers `agents` names, every call when absent. Each list has a
/// comma between two. Queries are the backend's alone and are not emitted.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UsageBucketsQuery {
    pub from: Timestamp,
    pub to: Timestamp,
    pub bucket: UsageBucketSize,
    #[serde(default)]
    pub time_zone: Option<String>,
    #[serde(default)]
    pub group_by: Option<String>,
    #[serde(default)]
    pub conversations: Option<String>,
    #[serde(default)]
    pub agents: Option<String>,
}

/// How long a report's bucket is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UsageBucketSize {
    Minute,
    Hour,
    Day,
}

/// What a report groups a bucket's calls by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UsageDimension {
    Conversation,
    /// The number the call's conversation knows its agent by, 0 for the
    /// main agent; none for a side question's call and one no agent made,
    /// such as a title's.
    Agent,
    Model,
    Provider,
    /// The provider entry's account; none for an API key.
    Account,
    Turn,
    /// The assignment the call's agent worked in, by the id of the message
    /// that opened it: a message's own, which later turns that continue its
    /// work share; none for a call no agent worked for, such as a title's.
    Assignment,
    /// Why the call was made: a turn, a compaction, a title and so on.
    Purpose,
}

/// `GET /usage/report`: each bucket of the period that holds a call, oldest
/// first; the first and the last start and end with the period.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UsageBuckets {
    pub buckets: Vec<UsageBucket>,
}

/// One minute, hour or day of a report, and its calls' groups.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UsageBucket {
    pub start: Timestamp,
    pub end: Timestamp,
    pub groups: Vec<UsageBucketGroup>,
}

/// The calls of a bucket that share each of the report's dimensions and
/// labels, which it names; a dimension the report does not group by is
/// absent, and one a call has no value of, such as the agent of a title's
/// call, is null.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UsageBucketGroup {
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    #[schemars(with = "Option<String>")]
    pub conversation: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    #[schemars(with = "Option<u64>")]
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub agent: Option<Option<u64>>,
    /// The value of each label the report groups by, by its key, null for
    /// the calls without it; absent when it groups by none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "BTreeMap<String, Option<String>>")]
    pub labels: Option<BTreeMap<String, Option<String>>>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    #[schemars(with = "Option<String>")]
    pub model: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    #[schemars(with = "Option<String>")]
    pub provider: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    #[schemars(with = "Option<String>")]
    pub account: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    #[schemars(with = "Option<String>")]
    pub turn: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    #[schemars(with = "Option<String>")]
    pub assignment: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "double_option")]
    #[schemars(with = "Option<String>")]
    pub purpose: Option<Option<String>>,
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub calls: u64,
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub input_tokens: u64,
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub output_tokens: u64,
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub cache_read_tokens: u64,
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub cache_write_tokens: u64,
    /// What the vendors said the calls cost, by currency, never converted.
    pub cost: UsageCosts,
    /// What the calls' tokens would cost at their models' API prices, in
    /// dollars, as each row fixed it when it was written.
    pub api_price: f64,
    /// The calls whose tokens `api_price` leaves out, their model having no
    /// price for a kind they used. A call the vendor counted no tokens
    /// for, as a refused one, is none of them.
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub unpriced_calls: u64,
}

/// Amounts by currency; a currency no call cost in is absent.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UsageCosts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cny: Option<f64>,
}

/// `?conversation=&after=` of `GET /usage/calls`: the calls of
/// `conversation`, a deleted one's included, after the call `after`, or from
/// the first. Queries are the backend's alone and are not emitted.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UsageCallsQuery {
    pub conversation: ConversationId,
    #[serde(default)]
    pub after: Option<String>,
}

/// `GET /usage/calls`: a page of a conversation's calls to model vendors, in
/// the order they ended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase")]
pub struct UsageCalls {
    #[garde(dive)]
    pub calls: Vec<UsageCall>,
    /// The id of the page's last call, which `after` takes for the next page;
    /// null on the last page.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    #[garde(skip)]
    pub next: Option<String>,
}

/// One call to a model vendor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase")]
pub struct UsageCall {
    #[garde(skip)]
    pub id: String,
    /// The number the conversation knows its agent by, 0 for the main agent;
    /// null for a side question's call and one no agent made, such as a
    /// title's.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<u64>")]
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub agent: Option<u64>,
    /// The turn it was made in; null outside a turn.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    #[garde(skip)]
    pub turn: Option<String>,
    /// Why it was made: `turn`, `compaction`, `title`, `suggested_replies`,
    /// `image`, `video` or `audio`; null for a call of an early release.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    #[garde(skip)]
    pub purpose: Option<String>,
    /// The provider entry it went through, by its id.
    #[garde(skip)]
    pub provider: String,
    /// The entry's account that answered it, by its id; null for an API key.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    #[garde(skip)]
    pub account: Option<String>,
    #[garde(skip)]
    pub model: String,
    /// Null when the vendor counted none, as for a refused call.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<TokenUsage>")]
    #[garde(dive)]
    pub tokens: Option<TokenUsage>,
    /// `answered`, `cancelled` or the failure code of a refused call.
    #[garde(skip)]
    pub outcome: String,
    /// Null for a call of an early release.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<Timestamp>")]
    #[garde(skip)]
    pub started_at: Option<Timestamp>,
    #[garde(skip)]
    pub ended_at: Timestamp,
    /// What the vendor said it cost; null when it said nothing.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<Cost>")]
    #[garde(skip)]
    pub cost: Option<Cost>,
    /// What its tokens would cost at the model's API prices, in dollars, as
    /// fixed when it ended; null when the model has no price for a kind it
    /// used, and for a call without tokens.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<f64>")]
    #[garde(skip)]
    pub api_price: Option<f64>,
    /// Why a turn's call missed the cache; null for one that did not, and for
    /// every other call.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<CacheMiss>")]
    #[garde(skip)]
    pub cache_miss: Option<CacheMiss>,
}

/// What a report's rows are, as `GET /usage`'s `split` query names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum UsageSplit {
    /// The caller's calls, a row per subscription account or API key.
    Account,
    /// The caller's calls, a row per model of an entry.
    Model,
    /// Every user's calls, a row per user: an administrator's of a shared
    /// instance alone.
    User,
}

/// `GET /usage?edges=…&split=…`: the period's calls, split by `split`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase")]
pub struct UsageReport {
    #[garde(dive)]
    pub totals: UsageFigures,
    /// By price, largest first; a row without a price after every row with
    /// one, by tokens.
    #[garde(dive)]
    pub rows: Vec<UsageRow>,
    /// The cost of media a vendor priced in another currency than dollars,
    /// one per currency, which the price leaves out and no rate converts.
    #[garde(skip)]
    pub other_currencies: Vec<Cost>,
}

/// One account's, model's or user's calls of the period.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase")]
pub struct UsageRow {
    #[garde(skip)]
    pub key: UsageKey,
    #[garde(dive)]
    pub figures: UsageFigures,
    /// One per bar of the period, in order.
    #[garde(dive)]
    pub bars: Vec<UsageBar>,
}

/// What a row counts, with the names the user knows it by, resolved when
/// the report is read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum UsageKey {
    #[serde(rename_all = "camelCase")]
    Account {
        provider_id: ProviderId,
        /// The entry's name; null once the entry is gone.
        #[serde(deserialize_with = "Option::deserialize")]
        #[schemars(with = "Nullable<String>")]
        entry: Option<String>,
        account: UsageAccount,
    },
    #[serde(rename_all = "camelCase")]
    Model {
        provider_id: ProviderId,
        /// The entry's name; null once the entry is gone.
        #[serde(deserialize_with = "Option::deserialize")]
        #[schemars(with = "Nullable<String>")]
        entry: Option<String>,
        model_id: String,
    },
    #[serde(rename_all = "camelCase")]
    User {
        user_id: UserId,
        /// Null once the user is gone.
        #[serde(deserialize_with = "Option::deserialize")]
        #[schemars(with = "Nullable<EmailAddress>")]
        email: Option<EmailAddress>,
    },
}

/// What answered an account row's calls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum UsageAccount {
    /// The entry's API key.
    ApiKey,
    /// One of the user's subscription accounts of the entry, by its label;
    /// null once the account is removed.
    Subscription {
        #[serde(deserialize_with = "Option::deserialize")]
        #[schemars(with = "Nullable<String>")]
        label: Option<String>,
    },
    /// The subscription accounts of an entry another user configures, which
    /// are that user's to see, as one row.
    Shared,
}

/// What some calls add up to.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase")]
pub struct UsageFigures {
    /// Every call to a vendor, answered or not.
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub requests: u64,
    /// Their tokens and equivalent API price, as the context card sums a
    /// conversation's.
    #[garde(dive)]
    pub totals: CostTotals,
    /// The calls the vendor counted tokens for that no catalog price
    /// covers, which the price leaves out.
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub unpriced_requests: u64,
}

/// One bar of a row: its tokens of every kind together, and their price.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase")]
pub struct UsageBar {
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub tokens: u64,
    /// In dollars; null when no call of the bar had a price.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<f64>")]
    #[garde(skip)]
    pub price: Option<f64>,
}
