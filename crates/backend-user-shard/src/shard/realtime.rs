//! The Providers service of the plugins' port for realtime sessions
//! (`crates/plugin-interface/src/realtime.rs`): the backend sends a
//! program's offer with a subscription's sign-in, and the program connects to
//! the vendor itself.
//!
//! # Which subscription opens a session
//!
//! The first in the order of Settings › Providers that the user has on, is
//! signed in to and whose vendor opens the kind. One whose every account is
//! used up hands the offer on to the next; any other refusal ends the call.
//!
//! # From where
//!
//! A vendor may refuse a place, such as a data center or a country. The offer
//! goes out as every request of the subscription does, and once more from the
//! device the program runs on when that place is refused. The runner that
//! makes the request holds the account's token for it, so this is done only
//! for the user's own subscription on the user's own unrestricted device.

use jush_backend_providers::vault::entries::Vault;
use jush_device_interface::PortError;
use jush_plugin_interface::{MediaRefusal, PortFailure, PortRefusal, RealtimeAsk, RealtimeRefusal, RealtimeSession};
use jush_provider_common::media::MediaFailure;
use jush_provider_common::realtime::{RealtimeMaker, RealtimeOffer, RealtimeStarted};
use jush_provider_common::{ErrorCode, ProviderHttp};
use jush_provider_registry::entry::ProviderEntry;
use jush_provider_registry::registry::RegistryError;
use jush_shared_types::Metered;
use jush_web_api_protocol::ids::DeviceId;
use tokio_util::sync::CancellationToken;

use super::Shard;
use super::accounts::{AccountCall, Unmade};
use super::media::{model_of, vendor_refusal};

fn refused(refusal: RealtimeRefusal) -> PortFailure {
    PortFailure::Refused(PortRefusal::Realtime { refusal })
}

fn failed(error: impl ToString) -> PortFailure {
    refused(RealtimeRefusal::Vendor { refusal: MediaRefusal::Failed { message: error.to_string() } })
}

/// Opens the session `ask` offers for a program on `device`.
pub(crate) async fn start(
    shard: &Shard,
    device: Option<&DeviceId>,
    ask: RealtimeAsk,
    cancel: &CancellationToken,
) -> Result<RealtimeSession, PortFailure> {
    let offer = RealtimeOffer { kind: ask.kind, session: ask.session, sdp: ask.sdp };
    tokio::select! {
        opened = open(shard, device, &offer) => opened,
        () = cancel.cancelled() => Err(PortError::Ended("the call was stopped".into()).into()),
    }
}

async fn open(shard: &Shard, device: Option<&DeviceId>, offer: &RealtimeOffer) -> Result<RealtimeSession, PortFailure> {
    let services = shard.services();
    let mut none = RealtimeRefusal::NoSubscription;
    for entry in services.vault.entries_for(shard.user()).await.map_err(failed)? {
        if !opens(shard, &entry, offer).await.map_err(failed)? {
            continue;
        }
        match open_on(shard, &entry, device, offer).await {
            Ok(started) => return Ok(RealtimeSession { id: started.id, sdp: started.sdp }),
            // The next subscription may have some left.
            Err(refusal @ RealtimeRefusal::Vendor { refusal: MediaRefusal::UsedUp { .. } }) => none = refusal,
            Err(refusal) => return Err(refused(refusal)),
        }
    }
    Err(refused(none))
}

