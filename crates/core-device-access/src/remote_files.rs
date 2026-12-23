//! Files on the user's devices that a message refers to.
//!
//! - Every referenced device must be the user's and connected before any is
//!   granted.
//! - A device that is not the conversation's primary device is reached, so
//!   its release waits for the conversation to let go of it.
//! - Each reference keeps its device's identity and the shell-quoted command
//!   that reads the file when the agent runs it: `jush device shell --device`,
//!   which reads it wherever the conversation works by then, and where no
//!   plugin has that command, `cat` for a file of the conversation's own device
//!   and none for another's, which only a plugin of the program's reaches.
//!
//! A reference is no snapshot of the file's bytes: a device revoked or
//! disconnected before the read makes the command fail.

use jush_core_store::StorageError;
use jush_core_store::conversation_index::{ChangeOutcome, RecordChange};
use jush_core_store::devices::DeviceRecord;
use jush_shared_types::UserContentBlock;
use jush_web_api_protocol::ids::{ConversationId, DeviceId};

use crate::DeviceCore;

/// A file a message names on one of the user's devices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteFile {
    pub device: String,
    /// Absolute on the device.
    pub path: String,
}

/// Why a message's remote files are granted none.
#[derive(Debug, thiserror::Error)]
pub enum RemoteFileRefusal {
    #[error("Referenced device is not accessible")]
    NotAccessible,
    #[error("Referenced device {0} is offline")]
    Offline(String),
    #[error("A referenced path cannot be written in a shell command")]
    Unquotable,
    #[error(transparent)]
    Storage(#[from] StorageError),
}

impl dyn DeviceCore + '_ {
    /// The reference each of `files` stands for, in their order;
    /// `device_shell` says whether a plugin has `jush device shell`.
    pub async fn reference_remote_files(
        &self,
        conversation: &ConversationId,
        files: &[RemoteFile],
        device_shell: bool,
    ) -> Result<Vec<UserContentBlock>, RemoteFileRefusal> {
        let store = self.store();
        let record = store
            .conversation(conversation.clone())
            .await?
            .ok_or(RemoteFileRefusal::NotAccessible)?;
        let mut devices: Vec<DeviceRecord> = Vec::new();
        for file in files {
            let id = DeviceId::try_from(file.device.as_str())
                .map_err(|_| RemoteFileRefusal::NotAccessible)?;
            if devices.iter().any(|device| device.id == id) {
                continue;
            }
            let device = store
                .device(id)
                .await?
                .filter(DeviceRecord::is_device)
                .ok_or(RemoteFileRefusal::NotAccessible)?;
            if !self.devices().online(&device.id) {
                return Err(RemoteFileRefusal::Offline(device.name));
            }
            devices.push(device);
        }
        let primary = record.target.device;
        let references = files
            .iter()
            .map(|file| {
                let device = devices
                    .iter()
                    .find(|device| device.id.as_str() == file.device)
                    .expect("every referenced device was checked");
                let read = format!("cat -- {}", quote(&file.path)?);
                let command = if device_shell {
                    Some(format!("jush device shell --device {} {}", quote(device.id.as_str())?, quote(&read)?))
                } else {
                    (device.id == primary).then_some(read)
                };
                Ok(reference(device, &file.path, command.as_deref()))
            })
            .collect::<Result<Vec<_>, RemoteFileRefusal>>()?;
        for device in devices {
            if device.id == primary {
                continue;
            }
            let reached = store
                .change_conversation(record.id.clone(), RecordChange::Reach(device.id))
                .await?;
            if reached == ChangeOutcome::Missing {
                return Err(RemoteFileRefusal::NotAccessible);
            }
        }
        Ok(references)
    }
}

/// The text a model reads for `path` on `device`: a `file:` URL of the path
/// that names the device and `command`, which reads the file.
fn reference(device: &DeviceRecord, path: &str, command: Option<&str>) -> UserContentBlock {
    let mut url = url::Url::parse("file:///").expect("the root file URL parses");
    url.set_path(path);
    let mut query = url.query_pairs_mut();
    query.append_pair("device", &device.name).append_pair("deviceId", device.id.as_str());
    if let Some(command) = command {
        query.append_pair("readCommand", command);
    }
    drop(query);
    UserContentBlock::Reference { reference: url.into() }
}

/// `word` as one shell word.
fn quote(word: &str) -> Result<String, RemoteFileRefusal> {
    shlex::try_quote(word)
        .map(|quoted| quoted.into_owned())
        .map_err(|_| RemoteFileRefusal::Unquotable)
}
