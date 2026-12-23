//! The Cloud's side of the user's core (`crates/core/src/lib.rs`): what the
//! Cloud needs of the core (`CloudCore`), with what the server keeps in the
//! core for it (`CloudSide`), and the machines as the core sees them: devices
//! the server starts and stops (`DeviceKeeper`), and the machines
//! subscription accounts run on (`AccountMachines`).

use std::rc::Rc;
use std::time::Duration;

use jush_backend_database::control::ControlService;
use jush_core::Core;
use jush_core::holds::{IdleHold, ResetHold};
use jush_backend_product_store::{ProductStore, session_of};
use jush_core_device_access::account_machines::{AccountMachines, CloudError, MachineAccess};
use jush_core_device_access::keeper::{Asks, DeviceHold, DeviceKeeper, StartError};
use jush_core_idle_watch::Activity;
use jush_core_providers::vault::entries::Vault;
use jush_core_devices::devices::Devices;
use jush_core_devices::public_url::PublicUrl;
use jush_core_store::StorageError;
use jush_core_store::devices::{DeviceChange, DeviceRecord, NewDevice};
use jush_core_store::store::CoreStore;
use jush_core_sync::UserMarks;
use jush_plugin_host::Lost;
use jush_provider_registry::registry::ProviderRegistry;
use jush_runner_client::Admission;
use jush_web_api_protocol::ids::{ConversationId, DeviceId, ProviderId, UserId};
use futures_util::future::LocalBoxFuture;
use tokio_util::sync::WaitForCancellationFuture;
use tokio_util::task::TaskTracker;

use crate::machine::Cloud;
use crate::{CloudServices, CloudCore, CloudSide, ConversationHold};

impl ConversationHold for IdleHold {}

impl ConversationHold for ResetHold {}

/// What the server keeps in `core` for its Cloud.
fn side(core: &Core) -> &CloudSide {
    core.extension()
        .expect("the server starts each of its cores with its Cloud's side")
}

impl CloudCore for Core {
    fn user(&self) -> &UserId {
        Core::user(self)
    }

    fn cloud(&self) -> &Cloud {
        &side(self).cloud
    }

    fn devices(&self) -> &Devices {
        Core::devices(self)
    }

    fn control(&self) -> &ControlService {
        &side(self).control
    }

    fn store(&self) -> &CoreStore {
        Core::store(self)
    }

    fn product(&self) -> &ProductStore {
        &side(self).product
    }

    fn cloud_services(&self) -> &CloudServices {
        &side(self).services
    }

    fn public_url(&self) -> &PublicUrl {
        &self.services().public_url
    }

    fn idle_window(&self) -> Duration {
        self.services().lifecycle.idle_window
    }

    fn marks(&self) -> UserMarks {
        self.services().sync.of(Core::user(self))
    }

    fn vault(&self) -> &Vault {
        &self.services().vault
    }

    fn provider_registry(&self) -> &ProviderRegistry {
        &self.services().provider_registry
    }

    fn tasks(&self) -> &TaskTracker {
        Core::tasks(self)
    }

    fn closed(&self) -> WaitForCancellationFuture<'_> {
        Core::closed(self)
    }

    fn this(&self) -> Rc<dyn CloudCore> {
        Core::this(self)
    }

    fn ensure_device(&self, id: DeviceId, new: NewDevice) -> LocalBoxFuture<'_, Result<DeviceRecord, StorageError>> {
        Box::pin(Core::ensure_device(self, id, new))
    }

    fn change_device(&self, device: DeviceId, change: DeviceChange) -> LocalBoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move { Core::change_device(self, device, change).await.map(|_| ()) })
    }

    fn announce_device(&self, device: DeviceId, id: String, text: &'static str) -> LocalBoxFuture<'_, Result<(), StorageError>> {
        Box::pin(Core::announce_device(self, device, id, text.to_owned()))
    }

    fn activity(&self, conversation: &ConversationId) -> Activity {
        self.conversation_activity(conversation)
    }

    fn tree_providers(&self, conversation: &ConversationId) -> Vec<ProviderId> {
        Core::tree_providers(self, conversation)
    }

    fn attended(&self, conversation: &ConversationId) -> bool {
        Core::attended(self, conversation)
    }

    fn hold_for_idle(&self, conversation: &ConversationId) -> Option<Box<dyn ConversationHold>> {
        let held: Box<dyn ConversationHold> = Box::new(Core::hold_for_idle(self, conversation)?);
        Some(held)
    }

    fn packages_lost(&self, device: &DeviceId) {
        let core = Core::this(self);
        let device = device.clone();
        Core::tasks(self).spawn_local(async move {
            core.package_lost(&device, Lost::Every).await;
        });
    }

    fn hold_for_reset<'a>(
        &'a self,
        conversation: &'a ConversationId,
        files_on_cloud: bool,
        hold: Duration,
    ) -> LocalBoxFuture<'a, Option<Box<dyn ConversationHold>>> {
        Box::pin(async move {
            let held: Box<dyn ConversationHold> =
                Box::new(Core::hold_for_reset(self, conversation, files_on_cloud, hold).await?);
            Some(held)
        })
    }
}

