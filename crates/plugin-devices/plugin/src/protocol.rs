//! What the web app reads and sends of the devices plugin: the attached
//! devices of a conversation, which its device menu lists, and its Detach.

use jush_web_api_protocol::ids::DeviceId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The plugin's state of a conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DevicesState {
    /// The conversation's attached devices, first attached first, those the
    /// user has removed since included.
    pub attached: Vec<AttachedDevice>,
}

/// A device the conversation has beside its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachedDevice {
    pub device_id: DeviceId,
    /// Where its commands start; its home for none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory: Option<String>,
}

/// `detach`: the user detaches `device`, which stops the conversation's
/// commands there, except those of a subagent that works there; one not
/// attached is detached already.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Detach {
    pub device: DeviceId,
}
