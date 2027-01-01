//! How bytes move between the runner and the backend: pipes, and the frames of
//! a pipe's byte stream (data, idle, end).
//!
//! The same framing is a pipe's on every path, the relay's HTTP as much as a
//! direct channel, so a pipe moves between them without a second definition.
//!
//! # Pipes from the runner
//!
//! A pipe from the runner is one of two kinds:
//!
//! - A content pipe: one finite thing (a file, kept output, edit copies,
//!   media), sent as the body of `PUT /api/pipes/:id`.
//! - A stream pipe: bytes that must arrive as they are written (a resident
//!   stream's output, a job's input and output passed on while it runs), sent
//!   over a lane of the runner's pipe connection (`pipe_connection`).
//!
//! The difference is a TLS edge in front of the backend such as Cloudflare's.
//! It holds a request's body until it ends or passes about 2 MB, but passes
//! WebSocket messages as they come. The live browser view of a still page,
//! whose frames are small, showed nothing for minutes while its pictures waited
//! in a body.
//!
//! # A content pipe in chunks
//!
//! The edge holds a request's body, so a body that breaks at 90% may give the
//! backend none of it. A content pipe goes as `PUT` requests of at most
//! [`UPLOAD_CHUNK_BYTES`], as the IETF draft of resumable uploads (tus's
//! successor) and Google Cloud Storage's resumable uploads send theirs:
//!
//! - Each names the offset of its first byte in [`UPLOAD_OFFSET`], and the last
//!   says `?1` in [`UPLOAD_COMPLETE`].
//! - The backend answers a chunk that is not the last with `204` and the offset
//!   it took in [`UPLOAD_OFFSET`]. Only a drained final chunk gets `200`,
//!   its final offset and `?1` in [`UPLOAD_COMPLETE`].
//! - A chunk whose offset is not the one the backend took is answered `409` with
//!   that offset; the runner sends from there.
//! - `HEAD` fences the previous writer and answers the accepted offset,
//!   the Files prefix receipt when needed, and the state of a final PUT:
//!   `?0` while the reader drains, `?1` when done. Without that header a
//!   racing PUT must still claim the writer at exactly that offset.
//! - A request without [`UPLOAD_OFFSET`] is the whole pipe, which a refusal or a
//!   break ends.
//!
//! # Pipes the runner reads
//!
//! A pipe the runner reads is a `GET` whose response streams. The same edge
//! ends a response that sends nothing for about 100 seconds, its head included:
//! a command waiting silently, or a stop waiting for an absent runner, broke
//! their pipes with a 524. So the backend answers at once and frames the body.
//!
//! - Only the end frame ends the pipe. A body that stops without one is a
//!   broken pipe, never an ordinary end.
//! - Idle frames keep the response alive and never reach the reader.
//! - The pipe connection pings after the same idle time.
//!
//! # A pipe that resumes
//!
//! A call's standard output goes over a WebSocket of its own, whose messages
//! are the frames of a session (`crates/runner-protocol/src/wire/session.rs`):
//! each carries one data or end frame, and a connection that replaces another
//! opens with the count of messages the runner received, which the backend
//! writes again from. A drop of the connection ends nothing: the runner
//! connects again and the pipe goes on from where it got to. The runner closes
//! the WebSocket itself once it reads no more, at the pipe's end or when its
//! reader let go; a connection that closed without that was lost.
//!
//! The runner's HTTP client speaks HTTP/2 where the edge offers it, so a
//! concurrent pipe costs no new connection, which through a proxy and a TLS
//! edge costs two or three round trips.
//!
//! # A pipe between two devices
//!
//! A pipe whose source and sink are two runners that may talk directly moves
//! its bytes to the pair's direct channel and back
//! (`crates/runner-process/src/pipes/moves.rs`). Its relay legs stay for as
//! long as it lasts and carry its start, its end, its failure and its moves:
//!
//! - The backend names the sink and route in a [`PipeSink`]. Forwarded
//!   calls use a connection-local control, other streams a text message.
//! - A forwarded source numbers [`PipeFrame::Moved`] alongside its data
//!   and end. The relay fills in the source from its own registration.
//!   A connection-local stream uses a [`PipeMove`] text message instead.
//!
//! A move counts bytes from the pipe's first: the bytes from `at` on come the
//! new way. A move back to the relay may name a byte the sink holds already,
//! since the source sends again what the sink did not confirm; the sink drops
//! what it holds.

use std::time::Duration;

use bytes::{Buf, BufMut, Bytes, BytesMut};
use serde::{Deserialize, Serialize};

/// How long a pipe's writer goes without a frame before it sends an idle
/// one, and the pipe connection without a message before a ping.
pub const PIPE_IDLE: Duration = Duration::from_secs(30);
/// The most bytes of one data frame; a writer splits larger chunks, so a
/// reader holds one frame at a time.
pub const PIPE_DATA_BYTES: usize = super::STREAM_PIPE_MESSAGE_BYTES;
/// The most bytes of an end frame's map, its cause's words included: a reader
/// holds the frame whole.
const PIPE_END_BYTES: usize = 64 * 1024;

