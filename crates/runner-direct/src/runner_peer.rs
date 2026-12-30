//! A peer with another runner (`crates/runner-direct/src/pairs.rs`): ICE finds
//! the path, and QUIC carries the pair's channels on it.
//!
//! ```text
//! offers:   sockets, key, PairEnd -->  backend  --> PairEnd :answers
//!           ICE checks <=================================> ICE checks
//!           nominates a route ------ QUIC handshake -----> accepts
//!           connected: channels and probes, both ways
//! ```
//!
//! - ICE is str0m's agent alone, without the DTLS and SCTP a page's peer needs
//!   (`crate::page_peer`). Its checks go on as long as the peer lives, so they
//!   notice a path that went and keep a NAT's mapping.
//! - QUIC runs on the same sockets ([`wire`]), and each side takes only the key
//!   the backend told it ([`keys`]).
//! - The peer is connected once QUIC's handshake is done, and carries anything
//!   from then on.
//!
//! # Why QUIC between runners
//!
//! SCTP's window halves at each loss and grows by one packet a round trip, so
//! over 270 ms with 0.7 % loss it carries about 0.1 MB/s. BBR sends at the rate
//! that arrives instead, and carries what the path does; QUIC's usual CUBIC
//! fails there as SCTP does. A browser has no such transport to offer a page.
//!
//! # Datagrams of 1,200 bytes
//!
//! QUIC would search for the largest datagram the path takes. A proxy or a
//! tunnel on the way can end the whole flow at one that is too large, rather
//! than drop it, so the peer keeps to the size every path that carries QUIC or
//! WebRTC takes.

mod keys;
mod wire;

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use futures_util::future::BoxFuture;
use jush_runner_protocol::direct::{CONNECT_TIMEOUT, MAX_CHANNELS, StunUrl};
use jush_runner_protocol::pairs::{PROBE, PROBE_ANSWER, PairEnd, PairHeader};
use noq::congestion::Bbr3Config;
use noq::{Connection, ConnectionError, Endpoint, EndpointConfig, PathId, TokioRuntime, TransportConfig, VarInt};
use str0m::crypto::CryptoProvider;
use str0m::ice::{IceAgent, IceAgentEvent, IceCreds, StunMessage, StunPacket};
use str0m::net::Protocol;
use str0m::{Candidate, IceConnectionState};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;

use crate::ending::{Course, End, Path, failed};
use crate::fine_timers::FineTimers;
use crate::gathering::{self, Asking, Gathering};
use crate::operation::Operations;
use crate::pair_channel::PairChannel;
use crate::sockets::{self, OfferError, is_public};
use crate::{PeerStatus, Remote};

/// The most of one channel's bytes on their way or not yet read. It bounds
/// what a pipe's source keeps to send again, and carries 30 MB/s over 270 ms.
/// The channels together have no window, so one whose reader stopped holds up
/// no other.
const CHANNEL_WINDOW: u32 = 8 * 1024 * 1024;
/// The most bytes a peer's channels have on their way together.
const PEER_WINDOW: u64 = 16 * 1024 * 1024;
/// A quiet connection says something this often, well within the 30 s after
/// which QUIC gives up on one.
const KEEP_ALIVE: Duration = Duration::from_secs(10);
/// How long a closing peer has to tell the other side.
const CLOSING: Duration = Duration::from_millis(500);

/// Where the answers to this side's probes go, while a measurement listens.
pub(crate) type ProbeAnswers = Arc<Mutex<Option<mpsc::UnboundedSender<u32>>>>;

/// What a served peer hears from the other side and tells the runner.
pub(crate) struct Signals {
    /// The other side's answer and candidates.
    pub(crate) remote: mpsc::UnboundedReceiver<Remote>,
    /// The candidates this side finds after its offer or answer.
    pub(crate) found: mpsc::UnboundedSender<String>,
    pub(crate) status: watch::Sender<PeerStatus>,
    /// The connection, once it is made.
    pub(crate) connection: watch::Sender<Option<Connection>>,
    /// How many channels the peer has open, for the runner's pairs.
    pub(crate) channels: Arc<AtomicUsize>,
    pub(crate) answers: ProbeAnswers,
    /// The verdict of the other runner's measurement, once it sent one.
    pub(crate) verdict: watch::Sender<Option<bool>>,
}

