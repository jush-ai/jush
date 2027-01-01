//! The runner's side of direct channels, with a page or with another runner of
//! the user's (a port forward, or a pipe between the two).
//!
//! The crate handles:
//!
//! - the peers the backend introduces, offering or answering;
//! - their UDP sockets on `127.0.0.1` and the local network's addresses;
//! - a page's peer (`page_peer`): WebRTC through str0m, whose channels carry the
//!   page's operations, each with its header and answer, which the runner
//!   carries out through [`Operations`];
//! - another runner's peer (`runner_peer`): str0m's ICE and QUIC, whose channels
//!   are byte streams both ways ([`PairChannel`]), a forwarded TCP connection's
//!   or a pipe's.
//!
//! # Why a direct channel
//!
//! A page and a paired device's runner can talk without the backend between
//! them, when the network lets them. A user's Mac that is the device of a
//! conversation on a far server would otherwise send every byte of a file or a
//! live view to the server and back to the same Mac.
//!
//! ```text
//! relay:   page --WSS--> backend --WS--> runner --> Chrome, files
//! direct:  page ====== WebRTC data channels ======> runner --> Chrome, files
//!          page --WSS--> backend --WS--> runner   (the introduction, and
//!                                                 everything else)
//! ```
//!
//! The direct channel is an optimization of a path that always exists:
//!
//! - The page starts every operation on the relay at once, tries the direct
//!   channel beside it, moves to it when it connects and goes back when it
//!   fails.
//! - Nothing waits for it, so a firewall, a policy or a browser's permission
//!   prompt can never slow or break the page.
//! - Only operations whose bytes are large or whose round trips the user feels
//!   go direct, for a conversation whose primary device is a paired one. A
//!   Cloud runs beside the backend, so it is never offered one.
//!
//! # Why WebRTC for a page
//!
//! A server on `localhost` was refused:
//!
//! - A page from a public origin that connects to `http://127.0.0.1` is blocked
//!   as mixed content in Safari, and Chrome asks for local network permission
//!   first for `fetch` and WebSockets.
//! - A server on a fixed port also answers every web page and local program
//!   that finds it.
//!
//! A data channel listens on nothing until the backend introduces a page, needs
//! no certificate and reaches a machine on the local network too.
//!
//! The files peer can lend its selected private socket address to a temporary
//! HTTP listener (`local`). A large picture's checked bytes can travel there
//! as ciphertext. Only the data channel grants a window and carries its key.
//! Changing the ICE route or dropping the peer ends the listener and its grants.
//!
//! Each side learns its public address from a STUN server, which sees that the
//! browser and the device asked and carries none of their traffic. This does
//! not work where both networks map each connection to a new address (symmetric
//! NAT) or block UDP, and the relay then serves everything.
//!
//! # Trust
//!
//! The backend's introduction is the only check. A runner accepts no peer it
//! was not told about, and everything a peer then does is the device owner's
//! work on their own device, for any of their conversations on it.
//!
//! Jush adds no gate per conversation or per operation. The page names the
//! conversation in each operation so the runner acts in that conversation's
//! directory. The channel is encrypted end to end with DTLS, the fingerprints
//! travelling in the offer and the answer.
//!
//! # Two peers per device
//!
//! A page keeps two peers with a device:
//!
//! - One for files and calls, whose SCTP association keeps its standard
//!   congestion window. A bulk file transfer has no rate control of its own, so
//!   it keeps the window.
//! - One for live views, whose association runs without the window.
//!
//! A live view's sender limits itself by its own rate control, which a loss
//! only delays, while SCTP's window halves the rate at every loss (at 2 % loss
//! a picture stays near 1 Mbps on a link of 8). The live-view association also
//! resends a lost chunk after 50 ms at the least where SCTP's defaults wait a
//! second, and queues more on its `video` channels, since the view's own window
//! is its limit.
//!
//! The change is the runner's sender alone; the browser's side is unchanged.
//! Each peer counts toward the runner's limit of peers.
//!
//! # Threads
//!
//! The peers run on a thread of their own, off the runner's control thread,
//! since a peer at full speed fills a core. The runner drives them through
//! [`Direct`], and runs [`DirectDriver`] on that thread.
//!
//! A pair of runners keeps one peer as [`Pairs`] says, whichever runner offered
//! it: made at the pair's first connection, closed a minute after its last,
//! and tried again on the direct channel's schedule while the pair is on the
//! relay. Both runners open channels on it.
//!
//! # Boundaries
//!
//! The crate knows no backend connection, jobs or commands, and carries out no
//! operation in a way of its own: only through the device operations and resident
//! streams the runner supplies.

