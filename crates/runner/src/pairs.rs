//! This runner's pairs with the other runners of the user, for as long as its
//! connection to the backend lasts (`crates/runner-direct/src/pairs.rs`): the
//! one peer per pair, whichever runner offered it, which the user's forwards
//! (`crate::forward`) and the pipes between two devices
//! (`crates/runner-process/src/pipes/moves.rs`) open channels on.
//!
//! - This runner offers a peer through the backend, which introduces it to the
//!   other runner ([`RunnerDial`]).
//! - An offer of the other runner's, which the connection's owner answers,
//!   becomes the pair's peer ([`Pairing::answers`], [`Pairing::adopt`]).
//! - A pipe channel waits here for the reader to reach its move, not just
//!   for its lane to take it. Only an unclaimed channel times out.
//! - A peer this runner measures probes the relay through the backend
//!   (`pair_ping`), whose answers come back here by the peer's id
//!   (`pair_pong`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use bytes::Bytes;
use jush_runner_direct::measure::{self, ProbedPath};
use jush_runner_direct::{Dial, Direct, PairChannel, PairPeer, Pairs, PathGuard, PeerLink, PipeIn, PipeOut};
use jush_runner_process::pipes::{Carried, PairPlace, PipePairs, PipeRegistry, SinkChannel, SourceChannel};
use jush_runner_protocol::direct::{CONNECT_TIMEOUT, DialRefusal};
use jush_runner_protocol::pairs::{PairHeader, PairReason, PairRoute};
use jush_runner_protocol::wire::{self, Inbound, Outbound};
use futures_util::future::BoxFuture;
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;

/// What the backend answers to a request of the runner's, by its id.
#[derive(Clone, Default)]
pub(crate) struct Replies(Arc<Mutex<HashMap<String, oneshot::Sender<Inbound>>>>);

impl Replies {
    pub(crate) fn wait(&self, id: &str) -> oneshot::Receiver<Inbound> {
        let (answer, answered) = oneshot::channel();
        self.0.lock().expect("the replies are whole").insert(id.to_owned(), answer);
        answered
    }

    /// Stops waiting for the reply to `id`.
    pub(crate) fn forget(&self, id: &str) {
        self.0.lock().expect("the replies are whole").remove(id);
    }

    /// Hands `reply` to what waits for it; one nobody waits for is passed
    /// over.
    pub(crate) fn answer(&self, id: &str, reply: Inbound) {
        if let Some(waiting) = self.0.lock().expect("the replies are whole").remove(id) {
            // The connection that asked may have gone.
            let _ = waiting.send(reply);
        }
    }
}

/// The answers to this runner's probes of the relay, by the peer each
/// measures.
#[derive(Clone, Default)]
pub(crate) struct Pongs(Arc<Mutex<HashMap<String, mpsc::UnboundedSender<u32>>>>);

impl Pongs {
    /// The answers of peer `peer`'s relay probes from now on, until the
    /// listening is dropped.
    fn listen(&self, peer: &str) -> Listening {
        let (answers, answered) = mpsc::unbounded_channel();
        self.0.lock().expect("the pongs are whole").insert(peer.to_owned(), answers);
        Listening {
            pongs: self.clone(),
            peer: peer.to_owned(),
            answers: answered,
        }
    }

    fn answer(&self, peer: &str, id: u32) {
        if let Some(answers) = self.0.lock().expect("the pongs are whole").get(peer) {
            // A measurement that ended meanwhile takes no more.
            let _ = answers.send(id);
        }
    }
}

/// The answers to one peer's relay probes, which stop when it is dropped.
struct Listening {
    pongs: Pongs,
    peer: String,
    answers: mpsc::UnboundedReceiver<u32>,
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.pongs.0.lock().expect("the pongs are whole").remove(&self.peer);
    }
}

/// The relay as the path a measurement probes: each probe goes to the
/// other runner of peer `peer` through the backend.
struct RelayProbes {
    backend: Backend,
    peer: String,
}

impl ProbedPath for RelayProbes {
    fn send(&self, id: u32) {
        // A connection that ended answers nothing, which the relay's
        // figures then lack.
        self.backend.send(&Outbound::PairPing { peer: self.peer.clone(), id });
    }
}

/// The connection's way to the backend.
#[derive(Clone)]
pub(crate) struct Backend {
    pub(crate) control: mpsc::UnboundedSender<wire::Frame>,
    pub(crate) closed: CancellationToken,
}

