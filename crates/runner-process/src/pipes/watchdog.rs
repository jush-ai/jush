//! Only the sink that joins the paths knows where direct bytes ended.
//! Ask it through the two relay lanes, independently of the data queues.
//! A datagram answer proves the peer is alive, not that this stream works.
//!
//!   source --- probe ---> relay --- probe ---> sink
//!          <-- sample ---       <-- sample ---
//!          -------- peer datagrams ---------->
//!
//! Inspect only outstanding work. Keep a round across canceled waits in
//! the source's select loop; discard it at the first sign of progress.

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use jush_runner_protocol::pairs::PIPE_STALL_MIN;
use jush_runner_protocol::wire::{PIPE_WRITE_TIMEOUT, LaneProbes, PipeObservation, PipeProbe, PipeReading};
use tokio::sync::{Notify, watch};
use tokio::time::{Instant, sleep_until, timeout};

use super::moves::{CurrentPairs, SourceChannel};

/// Published by the encoded reader, not the decoder, the relay handoff
/// or the lane's acknowledgment count. The position survives reattachment.
#[derive(Clone, Default)]
pub(super) struct Position(Arc<Mutex<Option<Sample>>>);

struct Sample {
    generation: u64,
    observation: PipeObservation,
    pairs: CurrentPairs,
}

impl Position {
    pub fn moved(&self, generation: u64, at: u64, pairs: &CurrentPairs) {
        *self.0.lock().expect("pipe position") = Some(Sample {
            generation, observation: PipeObservation { at, reading: PipeReading::Reading }, pairs: pairs.clone(),
        });
    }

    pub fn update(&self, at: u64, reading: PipeReading) {
        if let Some(sample) = self.0.lock().expect("pipe position").as_mut() {
            sample.observation = PipeObservation { at, reading };
        }
    }

    pub fn relayed(&self) {
        *self.0.lock().expect("pipe position") = None;
    }

    pub async fn answer(&self, mut port: LaneProbes, attempt: u64, checking: &Notify) -> io::Result<()> {
        loop {
            let mut probe = port.next().await?;
            if probe.sink != attempt || probe.observation.is_some() { continue; }
            let position = self.0.lock().expect("pipe position");
            let Some(sample) = position.as_ref().filter(|value| value.generation == probe.generation) else { continue };
            let mut observation = sample.observation;
            if sample.pairs.has_changed().unwrap_or(true) { observation.reading = PipeReading::Lost; }
            // A filter may produce nothing until this input arrives. Let
            // its other direction check the same active peer in parallel,
            // not three seconds later when the filter produces its reply.
            // This is only a wakeup, never evidence about the other pipe.
            if !probe.last && observation.reading == PipeReading::Reading && observation.at < probe.offered {
                checking.notify_waiters();
            }
            probe.observation = Some(observation);
            port.send(probe)?;
        }
    }
}

#[derive(Clone)]
pub(super) struct Lane {
    attempt: u64,
    port: LaneProbes,
}

#[derive(Clone)]
pub(super) struct Relay {
    pub current: watch::Receiver<Option<Lane>>,
    pub checking: Arc<Notify>,
}

/// Detach even when the owner interrupts a blocked lane write.
pub(super) struct Attached<'a>(&'a watch::Sender<Option<Lane>>);

impl<'a> Attached<'a> {
    pub fn new(current: &'a watch::Sender<Option<Lane>>, attempt: u64, port: LaneProbes) -> Self {
        current.send_replace(Some(Lane { attempt, port }));
        Self(current)
    }
}

impl Drop for Attached<'_> {
    fn drop(&mut self) { self.0.send_replace(None); }
}

pub(super) struct Decision {
    pub at: u64,
    pub leave: Option<&'static str>,
}

enum Phase {
    Idle,
    Waiting(Instant),
    Checking(BoxFuture<'static, Option<Decision>>),
}

pub(super) struct Watchdog {
    generation: u64,
    relay: Relay,
    round: u64,
    phase: Phase,
    allowance: Duration,
}

impl Watchdog {
    pub fn new(generation: u64, relay: Relay) -> Self {
        Self { generation, relay, round: 0, phase: Phase::Idle, allowance: Duration::ZERO }
    }

    pub fn progress(&mut self) {
        self.phase = Phase::Idle;
        self.allowance = Duration::ZERO;
    }

