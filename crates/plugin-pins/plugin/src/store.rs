//! The documents each conversation's main agent pinned, as the plugin's value
//! `pins.<conversation>`.
//!
//! A file is pinned once at a time, and the pinned documents of a
//! conversation hold at most a number of tokens together. A pin's id counts
//! within its conversation and is never taken again; a fork copies the value
//! with its ids, which the transcript it copies names. A document the user
//! unpinned stays listed without its text, so that the agent can be told; one
//! the agent unpinned goes.

use jush_plugin_interface::{PluginError, PluginPort, Scope, StoredValue};
use jush_shared_types::text_tokens;
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex;

/// The prefix of the key of a conversation's value.
pub const PREFIX: &str = "pins.";

/// A conversation's pins.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Pins {
    /// The id the next pin takes.
    pub next: u64,
    /// The pinned documents, in the order they were pinned.
    pub pinned: Vec<Pin>,
    /// The documents the user unpinned.
    pub unpinned: Vec<Unpinned>,
}

/// A pinned document: a file of a device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Pin {
    pub id: u64,
    pub device: DeviceId,
    /// Its absolute path on that device.
    pub path: String,
    /// Its text as last read.
    pub text: String,
}

impl Pin {
    pub(crate) fn tokens(&self) -> u64 {
        text_tokens(&self.text)
    }
}

/// A document the user unpinned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Unpinned {
    pub id: u64,
    pub device: DeviceId,
    pub path: String,
    /// Whether the agent was told.
    pub told: bool,
}

/// What a pin did.
pub(crate) enum Pinned {
    Pinned,
    /// The file is pinned already.
    Already,
    /// Its text would take the pinned documents past their limit, which hold
    /// this many tokens already.
    Over { pinned: u64 },
}

/// The conversations' pins of one user.
#[derive(Default)]
pub(crate) struct Store {
    /// Held by each change, so two never interleave.
    changing: Mutex<()>,
}

fn key(conversation: &ConversationId) -> String {
    format!("{PREFIX}{conversation}")
}

fn read(stored: StoredValue) -> Result<Pins, PluginError> {
    serde_json::from_value(stored.value).map_err(|error| PluginError::failed(format!("the pins do not read: {error}")))
}

fn encode(pins: &Pins) -> Value {
    serde_json::to_value(pins).expect("the pins encode as JSON")
}

impl Store {
    pub async fn pins(&self, port: &PluginPort, conversation: &ConversationId) -> Result<Pins, PluginError> {
        port.value(key(conversation)).await?.map_or_else(|| Ok(Pins::default()), read)
    }

    /// Applies `change` to the conversation's pins and writes them when it
    /// changed them.
    async fn change<T>(
        &self,
        port: &PluginPort,
        conversation: &ConversationId,
        change: impl FnOnce(&mut Pins) -> T,
    ) -> Result<(T, bool), PluginError> {
        let _changing = self.changing.lock().await;
        let stored = port.value(key(conversation)).await?;
        let revision = stored.as_ref().map(|stored| stored.revision);
        let before = stored.map_or_else(|| Ok(Pins::default()), read)?;
        let mut pins = before.clone();
        let answer = change(&mut pins);
        let changed = pins != before;
        if changed {
            port.write_value(key(conversation), encode(&pins), revision).await?;
        }
        Ok((answer, changed))
    }

    /// Pins the document at `path` on `device`, whose text is `text`, while
    /// the pinned documents then hold at most `limit` tokens.
    pub async fn pin(
        &self,
        port: &PluginPort,
        conversation: &ConversationId,
        device: DeviceId,
        path: String,
        text: String,
        limit: u64,
    ) -> Result<Pinned, PluginError> {
        let (pinned, changed) = self
            .change(port, conversation, |pins| {
                if pins.pinned.iter().any(|pin| pin.device == device && pin.path == path) {
                    return Pinned::Already;
                }
                let pinned = pins.pinned.iter().map(Pin::tokens).sum();
                if pinned + text_tokens(&text) > limit {
                    return Pinned::Over { pinned };
                }
                let id = pins.next.max(1);
                pins.next = id + 1;
                pins.pinned.push(Pin { id, device, path, text });
                Pinned::Pinned
            })
            .await?;
        if changed {
            port.changed(Scope::Conversation).await?;
        }
        Ok(pinned)
    }

    /// The agent unpins the document at `path` on `device`; false when it is
    /// not pinned.
    pub async fn remove(&self, port: &PluginPort, conversation: &ConversationId, device: &DeviceId, path: &str) -> Result<bool, PluginError> {
        let ((), removed) = self
            .change(port, conversation, |pins| {
                pins.pinned.retain(|pin| pin.device != *device || pin.path != path);
            })
            .await?;
        if removed {
            port.changed(Scope::Conversation).await?;
        }
        Ok(removed)
    }

    /// The user unpins the document `id`, if it is pinned.
    pub async fn unpin(&self, port: &PluginPort, conversation: &ConversationId, id: u64) -> Result<(), PluginError> {
        let ((), unpinned) = self
            .change(port, conversation, |pins| {
                if let Some(at) = pins.pinned.iter().position(|pin| pin.id == id) {
                    let Pin { id, device, path, .. } = pins.pinned.remove(at);
                    pins.unpinned.push(Unpinned { id, device, path, told: false });
                }
            })
            .await?;
        if unpinned {
            port.changed(Scope::Conversation).await?;
        }
        Ok(())
    }

    /// Records what a block gave the agent: the documents' texts as `read`
    /// just now, by their pins' ids, and the unpins `told`.
    pub async fn given(
        &self,
        port: &PluginPort,
        conversation: &ConversationId,
        mut read: Vec<(u64, String)>,
        told: &[u64],
    ) -> Result<(), PluginError> {
        self.change(port, conversation, |pins| {
            for pin in &mut pins.pinned {
                if let Some(at) = read.iter().position(|(id, _)| *id == pin.id) {
                    pin.text = read.swap_remove(at).1;
                }
            }
            for unpinned in &mut pins.unpinned {
                unpinned.told |= told.contains(&unpinned.id);
            }
        })
        .await?;
        Ok(())
    }

    /// Gives `conversation`, a fork of `from`, its pins. A fork told again
    /// keeps the pins it has, which may have changed since.
    pub async fn copy(&self, port: &PluginPort, from: &ConversationId, conversation: &ConversationId) -> Result<(), PluginError> {
        let _changing = self.changing.lock().await;
        if port.value(key(conversation)).await?.is_none()
            && let Some(pins) = port.value(key(from)).await?
        {
            port.write_value(key(conversation), pins.value, None).await?;
        }
        Ok(())
    }

    /// Forgets the pins of `conversation`, which was deleted.
    pub async fn forget(&self, port: &PluginPort, conversation: &ConversationId) -> Result<(), PluginError> {
        let _changing = self.changing.lock().await;
        if let Some(stored) = port.value(key(conversation)).await? {
            port.remove_value(key(conversation), stored.revision).await?;
        }
        Ok(())
    }
}