/// Whether `entry` as it is now would be sent `offer`.
async fn opens(shard: &Shard, entry: &ProviderEntry, offer: &RealtimeOffer) -> Result<bool, RegistryError> {
    let services = shard.services();
    if entry.active().is_none() {
        return Ok(false);
    }
    let preferences = services
        .control
        .preferences(shard.user().clone())
        .await
        .map_err(jush_provider_registry::store::StoreError::new)?;
    if preferences.hides_provider(&entry.id) {
        return Ok(false);
    }
    match services.provider_registry.provider_for(entry).await {
        Ok(provider) => Ok(provider.realtime().is_some_and(|realtime| realtime.opens(offer.kind))),
        // An entry that lacks what it needs opens nothing yet.
        Err(RegistryError::Incomplete) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Opens the session through `entry`, on its accounts in turn.
async fn open_on(
    shard: &Shard,
    entry: &ProviderEntry,
    device: Option<&DeviceId>,
    offer: &RealtimeOffer,
) -> Result<RealtimeStarted, RealtimeRefusal> {
    let services = shard.services();
    let manages = Vault::manages(shard.user(), entry);
    let unmade = |refusal| RealtimeRefusal::Vendor { refusal };
    let provider = services
        .provider_registry
        .provider_for(entry)
        .await
        .map_err(|error| unmade(MediaRefusal::Failed { message: error.to_string() }))?;
    let Some(realtime) = provider.realtime() else {
        return Err(RealtimeRefusal::NoSubscription);
    };
    let vendor = realtime.name().to_owned();
    let served = services.provider_registry.http_for(entry, shard.http().clone());
    let own = match device {
        Some(device) if manages && entry.through_device.as_ref() != Some(device) => own_device(shard, device).await,
        _ => None,
    };
    let from_device = own.map(|device| services.provider_registry.http_from(entry, shard.http().clone(), &device));
    // The windows a session counts against are the account's own: its vendor
    // names none for it.
    let model = model_of("");
    let call = AccountCall { entry, vendor: &vendor, model: &model, metered: Metered::Account, manages };
    let offered = async || {
        let now = services.vault.entry(entry.id.clone()).await.map_err(jush_provider_registry::store::StoreError::new)?;
        match now {
            Some(now) => opens(shard, &now, offer).await,
            None => Ok(false),
        }
    };
    let sent = call
        .send(shard, offered, async |provider, _, label| {
            let Some(realtime) = provider.realtime() else {
                return Err(Unmade::Refusal(MediaRefusal::NoProvider));
            };
            send(realtime, &served, from_device.as_ref(), offer)
                .await
                .map_err(|failure| Unmade::Vendor { failure, label })
        })
        .await;
    sent.map_err(|failure| match failure {
        Unmade::Vendor { failure, .. } if refuses_place(&failure) => RealtimeRefusal::Place { vendor: vendor.clone() },
        Unmade::Vendor { failure, label } => unmade(vendor_refusal(failure, vendor.clone(), label, manages)),
        Unmade::Refusal(refusal) => unmade(refusal),
    })
}

/// Sends `offer` as the subscription's requests go, and from the program's
/// device where the vendor refuses that place.
async fn send(
    realtime: &dyn RealtimeMaker,
    served: &ProviderHttp,
    from_device: Option<&ProviderHttp>,
    offer: &RealtimeOffer,
) -> Result<RealtimeStarted, MediaFailure> {
    let refusal = match realtime.start(served, offer).await.result {
        Err(failure) if refuses_place(&failure) => failure,
        ended => return ended,
    };
    let Some(device) = from_device else {
        return Err(refusal);
    };
    tracing::info!(event = "realtime.place_refused", refusal = ?refusal, "the vendor refused a session's offer; it is sent from the task's device");
    match realtime.start(device, offer).await.result {
        // The device could not send it: the vendor's refusal stands.
        Err(MediaFailure::Unanswered { cause, .. }) => {
            tracing::warn!(event = "realtime.device_unsent", cause, "a session's offer was not answered from the task's device");
            Err(refusal)
        }
        ended => ended,
    }
}

/// Whether the vendor refused the place an offer came from, for all it says.
fn refuses_place(failure: &MediaFailure) -> bool {
    matches!(failure, MediaFailure::Refused { code: Some(ErrorCode::PermissionDenied), .. })
}

/// `device` when it is one of the user's that may carry an account's token.
async fn own_device(shard: &Shard, device: &DeviceId) -> Option<DeviceId> {
    let devices = match shard.device_records().await {
        Ok(devices) => devices,
        Err(error) => {
            tracing::warn!(event = "realtime.devices_unread", error = &error as &dyn std::error::Error, "the user's devices were not read");
            return None;
        }
    };
    devices
        .into_iter()
        .find(|known| known.id == *device && !known.restricted)
        .map(|known| known.id)
}