    pub async fn wait(&mut self, channel: &dyn SourceChannel, at: u64, offered: u64, blocked: bool) -> Decision {
        loop {
            let quiet = match &mut self.phase {
                Phase::Idle if at == offered && !blocked => {
                    // No timer for an idle pair. Only the matching active
                    // operation can wake us, and only while we are here.
                    self.relay.checking.notified().await;
                    channel.stall_after()
                }
                Phase::Idle => {
                    self.phase = Phase::Waiting(Instant::now());
                    continue;
                }
                Phase::Waiting(start) => {
                    // Don't lock QUIC for RTT statistics on the hot path.
                    sleep_until(*start + PIPE_STALL_MIN).await;
                    let quiet = channel.stall_after();
                    sleep_until(*start + quiet).await;
                    quiet
                }
                Phase::Checking(check) => {
                    let result = check.await;
                    self.phase = Phase::Idle;
                    if let Some(decision) = result {
                        self.allowance = Duration::ZERO;
                        return decision;
                    }
                    // The two relay hops can be much longer than direct.
                    // On a missing sample back off to their combined echo
                    // waits. Only the existing recovery deadline ends work.
                    self.allowance = (self.allowance * 2).min(2 * PIPE_WRITE_TIMEOUT);
                    continue;
                }
            };
            self.round += 1;
            let span = quiet * 2;
            self.allowance = self.allowance.max(span);
            let check = Check {
                generation: self.generation, round: self.round, offered,
                relay: self.relay.current.clone(), span, allowance: self.allowance,
            };
            let peer = channel.probe(span);
            self.phase = Phase::Checking(Box::pin(check.run(peer, at, blocked)));
        }
    }
}

struct Check {
    generation: u64,
    round: u64,
    offered: u64,
    relay: watch::Receiver<Option<Lane>>,
    span: Duration,
    allowance: Duration,
}

impl Check {
    async fn ask(&self, last: bool) -> Option<(PipeProbe, PipeObservation)> {
        let mut relay = self.relay.clone();
        let Lane { attempt, mut port } = relay.borrow_and_update().clone()?;
        let query = PipeProbe {
            generation: self.generation, round: self.round, last, offered: self.offered,
            source: attempt, sink: 0, observation: None,
        };
        port.send(query).ok()?;
        let answer = async {
            loop {
                let probe = port.next().await.ok()?;
                if probe.source == attempt && probe.sink != 0 && probe.generation == self.generation
                    && probe.round == self.round && probe.last == last && probe.offered == self.offered
                    && let Some(observation) = probe.observation
                {
                    return Some((probe, observation));
                }
            }
        };
        tokio::select! {
            biased;
            _ = relay.changed() => None,
            sample = timeout(self.allowance, answer) => sample.ok().flatten(),
        }
    }

    async fn run(self, mut peer: BoxFuture<'static, bool>, at: u64, blocked: bool) -> Option<Decision> {
        let until = Instant::now() + self.span;
        // Even a final lost direct acknowledgment can be replaced by the
        // first sample. A first sample behind a newer total proves nothing.
        let asking = self.ask(false);
        tokio::pin!(asking);
        let (first, answer) = tokio::select! {
            biased;
            sample = &mut asking => (sample, None),
            answered = &mut peer => (asking.await, Some(answered)),
        };
        if let Some((_, sample)) = first && sample.at >= at && (sample.at > at || sample.reading == PipeReading::Lost) {
            return Some(Decision { at: sample.at, leave: (sample.reading == PipeReading::Lost).then_some("channel_lost") });
        }
        // A late joiner can share a peer round, but cannot shorten the
        // interval between its own two observations of the stream.
        let answered = match answer { Some(answered) => answered, None => peer.await };
        sleep_until(until).await;
        let (probe, last) = self.ask(true).await?;
        if last.at < at { return None; }
        let leave = if last.reading == PipeReading::Lost {
            Some("channel_lost")
        } else if last.at > at {
            None
        } else if !answered {
            Some("peer_silent")
        } else if self.offered == at && blocked {
            // A blocked half-close with all bytes accounted for needs no
            // replay. The numbered end still goes through the relay.
            Some("finish_stalled")
        } else if self.offered > at && last.reading == PipeReading::Reading && first.is_some_and(|(start, sample)| {
            start.source == probe.source && start.sink == probe.sink && sample == last
        }) {
            Some("stream_stalled")
        } else {
            None
        };
        Some(Decision { at: last.at, leave })
    }
}