/// A peer with another runner, before it serves.
pub(crate) struct RunnerPeer {
    ice: IceAgent,
    wire: wire::Wire,
    endpoint: Endpoint,
    key: keys::Key,
    /// The end of the runner that offered; none when this one did.
    offered: Option<PairEnd>,
    operations: Arc<dyn Operations>,
    /// The other runner's device.
    device: String,
    /// The STUN servers the backend named with the other runner's offer; an
    /// offering runner hears them with its answer.
    stun: Vec<StunUrl>,
}

/// What QUIC does alike on both sides.
fn transport() -> Arc<TransportConfig> {
    let mut transport = TransportConfig::default();
    transport
        .congestion_controller_factory(Arc::new(Bbr3Config::default()))
        .mtu_discovery_config(None)
        .stream_receive_window(VarInt::from_u32(CHANNEL_WINDOW))
        .receive_window(VarInt::MAX)
        .send_window(PEER_WINDOW)
        // A verdict goes beside the channels the pairs count.
        .max_concurrent_bidi_streams(VarInt::from_u32(MAX_CHANNELS as u32 + 1))
        .max_concurrent_uni_streams(VarInt::from_u32(0))
        .keep_alive_interval(Some(KEEP_ALIVE));
    Arc::new(transport)
}

impl RunnerPeer {
    /// Offers a new peer to the runner of `device`, with sockets on
    /// `addresses`: the peer, which connects once the other's answer arrives as
    /// [`Remote::Answer`], and this runner's end of it.
    pub(crate) fn offer(
        addresses: Vec<Ipv4Addr>,
        provider: &CryptoProvider,
        operations: Arc<dyn Operations>,
        device: String,
    ) -> Result<(Self, PairEnd), OfferError> {
        Self::make(addresses, provider, None, operations, device, Vec::new())
    }

    /// Answers the runner of `device`, whose end of a new peer is `offered`:
    /// the peer, and this runner's end of it.
    pub(crate) fn answer(
        offered: PairEnd,
        addresses: Vec<Ipv4Addr>,
        provider: &CryptoProvider,
        operations: Arc<dyn Operations>,
        device: String,
        stun: Vec<StunUrl>,
    ) -> Result<(Self, PairEnd), OfferError> {
        Self::make(addresses, provider, Some(offered), operations, device, stun)
    }

    fn make(
        addresses: Vec<Ipv4Addr>,
        provider: &CryptoProvider,
        offered: Option<PairEnd>,
        operations: Arc<dyn Operations>,
        device: String,
        stun: Vec<StunUrl>,
    ) -> Result<(Self, PairEnd), OfferError> {
        let key = keys::Key::new();
        let credentials = IceCreds::new();
        let mut ice = IceAgent::with_hmac(credentials.clone(), provider.sha1_hmac_provider);
        ice.set_controlling(offered.is_none());
        let mut candidates = Vec::new();
        let mut bound = Vec::new();
        for (socket, candidate) in sockets::bind(addresses)? {
            candidates.push(candidate.to_sdp_string());
            ice.add_local_candidate(candidate);
            bound.push(socket);
        }
        let (wire, shared) = wire::share(bound).map_err(OfferError::Sockets)?;
        let mut config = EndpointConfig::default();
        // The bit tells QUIC from ICE's STUN on the sockets they share.
        config.grease_quic_bit(false);
        let accepts = offered.as_ref().map(|other| {
            let mut accepts = noq::ServerConfig::with_crypto(Arc::new(key.server(&other.key)));
            accepts.transport_config(transport());
            accepts
        });
        let endpoint = Endpoint::new_with_abstract_socket(config, accepts, Box::new(shared), Arc::new(TokioRuntime))
            .map_err(OfferError::Sockets)?;
        let end = PairEnd {
            ice_ufrag: credentials.ufrag,
            ice_password: credentials.pass,
            key: key.digest().to_owned(),
            candidates,
        };
        let peer = Self {
            ice,
            wire,
            endpoint,
            key,
            offered,
            operations,
            device,
            stun,
        };
        Ok((peer, end))
    }