/// The most bytes of one `PUT` of a content pipe: the chunk Google Cloud
/// Storage's client libraries and the AWS CLI upload by default.
pub const UPLOAD_CHUNK_BYTES: u64 = 8 * 1024 * 1024;

/// The header of a chunk's offset, and of the offset the backend took.
pub const UPLOAD_OFFSET: &str = "upload-offset";
/// Digest of accepted blocks, including the last partial one, on a Files
/// read. A resumed sender checks it before reading another mutable byte.
pub const UPLOAD_RECEIPT: &str = "x-jush-upload-receipt";

/// The header of a chunk that ends the pipe's bytes, `?1`, as a structured
/// field's true.
pub const UPLOAD_COMPLETE: &str = "upload-complete";

/// The route of a call's standard output, which the runner reads over a
/// WebSocket that resumes (`/api/pipes/{id}` serves every other pipe).
pub const CALL_OUTPUT_ROUTE: &str = "/api/call-outputs";

/// The most bytes of one message of a pipe's session: a data or an end frame
/// and the session's head.
pub const PIPE_SESSION_MESSAGE_BYTES: usize = PIPE_DATA_BYTES + 64;

const DATA: u8 = 0x01;
const IDLE: u8 = 0x02;
const END: u8 = 0x03;
const MOVED: u8 = 0x04;
/// The most bytes of a moved frame's map: a device id and a position.
const PIPE_MOVED_BYTES: usize = 1024;
/// A frame's type byte and its length.
const HEAD_BYTES: usize = 5;

/// How a pipe ended: whole, or broken with the words its reader reports.
pub type PipeEnd = Result<(), String>;

/// One frame of a pipe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PipeFrame {
    /// The pipe's next bytes, at most [`PIPE_DATA_BYTES`].
    Data(Bytes),
    /// Nothing to send yet.
    Idle,
    /// The pipe's end.
    End { result: PipeEnd, at: Option<u64> },
    /// The pipe's bytes from `at` on come over `to`; `source` is the device
    /// of the pipe's source, whose direct channel a move there names.
    Moved { to: PipePath, at: u64, generation: u64, source: String },
}

/// The way a pipe between two devices carries its bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PipePath {
    /// Through the backend, as every pipe starts.
    Relay,
    /// The direct channel between the two runners.
    Direct,
}

/// A stream pipe's source's move, in a text message on its lane: its bytes
/// from `at` on go over `to`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PipeMove {
    pub generation: u64,
    pub to: PipePath,
    pub at: u64,
}

/// What the backend tells a stream pipe's source in a text message on its
/// lane: the device its sink is, once the sink is a runner the source's may
/// talk directly with, and how the two may.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PipeSink {
    pub sink: String,
    pub route: crate::pairs::PairRoute,
}

/// A moved frame's map.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MovedRecord {
    generation: u64,
    to: PipePath,
    at: u64,
    source: String,
}

/// An end frame's map: `{ ok: true }` or `{ ok: false, cause }`.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EndRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    at: Option<u64>,
    ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cause: Option<String>,
}

/// Why a pipe's bytes are not frames.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PipeFrameError {
    #[error("unknown pipe frame type {0:#04x}")]
    UnknownType(u8),
    #[error("a pipe frame of {length} bytes, over the {limit}-byte limit")]
    TooLong { length: usize, limit: usize },
    #[error("an invalid pipe end frame: {0}")]
    InvalidEnd(String),
    #[error("an invalid pipe moved frame: {0}")]
    InvalidMoved(String),
}

/// Appends `bytes` to `frames` as data frames of at most
/// [`PIPE_DATA_BYTES`] each; empty bytes make no frame.
pub fn encode_data(bytes: &[u8], frames: &mut BytesMut) {
    for part in bytes.chunks(PIPE_DATA_BYTES) {
        frames.reserve(HEAD_BYTES + part.len());
        frames.put_u8(DATA);
        frames.put_u32(part.len() as u32);
        frames.put_slice(part);
    }
}

/// The idle frame.
pub fn idle_frame() -> Bytes {
    Bytes::from_static(&[IDLE])
}

/// The end frame for `end`.
pub fn end_frame(end: &PipeEnd) -> Bytes {
    end_at(end, None)
}

fn end_at(end: &PipeEnd, at: Option<u64>) -> Bytes {
    let record = match end {
        Ok(()) => EndRecord {
            at,
            ok: true,
            cause: None,
        },
        Err(cause) => EndRecord {
            at,
            ok: false,
            cause: Some(cause.clone()),
        },
    };
    let map = rmp_serde::to_vec_named(&record).expect("an end record encodes");
    let mut frame = BytesMut::with_capacity(HEAD_BYTES + map.len());
    frame.put_u8(END);
    frame.put_u32(map.len() as u32);
    frame.put_slice(&map);
    frame.freeze()
}

/// The moved frame of a move to `to` at byte `at` of `source`'s pipe.
pub fn moved_frame(to: PipePath, at: u64, source: &str) -> Bytes {
    move_at(to, at, 0, source)
}

