//! The Providers service's realtime sessions: a live session of a vendor's
//! with a program on a device, opened through a subscription of the user's.

use jush_shared_types::RealtimeKind;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::MediaRefusal;

/// A program's offer of a session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RealtimeAsk {
    pub kind: RealtimeKind,
    /// What the session is, in the vendor's terms.
    pub session: Value,
    /// The program's WebRTC offer.
    pub sdp: String,
}

/// The session a vendor opened, which the program connects to itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RealtimeSession {
    /// The vendor's id of it.
    pub id: String,
    /// The vendor's WebRTC answer.
    pub sdp: String,
}

/// Why no session was opened.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
#[serde(tag = "type", rename_all = "snake_case", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum RealtimeRefusal {
    /// No subscription the user has on and is signed in to opens sessions of
    /// the kind.
    #[error("no subscription opens the session")]
    NoSubscription,
    /// The vendor refused the offer from every place it was sent from, while
    /// it may take it from another.
    #[error("{vendor} does not offer the session here")]
    Place { vendor: String },
    /// The vendor did not open it, as it does not make a medium.
    #[error("{refusal}")]
    Vendor { refusal: MediaRefusal },
}
