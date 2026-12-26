//! A call to a subscription's vendor outside a turn, on the accounts of its
//! entry: a medium (`super::media`) or a realtime session
//! (`super::realtime`).

use std::sync::Arc;

use jush_plugin_interface::MediaRefusal;
use jush_provider_common::Provider;
use jush_provider_common::media::MediaFailure;
use jush_provider_registry::entry::ProviderEntry;
use jush_provider_registry::registry::RegistryError;
use jush_provider_registry::rotation::{Choice, USED_UP_FOR_MS};
use jush_shared_types::{Metered, Model, Rotation, Timestamp, VendorTrace};
use jush_web_api_protocol::ids::CredentialId;

use super::Shard;

/// Why a call on an entry ended without what it made.
pub(super) enum Unmade {
    /// Jush's, told before a request is sent or instead of the vendor's
    /// answer, such as every account used up.
    Refusal(MediaRefusal),
    /// The vendor's, on the account `label` names to whoever manages the
    /// entry; none for a key or for anyone else.
    Vendor { failure: MediaFailure, label: Option<String> },
}

/// What a call needs of its entry to take the accounts in turn.
pub(super) struct AccountCall<'a> {
    pub(super) entry: &'a ProviderEntry,
    /// The vendor's name, as the user knows it.
    pub(super) vendor: &'a str,
    pub(super) model: &'a Model,
    pub(super) metered: Metered,
    /// Whether the user manages the entry, and so is told its accounts.
    pub(super) manages: bool,
}

impl AccountCall<'_> {
    /// Sends the call with `send` on the account the entry's rotation takes,
    /// and on another at once when the vendor finds that one used up, while
    /// `offered` says that the entry may still make the call. Each used-up
    /// account is marked as a turn's failure marks it.
    pub(super) async fn send<T>(
        &self,
        shard: &Shard,
        offered: impl AsyncFn() -> Result<bool, RegistryError>,
        mut send: impl AsyncFnMut(&Arc<dyn Provider>, &CredentialId, Option<String>) -> Result<T, Unmade>,
    ) -> Result<T, Unmade> {
        let Self { entry, vendor, model, metered, manages } = *self;
        let failed = |error: &dyn std::fmt::Display| Unmade::Refusal(MediaRefusal::Failed { message: error.to_string() });
        let services = shard.services();
        let provider_registry = &services.provider_registry;
        let rotation = entry.rotation();
        // The accounts that refused the call, which it does not ask again.
        let mut tried: Vec<CredentialId> = Vec::new();
        let mut last_moment = None;
        // What the vendor named to trace the last usage limit, which the
        // call's words end with.
        let mut last_trace = VendorTrace::default();
        loop {
            let used_up = |resets_at, trace: &VendorTrace| {
                Unmade::Refusal(MediaRefusal::UsedUp { vendor: vendor.to_owned(), resets_at, trace: trace.clone() })
            };
            // Another account is sent to only while the entry may still
            // make the call.
            if !tried.is_empty() && !offered().await.map_err(|error| failed(&error))? {
                return Err(used_up(last_moment, &last_trace));
            }
            let (account, running) = match rotation {
                Rotation::Manual => {
                    let active = entry.active().cloned();
                    (active.ok_or(Unmade::Refusal(MediaRefusal::NoProvider))?, None)
                }
                Rotation::InOrder | Rotation::Smart => {
                    let (choice, _) =
                        provider_registry
                            .take_account(entry, model, metered, &tried)
                            .await
                            .map_err(|error| failed(&error))?;
                    match choice {
                        Some(Choice::Account(running)) => (running.account().clone(), Some(running)),
                        Some(Choice::AllTried) => return Err(used_up(last_moment, &last_trace)),
                        None => unreachable!("a rotating entry takes an account or finds them used up"),
                    }
                }
            };
            let provider = provider_registry
                .for_account(entry, &account)
                .await
                .map_err(|error| failed(&error))?
                .ok_or(Unmade::Refusal(MediaRefusal::NoProvider))?;
            // The account is named only to whoever manages the entry: on a
            // shared instance it is the administrator's
            // (`crates/backend-providers/src/vault/entries.rs`).
            let label = if manages {
                let record = services.vault.account(entry.id.clone(), account.clone()).await.ok().flatten();
                Some(record.map_or_else(|| account.to_string(), |record| record.label))
            } else {
                None
            };
            let sent = send(&provider, &account, label).await;
            // The call's account counts no longer: its request ended, and a
            // video's job, once asked for, is the vendor's.
            drop(running);
            let (retry_at, trace) = match sent {
                Err(Unmade::Vendor { failure: MediaFailure::UsageLimit { retry_at, trace }, .. }) => (retry_at, trace),
                sent => return sent,
            };
            let now = services.clock.now();
            let moment = retry_at
                .or_else(|| provider.quota()?.used_up_until(metered, now))
                .filter(|moment| *moment > now);
            let source = if moment.is_none() {
                "default"
            } else if retry_at.is_some() {
                "vendor_refusal"
            } else {
                "snapshot"
            };
            let until = moment.unwrap_or_else(|| {
                Timestamp::from_millisecond(now.as_millisecond() + USED_UP_FOR_MS)
                    .expect("half an hour from now is a time")
            });
            // Used up as a turn's failure marks it, whatever the call does
            // next.
            provider_registry.mark_used_up(&entry.id, &account, metered, until, source);
            if rotation == Rotation::Manual {
                return Err(used_up(moment, &trace));
            }
            tried.push(account);
            last_moment = moment;
            last_trace = trace;
        }
    }
}