impl Backend {
    /// Sends `message`; false once the connection's writer ended.
    pub(crate) fn send(&self, message: &Outbound) -> bool {
        let frame = match wire::encode(message) {
            Ok(frame) => frame,
            Err(error) => {
                // The runner's own messages always encode; one that does
                // not is not sent, and its connection is refused.
                tracing::warn!(event = "reply.encode_failed", what = "pair", %error, "a pair's message was not encoded");
                return true;
            }
        };
        self.control.send(frame).is_ok()
    }
}

/// The pipe channels the other runners opened, waiting for their readers.
#[derive(Clone)]
pub struct InboundPipes {
    meetings: Arc<Mutex<Meetings>>,
    registry: Arc<PipeRegistry>,
}

#[derive(Default)]
struct Meetings {
    /// Each pipe's channel or reader, by the source's device and the pipe.
    waiting: HashMap<(String, String), Meeting>,
    /// The number the next waiting channel takes.
    next: u64,
}

/// The generation orders two moves even when both start at the same byte.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Start {
    generation: u64,
    at: u64,
}

enum Meeting {
    Reader(Start, oneshot::Sender<RunnerSink>),
    Channel(RunnerSink, u64, AbortOnDropHandle<()>),
}

/// Leaving a move before its channel arrives must release the wait even
/// when no later channel or move comes along to replace it.
struct Waiting {
    inbound: InboundPipes,
    key: (String, String),
    accepted: oneshot::Receiver<RunnerSink>,
}

impl Drop for Waiting {
    fn drop(&mut self) {
        self.accepted.close();
        let mut meetings = self.inbound.meetings.lock().expect("the inbound pipes are whole");
        if matches!(meetings.waiting.get(&self.key), Some(Meeting::Reader(_, sender)) if sender.is_closed()) {
            meetings.waiting.remove(&self.key);
        }
    }
}

impl InboundPipes {
    pub(crate) fn new(registry: Arc<PipeRegistry>) -> Self {
        Self { meetings: Arc::default(), registry }
    }

    pub fn arrived(
        &self, from: String, pipe: String, at: u64, generation: u64, channel: PipeIn, runtime: &tokio::runtime::Handle,
    ) {
        let start = Start { generation, at };
        let channel = RunnerSink { channel, start };
        let key = (from, pipe);
        let mut meetings = self.meetings.lock().expect("the inbound pipes are whole");
        match meetings.waiting.get(&key) {
            Some(Meeting::Reader(wanted, _)) if *wanted > start => return,
            Some(Meeting::Channel(old, ..)) if old.start > start || (generation != 0 && old.start == start) => return,
            Some(Meeting::Reader(wanted, _)) if *wanted == start => {
                let Some(Meeting::Reader(_, reader)) = meetings.waiting.remove(&key) else { unreachable!() };
                let _ = reader.send(channel);
                return;
            }
            _ => {}
        }
        meetings.next += 1;
        let number = meetings.next;
        let waiting = Arc::downgrade(&self.meetings);
        let registry = self.registry.clone();
        let expiring = key.clone();
        let expiry = runtime.spawn(async move {
            if generation != 0 && let Some(settled) = registry.sink_settled(&expiring.1) {
                settled.await;
            } else {
                // A header can also beat the original job start. Keep the
                // usual grace for an unclaimed channel, then check again.
                tokio::time::sleep(CONNECT_TIMEOUT).await;
                if generation != 0 && let Some(settled) = registry.sink_settled(&expiring.1) {
                    settled.await;
                }
            }
            let Some(waiting) = waiting.upgrade() else { return };
            let mut meetings = waiting.lock().expect("the inbound pipes are whole");
            if matches!(meetings.waiting.get(&expiring), Some(Meeting::Channel(_, id, _)) if *id == number) {
                meetings.waiting.remove(&expiring);
            }
        });
        meetings.waiting.insert(key, Meeting::Channel(channel, number, AbortOnDropHandle::new(expiry)));
    }

