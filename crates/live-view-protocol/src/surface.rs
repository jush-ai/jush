//! A surface: a screen that a program on the device offers another to operate,
//! such as a browser's tab, over a private local socket or its own stdin and
//! stdout.
//!
//! ```text
//! surface  -- control: SurfaceMessage --------->  operator
//!          -- H264_FRAME or JPEG_FRAME -------->
//!          <-- control: OperatorMessage -------
//! ```
//!
//! The bytes are the live view's frames ([`FrameSplitter`](crate::FrameSplitter)),
//! and the input is a viewer's. The pictures are whole: the way is the
//! device's own, so nothing is cut into chunks, acknowledged or paced as on
//! the way to a page. An operator that reads slowly holds the surface's
//! writes, and the surface then sends fewer pictures.
//!
//! Neither side knows what the other is. Any program that speaks this protocol
//! is a surface, one without an encoder by sending JPEGs. Agents write such
//! programs from `crates/plugin-skydive/command/src/surface.md`, which says in
//! their words what these types say and changes with them.
//!
//! What an operator does shows in the pictures only once the screen took it,
//! which a busy screen may do late, and pictures from before may still be on
//! their way then. So an operator that acts on what it sees marks its input
//! ([`OperatorMessage::Mark`]) and hears first that the screen took it, and
//! then, in order with the pictures, from where on they show what it did.
//! Input is never taken back: an operator that may change its mind gives the
//! next input once the last is taken.
//!
//! One operator uses a surface at a time; another is told [`SurfaceMessage::Gone`].

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{Platform, ViewerInput};

/// One picture, H.264 Annex B in [`VIDEO_CODEC`](crate::VIDEO_CODEC): a whole
/// access unit, with the parameter sets in front of a key frame. The first
/// after each [`SurfaceMessage::Screen`] is a key frame.
pub const H264_FRAME: u8 = 4;
/// One picture, a whole JPEG.
pub const JPEG_FRAME: u8 = 5;

/// What a surface says.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum SurfaceMessage {
    /// First, and again whenever the pictures start over, as after a change
    /// of size: what the surface is called, and the size its input's
    /// coordinates are in, which its pictures may have more pixels than.
    Screen {
        #[garde(length(chars, min = 1, max = 200))]
        name: String,
        #[garde(range(min = 1, max = 4096))]
        width: u32,
        #[garde(range(min = 1, max = 4096))]
        height: u32,
    },
    /// The screen took all input before this mark, or never will. It answers
    /// every earlier mark too.
    Taken {
        #[garde(skip)]
        mark: u32,
    },
    /// In place of [`Taken`](Self::Taken): the screen did not do the input
    /// between this mark and the one before, for this reason, which the
    /// operator reads, and goes on. A release is never refused.
    Refused {
        #[garde(skip)]
        mark: u32,
        #[garde(length(chars, min = 1))]
        reason: String,
    },
    /// The picture before this message and all after it show what the input
    /// before this mark did. It answers every earlier mark too.
    Reached {
        #[garde(skip)]
        mark: u32,
    },
    /// The surface is gone or refuses the operator, for this reason, and
    /// ends the connection.
    Gone {
        #[garde(length(chars, min = 1))]
        reason: String,
    },
}

/// What an operator says.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum OperatorMessage {
    /// First: the platform whose shortcuts the operator's keys are, which
    /// the surface turns into its own, as Command+A into Control+A.
    Hello {
        #[garde(skip)]
        platform: Platform,
    },
    Input {
        #[garde(dive)]
        input: ViewerInput,
    },
    /// Release every key, button and finger the operator holds.
    Release {},
    /// Say [`SurfaceMessage::Taken`] once the screen took all input before
    /// this, or [`SurfaceMessage::Refused`], and [`SurfaceMessage::Reached`]
    /// once a picture shows what it did.
    Mark {
        #[garde(skip)]
        mark: u32,
    },
}