mod addresses;
mod channel;
mod ending;
mod fine_timers;
mod forward;
mod gathering;
mod local;
pub mod measure;
mod operation;
mod page_peer;
mod pair_channel;
mod pairs;
mod probes;
mod runner_peer;
mod sockets;

use std::collections::HashMap;
use std::sync::Arc;

use jush_runner_protocol::direct::{CONNECT_TIMEOUT, Introduced, MAX_PEERS, OfferRefusal, PeerAnswer, StunUrl};
use jush_runner_protocol::pairs::{PROBE, PairEnd, PairHeader, PairReason};
use futures_util::FutureExt as _;
use noq::Connection;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

pub use addresses::{Addresses, offered};
pub use forward::{Forwarded, connect_target, give_up_on};
pub use pair_channel::{ChannelGone, PairChannel, PipeIn, PipeOut};
pub use operation::{
    Answer, ByteStream, DrivesListing, FileRange, FileText, GitBody, GitRead, Listing, Operations, Scope,
    PreparedControl, StreamActivity, StreamRequest, WatchStream,
};
pub use pairs::{Dial, Opened, PairPeer, Pairs, Path, PathGuard};

use page_peer::PagePeer;
use probes::ProbeAnswers;
use runner_peer::RunnerPeer;
use sockets::OfferError;

/// The runner's hold on its peers. Dropping it ends the driver, and with it
/// every peer.
#[derive(Clone)]
pub struct Direct {
    commands: mpsc::UnboundedSender<Command>,
    peers: watch::Receiver<usize>,
}

/// A runner's answer to an offer, and the candidates it finds after, such as
/// the address a STUN server saw it at, until the peer ends.
pub struct Answered {
    pub answer: PeerAnswer,
    pub candidates: mpsc::UnboundedReceiver<String>,
    /// The peer with another runner, on which this one opens channels too; none
    /// for a page's.
    pub link: Option<PeerLink>,
}

/// A runner's offer to another runner: its end of the peer, the candidates it
/// finds after, and the peer, which connects once the other runner's answer
/// arrives ([`Direct::answered`]).
pub struct Dialing {
    pub end: PairEnd,
    pub candidates: mpsc::UnboundedReceiver<String>,
    pub link: PeerLink,
}

/// What the other side says after its offer.
pub(crate) enum Remote {
    /// A candidate it found after the offer or the answer.
    Candidate(String),
    /// Another runner's answer, to a peer this side offered, and the STUN
    /// servers the backend names with it.
    Answer(PairEnd, Vec<StunUrl>),
}

/// Where a peer with another runner is: connecting, connected, or ended, with
/// why a direct path failed when it failed
/// (`crates/runner-protocol/src/forward.rs`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerStatus {
    Connecting,
    Connected,
    /// Ended; why, unless the runner closed it.
    Ended(Option<PairReason>),
}

/// What a runner says to an offer it does not answer, or why it made no
/// offer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub code: OfferRefusal,
    pub message: String,
}

/// A peer with another runner, whichever offered it: this runner opens
/// channels on it, and hears where the peer is.
#[derive(Clone)]
pub struct PeerLink {
    status: watch::Receiver<PeerStatus>,
    connection: watch::Receiver<Option<Connection>>,
    /// The channels open on the peer now, whichever side opened them.
    channels: Arc<std::sync::atomic::AtomicUsize>,
    answers: ProbeAnswers,
    verdict: watch::Receiver<Option<bool>>,
}

/// The peer as the path a measurement probes ([`measure::ProbedPath`]), whose
/// answers come on the receiver [`PeerLink::probes`] gives with it.
pub struct DirectProbes {
    connection: watch::Receiver<Option<Connection>>,
}

impl measure::ProbedPath for DirectProbes {
    fn send(&self, id: u32) {
        // A peer that ended answers nothing, which counts as lost.
        if let Some(connection) = &*self.connection.borrow() {
            let _ = connection.send_datagram(runner_peer::probe(PROBE, id));
        }
    }
}

impl PeerLink {
    /// Whether the peer carries a channel, one either side opened.
    pub fn carries(&self) -> bool {
        self.channels.load(std::sync::atomic::Ordering::Relaxed) > 0
    }

    /// Where the peer is now, and from now on.
    pub fn status(&self) -> watch::Receiver<PeerStatus> {
        self.status.clone()
    }

