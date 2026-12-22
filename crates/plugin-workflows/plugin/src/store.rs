//! What the plugin keeps, as its values:
//!
//! - `conversation.<id>`: a conversation's choice and its board's rows, in one
//!   value, so a change of the choice and a change of a row never cross.
//! - `starting`: the choice the user last made outside projects and in each
//!   project, which a new conversation starts with.
//! - `list.<device>.<directory's SHA-256>`: the workflows a directory last had,
//!   with when they were read, which a page shows at once, also while the
//!   device is offline and after a restart. The lists of a device the user
//!   removed go when another directory's is first stored.

use std::collections::{BTreeMap, HashMap};

use jush_plugin_interface::{PluginError, PluginPort, StoredValue};
use jush_shared_types::Timestamp;
use jush_web_api_protocol::ids::{ConversationId, DeviceId, ProjectId};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use tokio::sync::Mutex;

use crate::board::{BoardRow, BoardSchema};
use crate::protocol::{DirectoryWorkflows, StartingWorkflows, WorkflowChoice};

/// The key of the last choices.
pub const STARTING: &str = "starting";

/// What is kept of a conversation.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeptConversation {
    pub choice: WorkflowChoice,
    /// Its task board; none before its first row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board: Option<KeptBoard>,
}

/// A conversation's task board.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeptBoard {
    /// The columns of the workflow that last wrote a row, which the board
    /// shows once its workflow has none.
    pub schema: BoardSchema,
    /// In the order they were added.
    pub rows: Vec<BoardRow>,
}

/// The last choices, each none before the first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LastChoices {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outside: Option<WorkflowChoice>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub projects: BTreeMap<ProjectId, WorkflowChoice>,
}

impl LastChoices {
    /// What a new conversation starts with in each place: No Subagents until
    /// the user chose something.
    pub(crate) fn starting(self) -> StartingWorkflows {
        StartingWorkflows { outside: self.outside.unwrap_or(WorkflowChoice::None), projects: self.projects }
    }
}

/// A directory's workflows as last read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KeptList {
    pub list: DirectoryWorkflows,
    pub read_at: Timestamp,
    /// The digest of what its files say (`Workflows::digest`), of which the
    /// list shows a part; empty for a list of the time before the plugin.
    pub digest: String,
}

impl KeptList {
    /// Whether `other` offers the same workflows, wherever their files are.
    pub(crate) fn offers_same(&self, other: &Self) -> bool {
        let shown = |kept: &Self| {
            let mut workflows = kept.list.workflows.clone();
            for workflow in &mut workflows {
                workflow.path.clear();
                // Names the path.
                workflow.unavailable = workflow.unavailable.take().map(|_| String::new());
            }
            (kept.list.unavailable.is_some(), workflows)
        };
        self.digest == other.digest && shown(self) == shown(other)
    }
}

/// The key of what is kept of `conversation`.
pub fn conversation_key(conversation: &str) -> String {
    format!("conversation.{conversation}")
}

/// The key of the list of `directory` on `device`.
pub fn list_key(device: &str, directory: &str) -> String {
    format!("list.{device}.{}", hex::encode(Sha256::digest(directory)))
}

/// The device of the list `key` names; none for another value.
fn device_of(key: &str) -> Option<DeviceId> {
    let (device, _) = key.strip_prefix("list.")?.rsplit_once('.')?;
    DeviceId::try_from(device).ok()
}

/// One user's values.
#[derive(Default)]
pub(crate) struct Store {
    /// Held by each change, so two never interleave.
    changing: Mutex<()>,
}

fn read<T: DeserializeOwned + Default>(key: &str, stored: Option<StoredValue>) -> Result<T, PluginError> {
    stored.map_or_else(
        || Ok(T::default()),
        |stored| {
            serde_json::from_value(stored.value)
                .map_err(|error| PluginError::failed(format!("the value {key} does not read: {error}")))
        },
    )
}

fn encode(value: &impl Serialize) -> Value {
    serde_json::to_value(value).expect("the plugin's values encode as JSON")
}

impl Store {
    pub(crate) async fn conversation(
        &self,
        port: &PluginPort,
        conversation: &ConversationId,
    ) -> Result<KeptConversation, PluginError> {
        let key = conversation_key(conversation.as_str());
        read(&key, port.value(&key).await?)
    }

    pub(crate) async fn last_choices(&self, port: &PluginPort) -> Result<LastChoices, PluginError> {
        read(STARTING, port.value(STARTING).await?)
    }