    fn accept(&self, from: String, pipe: String, start: Start) -> Waiting {
        let (reader, accepted) = oneshot::channel();
        let key = (from, pipe);
        let mut meetings = self.meetings.lock().expect("the inbound pipes are whole");
        match meetings.waiting.remove(&key) {
            Some(Meeting::Channel(channel, ..)) if channel.start == start => {
                let _ = reader.send(channel);
            }
            Some(Meeting::Channel(channel, number, expiry)) if channel.start > start => {
                meetings.waiting.insert(key.clone(), Meeting::Channel(channel, number, expiry));
            }
            _ => { meetings.waiting.insert(key.clone(), Meeting::Reader(start, reader)); }
        }
        Waiting { inbound: self.clone(), key, accepted }
    }

    /// Drops every waiting channel and reader: the connection ended.
    fn clear(&self) {
        self.meetings.lock().expect("the inbound pipes are whole").waiting.clear();
    }
}

/// This connection's pairs: the peers, the backend's answers and the pipe
/// channels waiting for their readers.
pub struct Pairing {
    pairs: Arc<Pairs<RunnerDial>>,
    pub(crate) replies: Replies,
    pub(crate) backend: Backend,
    inbound: InboundPipes,
    direct: Direct,
    pongs: Pongs,
}

impl Pairing {
    /// The pairs of the connection whose messages go to `control` until
    /// `closed`, with `direct`'s peers, this runner's device as `own` names
    /// it once the backend said it, and `inbound` for the pipe channels the
    /// other runners open.
    pub fn new(
        direct: Direct,
        own: Arc<OnceLock<String>>,
        inbound: InboundPipes,
        control: mpsc::UnboundedSender<wire::Frame>,
        closed: CancellationToken,
    ) -> Arc<Self> {
        let replies = Replies::default();
        let backend = Backend { control, closed };
        let pongs = Pongs::default();
        let pairs = Pairs::new(
            RunnerDial {
                direct: direct.clone(),
                backend: backend.clone(),
                replies: replies.clone(),
                pongs: pongs.clone(),
            },
            own,
        );
        Arc::new(Self {
            pairs: Arc::new(pairs),
            replies,
            backend,
            inbound,
            direct,
            pongs,
        })
    }

    pub(crate) fn pairs(&self) -> &Arc<Pairs<RunnerDial>> {
        &self.pairs
    }

    /// Whether this runner answers the runner of `device`'s offer of a peer.
    pub async fn answers(&self, device: &str) -> bool {
        self.pairs.answers(device).await
    }

    /// Takes the peer `peer`, which this runner answered for the runner of
    /// `device`, as the pair's.
    pub fn adopt(&self, device: &str, route: PairRoute, peer: String, link: PeerLink) {
        self.pairs.adopt(
            device,
            route,
            RunnerPeer {
                link,
                peer,
                direct: self.direct.clone(),
                backend: self.backend.clone(),
                pongs: self.pongs.clone(),
            },
        );
    }

    /// A message of the backend's for this runner's offers: whether it was
    /// one.
    pub fn handle(&self, message: Inbound) -> Result<(), Inbound> {
        match message {
            Inbound::DirectDialed { ref id, .. } | Inbound::DirectDialRefused { ref id, .. } => {
                let id = id.clone();
                self.replies.answer(&id, message);
                Ok(())
            }
            Inbound::PairPong { peer, id } => {
                self.pongs.answer(&peer, id);
                Ok(())
            }
            other => Err(other),
        }
    }
}

impl Drop for Pairing {
    fn drop(&mut self) {
        self.inbound.clear();
    }
}

impl PipePairs for Pairing {
    fn relay(&self, device: String, route: PairRoute) -> BoxFuture<'static, Box<dyn PairPlace>> {
        let pairs = self.pairs.clone();
        Box::pin(async move {
            let guard = pairs.relay(&device, route).await;
            Box::new(RunnerPlace(Arc::new(Place {
                pairs,
                guard,
                peer: Mutex::new(None),
            }))) as Box<dyn PairPlace>
        })
    }

    fn accept(&self, device: String, pipe: String, at: u64, generation: u64) -> BoxFuture<'static, Option<Box<dyn SinkChannel>>> {
        let mut waiting = self.inbound.accept(device, pipe, Start { generation, at });
        Box::pin(async move {
            (&mut waiting.accepted)
                .await
                .ok()
                .map(|channel| Box::new(channel) as Box<dyn SinkChannel>)
        })
    }
}

/// A pipe's place among its pair's connections.
struct RunnerPlace(Arc<Place>);

