//! The devices each conversation has attached, as the plugin's value
//! `devices.<conversation>`.
//!
//! A device is attached once, and stays until it is detached or the
//! conversation is deleted; a revoked one is no longer listed, as the core
//! has no device of its id. The conversation's primary device is never one
//! of them: a move to an attached device takes it out, and the device a move
//! leaves is attached, starting in the directory the conversation worked in
//! there. A fork starts with none, since its work left nothing on them.

use std::collections::HashMap;

use jush_plugin_interface::{CoreDevice, PluginError, PluginPort, Scope, StoredValue};
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex;

/// The prefix of the key of a conversation's value.
pub const PREFIX: &str = "devices.";

/// A conversation's attached devices.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Attached {
    /// First attached first.
    pub devices: Vec<AttachedDevice>,
    /// The device the latest move left, while it stays attached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub departed: Option<Departed>,
}

impl Attached {
    /// What the agents of a conversation on `primary` call its devices, of
    /// the user's `devices`: each its name, and one whose name the primary
    /// device or one attached before it goes by the first free `name-2`,
    /// `name-3` and so on, so no name stands for two of them.
    pub fn names(&self, primary: Option<&DeviceId>, devices: &[CoreDevice]) -> HashMap<DeviceId, String> {
        let mut names: HashMap<DeviceId, String> = HashMap::new();
        for id in primary.into_iter().chain(self.devices.iter().map(|each| &each.device)) {
            let Some(device) = devices.iter().find(|device| device.id == *id) else {
                continue;
            };
            let mut name = device.name.clone();
            let mut suffix = 2;
            while names.iter().any(|(other, taken)| other != id && *taken == name) {
                name = format!("{}-{suffix}", device.name);
                suffix += 1;
            }
            names.insert(id.clone(), name);
        }
        names
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttachedDevice {
    pub device: DeviceId,
    /// Where its commands start; the device's home for none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory: Option<String>,
}

/// The device a move left, and the directory the conversation worked in
/// there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Departed {
    pub device: DeviceId,
    pub directory: String,
}

/// The conversations' attached devices of one user.
#[derive(Default)]
pub(crate) struct Store {
    /// Held by each change, so two never interleave.
    changing: Mutex<()>,
}

fn key(conversation: &ConversationId) -> String {
    format!("{PREFIX}{conversation}")
}

fn read(stored: StoredValue) -> Result<Attached, PluginError> {
    serde_json::from_value(stored.value)
        .map_err(|error| PluginError::failed(format!("the attached devices do not read: {error}")))
}

fn encode(attached: &Attached) -> Value {
    serde_json::to_value(attached).expect("the attached devices encode as JSON")
}

impl Store {
    pub async fn attached(&self, port: &PluginPort, conversation: &ConversationId) -> Result<Attached, PluginError> {
        port.value(key(conversation)).await?.map_or_else(|| Ok(Attached::default()), read)
    }

    /// Applies `change` to the conversation's attached devices, writes them
    /// when it changed them, and tells the page.
    async fn change<T>(
        &self,
        port: &PluginPort,
        conversation: &ConversationId,
        change: impl FnOnce(&mut Attached) -> T,
    ) -> Result<(T, bool), PluginError> {
        let _changing = self.changing.lock().await;
        let stored = port.value(key(conversation)).await?;
        let revision = stored.as_ref().map(|stored| stored.revision);
        let before = stored.map_or_else(|| Ok(Attached::default()), read)?;
        let mut attached = before.clone();
        let answer = change(&mut attached);
        let changed = attached != before;
        if changed {
            if attached == Attached::default() {
                if let Some(revision) = revision {
                    port.remove_value(key(conversation), revision).await?;
                }
            } else {
                port.write_value(key(conversation), encode(&attached), revision).await?;
            }
            port.changed(Scope::Conversation).await?;
        }
        Ok((answer, changed))
    }

    /// Attaches `device`, starting in `directory`; false when it is attached
    /// already.
    pub async fn attach(
        &self,
        port: &PluginPort,
        conversation: &ConversationId,
        device: DeviceId,
        directory: Option<String>,
    ) -> Result<bool, PluginError> {
        let ((), attached) = self
            .change(port, conversation, |attached| {
                if !attached.devices.iter().any(|each| each.device == device) {
                    attached.devices.push(AttachedDevice { device, directory });
                }
            })
            .await?;
        Ok(attached)
    }

    /// Detaches `device`; false when it is not attached.
    pub async fn detach(&self, port: &PluginPort, conversation: &ConversationId, device: &DeviceId) -> Result<bool, PluginError> {
        let ((), detached) = self
            .change(port, conversation, |attached| {
                attached.devices.retain(|each| each.device != *device);
                if attached.departed.as_ref().is_some_and(|departed| departed.device == *device) {
                    attached.departed = None;
                }
            })
            .await?;
        Ok(detached)
    }

    /// The conversation moved to `to`, from `from`, its device and
    /// directory there: the device it reached is no longer attached, and one
    /// it left stays attached where the conversation worked.
    pub async fn moved(
        &self,
        port: &PluginPort,
        conversation: &ConversationId,
        from: Option<Departed>,
        to: Option<&DeviceId>,
    ) -> Result<(), PluginError> {
        self.change(port, conversation, |attached| {
            attached.devices.retain(|each| Some(&each.device) != to);
            attached.departed = None;
            let Some(from) = from.filter(|from| Some(&from.device) != to) else {
                return;
            };
            if !attached.devices.iter().any(|each| each.device == from.device) {
                attached.devices.push(AttachedDevice {
                    device: from.device.clone(),
                    directory: Some(from.directory.clone()),
                });
            }
            attached.departed = Some(from);
        })
        .await?;
        Ok(())
    }

    /// Forgets the attached devices of `conversation`, which was deleted.
    pub async fn forget(&self, port: &PluginPort, conversation: &ConversationId) -> Result<(), PluginError> {
        let _changing = self.changing.lock().await;
        if let Some(stored) = port.value(key(conversation)).await? {
            port.remove_value(key(conversation), stored.revision).await?;
        }
        Ok(())
    }
}
