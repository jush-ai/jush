//! The machines themselves, for work that is no conversation's.
//!
//! The user's Cloud is the device `cloud_device` names, which the core reaches
//! as any other (`crates/core/src/device.rs`). A machine that runs
//! subscription accounts is reached here alone: its admission wakes it when it
//! is stopped, and is held while the work runs.

use jush_core_device_access::account_machines::MachineAccess;
use jush_core_store::StorageError;
use jush_core_store::devices::{DeviceRecord, ManagedMachine, NewDevice};
use jush_core_sync::Part;
use jush_runner_protocol::wire::RunnerPlatform;
use jush_web_api_protocol::devices::DeviceRoute;
use jush_web_api_protocol::ids::DeviceId;

use crate::CloudCore;
use crate::isolation::{NETWORK_POLICY, network_policy_will_apply};
use crate::machine::CloudError;

/// The name every user's Cloud has, which the pages and the agents call it by.
const NAME: &str = "Cloud";

/// The home of a Cloud, which its image sets (`crates/machine-manager/src/lib.rs`).
pub const CLOUD_HOME: &str = "/home/jush";

impl dyn CloudCore {
    /// The user's Cloud, made on its first use, which the user's pages then
    /// show among the devices and as the Cloud.
    ///
    /// Its row names it before the core knows it, so a server that stopped in
    /// between finds the same one.
    pub async fn cloud_device(&self) -> Result<DeviceRecord, StorageError> {
        let cloud = self.product().cloud_or_new().await?;
        if let Some(device) = self.store().device(cloud.clone()).await? {
            return Ok(device);
        }
        let limited = network_policy_will_apply(self.control(), self.cloud_services()).await?;
        let new = NewDevice {
            name: Some(NAME.to_owned()),
            about: limited.then(|| NETWORK_POLICY.to_owned()),
            // Its bytes always go through the server, beside which it runs.
            route: Some(DeviceRoute::Server),
            platform: Some(RunnerPlatform::Linux),
            home: Some(CLOUD_HOME.to_owned()),
        };
        let device = self.ensure_device(cloud, new).await?;
        self.marks().mark(Part::Cloud);
        Ok(device)
    }

    /// The Subscriptions machine, made on its first use and woken when it is
    /// stopped, for the core of the instance's master, whose record it
    /// is.
    pub async fn subscriptions_access(&self) -> Result<MachineAccess, CloudError> {
        let device = self.store().subscriptions_machine_or_create().await?;
        self.access(device).await
    }

    /// The machine of one of the user's subscription accounts, woken when it
    /// is stopped. One that is no longer the user's, as after its removal,
    /// is refused.
    pub async fn account_access(&self, device: &DeviceId) -> Result<MachineAccess, CloudError> {
        let device = self
            .store()
            .device(device.clone())
            .await?
            .filter(|record| record.machine == Some(ManagedMachine::Account))
            .ok_or_else(|| CloudError::Failed("The account's machine was removed".into()))?;
        self.access(device).await
    }

    /// The machine of one of the user's subscription accounts if it runs now,
    /// for routine work, which starts no machine; none when it doesn't run.
    pub fn running_account_access(&self, device: &DeviceId) -> Option<MachineAccess> {
        let machine = self.cloud().account(device)?;
        let admission = self.admit_running(&machine)?;
        let home = self.devices().home(device)?;
        let remote = self
            .devices()
            .machine_device(device, home.clone(), admission.per_operation.clone());
        Some(MachineAccess::new(machine.device.clone(), remote, home, admission))
    }

    /// The managed machine `device`, woken when it is stopped.
    async fn access(&self, device: DeviceRecord) -> Result<MachineAccess, CloudError> {
        let admission = self.admit_cloud(&device).await?;
        let home = self.devices().home(&device.id).ok_or_else(|| {
            CloudError::Failed("The machine did not report its home directory".into())
        })?;
        let remote =
            self.devices()
                .machine_device(&device.id, home.clone(), admission.per_operation.clone());
        Ok(MachineAccess::new(device, remote, home, admission))
    }
}
