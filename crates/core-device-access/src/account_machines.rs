//! The machines subscription accounts run on, as the core asks for them of
//! whoever runs it.

use jush_core_store::StorageError;
use jush_core_store::devices::DeviceRecord;
use jush_runner_client::RemoteDevice;
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::ids::DeviceId;
use futures_util::future::LocalBoxFuture;

use crate::keeper::{DeviceHold, StartError};

/// The machines that run the accounts of the core's principal.
pub trait AccountMachines {
    /// The Subscriptions machine, made on its first use and woken when it is
    /// stopped, for the core of the instance's master, whose record it is.
    fn subscriptions_access(&self) -> LocalBoxFuture<'_, Result<MachineAccess, CloudError>>;

    /// The machine of one of the user's subscription accounts, woken when it
    /// is stopped. One that is no longer the user's, as after its removal,
    /// is refused.
    fn account_access<'a>(&'a self, device: &'a DeviceId) -> LocalBoxFuture<'a, Result<MachineAccess, CloudError>>;

    /// The machine of one of the user's subscription accounts if it runs now,
    /// for routine work, which starts no machine; none when it doesn't run.
    fn running_account_access(&self, device: &DeviceId) -> Option<MachineAccess>;

    /// Whether the account machine `device` takes work now without being
    /// woken, as routine work asks.
    fn account_machine_runs(&self, device: &DeviceId) -> bool;

    /// Stops the account machine `device` if it runs, as a change of its
    /// proxy does: its jobs end, and it starts with the new proxy at its next
    /// need.
    fn stop_account_machine<'a>(&'a self, device: &'a DeviceId) -> LocalBoxFuture<'a, Result<(), CloudError>>;

    /// Removes the account machine `device`: it stops if it runs, the manager
    /// deletes its storage, and its record goes.
    fn remove_account_machine<'a>(&'a self, device: &'a DeviceId) -> LocalBoxFuture<'a, Result<(), CloudError>>;

    /// Why no machine can run behind a proxy, which a new use of one needs;
    /// none when machines can.
    fn proxies_unavailable(&self) -> Option<String>;
}

/// A managed machine, running, and a device on it that starts in its home;
/// the machine stays admitted while this is held.
pub struct MachineAccess {
    pub device: DeviceRecord,
    pub remote: RemoteDevice,
    /// The home directory the machine's runner reported.
    pub home: String,
    _hold: DeviceHold,
}

impl MachineAccess {
    pub fn new(device: DeviceRecord, remote: RemoteDevice, home: String, hold: DeviceHold) -> Self {
        Self {
            device,
            remote,
            home,
            _hold: hold,
        }
    }
}

/// The account machines of `core`'s starter.
pub fn machines_of(core: &(impl crate::DeviceCore + ?Sized)) -> Result<std::rc::Rc<dyn AccountMachines>, CloudError> {
    core.account_machines().ok_or(CloudError::Absent)
}

/// Why a managed machine, a Cloud among them, admits no operation, or why one
/// of its transitions failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CloudError {
    /// Whoever runs the core runs no Cloud.
    #[error("No Cloud runs here")]
    Absent,
    #[error("Cloud is shutting down")]
    Closed,
    /// Its runtime was lost too often in a short time.
    #[error("Cloud repeatedly failed; reset the environment to recover")]
    CrashLoop,
    #[error("Cloud capacity is currently full; retry later")]
    Capacity,
    /// Another reset holds the Cloud.
    #[error("Another reset is in progress")]
    Resetting,
    /// A boot, a save or a reset failed, or the machine manager did.
    #[error("{0}")]
    Failed(String),
}

impl CloudError {
    /// The code and HTTP status an operation refused this way answers with.
    pub fn code(&self) -> (ErrorCode, u16) {
        match self {
            Self::Absent => (ErrorCode::CloudUnavailable, 503),
            Self::Closed => (ErrorCode::BackendClosing, 503),
            Self::CrashLoop => (ErrorCode::CloudCrashLoop, 503),
            Self::Capacity => (ErrorCode::CloudCapacity, 503),
            Self::Resetting => (ErrorCode::CloudResetting, 409),
            Self::Failed(_) => (ErrorCode::CloudUnavailable, 503),
        }
    }
}

impl From<StorageError> for CloudError {
    fn from(error: StorageError) -> Self {
        tracing::error!(
            event = "cloud_records.failed",
            error = &error as &dyn std::error::Error,
            "the Cloud's records failed"
        );
        Self::Failed(format!(
            "The Cloud's records could not be read or written: {error}"
        ))
    }
}

impl From<CloudError> for StartError {
    fn from(error: CloudError) -> Self {
        let (code, status) = error.code();
        Self {
            code,
            status,
            message: error.to_string(),
        }
    }
}
