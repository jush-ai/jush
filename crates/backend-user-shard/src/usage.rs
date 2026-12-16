//! Settings › Usage's report of a period.
//!
//! The report sums a period's calls, read by a core's store
//! (`crates/core-store/src/usage.rs` § A period's usage), a row per account,
//! model or user, and names each row with the names the core's user knows
//! (`crates/core/src/usage.rs`). The Account and Model splits read the
//! user's own core; the User split reads every user's, and names each row
//! by the user's email.
//!
//! ```text
//!  usage_ledger ── usage_period: a row per (entry, account), (entry,
//!                  model) or user, a bar per span of the page's edges
//!          │
//!          └── report: the shared entries' accounts made one row, each
//!              row named, ordered by price, and summed into the totals
//! ```

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};

use jush_core_store::StorageError;
use jush_conversation_lane_protocol::CostTotals;
use jush_core::Core;
use jush_core::usage::EntryNames;
use jush_core_store::usage::{PeriodKey, PeriodRow, PeriodSum};
use jush_shared_types::Timestamp;
use jush_web_api_protocol::ids::{CredentialId, ProviderId, UserId};
use jush_web_api_protocol::text::EmailAddress;
use jush_web_api_protocol::usage::{UsageAccount, UsageBar, UsageFigures, UsageKey, UsageReport, UsageRow, UsageSplit};

use crate::services::Services;

/// Settings › Usage's report of the Account or the Model split: the rows
/// of the period between the first and the last of `edges`, of the core's
/// user's calls.
pub async fn report(core: &Core, edges: Vec<Timestamp>, split: UsageSplit) -> Result<UsageReport, StorageError> {
    let rows = core.store().usage_period(edges, split).await?;
    let mut named = BTreeMap::new();
    for row in &rows {
        if let PeriodKey::Account { provider, account } = &row.key {
            *named.entry(provider.clone()).or_insert(false) |= account.is_some();
        }
        if let PeriodKey::Model { provider, .. } = &row.key {
            named.entry(provider.clone()).or_insert(false);
        }
    }
    let names = EntryNames::of(core, &named).await;
    Ok(named_report(rows, &names, &HashMap::new()))
}

/// Settings › Usage's report of the User split: a row per user of the
/// period between the first and the last of `edges`, read from every
/// user's core.
///
/// The caller has checked that its user may read every user's calls.
pub async fn users_report(services: &Services, edges: Vec<Timestamp>) -> Result<UsageReport, StorageError> {
    let mut rows = Vec::new();
    let mut emails = HashMap::new();
    for listed in services.control.users().await? {
        let store = services.stores.of(&listed.user.id).await?;
        rows.extend(store.usage_period(edges.clone(), UsageSplit::User).await?);
        emails.insert(listed.user.id, listed.user.email);
    }
    Ok(named_report(rows, &EntryNames::default(), &emails))
}

/// A report's row before it is named: the key the user tells it by.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Shown {
    Account { provider: ProviderId, account: ShownAccount },
    Model { provider: ProviderId, model: String },
    User(UserId),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum ShownAccount {
    ApiKey,
    Subscription(CredentialId),
    Shared,
}

/// The report of `rows`, named by `names` and, for the User split, by
/// `emails`.
fn named_report(rows: Vec<PeriodRow>, names: &EntryNames, emails: &HashMap<UserId, EmailAddress>) -> UsageReport {
    // The accounts of an entry the user does not see are one row.
    let mut shown: Vec<(Shown, PeriodRow)> = Vec::new();
    for row in rows {
        let key = match &row.key {
            PeriodKey::Account { provider, account } => Shown::Account {
                provider: provider.clone(),
                account: match account {
                    None => ShownAccount::ApiKey,
                    Some(account) => match names.seen(provider, account) {
                        Some(account) => ShownAccount::Subscription(account),
                        None => ShownAccount::Shared,
                    },
                },
            },
            PeriodKey::Model { provider, model } => Shown::Model {
                provider: provider.clone(),
                model: model.clone(),
            },
            PeriodKey::User(user) => Shown::User(user.clone()),
        };
        match shown.iter_mut().find(|(kept, _)| *kept == key) {
            Some((_, kept)) => kept.merge(&row),
            None => shown.push((key, row)),
        }
    }

    let mut totals = PeriodSum::default();
    for (_, row) in &shown {
        totals.merge(&row.sum);
    }
    let mut rows: Vec<UsageRow> = shown
        .into_iter()
        .map(|(key, row)| UsageRow {
            key: match key {
                Shown::Account { provider, account } => UsageKey::Account {
                    entry: names.entry_name(&provider),
                    account: match account {
                        ShownAccount::ApiKey => UsageAccount::ApiKey,
                        ShownAccount::Subscription(account) => UsageAccount::Subscription {
                            label: names.account_label(&provider, &account),
                        },
                        ShownAccount::Shared => UsageAccount::Shared,
                    },
                    provider_id: provider,
                },
                Shown::Model { provider, model } => UsageKey::Model {
                    entry: names.entry_name(&provider),
                    provider_id: provider,
                    model_id: model,
                },
                Shown::User(user) => UsageKey::User {
                    email: emails.get(&user).cloned(),
                    user_id: user,
                },
            },
            figures: figures(&row.sum),
            bars: row.bars.iter().map(|cost| bar(&cost.totals)).collect(),
        })
        .collect();
    rows.sort_by(|a, b| larger(&a.figures, &b.figures));
    UsageReport {
        totals: figures(&totals),
        rows,
        other_currencies: totals.other_currencies,
    }
}

fn figures(sum: &PeriodSum) -> UsageFigures {
    UsageFigures {
        requests: sum.requests,
        totals: sum.cost.totals,
        unpriced_requests: sum.unpriced,
    }
}

fn bar(totals: &CostTotals) -> UsageBar {
    UsageBar {
        tokens: tokens(totals),
        price: totals.price.total,
    }
}

fn tokens(totals: &CostTotals) -> u64 {
    totals.input_tokens + totals.cache_write_tokens + totals.cache_read_tokens + totals.output_tokens
}

/// The larger first: by price, a row with none after every row with one,
/// then by tokens.
fn larger(a: &UsageFigures, b: &UsageFigures) -> Ordering {
    let price = |figures: &UsageFigures| figures.totals.price.total;
    match (price(a), price(b)) {
        (Some(a), Some(b)) => b.total_cmp(&a),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
    .then_with(|| tokens(&b.totals).cmp(&tokens(&a.totals)))
}
