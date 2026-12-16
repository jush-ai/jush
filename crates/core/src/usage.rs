//! What the usage ledger's rows are called.
//!
//! A row of the ledger names its entry and account by id; [`EntryNames`] gives
//! the names the user knows them by, for `jush conversation cost` and for
//! Settings › Usage's report alike. The accounts of an entry another user
//! configures are that user's, as Settings keeps them: no report names them
//! or tells them apart.

use std::collections::{BTreeMap, BTreeSet};

use jush_core_providers::vault::accounts as vault_accounts;
use jush_core_providers::vault::entries::Vault;
use jush_core_store::usage::LedgerCall;
use jush_web_api_protocol::ids::{CredentialId, ProviderId};

use crate::Core;
use crate::conversation::product::entries;

/// What the user knows each entry and account by.
#[derive(Default)]
pub struct EntryNames {
    entries: BTreeMap<ProviderId, String>,
    accounts: BTreeMap<(ProviderId, CredentialId), String>,
    /// The entries whose accounts the user sees.
    disclosed: BTreeSet<ProviderId>,
}

impl EntryNames {
    /// The names of the entries `named` names, each with whether a call
    /// of it was answered by a subscription account.
    pub async fn of(core: &Core, named: &BTreeMap<ProviderId, bool>) -> Self {
        let mut names = Self::default();
        // An entry that cannot be read leaves only its id to show.
        let entries = entries(core).await.unwrap_or_default();
        for entry in entries {
            let Some(&accounts) = named.get(&entry.id) else {
                continue;
            };
            if accounts && Vault::manages(core.user(), &entry) {
                names.disclosed.insert(entry.id.clone());
                if let Ok(listed) = vault_accounts::list(&core.services().vault, &entry, true).await {
                    for account in listed.accounts {
                        if let Ok(id) = CredentialId::try_from(account.id.as_str()) {
                            names.accounts.insert((entry.id.clone(), id), account.label);
                        }
                    }
                }
            }
            names.entries.insert(entry.id.clone(), entry.label.clone());
        }
        names
    }

    /// The names of the entries and accounts `calls` name.
    pub async fn of_calls(core: &Core, calls: &[LedgerCall]) -> Self {
        let mut named = BTreeMap::new();
        for call in calls {
            *named.entry(call.provider.clone()).or_insert(false) |= call.account.is_some();
        }
        Self::of(core, &named).await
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
    pub fn seen(&self, provider: &ProviderId, account: &CredentialId) -> Option<CredentialId> {
        self.disclosed.contains(provider).then(|| account.clone())
    }

    /// The account's label, or its id once it is removed.
    pub fn account(&self, provider: &ProviderId, account: Option<&CredentialId>) -> Option<String> {
        account.map(|account| self.account_label(provider, account).unwrap_or_else(|| account.to_string()))
    }

    /// The account's label; none once it is removed.
    pub fn account_label(&self, provider: &ProviderId, account: &CredentialId) -> Option<String> {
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