    /// Serves the peer until it gives up, fails or `cancel` closes it.
    pub(crate) async fn serve(self, cancel: CancellationToken, signals: Signals) {
        let Self {
            mut ice,
            mut wire,
            endpoint,
            key,
            offered,
            operations,
            device,
            stun,
        } = self;
        let Signals {
            mut remote,
            found,
            status,
            connection: published,
            channels,
            answers,
            verdict,
        } = signals;
        let offers = offered.is_none();
        let mut course = Course::new(if offers { "offerer" } else { "runner" }, !stun.is_empty(), false);
        let give_up = course.began + CONNECT_TIMEOUT;
        // The STUN servers' addresses, resolved beside the peer's start; the
        // requests go once they are known.
        let mut resolving = (!offers).then(|| resolve(stun));
        let mut gathering = Gathering::default();
        let mut remote_open = true;
        // The other runner's candidates from before its answer, which ICE
        // cannot check without its credentials.
        let mut early = Vec::new();
        let mut other_key: Option<String> = None;
        // The handshake: the answering side waits for it, the offering one
        // begins it once ICE nominated a route.
        let mut connecting: Option<BoxFuture<'static, Result<Connection, ConnectionError>>> = None;
        if let Some(other) = offered {
            meet(&mut ice, &mut course, other);
            connecting = Some(Box::pin(accept(endpoint.clone())));
        }
        let mut connection: Option<Connection> = None;
        let mut carrying = JoinSet::new();
        let mut _timers = None;
        ice.handle_timeout(std::time::Instant::now());
        let end = 'serving: loop {
            while let Some(transmit) = ice.poll_transmit() {
                if let Err(error) = wire.send(transmit.source, transmit.destination, &transmit.contents).await {
                    // A pair that cannot route, such as loopback to a network
                    // address, is one ICE does not pick.
                    tracing::trace!(event = "direct_datagram.send_failed", destination = %transmit.destination, %error, "a direct peer's datagram did not go");
                }
            }
            while let Some(event) = ice.poll_event() {
                match event {
                    IceAgentEvent::NominatedSend { source, destination, .. } => {
                        wire.take(source, destination);
                        if let Some(other) = &other_key
                            && connecting.is_none()
                            && connection.is_none()
                        {
                            let mut config = noq::ClientConfig::new(Arc::new(key.client(other)));
                            config.transport_config(transport());
                            match endpoint.connect_with(config, wire::OTHER, "pair") {
                                Ok(made) => connecting = Some(Box::pin(async move { made.await })),
                                Err(error) => break 'serving failed("connection_failed", Some(error.to_string())),
                            }
                        }
                    }
                    IceAgentEvent::IceConnectionStateChange(IceConnectionState::Disconnected) if connection.is_some() => {
                        break 'serving failed("path_lost", None);
                    }
                    _ => {}
                }
            }
            let checks = ice.poll_timeout();
            let resend = gathering.next();
            tokio::select! {
                biased;
                () = cancel.cancelled() => break End::Closed,
                () = tokio::time::sleep_until(give_up), if connection.is_none() => break End::TimedOut,
                heard = wire.stun.recv() => {
                    let Some(heard) = heard else {
                        break failed("sockets_closed", None);
                    };
                    if let Some(mapped) = gathering.answer(heard.destination, &heard.contents) {
                        course.found_public |= gathering::offer_public(mapped, heard.destination, &found, |candidate| {
                            ice.add_local_candidate(candidate).map(Candidate::to_sdp_string)
                        });
                    } else if let Ok(message) = StunMessage::parse(&heard.contents)
                        && ice.accepts_message(&message)
                    {
                        let packet = StunPacket {
                            proto: Protocol::Udp,
                            source: heard.source,
                            destination: heard.destination,
                            message,
                        };
                        ice.handle_packet(std::time::Instant::now(), packet);
                    }
                }
                made = async { connecting.as_mut().expect("the handshake is under way").await }, if connecting.is_some() => {
                    connecting = None;
                    match made {
                        Ok(made) => {
                            course.connected();
                            // The peer is one connection: no other is taken.
                            endpoint.set_server_config(None);
                            _timers = Some(FineTimers::hold());
                            let shared = Carrying {
                                connection: made.clone(),
                                operations: operations.clone(),
                                device: device.clone(),
                                channels: channels.clone(),
                                verdict: verdict.clone(),
                            };
                            carrying.spawn(shared.accept());
                            carrying.spawn(probes(made.clone(), answers.clone()));
                            published.send_replace(Some(made.clone()));
                            status.send_replace(PeerStatus::Connected);
                            connection = Some(made);
                        }
                        Err(error) => break failed("connection_failed", Some(error.to_string())),
                    }
                }
                error = async { connection.as_ref().expect("the peer is connected").closed().await }, if connection.is_some() => {
                    break match error {
                        ConnectionError::ApplicationClosed(_) => failed("connection_closed", None),
                        error => failed("connection_lost", Some(error.to_string())),
                    };
                }
                servers = async { resolving.as_mut().expect("the servers are being resolved").await }, if resolving.is_some() => {
                    resolving = None;
                    // A resolver that ended without an answer found nothing.
                    let asking = gathering.start(&servers.unwrap_or_default(), wire.locals());
                    ask(&mut wire, asking).await;
                }
                () = async { tokio::time::sleep_until(resend.unwrap_or_else(Instant::now)).await }, if resend.is_some() => {
                    let asking = gathering.resend();
                    ask(&mut wire, asking).await;
                }
                said = remote.recv(), if remote_open => match said {
                    Some(Remote::Candidate(candidate)) => {
                        if offers && other_key.is_none() {
                            early.push(candidate);
                        } else {
                            check(&mut ice, &mut course, &candidate);
                        }
                    }
                    Some(Remote::Answer(mut other, stun)) => {
                        if !offers || other_key.is_some() {
                            tracing::debug!(event = "direct_answer.skipped", reason = "no_offer", "an answer to a peer that offered nothing is passed over");
                            continue;
                        }
                        course.crossing = !stun.is_empty();
                        resolving = Some(resolve(stun));
                        other_key = Some(other.key.clone());
                        other.candidates.append(&mut early);
                        meet(&mut ice, &mut course, other);
                        ice.handle_timeout(std::time::Instant::now());
                    }
                    None => remote_open = false,
                },
                () = async { tokio::time::sleep_until(checks.unwrap_or_else(std::time::Instant::now).into()).await }, if checks.is_some() => {
                    ice.handle_timeout(std::time::Instant::now());
                }
            }
        };
        let path = connection.as_ref().and_then(|connection| connection.path_stats(PathId::ZERO));
        let reason = course.ended(
            end,
            path.map(|path| Path {
                sent: path.udp_tx.datagrams,
                lost: path.lost_packets,
                rtt_ms: path.rtt.as_millis() as u64,
            }),
        );
        published.send_replace(None);
        status.send_replace(PeerStatus::Ended(reason));
        // The channels' work ends with them.
        drop(carrying);
        // The other side hears the close at once, rather than when its checks
        // of a peer gone quiet give up.
        endpoint.close(VarInt::from_u32(0), b"");
        // What could not be sent no longer matters.
        let _ = tokio::time::timeout(CLOSING, endpoint.wait_idle()).await;
    }
}

