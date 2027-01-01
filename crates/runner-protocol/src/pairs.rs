//! Two runners of one user that talk directly (`crates/runner-direct/src/pairs.rs`):
//! the pair's one QUIC connection, which either runner may have offered and on
//! which either opens channels, and what each channel carries: a forwarded
//! connection (`crate::forward`), or a pipe's bytes between two moves
//! (`crates/runner-protocol/src/wire/pipe_frames.rs`).
//!
//! A channel is one bidirectional stream. The runner that opened it writes its
//! [`PairHeader`] first, as JSON behind its length in two bytes, most
//! significant first. What follows depends on the header:
//!
//! - A forward's bytes go both ways, and each side's end is its half's end.
//! - A pipe's bytes go from the opening runner. The other one writes back how
//!   many it took so far, each time as eight bytes, most significant first.
//! - A verdict has nothing after it, and the other runner ends its half once it
//!   read it.
//!
//! A half that is reset, rather than ended, failed.
//!
//! The probes of a measurement (`crates/runner-direct/src/measure.rs`) go as
//! datagrams: [`PROBE`] and the probe's id in four bytes, which the other
//! runner sends back behind [`PROBE_ANSWER`].

use std::time::Duration;

use garde::Validate;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The first byte of a probe's datagram, and of its answer's.
pub const PROBE: u8 = 0;
pub const PROBE_ANSWER: u8 = 1;

/// Don't suspect a direct stream on a brief scheduling pause, even on a LAN.
pub const PIPE_STALL_MIN: std::time::Duration = std::time::Duration::from_secs(1);

/// A runner's end of a peer with another runner, which the backend passes on
/// with the offer or the answer: what the other needs to find it, and to know
/// it by.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PairEnd {
    /// The ICE credentials its checks carry.
    #[garde(length(min = 4, max = 256))]
    pub ice_ufrag: String,
    #[garde(length(min = 22, max = 256))]
    pub ice_password: String,
    /// The SHA-256 digest, in lowercase hex, of the public key it proves in
    /// QUIC's handshake.
    #[garde(pattern("^[0-9a-f]{64}$"))]
    pub key: String,
    /// The candidates it has already, as `candidate:` lines; the ones it finds
    /// later follow on their own.
    #[garde(inner(length(min = 1, max = crate::direct::CANDIDATE_CHARS)))]
    pub candidates: Vec<String>,
}

/// How long a pair's peer stays once the last connection between the pair
/// ended (`crates/runner-direct/src/pairs.rs`).
pub const PEER_IDLE: Duration = Duration::from_secs(60);

/// The waits before each new attempt at a direct peer while a pair is on
/// the relay: 1, 2 and 5 minutes, then every 10, as the page's
/// (`packages/web/src/direct/index.ts`).
pub const RETRY_WAITS: [Duration; 4] = [
    Duration::from_secs(60),
    Duration::from_secs(2 * 60),
    Duration::from_secs(5 * 60),
    Duration::from_secs(10 * 60),
];

/// Why a pair of runners talks through the relay although it may talk
/// directly: the direct channel's reasons that two runners can meet
/// (`packages/web-ui/src/devices/direct.ts`), the runner that offered on the
/// page's side and the one that answered on the device's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum PairReason {
    /// Every pair of addresses was checked and none answered, and both
    /// found their public address.
    Unreachable,
    /// One side found no public address: its network blocks UDP or STUN.
    Network { side: PairSide },
    /// The runner that answers keeps as many peers as it may.
    Busy,
    /// The peer connected, and its measurement found it worse than the
    /// relay (`crates/runner-direct/src/measure.rs`).
    Slower,
    /// A connected peer failed.
    Dropped,
    /// Crossing networks is off and no local pair answered.
    NotOffered,
}

/// A side of a pair, as the direct channel names a page's and a device's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum PairSide {
    /// The runner that offered the peer, as a page does.
    Browser,
    /// The runner that answered, as a device does.
    Device,
}

/// The first message on a channel one runner of a pair opens: what the
/// channel carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Validate)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum PairHeader {
    /// A connection of the forward that the opening runner listens for.
    Forward {
        #[garde(length(min = 1))]
        forward: String,
    },
    /// The bytes of pipe `pipe`, whose source is the opening runner, from
    /// byte `at` on, until its half ends.
    Pipe {
        #[garde(length(min = 1))]
        pipe: String,
        #[garde(skip)]
        at: u64,
        /// Zero on an unnumbered stream. A resumed pipe can move twice
        /// at the same byte, but never twice with the same generation.
        #[garde(skip)]
        generation: u64,
    },
    /// The verdict of the runner that measured the pair's peer, the one
    /// whose device id sorts first: the other runner uses the peer only
    /// once it hears `slower: false`, and the measuring one closes it on
    /// `true` (`crates/runner-direct/src/pairs.rs`).
    Measured {
        #[garde(skip)]
        slower: bool,
    },
}

/// How a pair of runners may talk, from their two devices' routes: the
/// backend says it with each forward and each pipe between them, and with
/// each offer of a peer one runner makes the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum PairRoute {
    /// Through the relay only: an end is a Cloud, which runs beside the
    /// backend, or a device whose route is Relay Only.
    Relay,
    /// Directly once the peer's measurement finds it no worse than the
    /// relay, which carries the pair meanwhile.
    Automatic,
    /// Directly once the peer connects, unmeasured: a device's route is
    /// Prefer P2P.
    Direct,
}
