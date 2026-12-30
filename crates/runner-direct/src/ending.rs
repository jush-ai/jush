//! How a peer's loop ends, and what the log and the runner's pairs hear of its
//! path, a page's peer (`crate::page_peer`) and another runner's
//! (`crate::runner_peer`) alike.

use jush_runner_protocol::pairs::{PairReason, PairSide};
use tokio::time::Instant;

/// How a peer's loop ended.
#[derive(Debug)]
pub(crate) enum End {
    /// The runner closed it.
    Closed,
    /// It did not connect in time.
    TimedOut,
    /// It broke, for `why`, with the error that said so.
    Failed {
        why: &'static str,
        error: Option<String>,
    },
}

/// A peer's loop ends failed, which `direct_peer.ended` says why.
pub(crate) fn failed(why: &'static str, error: Option<String>) -> End {
    End::Failed { why, error }
}

/// What a peer's path did while it lasted, as its transport counted it.
pub(crate) struct Path {
    pub(crate) sent: u64,
    pub(crate) lost: u64,
    pub(crate) rtt_ms: u64,
}

/// A peer's course, from its start to its end.
pub(crate) struct Course {
    /// Whom the peer is with, and which of two runners this one is.
    pub(crate) kind: &'static str,
    /// Whether the peer may cross networks: it asks a STUN server.
    pub(crate) crossing: bool,
    /// The other side offered an address the internet sees it at.
    pub(crate) remote_public: bool,
    /// A STUN server saw this side.
    pub(crate) found_public: bool,
    /// The candidates of the other side's it checked.
    pub(crate) tried: u32,
    pub(crate) began: Instant,
    /// How long it took to connect, once it did.
    setup_ms: Option<u64>,
}

impl Course {
    pub(crate) fn new(kind: &'static str, crossing: bool, remote_public: bool) -> Self {
        Self {
            kind,
            crossing,
            remote_public,
            found_public: false,
            tried: 0,
            began: Instant::now(),
            setup_ms: None,
        }
    }

    fn ms(&self) -> u64 {
        self.began.elapsed().as_millis() as u64
    }

    /// The peer connected.
    pub(crate) fn connected(&mut self) {
        let setup_ms = self.ms();
        self.setup_ms = Some(setup_ms);
        tracing::info!(
            event = "direct_path.chosen",
            path = "direct",
            peer = self.kind,
            why = if self.crossing && self.remote_public { "stun_ok" } else { "local_pair" },
            setup_ms,
            "a peer connected on a direct path"
        );
    }

    /// The peer ended: why its path failed, unless the runner closed it.
    pub(crate) fn ended(self, end: End, path: Option<Path>) -> Option<PairReason> {
        let connected = self.setup_ms.is_some();
        let (outcome, cause, error) = match &end {
            End::Closed => ("closed", "closed_by_runner", None),
            End::TimedOut => ("timed_out", "connect_timeout", None),
            // The other side closed it: an ending, not a failure.
            End::Failed { why: "connection_closed", .. } => ("closed", "closed_by_peer", None),
            End::Failed { why, error } => ("failed", *why, error.as_deref()),
        };
        let reason = match end {
            End::Closed => None,
            _ if connected => Some(PairReason::Dropped),
            _ if !self.crossing => Some(PairReason::NotOffered),
            _ if !self.found_public => Some(PairReason::Network {
                side: PairSide::Browser,
            }),
            _ if !self.remote_public => Some(PairReason::Network {
                side: PairSide::Device,
            }),
            _ => Some(PairReason::Unreachable),
        };
        if !connected {
            tracing::info!(
                event = "direct_path.chosen",
                path = "relay",
                peer = self.kind,
                why = match reason {
                    None => "closed_before_connecting",
                    Some(PairReason::NotOffered) => "no_candidate",
                    Some(PairReason::Network { side: PairSide::Browser }) => "browser_network",
                    Some(PairReason::Network { side: PairSide::Device }) => "device_network",
                    Some(_) => "unreachable",
                },
                candidates_tried = self.tried,
                setup_ms = self.ms(),
                "a peer did not connect, so the relay carries"
            );
        }
        tracing::info!(
            event = "direct_peer.ended",
            peer = self.kind,
            outcome,
            cause,
            error,
            connected,
            setup_ms = self.setup_ms,
            ms = self.ms(),
            sent = path.as_ref().map(|path| path.sent),
            lost = path.as_ref().map(|path| path.lost),
            rtt_ms = path.as_ref().map(|path| path.rtt_ms),
            "a direct peer ended"
        );
        reason
    }
}