    /// Waits until the peer connected, or answers why it ended first.
    pub async fn connected(&self) -> Result<(), Option<PairReason>> {
        let mut status = self.status.clone();
        let seen = status
            .wait_for(|status| *status != PeerStatus::Connecting)
            .await
            .map(|status| status.clone())
            .unwrap_or(PeerStatus::Ended(None));
        match seen {
            PeerStatus::Connected => Ok(()),
            PeerStatus::Connecting => unreachable!("the wait passed connecting"),
            PeerStatus::Ended(reason) => Err(reason),
        }
    }

    /// Waits until the peer ended, and answers why.
    pub async fn ended(&self) -> Option<PairReason> {
        let mut status = self.status.clone();
        let seen = status
            .wait_for(|status| matches!(status, PeerStatus::Ended(_)))
            .await
            .map(|status| status.clone());
        match seen {
            Ok(PeerStatus::Ended(reason)) => reason,
            // A peer whose loop is gone ended with it.
            _ => None,
        }
    }

    /// The connected peer for this side's measurement, and the ids its probes
    /// come back with, from now on.
    pub fn probes(&self) -> (DirectProbes, mpsc::UnboundedReceiver<u32>) {
        let (answers, answered) = mpsc::unbounded_channel();
        self.answers.measure(answers);
        let probes = DirectProbes {
            connection: self.connection.clone(),
        };
        (probes, answered)
    }

    /// The other runner's verdict on the peer once it sent one, whether the
    /// peer is slower than the relay; none when the peer ended first.
    pub async fn verdict(&self) -> Option<bool> {
        let mut verdict = self.verdict.clone();
        let mut status = self.status.clone();
        tokio::select! {
            said = verdict.wait_for(Option::is_some) => said.ok().and_then(|said| *said),
            _ = status.wait_for(|status| matches!(status, PeerStatus::Ended(_))) => None,
        }
    }

    /// Tells the other runner this side's verdict on the peer, and waits
    /// until it heard it, at most as long as a peer takes to connect.
    pub async fn tell(&self, slower: bool) {
        let Some(channel) = self.open(&PairHeader::Measured { slower }).await else {
            return;
        };
        let _ = tokio::time::timeout(CONNECT_TIMEOUT, channel.acknowledged()).await;
    }

    /// Opens a channel that carries what `header` says; none when the peer has
    /// no room for one, or ended.
    pub async fn open(&self, header: &PairHeader) -> Option<PairChannel> {
        let connection = self.connection.borrow().clone()?;
        // The other runner may still hold channels this one is done with, such
        // as a forward's whose target does not read. One past its room would
        // wait for them, where the relay carries at once.
        let (sending, receiving) = connection.open_bi().now_or_never()?.ok()?;
        let mut channel = PairChannel::new(sending, receiving, &self.channels);
        channel.begin(header).await.then_some(channel)
    }
}

enum Command {
    Offer {
        peer: String,
        introduced: Introduced,
        stun: Vec<StunUrl>,
        answer: oneshot::Sender<Result<Answered, Refused>>,
    },
    Dial {
        peer: String,
        device: String,
        dialing: oneshot::Sender<Result<Dialing, Refused>>,
    },
    Remote {
        peer: String,
        said: Remote,
    },
    Close {
        peer: String,
    },
    CloseAll,
}

/// Serves the peers on the thread it runs on, until [`Direct`] is dropped.
pub struct DirectDriver {
    commands: mpsc::UnboundedReceiver<Command>,
    peers: watch::Sender<usize>,
    operations: Arc<dyn Operations>,
    addresses: Addresses,
}

/// A runner's peers, which carry out their operations through
/// `operations`, with sockets on `addresses`.
pub fn direct(operations: Arc<dyn Operations>, addresses: Addresses) -> (Direct, DirectDriver) {
    let (commands, received) = mpsc::unbounded_channel();
    let (peers, counted) = watch::channel(0);
    let direct = Direct {
        commands,
        peers: counted,
    };
    let driver = DirectDriver {
        commands: received,
        peers,
        operations,
        addresses,
    };
    (direct, driver)
}

/// The refusal of a driver that ended.
fn gone() -> Refused {
    Refused {
        code: OfferRefusal::Busy,
        message: "the runner's peers have stopped".into(),
    }
}

impl Direct {
    /// Answers the offer of whom the backend introduced, a page or another
    /// runner, for peer `peer` with a new peer, which replaces the peer of
    /// that id and asks the STUN servers `stun` for its public addresses.
    pub async fn offer(
        &self,
        peer: String,
        introduced: Introduced,
        stun: Vec<StunUrl>,
    ) -> Result<Answered, Refused> {
        let (answer, answered) = oneshot::channel();
        let command = Command::Offer {
            peer,
            introduced,
            stun,
            answer,
        };
        self.commands.send(command).map_err(|_| gone())?;
        answered.await.map_err(|_| gone())?
    }