fn move_at(to: PipePath, at: u64, generation: u64, source: &str) -> Bytes {
    let record = MovedRecord {
        generation,
        to,
        at,
        source: source.to_owned(),
    };
    let map = rmp_serde::to_vec_named(&record).expect("a moved record encodes");
    let mut frame = BytesMut::with_capacity(HEAD_BYTES + map.len());
    frame.put_u8(MOVED);
    frame.put_u32(map.len() as u32);
    frame.put_slice(&map);
    frame.freeze()
}

impl PipeFrame {
    pub(super) fn encode(self, head: &[u8]) -> Option<Bytes> {
        // Data and both headers share the one charged replay allocation.
        let body = match self {
            Self::Data(bytes) => {
                if bytes.is_empty() || bytes.len() > PIPE_DATA_BYTES { return None; }
                let mut frame = BytesMut::with_capacity(head.len() + HEAD_BYTES + bytes.len());
                frame.put_slice(head);
                encode_data(&bytes, &mut frame);
                return Some(frame.freeze());
            }
            Self::Moved { to, at, generation, source } => move_at(to, at, generation, &source),
            Self::End { result, at } => end_at(&result, at),
            Self::Idle => return None,
        };
        if head.len() + body.len() > PIPE_SESSION_MESSAGE_BYTES { return None; }
        let mut frame = BytesMut::with_capacity(head.len() + body.len());
        frame.put_slice(head);
        frame.put_slice(&body);
        Some(frame.freeze())
    }
}

/// Count only the body of an already encoded data message. A replayed
/// move or end carries no bytes of the user's stream.
pub(super) fn data_bytes(message: &[u8]) -> u64 {
    if message.first() == Some(&DATA) { (message.len() - HEAD_BYTES) as u64 } else { 0 }
}

/// The frame a message of a pipe's session carries: one whole frame.
pub fn decode_message(message: Bytes) -> Result<PipeFrame, PipeFrameError> {
    let mut decoder = PipeFrameDecoder { buffer: message.into() };
    match decoder.next_frame()? {
        Some(frame) if !decoder.is_partial() => Ok(frame),
        _ => Err(PipeFrameError::InvalidEnd(
            "a session message is not one whole frame".into(),
        )),
    }
}

/// Reads frames from a pipe's bytes as they arrive, in whatever pieces.
#[derive(Default)]
pub struct PipeFrameDecoder {
    buffer: BytesMut,
}

impl PipeFrameDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes the next bytes of the stream.
    pub fn extend(&mut self, bytes: &[u8]) {
        self.buffer.extend_from_slice(bytes);
    }

    /// The next whole frame, or none until more bytes arrive.
    pub fn next_frame(&mut self) -> Result<Option<PipeFrame>, PipeFrameError> {
        let Some(&kind) = self.buffer.first() else {
            return Ok(None);
        };
        let limit = match kind {
            IDLE => {
                self.buffer.advance(1);
                return Ok(Some(PipeFrame::Idle));
            }
            DATA => PIPE_DATA_BYTES,
            END => PIPE_END_BYTES,
            MOVED => PIPE_MOVED_BYTES,
            kind => return Err(PipeFrameError::UnknownType(kind)),
        };
        if self.buffer.len() < HEAD_BYTES {
            return Ok(None);
        }
        let length = u32::from_be_bytes(self.buffer[1..HEAD_BYTES].try_into().expect("four bytes"))
            as usize;
        if length > limit {
            return Err(PipeFrameError::TooLong { length, limit });
        }
        if self.buffer.len() < HEAD_BYTES + length {
            return Ok(None);
        }
        self.buffer.advance(HEAD_BYTES);
        let body = self.buffer.split_to(length).freeze();
        if kind == DATA {
            return Ok(Some(PipeFrame::Data(body)));
        }
        if kind == MOVED {
            let MovedRecord { to, at, generation, source } = rmp_serde::from_slice(&body)
                .map_err(|error| PipeFrameError::InvalidMoved(error.to_string()))?;
            return Ok(Some(PipeFrame::Moved { to, at, generation, source }));
        }
        let record: EndRecord = rmp_serde::from_slice(&body)
            .map_err(|error| PipeFrameError::InvalidEnd(error.to_string()))?;
        let at = record.at;
        let end = match record {
            EndRecord {
                at: _,
                ok: true,
                cause: None,
            } => Ok(()),
            EndRecord {
                at: _,
                ok: false,
                cause: Some(cause),
            } => Err(cause),
            EndRecord { ok, .. } => {
                let reason = if ok {
                    "a whole pipe's end names a cause"
                } else {
                    "a broken pipe's end names no cause"
                };
                return Err(PipeFrameError::InvalidEnd(reason.into()));
            }
        };
        Ok(Some(PipeFrame::End { result: end, at }))
    }

    /// Whether part of a frame is still waiting for its bytes.
    pub fn is_partial(&self) -> bool {
        !self.buffer.is_empty()
    }
}
