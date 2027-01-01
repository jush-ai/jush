//! The pipe connection: one more WebSocket a runner holds to the backend,
//! `WS /api/runner/pipes`, beside its link, whose lanes carry the stream
//! runners write or read. Ordinary lanes have additive credit and close with
//! their connection. A resumable lane attaches to one end of an existing pipe.
//! Its binary messages are session frames: numbered data, moves and the end,
//! acknowledgments, and connection-local controls. A connection frame echoes
//! the runner's challenge, even through a proxy that answers WebSocket pings.
//!
//! The link carries no pipe's bytes: it keeps each message until the backend
//! confirms it, which would make a second copy of a stream, and its control
//! would wait behind them.

use serde::{Deserialize, Serialize};

/// The path of the pipe connection.
pub const PIPE_CONNECTION_ROUTE: &str = "/api/runner/pipes";

/// How many of a lane's messages the runner may send that the backend's pipe
/// has not taken: at most [`STREAM_PIPE_MESSAGE_BYTES`](super::STREAM_PIPE_MESSAGE_BYTES)
/// each, about 1 MiB, what the relay keeps in flight for one pipe at 2 MB/s over
/// a half-second round trip. Without a bound, a pipe whose sink reads slowly
/// would hold its whole source in the backend's memory.
pub const PIPE_LANE_CREDIT: u16 = 16;

/// What a lane of the pipe connection carries, as the runner names it in the
/// lane's open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PipeLaneTarget {
    /// The stream pipe `pipe` this runner writes, its source.
    StreamPipe { pipe: String },
    Resume(Attach),
}

/// Why the backend refused a lane's open: the status and the words of the
/// answer a request for the pipe would have had.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PipeLaneRefusal {
    pub status: u16,
    pub message: String,
}

/// A replacement transport, not permission to create a pipe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attach {
    pub pipe: String,
    pub session: u64,
    pub attempt: u64,
    pub role: LaneRole,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "end", rename_all = "snake_case", deny_unknown_fields)]
pub enum LaneRole {
    Source,
    Sink { received: u64, through: u64 },
}

/// `through` is an exclusive sequence limit, never an increment. The
/// receiver can acknowledge ownership without having room for another item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum LaneControl {
    Attached { received: u64, through: u64 },
    Ready,
    Grant { through: u64 },
    Sink(super::PipeSink),
    Probe(PipeProbe),
}

/// A question travels from source to sink with no observation. The relay
/// stamps the destination attempt, never a position. The sink sends back
/// the same question with its own encoded byte count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PipeProbe {
    pub generation: u64,
    pub round: u64,
    /// Only the sink knows how much of this offer it already holds.
    pub offered: u64,
    pub last: bool,
    pub source: u64,
    pub sink: u64,
    pub observation: Option<PipeObservation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PipeObservation {
    pub at: u64,
    pub reading: PipeReading,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PipeReading {
    Reading,
    Paused,
    Lost,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PipeReport {
    /// A pipe with no session or role-specific receipt.
    Stream(super::PipeEnd),
    Source(super::PipeEnd),
    Sink(SinkResult),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SinkResult {
    Delivered,
    ReaderClosed,
    Failed(String),
}