    /// Offers a new peer `peer` to the runner of `device`; the other runner's
    /// answer arrives through [`Direct::answered`].
    pub async fn dial(&self, peer: String, device: String) -> Result<Dialing, Refused> {
        let (dialing, dialed) = oneshot::channel();
        let command = Command::Dial { peer, device, dialing };
        self.commands.send(command).map_err(|_| gone())?;
        dialed.await.map_err(|_| gone())?
    }

    /// The other runner's answer to peer `peer`'s offer, which then asks the
    /// STUN servers `stun` for its public addresses.
    pub fn answered(&self, peer: &str, end: PairEnd, stun: Vec<StunUrl>) {
        // A driver that ended has no peer left to answer.
        let _ = self.commands.send(Command::Remote {
            peer: peer.into(),
            said: Remote::Answer(end, stun),
        });
    }

    /// A candidate the other side of peer `peer` found after its offer or
    /// answer; one for a peer the runner no longer has is passed over.
    pub fn candidate(&self, peer: &str, candidate: String) {
        // A driver that ended has no peer left to check it.
        let _ = self.commands.send(Command::Remote {
            peer: peer.into(),
            said: Remote::Candidate(candidate),
        });
    }

    /// Closes peer `peer`, whose page's signaling lane closed, or whose
    /// other runner's side ended.
    pub fn close(&self, peer: &str) {
        // A driver that ended has no peer left to close.
        let _ = self.commands.send(Command::Close { peer: peer.into() });
    }

    /// Closes every peer: the runner's connection to the backend ended, so
    /// it can no longer hear that the other side went away.
    pub fn close_all(&self) {
        // A driver that ended has no peer left to close.
        let _ = self.commands.send(Command::CloseAll);
    }

    /// How many peers the runner keeps, from now on.
    pub fn peers(&self) -> watch::Receiver<usize> {
        self.peers.clone()
    }
}

/// A served peer: its generation, since a new offer replaces it under the
/// same id, what closes it, and where the other side's answer and later
/// candidates go.
struct Served {
    generation: u64,
    cancel: CancellationToken,
    remote: mpsc::UnboundedSender<Remote>,
}

impl DirectDriver {
    /// Runs the driver on a thread of its own with a runtime of its own;
    /// the thread ends when [`Direct`] is dropped.
    pub fn spawn(self) -> std::io::Result<std::thread::JoinHandle<()>> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        std::thread::Builder::new()
            .name("direct-peers".into())
            .spawn(move || runtime.block_on(self.run()))
    }

    /// Serves offers and closes until [`Direct`] is dropped, then closes
    /// every peer and waits for them to end.
    pub async fn run(mut self) {
        let provider = Arc::new(str0m::crypto::from_feature_flags());
        let mut served: HashMap<String, Served> = HashMap::new();
        let mut tasks: JoinSet<(String, u64)> = JoinSet::new();
        let mut generation = 0;
        loop {
            tokio::select! {
                command = self.commands.recv() => match command {
                    Some(Command::Offer { peer, introduced, stun, answer }) => {
                        // A new offer replaces the peer of its id.
                        if let Some(replaced) = served.remove(&peer) {
                            replaced.cancel.cancel();
                        }
                        if served.len() >= MAX_PEERS {
                            // The side that asked may have gone.
                            let _ = answer.send(Err(Refused {
                                code: OfferRefusal::Busy,
                                message: format!("the runner keeps {MAX_PEERS} peers"),
                            }));
                            continue;
                        }
                        generation += 1;
                        let (addresses, operations) = (self.addresses.current(), self.operations.clone());
                        let answered = match introduced {
                            Introduced::Page { sdp, page, live } => {
                                PagePeer::answer(&sdp, addresses, provider.clone(), operations, page, live, stun).map(|(made, sdp)| Answered {
                                    answer: PeerAnswer::Page { sdp },
                                    candidates: serve_page(&mut served, &mut tasks, peer, made, generation),
                                    link: None,
                                })
                            }
                            Introduced::Runner { end, device, .. } => {
                                RunnerPeer::answer(end, addresses, &provider, operations, device, stun).map(|(made, end)| {
                                    let (candidates, link) = serve_runner(&mut served, &mut tasks, peer, made, generation);
                                    Answered {
                                        answer: PeerAnswer::Runner { end },
                                        candidates,
                                        link: Some(link),
                                    }
                                })
                            }
                        };
                        // A side that went before its answer has a peer that
                        // gives up.
                        let _ = answer.send(answered.map_err(refusal));
                    }
                    Some(Command::Dial { peer, device, dialing }) => {
                        if let Some(replaced) = served.remove(&peer) {
                            replaced.cancel.cancel();
                        }
                        if served.len() >= MAX_PEERS {
                            // The runner that asked may have gone.
                            let _ = dialing.send(Err(Refused {
                                code: OfferRefusal::Busy,
                                message: format!("the runner keeps {MAX_PEERS} peers"),
                            }));
                            continue;
                        }
                        generation += 1;
                        let made = RunnerPeer::offer(self.addresses.current(), &provider, self.operations.clone(), device);
                        let dialed = made.map(|(made, end)| {
                            let (candidates, link) = serve_runner(&mut served, &mut tasks, peer, made, generation);
                            Dialing { end, candidates, link }
                        });
                        // The runner that asked may have gone; its peer then
                        // gives up unanswered.
                        let _ = dialing.send(dialed.map_err(refusal));
                    }
                    Some(Command::Remote { peer, said }) => {
                        if let Some(served) = served.get(&peer) {
                            // A peer that ended takes nothing.
                            let _ = served.remote.send(said);
                        }
                    }
                    Some(Command::Close { peer }) => {
                        if let Some(closed) = served.remove(&peer) {
                            closed.cancel.cancel();
                        }
                    }
                    Some(Command::CloseAll) => {
                        for (_, closed) in served.drain() {
                            closed.cancel.cancel();
                        }
                    }
                    None => break,
                },
                Some(ended) = tasks.join_next() => {
                    if let Ok((peer, ended)) = ended
                        && served.get(&peer).is_some_and(|peer| peer.generation == ended)
                    {
                        served.remove(&peer);
                    }
                }
            }
            self.peers.send_replace(served.len());
        }
        for (_, closed) in served.drain() {
            closed.cancel.cancel();
        }
        while tasks.join_next().await.is_some() {}
        self.peers.send_replace(0);
    }

}