/// The addresses of the STUN servers `stun`, beside the peer's loop.
fn resolve(stun: Vec<StunUrl>) -> AbortOnDropHandle<Vec<SocketAddr>> {
    AbortOnDropHandle::new(tokio::spawn(gathering::resolve(stun)))
}

/// Gives ICE the other runner's `end`: its checks begin.
fn meet(ice: &mut IceAgent, course: &mut Course, end: PairEnd) {
    ice.set_remote_credentials(IceCreds {
        ufrag: end.ice_ufrag,
        pass: end.ice_password,
    });
    for candidate in &end.candidates {
        check(ice, course, candidate);
    }
}

/// Has ICE check a `candidate` of the other runner's.
fn check(ice: &mut IceAgent, course: &mut Course, candidate: &str) {
    course.remote_public |= is_public(candidate);
    match Candidate::from_sdp_string(candidate) {
        Ok(candidate) => {
            ice.add_remote_candidate(candidate);
            course.tried += 1;
        }
        // A candidate ICE cannot use is passed over.
        Err(error) => tracing::debug!(event = "direct_candidate.skipped", %error, "a candidate is passed over"),
    }
}

/// Sends the STUN servers' requests.
async fn ask(wire: &mut wire::Wire, asking: Vec<Asking>) {
    for asking in asking {
        if let Err(error) = wire.send(asking.base, asking.server, &asking.bytes).await {
            asking.unsent(&error);
        }
    }
}

