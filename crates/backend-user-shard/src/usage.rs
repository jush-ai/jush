//! What the usage ledger's rows are called, and Settings › Usage's report.
//!
//! A row of the ledger names its entry and account by id; [`Labels`] gives
//! the names the user knows them by, for `jush conversation cost` and for
//! the report alike. The accounts of an entry another user configures are
//! that user's, as Settings keeps them: no report names them or tells them
//! apart.
//!
//! The report sums a period's calls, read by the control store
//! (`crates/backend-database/src/usage.rs` § A period's usage), a row per
//! account, model or user, and names each row:
//!
//! ```text
//!  usage_ledger ── usage_period: a row per (entry, account), (entry,
//!                  model) or user, a bar per span of the page's edges
//!          │
//!          └── report: the shared entries' accounts made one row, each
//!              row named, ordered by price, and summed into the totals
//! ```

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::cmp::Ordering;

use jush_backend_database::StorageError;
use jush_backend_database::usage::{LedgerCall, PeriodKey, PeriodRow, PeriodSum, PeriodUsers};
use jush_backend_providers::vault::accounts as vault_accounts;
use jush_backend_providers::vault::entries::Vault;
use jush_conversation_lane_protocol::CostTotals;
use jush_shared_types::Timestamp;
use jush_web_api_protocol::ids::{CredentialId, ProviderId, UserId};
use jush_web_api_protocol::usage::{UsageAccount, UsageBar, UsageFigures, UsageKey, UsageReport, UsageRow, UsageSplit};

use crate::services::Services;

/// What the user knows each entry and account by.
#[derive(Default)]
pub struct Labels {
    entries: BTreeMap<ProviderId, String>,
    accounts: BTreeMap<(ProviderId, CredentialId), String>,
    /// The entries whose accounts the user sees.
    disclosed: BTreeSet<ProviderId>,
}

impl Labels {
    /// The labels of the entries `named` names, each with whether a call
    /// of it was answered by a subscription account.
    pub async fn of(services: &Services, user: &UserId, named: &BTreeMap<ProviderId, bool>) -> Self {
        let mut labels = Self::default();
        // An entry that cannot be read leaves only its id to show.
        let entries = services.vault.entries_for(user).await.unwrap_or_default();
        for entry in entries {
            let Some(&accounts) = named.get(&entry.id) else {
                continue;
            };
            if accounts && Vault::manages(user, &entry) {
                labels.disclosed.insert(entry.id.clone());
                if let Ok(listed) = vault_accounts::list(&services.vault, &entry, true).await {
                    for account in listed.accounts {
                        if let Ok(id) = CredentialId::try_from(account.id.as_str()) {
                            labels.accounts.insert((entry.id.clone(), id), account.label);
                        }
                    }
                }
            }
            labels.entries.insert(entry.id.clone(), entry.label.clone());
        }
        labels
    }

    /// The labels of the entries and accounts `calls` name.
    pub async fn of_calls(services: &Services, user: &UserId, calls: &[LedgerCall]) -> Self {
        let mut named = BTreeMap::new();
        for call in calls {
            *named.entry(call.provider.clone()).or_insert(false) |= call.account.is_some();
        }
        Self::of(services, user, &named).await
    }

    /// The entry's name, or its id once it is gone.
    pub fn entry(&self, provider: &ProviderId) -> String {
        self.entry_name(provider).unwrap_or_else(|| provider.to_string())
    }

    /// The entry's name; none once it is gone.
    pub fn entry_name(&self, provider: &ProviderId) -> Option<String> {
        self.entries.get(provider).cloned()
    }

    /// The account that answered `call` as the user may tell it apart:
    /// none for an API key's, and the entry with no account for an entry
    /// whose accounts the user does not see.
    pub fn shown(&self, call: &LedgerCall) -> Option<(ProviderId, Option<CredentialId>)> {
        let account = call.account.as_ref()?;
        Some((call.provider.clone(), self.seen(&call.provider, account)))
    }

    /// `account`, when the user sees the entry's accounts.
    fn seen(&self, provider: &ProviderId, account: &CredentialId) -> Option<CredentialId> {
        self.disclosed.contains(provider).then(|| account.clone())
    }

    /// The account's label, or its id once it is removed.
    pub fn account(&self, provider: &ProviderId, account: Option<&CredentialId>) -> Option<String> {
        account.map(|account| self.account_label(provider, account).unwrap_or_else(|| account.to_string()))
    }

    fn account_label(&self, provider: &ProviderId, account: &CredentialId) -> Option<String> {
        self.accounts.get(&(provider.clone(), account.clone())).cloned()
    }

    /// The account that answered `call`, `entry · account`, or the entry
    /// alone when its accounts are not the user's to see; none for an API
    /// key's.
    pub fn account_of(&self, call: &LedgerCall) -> Option<String> {
        self.shown(call).map(|(provider, account)| match self.account(&provider, account.as_ref()) {
            Some(account) => format!("{} · {account}", self.entry(&provider)),
            None => self.entry(&provider),
        })
    }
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

/// Settings › Usage's report: `split`'s rows of the period between the
/// first and the last of `edges`, of `user`'s calls, or of every user's for
/// the User split.
///
/// The caller has checked that `user` may read every user's calls when
/// `split` is the User split.
pub async fn report(
    services: &Services,
    user: &UserId,
    edges: Vec<Timestamp>,
    split: UsageSplit,
) -> Result<UsageReport, StorageError> {
    let users = match split {
        UsageSplit::User => PeriodUsers::All,
        UsageSplit::Account | UsageSplit::Model => PeriodUsers::One(user.clone()),
    };
    let rows = services.control.usage_period(users, edges, split).await?;

    let mut named = BTreeMap::new();
    for row in &rows {
        if let PeriodKey::Account { provider, account } = &row.key {
            *named.entry(provider.clone()).or_insert(false) |= account.is_some();
        }
        if let PeriodKey::Model { provider, .. } = &row.key {
            named.entry(provider.clone()).or_insert(false);
        }
    }
    let labels = Labels::of(services, user, &named).await;
    let emails: HashMap<UserId, _> = match split {
        UsageSplit::User => services
            .control
            .users()
            .await?
            .into_iter()
            .map(|listed| (listed.user.id, listed.user.email))
            .collect(),
        UsageSplit::Account | UsageSplit::Model => HashMap::new(),
    };

    // The accounts of an entry the user does not see are one row.
    let mut shown: Vec<(Shown, PeriodRow)> = Vec::new();
    for row in rows {
        let key = match &row.key {
            PeriodKey::Account { provider, account } => Shown::Account {
                provider: provider.clone(),
                account: match account {
                    None => ShownAccount::ApiKey,
                    Some(account) => match labels.seen(provider, account) {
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
                    entry: labels.entry_name(&provider),
                    account: match account {
                        ShownAccount::ApiKey => UsageAccount::ApiKey,
                        ShownAccount::Subscription(account) => UsageAccount::Subscription {
                            label: labels.account_label(&provider, &account),
                        },
                        ShownAccount::Shared => UsageAccount::Shared,
                    },
                    provider_id: provider,
                },
                Shown::Model { provider, model } => UsageKey::Model {
                    entry: labels.entry_name(&provider),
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
    Ok(UsageReport {
        totals: figures(&totals),
        rows,
        other_currencies: totals.other_currencies,
    })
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
