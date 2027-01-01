//! Route measurement and stalled pipes share the peer's datagram reader,
//! not a listener or IDs. Only pipes still waiting for progress drive a
//! round. The last one to resume drops the round, not the connection.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::FutureExt as _;
use futures_util::future::{BoxFuture, Shared, WeakShared};
use jush_runner_protocol::pairs::{PIPE_STALL_MIN, PROBE};
use noq::PathId;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::{PeerLink, runner_peer::probe};

// Route measurements number their probes from zero. Never reuse an ID
// during a peer's lifetime, even when a pipe leaves a round early.
const CHECK: u32 = 1 << 31;
// One lost datagram is common. Allow four chances across eight RTTs.
const CHANCES: u32 = 4;

type Round = BoxFuture<'static, bool>;

#[derive(Default, Clone)]
pub(crate) struct ProbeAnswers(Arc<Mutex<Answers>>);

#[derive(Default)]
struct Answers {
    measure: Option<mpsc::UnboundedSender<u32>>,
    round: Option<WeakShared<Round>>,
    next: u32,
    sent: u32,
    answered: bool,
}

impl ProbeAnswers {
    pub(crate) fn measure(&self, answers: mpsc::UnboundedSender<u32>) {
        self.0.lock().expect("peer probes").measure = Some(answers);
    }

    pub(crate) fn heard(&self, id: u32) {
        let mut answers = self.0.lock().expect("peer probes");
        if id < CHECK {
            if let Some(measure) = &answers.measure { let _ = measure.send(id); }
        } else if id < answers.sent && id >= answers.next.saturating_sub(CHANCES) {
            answers.answered = true;
        }
    }
}

impl PeerLink {
    /// Allow a recent RTT spike, and at least a second even on a LAN.
    pub fn stall_after(&self) -> Duration {
        let connection = self.connection.borrow();
        let path = connection.as_ref().and_then(|peer| peer.path_stats(PathId::ZERO));
        PIPE_STALL_MIN.max(path.map_or(Duration::ZERO, |path| path.rtt.saturating_mul(4)))
    }

    pub async fn probe_stall(&self, span: Duration) -> bool {
        loop {
            let Some((round, fresh)) = self.round(span) else { return false };
            let answered = round.await;
            // A late joiner that missed every transmission cannot inherit
            // silence from before it joined. Finish driving the old round,
            // then share the next one instead of running two in parallel.
            if fresh { return answered; }
        }
    }

    fn round(&self, span: Duration) -> Option<(Shared<Round>, bool)> {
        let mut answers = self.answers.0.lock().expect("peer probes");
        if let Some(round) = answers.round.as_ref().and_then(WeakShared::upgrade)
            && round.peek().is_none()
        {
            return Some((round, answers.sent < answers.next));
        }
        let connection = self.connection.borrow().clone()?;
        let first = answers.next.max(CHECK);
        answers.next = first.checked_add(CHANCES)?;
        answers.sent = first;
        answers.answered = false;
        let state = self.answers.clone();
        let round = async move {
            let start = Instant::now();
            for offset in 0..CHANCES {
                tokio::time::sleep_until(start + span / CHANCES * offset).await;
                let id = first + offset;
                state.0.lock().expect("peer probes").sent = id + 1;
                let _ = connection.send_datagram(probe(PROBE, id));
            }
            tokio::time::sleep_until(start + span).await;
            state.0.lock().expect("peer probes").answered
        }.boxed().shared();
        answers.round = round.downgrade();
        Some((round, true))
    }
}
