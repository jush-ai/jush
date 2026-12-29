//! The protocol of a task's window: what the page and `jush-skydive` say to
//! each other over a `skydive` user stream about its one task, beside the
//! live view's own frames and pictures (`live-view-protocol`).
//!
//! The window shows the picture Skydive gets and takes no input: the screen
//! has a window of its own, where the user works on it.
//!
//! The page and the resident ship in the same release; there is no version.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use jush_live_view_protocol::{LiveActivity, LiveHeartbeat, LiveKeyframe, LiveNotice, ModuleMessage};

use crate::skydive::{Task, TaskId};

/// The declared operation that serves a window.
pub const OPERATION: &str = "skydive.live";

/// A notice's code when the picture could not be coded for the window.
pub const PICTURE_FAILED: &str = "picture_failed";

/// The view's arguments: none; the page names the task in its hello.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, garde::Validate)]
#[serde(deny_unknown_fields)]
pub struct LiveInput {}

/// What the page sends on one task's stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum LiveViewerMessage {
    /// First, and once: the task the stream shows.
    Hello {
        #[garde(skip)]
        task: TaskId,
    },
    /// Whether the stream is looked at: whether its window shows in a
    /// visible page. A stream starts not looked at; while it is not, the
    /// resident sends nothing.
    Looked {
        #[garde(skip)]
        looked: bool,
    },
    Keyframe(#[garde(dive)] LiveKeyframe),
    /// The window shows the picture at `width` × `height` device pixels, which
    /// it needs no more than; sent again when that changes.
    Shown {
        #[garde(range(min = 1, max = 16384))]
        width: u32,
        #[garde(range(min = 1, max = 16384))]
        height: u32,
    },
}

/// What the resident sends on one task's stream, only while the stream is
/// looked at, but for [`LiveModuleMessage::Gone`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum LiveModuleMessage {
    /// The task as it is, once the stream is looked at and again as it
    /// changes, and the device's clock then, which the task's times are of.
    Task {
        #[garde(dive)]
        task: Task,
        /// Milliseconds since the Unix epoch.
        #[garde(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
        now: u64,
    },
    /// This device has no such task: the stream ends after this.
    Gone {},
    /// Video frames of this generation follow, starting with a key frame:
    /// `width` × `height` pixels of a picture whose own size, which the marks'
    /// points are in, is `picture_width` × `picture_height`.
    #[serde(rename_all = "camelCase")]
    Stream {
        #[garde(skip)]
        generation: u32,
        #[garde(range(min = 1))]
        width: u32,
        #[garde(range(min = 1))]
        height: u32,
        #[garde(range(min = 1))]
        picture_width: u32,
        #[garde(range(min = 1))]
        picture_height: u32,
    },
    /// Where Skydive last acted, in the picture's own pixels.
    Activity {
        #[garde(dive)]
        activity: LiveActivity,
    },
    Heartbeat(#[garde(dive)] LiveHeartbeat),
    /// Something failed; the stream goes on: [`PICTURE_FAILED`].
    Notice(#[garde(dive)] LiveNotice),
}

impl ModuleMessage for LiveModuleMessage {
    fn heartbeat(heartbeat: LiveHeartbeat) -> Self {
        Self::Heartbeat(heartbeat)
    }

    fn notice(notice: LiveNotice) -> Self {
        Self::Notice(notice)
    }
}
