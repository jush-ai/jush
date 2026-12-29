//! The devices the machine manager runs a sandbox for, which the core reaches
//! as any other (`crates/core/src/device.rs`): the user's Cloud, and the
//! machines of subscription accounts the core holds (`accounts.rs`).

use jush_core_store::StorageError;
use jush_core_store::devices::{DeviceRecord, NewDevice};
use jush_core_sync::Part;
use jush_runner_protocol::wire::RunnerPlatform;
use jush_web_api_protocol::devices::DeviceRoute;
use jush_web_api_protocol::ids::DeviceId;

use crate::CloudCore;
use crate::isolation::{NETWORK_POLICY, network_policy_will_apply};
use crate::machine::{MachineKind, ManagedMachine};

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
            ..NewDevice::default()
        };
        let device = self.ensure_device(cloud, new).await?;
        self.marks().mark(Part::Cloud);
        Ok(device)
    }

    /// The machine the manager runs for `device`, if it is one of the user's.
    pub fn managed_machine(&self, device: &DeviceId) -> Option<ManagedMachine> {
        let kind = if self.product().cloud().as_ref() == Some(device) {
            MachineKind::Cloud
        } else {
            let machine = self.cloud_services().account_machine(device)?;
            (machine.owner == *self.user()).then_some(machine.kind)?.into()
        };
        Some(ManagedMachine { id: device.clone(), kind })
    }
}
