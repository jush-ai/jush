//! A directory as the user or a program types it, which a move and a new
//! conversation store at once, and as its device first names it
//! (`crates/core-device-access/src/access.rs`).
//!
//! A destination is stored as typed (`crates/core-store/src/selection.rs`), and
//! the move or the creation answers without asking a device: a device that is
//! slow, offline or stopped holds nothing. The first use of the directory on a
//! connection asks its runner to create it with its parents and name it as its
//! file system keeps it, links followed; the name then replaces what was typed,
//! for every conversation there.

use jush_core_store::devices::DeviceRecord;
use jush_device_paths::DevicePaths;
use jush_web_api_protocol::conversations::ConversationTarget;

use crate::DeviceCore;
use crate::transition::ChangeRefusal;

impl dyn DeviceCore + '_ {
    /// `to`, whose device the core must have and whose directory must be one
    /// there: absolute, or named from the device's home.
    pub async fn destination(&self, to: ConversationTarget) -> Result<ConversationTarget, ChangeRefusal> {
        let device = self
            .store()
            .device(to.device.clone())
            .await?
            .filter(DeviceRecord::is_device)
            .ok_or(ChangeRefusal::DeviceNotFound)?;
        if let Some(path) = &to.path
            && !names_directory(&device, path)
        {
            return Err(ChangeRefusal::NotADirectory(format!(
                "{path}: give an absolute directory on {}",
                device.name
            )));
        }
        Ok(to)
    }
}

/// Whether `path` names a directory on `device`. A device whose runner never
/// connected may be of any system.
fn names_directory(device: &DeviceRecord, path: &str) -> bool {
    let names = |paths: DevicePaths| paths.home_relative(path).is_some() || paths.is_absolute(path);
    match device.report {
        Some(_) => names(device.platform.paths()),
        None => names(DevicePaths::Posix) || names(DevicePaths::Windows),
    }
}
