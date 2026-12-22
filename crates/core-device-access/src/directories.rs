//! A directory as the user types it, which a move and a new conversation
//! store at once, and as its device first names it
//! (`crates/core-device-access/src/access.rs`).
//!
//! A destination is stored as typed, with `~` expanded to the device's home and a
//! trailing separator dropped, and the move or the creation answers without
//! asking a device: a device that is slow, offline or a stopped Cloud holds nothing.
//! The first use of the directory on a connection asks its runner to create
//! it with its parents and name it as its file system keeps it, links followed;
//! the name then replaces what was typed, for every conversation there.

use jush_core_store::devices::DeviceRecord;
use jush_web_api_protocol::conversations::ConversationTarget;
use jush_web_api_protocol::devices::DeviceKind;
use jush_web_api_protocol::ids::DeviceId;

use crate::DeviceCore;
use crate::transition::ChangeRefusal;

impl dyn DeviceCore + '_ {
    /// `to` with its directory as typed, as a new conversation starts there.
    /// The Cloud's directory of a conversation or a Fork's source's is one the
    /// core made and names as it is. The Cloud is a destination only where
    /// whoever runs the core runs one, as a device is only while it exists.
    pub async fn resolved_destination(
        &self,
        to: ConversationTarget,
    ) -> Result<ConversationTarget, ChangeRefusal> {
        match to {
            ConversationTarget::Device { device_id, path } => {
                let path = self.device_directory(&device_id, &path).await?;
                Ok(ConversationTarget::Device { device_id, path })
            }
            ConversationTarget::Cloud { .. } => {
                crate::cloud::cloud_of(self)?;
                Ok(to)
            }
        }
    }

    /// `path` on the user's paired device `device_id` as typed.
    pub async fn device_directory(&self, device_id: &DeviceId, path: &str) -> Result<String, ChangeRefusal> {
        let device = self.paired_device(device_id).await?;
        typed_directory(&device, path)
    }

    /// The user's paired device `device_id`.
    async fn paired_device(&self, device_id: &DeviceId) -> Result<DeviceRecord, ChangeRefusal> {
        self.store()
            .device(device_id.clone())
            .await?
            .filter(|device| device.kind == DeviceKind::User)
            .ok_or(ChangeRefusal::DeviceNotFound)
    }

    /// A move's destination `to` as typed, for the move to store and answer:
    ///
    /// - A directory of a paired device is stored as it is typed.
    /// - A Cloud directory a move names, as `jush device move` does, is stored
    ///   as typed, and the Cloud is not woken for it.
    /// - The Cloud's directory of a conversation is one the core made.
    pub async fn move_destination(
        &self,
        to: ConversationTarget,
    ) -> Result<ConversationTarget, ChangeRefusal> {
        match to {
            ConversationTarget::Device { device_id, path } => {
                let device = self.paired_device(&device_id).await?;
                let path = typed_directory(&device, &path)?;
                Ok(ConversationTarget::Device { device_id, path })
            }
            ConversationTarget::Cloud { path: Some(path) } => {
                let device = crate::cloud::cloud_of(self)?.cloud_device().await?;
                let path = typed_directory(&device, &path)?;
                Ok(ConversationTarget::Cloud { path: Some(path) })
            }
            ConversationTarget::Cloud { path: None } => {
                crate::cloud::cloud_of(self)?;
                Ok(ConversationTarget::Cloud { path: None })
            }
        }
    }
}

/// `path` as typed on `device`: `~` and `~/…` are the device's home, and the
/// result must be absolute there.
fn typed_directory(device: &DeviceRecord, path: &str) -> Result<String, ChangeRefusal> {
    let name = if device.kind == DeviceKind::Managed { "Cloud" } else { device.name.as_str() };
    let paths = device.platform.paths();
    let path = match paths.home_relative(path) {
        Some(_) => {
            let home = match device.kind {
                DeviceKind::Managed => device.home.as_deref().unwrap_or(jush_core_store::CLOUD_HOME),
                DeviceKind::User => device.home.as_deref().ok_or(ChangeRefusal::DeviceHomeUnknown)?,
            };
            paths.from_home(home, path)
        }
        None => path.to_owned(),
    };
    if !paths.is_absolute(&path) {
        return Err(ChangeRefusal::NotADirectory(format!("{path}: give an absolute directory on {name}")));
    }
    Ok(path)
}