struct Place {
    pairs: Arc<Pairs<RunnerDial>>,
    guard: PathGuard,
    peer: Mutex<Option<ChannelPeer>>,
}

enum ChannelPeer {
    Ready(RunnerPeer),
    /// Even after releasing the channel reservation, this pipe must not
    /// retry the same stalled peer. Other pipes keep their own choices.
    Used(PeerLink),
}

impl PairPlace for RunnerPlace {
    fn ready(&self) -> BoxFuture<'static, bool> {
        let place = self.0.clone();
        Box::pin(async move {
            let previous = place.peer.lock().expect("the place is whole").take();
            if let Some(ChannelPeer::Used(link)) = previous { link.ended().await; }
            let Some(peer) = place.pairs.direct(&place.guard).await else {
                return false;
            };
            *place.peer.lock().expect("the place is whole") = Some(ChannelPeer::Ready(peer));
            true
        })
    }

    fn open(&self, pipe: String, at: u64, generation: u64) -> BoxFuture<'_, Option<Box<dyn SourceChannel>>> {
        Box::pin(async move {
            let Some(ChannelPeer::Ready(peer)) = self.0.peer.lock().expect("the place is whole").take() else {
                return None;
            };
            let link = peer.link;
            let header = PairHeader::Pipe { pipe, at, generation };
            let channel = if generation == 0 {
                tokio::time::timeout(CONNECT_TIMEOUT, link.open(&header)).await.ok().flatten()
            } else {
                *self.0.peer.lock().expect("the place is whole") = Some(ChannelPeer::Used(link.clone()));
                // No move has gone out. A stalled open can leave this pipe
                // on the relay even if the peer still answers datagrams.
                let quiet = link.stall_after();
                tokio::select! {
                    biased;
                    opened = link.open(&header) => opened,
                    _ = link.ended() => None,
                    () = async {
                        tokio::time::sleep(quiet).await;
                        link.probe_stall(quiet * 2).await;
                    } => None,
                }
            };
            match channel {
                Some(channel) => Some(Box::new(RunnerSource(channel.source(), link)) as Box<dyn SourceChannel>),
                None => {
                    self.0.guard.relayed();
                    None
                }
            }
        })
    }

    fn relayed(&self) {
        self.0.guard.relayed();
    }
}

/// A pair's channel that carries a pipe whose source this runner is.
struct RunnerSource(PipeOut, PeerLink);

impl SourceChannel for RunnerSource {
    fn stall_after(&self) -> Duration {
        self.1.stall_after()
    }

    fn probe(&self, span: Duration) -> BoxFuture<'static, bool> {
        let link = self.1.clone();
        Box::pin(async move { link.probe_stall(span).await })
    }

    fn send(&self, bytes: Bytes) -> BoxFuture<'_, bool> {
        Box::pin(self.0.send(bytes))
    }

    fn end(&self) -> BoxFuture<'_, bool> {
        Box::pin(self.0.end())
    }

    fn taken(&self) -> watch::Receiver<u64> {
        self.0.taken()
    }

    fn gone(&self) -> BoxFuture<'_, ()> {
        Box::pin(self.0.gone())
    }
}

/// A pair's channel that carries a pipe's bytes from `at` on, whose sink this
/// runner is.
struct RunnerSink {
    channel: PipeIn,
    start: Start,
}

impl SinkChannel for RunnerSink {
    fn at(&self) -> u64 {
        self.start.at
    }

    fn receive(&mut self) -> BoxFuture<'_, Option<Carried>> {
        Box::pin(async move {
            match self.channel.receive().await {
                Ok(Some(bytes)) => Some(Carried::Bytes(bytes)),
                Ok(None) => Some(Carried::End),
                Err(_) => None,
            }
        })
    }

    fn took(&self, bytes: usize) {
        self.channel.took(bytes);
    }
}

/// Makes peers with the user's other runners, introduced by the backend,
/// this runner offering.
pub(crate) struct RunnerDial {
    direct: Direct,
    backend: Backend,
    replies: Replies,
    pongs: Pongs,
}

/// A peer with another runner, whichever offered it.
#[derive(Clone)]
pub(crate) struct RunnerPeer {
    link: PeerLink,
    peer: String,
    direct: Direct,
    backend: Backend,
    pongs: Pongs,
}

impl PairPeer for RunnerPeer {
    type Channel = PairChannel;

