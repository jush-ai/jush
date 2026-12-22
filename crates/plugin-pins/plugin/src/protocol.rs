//! What the web app reads and sends of the pins plugin.

use jush_shared_types::MAX_SAFE_INTEGER;
use jush_web_api_protocol::ids::DeviceId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The plugin's state of a conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PinsState {
    /// The conversation's pinned documents, in the order they were pinned.
    pub pins: Vec<PinnedDocument>,
}

/// A pinned document: a file of a device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PinnedDocument {
    /// What unpins it.
    #[schemars(range(max = MAX_SAFE_INTEGER))]
    pub id: u64,
    pub device_id: DeviceId,
    /// What the user calls the device.
    pub device: String,
    /// Its absolute path on the device.
    pub path: String,
}

/// `unpin`: the user unpins the document `id`, which the agent learns before
/// its next request. A document no longer pinned answers as one just
/// unpinned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UnpinDocument {
    #[schemars(range(max = MAX_SAFE_INTEGER))]
    pub id: u64,
}
