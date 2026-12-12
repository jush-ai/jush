//! Machine access (`crates/backend-device-access/src/lib.rs`): the user's Cloud
//! itself, for work that needs it rather than a conversation's files on it,
//! such as making a Cloud project's directory.
//!
//! It takes the Cloud's admission, which wakes a stopped Cloud or waits for a
//! running reset, and no conversation's file gate.

use jush_backend_database::StorageError;
use jush_backend_database::devices::{DeviceRecord, ManagedMachine};
use jush_backend_page_sync::Part;
use jush_runner_client::RemoteDevice;
use jush_web_api_protocol::ids::DeviceId;

use crate::CloudShard;
use crate::machine::{CloudAdmission, CloudError};

/// The user's Cloud, running, and a device on it that starts in its home;
/// the Cloud stays admitted while this is held.
pub struct MachineAccess {
    pub device: DeviceRecord,
    pub remote: RemoteDevice,
    /// The home directory the Cloud's runner reported.
    pub home: String,
    _admission: CloudAdmission,
}

impl dyn CloudShard {
    /// The user's Cloud device, made on its first use, which the user's
    /// pages then show among the devices and as the Cloud.
    pub async fn cloud_device(&self) -> Result<DeviceRecord, StorageError> {
        let control = self.control();
        if let Some(device) = control.managed_device(self.user().clone()).await? {
            return Ok(device);
        }
        let device = control
            .managed_device_or_create(self.user().clone())
            .await?;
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
    /// stopped, for the shard of the instance's master, whose record it
    /// is.
    pub async fn subscriptions_access(&self) -> Result<MachineAccess, CloudError> {
        let device = self
            .control()
            .managed_machine_or_create(self.user().clone(), ManagedMachine::Subscriptions)
            .await?;
        self.access(device).await
    }

    /// The machine of one of the user's subscription accounts, woken when it
    /// is stopped. One that is no longer the user's, as after its removal,
    /// is refused.
    pub async fn account_access(&self, device: &DeviceId) -> Result<MachineAccess, CloudError> {
        let device = self
            .control()
            .device(device.clone())
            .await?
            .filter(|record| record.user == *self.user() && record.machine == Some(ManagedMachine::Account))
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
        Some(MachineAccess {
            device: machine.device.clone(),
            remote,
            home,
            _admission: admission,
        })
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
        Ok(MachineAccess {
            device,
            remote,
            home,
            _admission: admission,
        })
    }
}