/// Keeps peer `peer` of `generation` among `served`: what closes it, and where
/// what the other side says goes.
fn keep(served: &mut HashMap<String, Served>, peer: &str, generation: u64) -> (CancellationToken, mpsc::UnboundedReceiver<Remote>) {
    let cancel = CancellationToken::new();
    let (remote, heard) = mpsc::unbounded_channel();
    served.insert(
        peer.to_owned(),
        Served {
            generation,
            cancel: cancel.clone(),
            remote,
        },
    );
    (cancel, heard)
}

/// Serves `made`, a page's, as peer `peer` of `generation`: the candidates it
/// finds after its answer.
fn serve_page(
    served: &mut HashMap<String, Served>,
    tasks: &mut JoinSet<(String, u64)>,
    peer: String,
    made: PagePeer,
    generation: u64,
) -> mpsc::UnboundedReceiver<String> {
    let (cancel, remote) = keep(served, &peer, generation);
    let (found, candidates) = mpsc::unbounded_channel();
    tasks.spawn(async move {
        made.serve(cancel, page_peer::Signals { remote, found }).await;
        (peer, generation)
    });
    candidates
}

/// Serves `made`, another runner's, as peer `peer` of `generation`: the
/// candidates it finds after its offer or answer, and the runner's hold on it.
fn serve_runner(
    served: &mut HashMap<String, Served>,
    tasks: &mut JoinSet<(String, u64)>,
    peer: String,
    made: RunnerPeer,
    generation: u64,
) -> (mpsc::UnboundedReceiver<String>, PeerLink) {
    let (cancel, remote) = keep(served, &peer, generation);
    let (found, candidates) = mpsc::unbounded_channel();
    let (status, watching) = watch::channel(PeerStatus::Connecting);
    let (connection, connected) = watch::channel(None);
    let (verdict, verdicts) = watch::channel(None);
    let channels = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let answers = ProbeAnswers::default();
    let signals = runner_peer::Signals {
        remote,
        found,
        status,
        connection,
        channels: channels.clone(),
        answers: answers.clone(),
        verdict,
    };
    tasks.spawn(async move {
        made.serve(cancel, signals).await;
        (peer, generation)
    });
    let link = PeerLink {
        status: watching,
        connection: connected,
        channels,
        answers,
        verdict: verdicts,
    };
    (candidates, link)
}

/// What the other side hears when no peer was made.
fn refusal(error: OfferError) -> Refused {
    let code = match error {
        OfferError::Invalid(_) => OfferRefusal::InvalidOffer,
        OfferError::Sockets(_) => OfferRefusal::Busy,
    };
    Refused {
        code,
        message: error.to_string(),
    }
}
