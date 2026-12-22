//! What the web app reads and sends of the notifications plugin.

use jush_web_api_protocol::ids::ConversationId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The plugin's user state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NotificationsState {
    /// The conversations that show the card that asks the user to turn
    /// notifications on.
    pub cards: Vec<ConversationId>,
}

/// `dismiss`: the conversation never shows its card again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DismissCard {}
