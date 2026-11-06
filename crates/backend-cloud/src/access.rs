//! Machine access (`crates/core-device-access/src/lib.rs`): the user's Cloud
//! itself, for work that needs it rather than a conversation's files on it,
//! such as making a Cloud project's directory.
//!
//! It takes the Cloud's admission, which wakes a stopped Cloud or waits for a
//! running reset, and no conversation's file gate.

use jush_core_store::StorageError;
use jush_core_store::devices::{DeviceRecord, ManagedMachine};
use jush_core_sync::Part;
use jush_web_api_protocol::ids::DeviceId;

use crate::CloudCore;
use crate::machine::CloudError;
use jush_core_device_access::cloud::MachineAccess;

impl dyn CloudCore {
    /// The user's Cloud device, made on its first use, which the user's
    /// pages then show among the devices and as the Cloud.
    pub async fn cloud_device(&self) -> Result<DeviceRecord, StorageError> {
        let store = self.store();
        if let Some(device) = store.managed_device().await? {
            return Ok(device);
        }
        let device = store.managed_device_or_create().await?;
        let marks = self.marks();
        marks.mark(Part::Devices);
        marks.mark(Part::Cloud);
        Ok(device)
    }

    /// The user's Cloud, made on its first use and woken when it is stopped.
    pub async fn machine_access(&self) -> Result<MachineAccess, CloudError> {
        let device = self.cloud_device().await?;
        self.access(device).await
    }

    /// The Subscriptions machine, made on its first use and woken when it is
    /// stopped, for the core of the instance's master, whose record it
    /// is.
    pub async fn subscriptions_access(&self) -> Result<MachineAccess, CloudError> {
        let device = self
            .store()
            .managed_machine_or_create(ManagedMachine::Subscriptions)
            .await?;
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
