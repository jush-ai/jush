//! The page connection: the one WebSocket a page holds to the backend,
//! `WS /api/connect?page=<page id>&pieces=deflate`, and the lanes it carries.
//!
//! A lane carries what one of the page's parts says with the backend: the
//! synchronization channel, a conversation's lane, a file watch, a device's
//! signaling or a user stream. Each lane's messages are its protocol's, as
//! they would be on a WebSocket of its own. The connection numbers, cuts,
//! encodes and paces them in the frames of `crates/shared-lanes/src/lib.rs`,
//! whose JSON is this module's: the connection's own messages are
//! [`PageConnectionMessage`] and [`BackendConnectionMessage`], an open names
//! a [`LaneTarget`], and a refusal is a [`LaneRefusal`].
//!
//! Only a page that asks for `pieces=deflate` can receive compressed text.
//! Bits 3–2 of the data flags are zero for plain pieces. Otherwise the body
//! is the original size (u16, big-endian) and a complete raw DEFLATE stream.
//! The dictionary, if any, belongs to one lane on one connection. Plain and
//! independent pieces neither read nor change it.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::ErrorBody;

/// The path of the page connection under `/api`.
pub const CONNECT_ROUTE: &str = "/connect";

/// The coding of a text piece from the backend, in the data flags.
pub const PIECE_CODING: u8 = 0b1100;
/// An independent compressed piece.
pub const DEFLATE: u8 = 0b0100;
/// A compressed piece that starts a series with its decoded bytes.
pub const DEFLATE_START: u8 = 0b1000;
/// A compressed piece that uses the lane's dictionary and replaces it.
pub const DEFLATE_NEXT: u8 = 0b1100;

/// How many of a lane's messages the page may send that the lane's owner has
/// not taken: the backend reads the connection on for the other lanes while
/// one owner handles a message, and holds this many for it, as a page sends
/// a few while one is handled, such as a steer behind an upload.
pub const LANE_CREDIT: u16 = 8;

/// What a lane carries, as the page names it in the lane's open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum LaneTarget {
    /// The synchronization channel.
    Sync,
    /// A conversation's lane: its frames, as the conversation's protocol has
    /// them.
    Conversation { conversation: String },
    /// A conversation's file watch.
    FileWatch { conversation: String },
    /// A device's folder dialog's file watch, through device access.
    DeviceWatch { device: String },
    /// A paired device's direct channel signaling.
    Signaling { device: String },
    /// A plugin's user stream of a conversation, on the device of it
    /// `device` names, or on its primary device without one.
    UserStream {
        conversation: String,
        stream: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device: Option<String>,
    },
    /// The page's debugging (`crate::debug`): a new link, or the one the tab
    /// kept, which the backend gives back while it is the same user's and
    /// unexpired.
    Debug { resume: Option<String> },
    /// The core's requests of the program's plugin `plugin` in `version`,
    /// its current one for none (`crates/plugin-interface/src/wire.rs`);
    /// only a program opens it.
    Plugin {
        plugin: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<String>,
    },
    /// The core's calls of the program that starts and stops its devices
    /// (`crate::devices::DeviceCall`); only a program opens it.
    Devices,
}

/// Why the backend refused a lane's open: the status and the error answer a
/// request for it would have had.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LaneRefusal {
    pub status: u16,
    pub error: ErrorBody,
}

/// What the page says about the connection itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum PageConnectionMessage {
    /// Asks the backend to answer `pong` with `id` at once, as the page does
    /// when it returns, to learn whether the connection is still alive.
    Ping { id: u32 },
}

/// What the backend says about the connection itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BackendConnectionMessage {
    /// The answer to the page's ping `id`, ahead of any lane's message.
    Pong { id: u32 },
    /// Nothing else was sent for 30 seconds: the connection is quiet, not
    /// dead.
    Heartbeat,
}
