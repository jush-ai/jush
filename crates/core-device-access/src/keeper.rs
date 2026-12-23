//! Kept devices, which whoever runs the core starts and stops: a container
//! that is paused while nobody uses it, or a user's Cloud.
//!
//! The core asks for a device that work needs ([`DeviceKeeper::hold`]), holds
//! what it was given for as long as the work lasts, and knows nothing of how
//! the device starts.

use futures_util::future::LocalBoxFuture;
use jush_core_store::StorageError;
use jush_runner_client::Admission;
use jush_shared_gates::GateLease;
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::ids::DeviceId;

/// Whose work needs a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asks {
    /// A conversation's: it waits for the end of a start under way.
    Conversation,
    /// That of whoever runs the core: it goes on once a runner serves the
    /// device, as a start may set its machine up with it.
    Owner,
}

/// Whoever starts and stops devices of the core.
pub trait DeviceKeeper {
    /// Whether it starts or stops `device`, so that work there holds it.
    fn keeps(&self, device: &DeviceId) -> bool;

    /// Starts `device` when no runner serves it, joining a start under way,
    /// and holds it for the work of `asks`. None when no runner serves it all
    /// the same: the device is away, as a computer that is closed. Dropping
    /// the future ends no start.
    fn hold<'a>(&'a self, device: &'a DeviceId, asks: Asks) -> LocalBoxFuture<'a, Result<Option<DeviceHold>, StartError>>;

    /// Whether it may stop `device` under a command that holds nothing. A
    /// conversation that moves away while the device's runner is not connected
    /// then keeps the holds of its commands there.
    fn stops_unheld(&self, _device: &DeviceId) -> bool {
        false
    }

    /// What each operation on `device` takes that holds nothing of its own,
    /// as a command its runner took up: it starts nothing.
    fn operation_admission<'a>(&'a self, device: &'a DeviceId) -> LocalBoxFuture<'a, Result<Admission, StorageError>>;

    /// Whether the directory `path` on `device` is the keeper's to make, so
    /// that a read finds it empty where nothing ran yet, not missing.
    fn makes_directory(&self, _device: &DeviceId, _path: &str) -> bool {
        false
    }

    /// Starts nothing more, and stops nothing, as the core starts to close.
    fn stop(&self);

    /// Closes once the core's agents are gone: what is under way finishes,
    /// and a running device keeps running for whoever starts the core next.
    fn close(&self) -> LocalBoxFuture<'_, ()>;
}

/// A hold of a device: whoever keeps the device lets it run while it is held,
/// and each operation made under it takes `per_operation`.
pub struct DeviceHold {
    pub device: DeviceId,
    pub per_operation: Admission,
    _held: GateLease,
}

impl DeviceHold {
    pub fn new(device: DeviceId, per_operation: Admission, held: GateLease) -> Self {
        Self {
            device,
            per_operation,
            _held: held,
        }
    }
}

/// Why a device that work needs could not be started, in the words the agent
/// and the user read, with the code and the HTTP status a request answers
/// with.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct StartError {
    pub code: ErrorCode,
    pub status: u16,
    pub message: String,
}