/// The core as its Cloud sees it, whose operations it is.
pub trait CloudOfCore {
    fn cloud_core(&self) -> &(dyn CloudCore + 'static);
}

impl CloudOfCore for Core {
    fn cloud_core(&self) -> &(dyn CloudCore + 'static) {
        self
    }
}

/// The machines the server runs for the core's user, as the core sees them.
pub struct UserCloud(pub Rc<Core>);

impl UserCloud {
    /// The record of `device`, a machine the server runs.
    async fn record(&self, device: &DeviceId) -> Result<DeviceRecord, CloudError> {
        let core = self.0.cloud_core();
        if let Some(machine) = core.cloud().of(device) {
            return Ok(machine.device.clone());
        }
        let record = core.store().device(device.clone()).await?;
        record.ok_or_else(|| CloudError::Failed("The machine was removed".into()))
    }
}

impl DeviceKeeper for UserCloud {
    /// A machine that runs subscription accounts is kept too: its commands
    /// end with its sandbox as the Cloud's do.
    fn keeps(&self, device: &DeviceId) -> bool {
        let core = self.0.cloud_core();
        core.product().cloud().as_ref() == Some(device) || core.cloud().of(device).is_some()
    }

    /// Its idle watch counts the holds alone.
    fn stops_unheld(&self, device: &DeviceId) -> bool {
        self.keeps(device)
    }

    fn hold<'a>(&'a self, device: &'a DeviceId, _: Asks) -> LocalBoxFuture<'a, Result<Option<DeviceHold>, StartError>> {
        Box::pin(async move {
            let record = self.record(device).await?;
            Ok(Some(self.0.cloud_core().admit_cloud(&record).await?))
        })
    }

    fn operation_admission<'a>(&'a self, device: &'a DeviceId) -> LocalBoxFuture<'a, Result<Admission, StorageError>> {
        Box::pin(async move {
            let core = self.0.cloud_core();
            match core.store().device(device.clone()).await? {
                Some(record) => core.operation_admission(&record).await,
                None => Ok(Admission::Free),
            }
        })
    }

    /// A conversation's own directory on the Cloud, which its first command
    /// makes.
    fn makes_directory(&self, device: &DeviceId, path: &str) -> bool {
        self.0.cloud_core().product().cloud().as_ref() == Some(device) && session_of(path).is_some()
    }

    fn stop(&self) {
        side(&self.0).cloud.stop();
    }

    fn close(&self) -> LocalBoxFuture<'_, ()> {
        Box::pin(self.0.cloud_core().close_cloud())
    }
}

impl AccountMachines for UserCloud {
    fn subscriptions_access(&self) -> LocalBoxFuture<'_, Result<MachineAccess, CloudError>> {
        Box::pin(self.0.cloud_core().subscriptions_access())
    }

    fn account_access<'a>(&'a self, device: &'a DeviceId) -> LocalBoxFuture<'a, Result<MachineAccess, CloudError>> {
        Box::pin(self.0.cloud_core().account_access(device))
    }

    fn running_account_access(&self, device: &DeviceId) -> Option<MachineAccess> {
        self.0.cloud_core().running_account_access(device)
    }

    fn account_machine_runs(&self, device: &DeviceId) -> bool {
        self.0.cloud_core().account_machine_runs(device)
    }

    fn stop_account_machine<'a>(&'a self, device: &'a DeviceId) -> LocalBoxFuture<'a, Result<(), CloudError>> {
        Box::pin(self.0.cloud_core().stop_account_machine(device))
    }

    fn remove_account_machine<'a>(&'a self, device: &'a DeviceId) -> LocalBoxFuture<'a, Result<(), CloudError>> {
        Box::pin(self.0.cloud_core().remove_account_machine(device))
    }

    fn proxies_unavailable(&self) -> Option<String> {
        self.0.cloud_core().cloud_services().machines.proxies_unavailable()
    }
}