    fn open(&self, header: PairHeader) -> BoxFuture<'static, Option<PairChannel>> {
        let link = self.link.clone();
        Box::pin(async move { link.open(&header).await })
    }

    fn connected(&self) -> BoxFuture<'static, Result<(), Option<PairReason>>> {
        let link = self.link.clone();
        Box::pin(async move { link.connected().await })
    }

    fn ended(&self) -> BoxFuture<'static, Option<PairReason>> {
        let link = self.link.clone();
        Box::pin(async move { link.ended().await })
    }

    fn carries(&self) -> bool {
        self.link.carries()
    }

    fn close(&self) {
        self.direct.close(&self.peer);
    }

    fn measure(&self) -> BoxFuture<'static, bool> {
        let link = self.link.clone();
        let relay = RelayProbes {
            backend: self.backend.clone(),
            peer: self.peer.clone(),
        };
        let mut relay_answers = self.pongs.listen(&self.peer);
        Box::pin(async move {
            let (direct, mut direct_answers) = link.probes();
            let (direct, relay) = measure::measure(&direct, &mut direct_answers, &relay, &mut relay_answers.answers).await;
            let slower = measure::direct_worse(direct, relay);
            tracing::info!(
                event = "direct_path.measured",
                direct_lost = direct.lost,
                direct_ms = direct.latency.map(|latency| latency.as_millis() as u64),
                relay_ms = relay.latency.map(|latency| latency.as_millis() as u64),
                slower,
                "a pair's peer was measured against the relay"
            );
            slower
        })
    }

    fn tell(&self, slower: bool) -> BoxFuture<'static, ()> {
        let link = self.link.clone();
        Box::pin(async move { link.tell(slower).await })
    }

    fn verdict(&self) -> BoxFuture<'static, Option<bool>> {
        let link = self.link.clone();
        Box::pin(async move { link.verdict().await })
    }
}

impl Dial for RunnerDial {
    type Peer = RunnerPeer;

    fn dial(&self, device: String) -> BoxFuture<'static, Result<RunnerPeer, Option<PairReason>>> {
        let direct = self.direct.clone();
        let backend = self.backend.clone();
        let replies = self.replies.clone();
        let pongs = self.pongs.clone();
        Box::pin(async move {
            let peer = uuid::Uuid::new_v4().simple().to_string();
            let dialing = direct
                .dial(peer.clone(), device.clone())
                .await
                .map_err(|_| Some(PairReason::Busy))?;
            let id = uuid::Uuid::new_v4().simple().to_string();
            let answered = replies.wait(&id);
            let offer = Outbound::DirectDial {
                id,
                peer: peer.clone(),
                device,
                end: dialing.end,
            };
            if !backend.send(&offer) {
                direct.close(&peer);
                return Err(None);
            }
            let reason = match answered.await {
                Ok(Inbound::DirectDialed { end, stun, .. }) => {
                    direct.answered(&peer, end, stun);
                    None
                }
                Ok(Inbound::DirectDialRefused { code, message, .. }) => {
                    tracing::debug!(event = "pair.introduction_refused", code = ?code, reason = %message, "the backend did not introduce a pair");
                    Some(match code {
                        DialRefusal::Busy => Some(PairReason::Busy),
                        DialRefusal::InvalidOffer | DialRefusal::Unavailable => None,
                    })
                }
                _ => Some(None),
            };
            if let Some(reason) = reason {
                direct.close(&peer);
                return Err(reason);
            }
            // The candidates this side finds after its offer go to the
            // other runner, and the peer's end to the backend, which
            // closes the other side.
            let link = dialing.link;
            let mut candidates = dialing.candidates;
            let told = backend.clone();
            let ended = link.clone();
            let ending = peer.clone();
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        found = candidates.recv() => match found {
                            Some(candidate) => {
                                let found = Outbound::DirectCandidate { peer: ending.clone(), candidate };
                                if !told.send(&found) {
                                    return;
                                }
                            }
                            None => break,
                        },
                        _ = ended.ended() => break,
                    }
                }
                ended.ended().await;
                told.send(&Outbound::DirectClosed { peer: ending });
            });
            match link.connected().await {
                Ok(()) => Ok(RunnerPeer {
                    link,
                    peer,
                    direct,
                    backend,
                    pongs,
                }),
                Err(reason) => {
                    direct.close(&peer);
                    Err(reason)
                }
            }
        })
    }
}
