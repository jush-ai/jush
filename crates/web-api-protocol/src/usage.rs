//! What the user's calls used over a period, as Settings › Usage shows it,
//! summed from the usage ledger (`crates/backend-database/src/usage.rs`):
//! the period's totals, and one row per account, model or user with the
//! period's bars.

use jush_conversation_lane_protocol::CostTotals;
use jush_shared_types::{Cost, MAX_SAFE_INTEGER, Nullable};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ids::{ProviderId, UserId};
use crate::text::EmailAddress;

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