/// The other runner's connection, the first that proves its key. Anyone can
/// send a datagram to the sockets, so a handshake that fails is passed over.
async fn accept(endpoint: Endpoint) -> Result<Connection, ConnectionError> {
    loop {
        let Some(incoming) = endpoint.accept().await else {
            return Err(ConnectionError::LocallyClosed);
        };
        match incoming.await {
            Ok(connection) => return Ok(connection),
            Err(error) => tracing::debug!(event = "direct_handshake.failed", %error, "a handshake with a direct peer failed"),
        }
    }
}

/// Answers the other runner's probes, and hands on the answers to this one's,
/// until the connection ends.
async fn probes(connection: Connection, answers: ProbeAnswers) {
    while let Ok(datagram) = connection.read_datagram().await {
        let Some((kind, id)) = datagram.split_first() else {
            continue;
        };
        let Ok(id) = <[u8; 4]>::try_from(id) else {
            continue;
        };
        match *kind {
            PROBE => {
                // One that cannot go now is lost, as an unanswered one is.
                let _ = connection.send_datagram(probe(PROBE_ANSWER, u32::from_be_bytes(id)));
            }
            PROBE_ANSWER => {
                if let Some(answers) = &*answers.lock().expect("the answers are whole") {
                    // A measurement that ended meanwhile takes no more.
                    let _ = answers.send(u32::from_be_bytes(id));
                }
            }
            _ => {}
        }
    }
}

/// The datagram of a probe, or of its answer.
pub(crate) fn probe(kind: u8, id: u32) -> Bytes {
    let mut bytes = Vec::with_capacity(5);
    bytes.push(kind);
    bytes.extend_from_slice(&id.to_be_bytes());
    bytes.into()
}

/// What the channels the other runner opens need.
#[derive(Clone)]
struct Carrying {
    connection: Connection,
    operations: Arc<dyn Operations>,
    device: String,
    channels: Arc<AtomicUsize>,
    verdict: watch::Sender<Option<bool>>,
}

impl Carrying {
    /// Carries out each channel the other runner opens, until the connection
    /// ends, and with it their work.
    async fn accept(self) {
        let mut open = JoinSet::new();
        loop {
            tokio::select! {
                opened = self.connection.accept_bi() => {
                    let Ok((sending, receiving)) = opened else {
                        return;
                    };
                    let channel = PairChannel::new(sending, receiving, &self.channels);
                    open.spawn(self.clone().carry(channel));
                }
                Some(_) = open.join_next() => {}
            }
        }
    }

    async fn carry(self, mut channel: PairChannel) {
        // A channel with no pair's header carries nothing between runners, and
        // is reset as it is dropped.
        let Some(header) = channel.header().await else {
            return;
        };
        match header {
            PairHeader::Forward { forward } => {
                crate::forward::serve(self.operations, self.device, forward, channel).await;
            }
            PairHeader::Pipe { pipe, at } => self.operations.pipe(self.device, pipe, at, channel.sink()),
            PairHeader::Measured { slower } => {
                self.verdict.send_replace(Some(slower));
                channel.heard();
            }
        }
    }
}