    pub(crate) async fn list(
        &self,
        port: &PluginPort,
        device: &DeviceId,
        directory: &str,
    ) -> Result<Option<KeptList>, PluginError> {
        let key = list_key(device.as_str(), directory);
        match port.value(&key).await? {
            None => Ok(None),
            Some(stored) => serde_json::from_value(stored.value)
                .map(Some)
                .map_err(|error| PluginError::failed(format!("the value {key} does not read: {error}"))),
        }
    }

    /// Keeps `list` as the workflows of `directory` on `device`, unless a
    /// search that began after its own stored what it found already.
    pub(crate) async fn keep_list(
        &self,
        port: &PluginPort,
        device: &DeviceId,
        directory: &str,
        list: &KeptList,
    ) -> Result<(), PluginError> {
        let key = list_key(device.as_str(), directory);
        let _changing = self.changing.lock().await;
        let stored = port.value(&key).await?;
        match &stored {
            None => Self::forget_removed_devices(port).await?,
            // One that does not read is replaced.
            Some(stored) => {
                if serde_json::from_value::<KeptList>(stored.value.clone()).is_ok_and(|kept| kept.read_at > list.read_at) {
                    return Ok(());
                }
            }
        }
        port.write_value(key, encode(list), stored.map(|stored| stored.revision)).await?;
        Ok(())
    }

    /// Removes the lists of the devices the user no longer has.
    async fn forget_removed_devices(port: &PluginPort) -> Result<(), PluginError> {
        let mut removed = HashMap::new();
        for (key, stored) in port.values().await? {
            let Some(device) = device_of(&key) else {
                continue;
            };
            let gone = match removed.get(&device) {
                Some(gone) => *gone,
                None => {
                    let gone = port.describe_device(device.clone()).await?.paths.is_none();
                    removed.insert(device, gone);
                    gone
                }
            };
            if gone {
                port.remove_value(key, stored.revision).await?;
            }
        }
        Ok(())
    }

    /// Applies `change` to the value `key` and writes it when it changed;
    /// answers whether it did.
    async fn change<T, R>(
        &self,
        port: &PluginPort,
        key: String,
        change: impl FnOnce(&mut T) -> R,
    ) -> Result<(R, bool), PluginError>
    where
        T: DeserializeOwned + Default + Serialize + Clone + PartialEq,
    {
        let _changing = self.changing.lock().await;
        let stored = port.value(&key).await?;
        let revision = stored.as_ref().map(|stored| stored.revision);
        let before: T = read(&key, stored)?;
        let mut value = before.clone();
        let answer = change(&mut value);
        let changed = value != before;
        if changed {
            port.write_value(key, encode(&value), revision).await?;
        }
        Ok((answer, changed))
    }

    pub(crate) async fn change_conversation<R>(
        &self,
        port: &PluginPort,
        conversation: &ConversationId,
        change: impl FnOnce(&mut KeptConversation) -> R,
    ) -> Result<(R, bool), PluginError> {
        self.change(port, conversation_key(conversation.as_str()), change).await
    }

    /// Remembers `choice` as the user's last in `project`, or outside
    /// projects; answers whether it changed. A new conversation is in no
    /// linked worktree, so a worktree's workflow is remembered by its id.
    pub(crate) async fn remember(
        &self,
        port: &PluginPort,
        project: Option<ProjectId>,
        choice: WorkflowChoice,
    ) -> Result<bool, PluginError> {
        let choice = match choice {
            WorkflowChoice::Workflow { id, .. } => WorkflowChoice::Workflow { id, worktree: false },
            choice => choice,
        };
        let ((), changed) = self
            .change(port, STARTING.to_owned(), |last: &mut LastChoices| match project {
                Some(project) => {
                    last.projects.insert(project, choice);
                }
                None => last.outside = Some(choice),
            })
            .await?;
        Ok(changed)
    }

    /// Gives `conversation`, a fork of `from`, its choice. A fork told again
    /// keeps the choice it has, which may have changed since.
    pub(crate) async fn fork(
        &self,
        port: &PluginPort,
        from: &ConversationId,
        conversation: &ConversationId,
    ) -> Result<(), PluginError> {
        let key = conversation_key(conversation.as_str());
        let _changing = self.changing.lock().await;
        if port.value(&key).await?.is_none() {
            let choice = self.conversation(port, from).await?.choice;
            port.write_value(key, encode(&KeptConversation { choice, board: None }), None).await?;
        }
        Ok(())
    }

    /// Forgets `conversation`, which was deleted.
    pub(crate) async fn forget(&self, port: &PluginPort, conversation: &ConversationId) -> Result<(), PluginError> {
        let key = conversation_key(conversation.as_str());
        let _changing = self.changing.lock().await;
        if let Some(stored) = port.value(&key).await? {
            port.remove_value(key, stored.revision).await?;
        }
        Ok(())
    }
}
