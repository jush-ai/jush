//! A page's peer (`crates/runner-direct/src/lib.rs`): a WebRTC connection the
//! page offered and the backend introduced.
//!
//! The peer:
//!
//! - owns its UDP sockets, its str0m connection and its channels;
//! - learns the addresses the internet sees its sockets at and offers them to
//!   the page, and checks the candidates the page trickles;
//! - gives up when it has not connected within [`CONNECT_TIMEOUT`], and ends
//!   when its connection fails or the runner closes it.
//!
//! Its end closes its sockets and ends its channels' work.

use std::collections::{HashMap, HashSet};
use std::future::poll_fn;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::task::Poll;

use jush_runner_protocol::direct::{
    CONNECT_TIMEOUT, ChannelError, ChannelErrorCode, ChannelHeader, Introduction, MAX_CHANNELS,
    PROBE_LABEL, QUEUE_BYTES, StunUrl, VIDEO_QUEUE_BYTES, VideoOpened,
};
use garde::Validate;
use str0m::change::SdpOffer;
use str0m::channel::{ChannelData, ChannelId};
use str0m::crypto::CryptoProvider;
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output as RtcOutput, Rtc, RtcConfig};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;

use crate::Remote;
use crate::channel::{Channel, Kind, Phase};
use crate::ending::{Course, End, failed};
use crate::gathering::{self, Asking, Gathering};
use crate::operation::{self, OUTPUT_MESSAGES, Operations, Output, VideoEnds, refusal};
use crate::sockets::{self, OfferError, is_public};

/// The most bytes str0m queues on all of a peer's channels together: room
/// for a full queue on several channels at once. Each channel keeps its own
/// at [`QUEUE_BYTES`], since larger queues measured slower.
const SCTP_BUFFER: usize = 4 * QUEUE_BYTES;
/// What a live views' peer queues on all its channels together: room for a
/// few views' `video` channels.
const LIVE_SCTP_BUFFER: usize = 4 * VIDEO_QUEUE_BYTES;
/// The least a live views' peer's SCTP congestion window ever is: far
/// beyond what any path carries in a round trip, so the window never limits
/// what the views' own rate control sends (`crates/runner-direct/src/lib.rs`).
const LIVE_CONGESTION_WINDOW: u32 = 64 * 1024 * 1024;
/// A live views' peer resends a lost chunk after this long at the least, at
/// first and at the most, where SCTP's defaults wait a second at the least.
const LIVE_RTO: (std::time::Duration, std::time::Duration, std::time::Duration) = (
    std::time::Duration::from_millis(50),
    std::time::Duration::from_millis(250),
    std::time::Duration::from_secs(2),
);
/// The most bytes of one datagram; a data channel's are well under it.
const DATAGRAM_BYTES: usize = 2048;
/// Datagrams received that wait for the peer's loop: a peer at full speed must
/// not hold them in memory without end.
const DATAGRAMS: usize = 1024;
/// The time str0m reads, which is tokio's clock, so a paused clock pauses
/// a peer too.
fn now() -> std::time::Instant {
    Instant::now().into_std()
}

/// A page's peer made, before it serves.
pub(crate) struct PagePeer {
    rtc: Rtc,
    sockets: Vec<Arc<UdpSocket>>,
    /// Carries out the page's operations, for the user the backend introduced.
    operations: Arc<dyn Operations>,
    introduction: Arc<Introduction>,
    /// The page's peer for live views, which carries only their `stream` and
    /// `video` channels, without SCTP's congestion window.
    live: bool,
    stun: Vec<StunUrl>,
    /// The page offered an address the internet sees it at.
    remote_public: bool,
}

/// What a served peer hears from the page and tells it.
pub(crate) struct Signals {
    /// The page's candidates.
    pub(crate) remote: mpsc::UnboundedReceiver<Remote>,
    /// The candidates this side finds after its answer.
    pub(crate) found: mpsc::UnboundedSender<String>,
}

/// A connection with one socket on each of `addresses`, on a port the
/// system picks, offered as its candidates.
fn bind(
    addresses: Vec<Ipv4Addr>,
    provider: Arc<CryptoProvider>,
    live: bool,
) -> Result<(Rtc, Vec<Arc<UdpSocket>>), OfferError> {
    let config = RtcConfig::new().set_crypto_provider(provider);
    let config = if live {
        let (least, initial, most) = LIVE_RTO;
        config
            .set_sctp_max_buffered_amount(LIVE_SCTP_BUFFER)
            .set_sctp_congestion_window_floor(LIVE_CONGESTION_WINDOW)
            .set_sctp_rto(least, initial, most)
    } else {
        config.set_sctp_max_buffered_amount(SCTP_BUFFER)
    };
    let mut rtc = config.build(now());
    let mut bound = Vec::new();
    for (socket, candidate) in sockets::bind(addresses)? {
        rtc.add_local_candidate(candidate);
        bound.push(Arc::new(UdpSocket::from_std(socket).map_err(OfferError::Sockets)?));
    }
    Ok((rtc, bound))
}

impl PagePeer {
    /// Answers `offer` with a new peer whose channels carry the operations of
    /// the page that `introduction` introduces; once it serves, it asks the
    /// STUN servers `stun` for more candidates.
    pub(crate) fn answer(
        offer: &str,
        addresses: Vec<Ipv4Addr>,
        provider: Arc<CryptoProvider>,
        operations: Arc<dyn Operations>,
        introduction: Introduction,
        live: bool,
        stun: Vec<StunUrl>,
    ) -> Result<(Self, String), OfferError> {
        let parsed =
            SdpOffer::from_sdp_string(offer).map_err(|error| OfferError::Invalid(error.to_string()))?;
        let (mut rtc, sockets) = bind(addresses, provider, live)?;
        let answer = rtc
            .sdp_api()
            .accept_offer(parsed)
            .map_err(|error| OfferError::Invalid(error.to_string()))?;
        let peer = Self {
            rtc,
            sockets,
            operations,
            introduction: Arc::new(introduction),
            live,
            stun,
            remote_public: offer.lines().any(is_public),
        };
        Ok((peer, answer.to_sdp_string()))
    }

    /// Serves the peer until it gives up, fails or `cancel` closes it.
    pub(crate) async fn serve(self, cancel: CancellationToken, signals: Signals) {
        let Self {
            mut rtc,
            sockets,
            operations,
            introduction,
            live,
            stun,
            remote_public,
        } = self;
        let Signals { mut remote, found } = signals;
        let mut course = Course::new("page", !stun.is_empty(), remote_public);
        let mut remote_open = true;
        // The servers' addresses, resolved beside the peer's start; the
        // requests go once they are known.
        let (resolved, mut resolving) = tokio::sync::oneshot::channel();
        let _resolver = AbortOnDropHandle::new(tokio::spawn(async move {
            // A peer that ended no longer waits for the addresses.
            let _ = resolved.send(gathering::resolve(stun).await);
        }));
        let mut gathering = Gathering::default();
        let mut servers_known = false;
        let bases: Vec<SocketAddr> = sockets.iter().filter_map(|socket| socket.local_addr().ok()).collect();
        let (datagrams, mut received) = mpsc::channel(DATAGRAMS);
        let _readers: Vec<AbortOnDropHandle<()>> = sockets
            .iter()
            .map(|socket| AbortOnDropHandle::new(tokio::spawn(read(socket.clone(), datagrams.clone()))))
            .collect();
        drop(datagrams);
        let mut served = Served {
            channels: HashMap::new(),
            probes: HashSet::new(),
            local: crate::local::Local::default(),
            tasks: JoinSet::new(),
            operations,
            introduction,
            live,
            connected: false,
            videos: HashMap::new(),
            next_video: 0,
        };
        let mut told = false;
        let give_up = course.began + CONNECT_TIMEOUT;
        let end = loop {
            let timeout = match served.drain(&mut rtc, &sockets).await {
                Ok(Some(timeout)) => timeout,
                Ok(None) => break failed("connection_closed", None),
                Err(error) => break failed("connection_failed", Some(error.to_string())),
            };
            if served.connected && !told {
                told = true;
                course.connected();
            }
            if served.pump(&mut rtc) {
                // What was written goes out now, not at str0m's next timer.
                if let Err(error) = rtc.handle_input(Input::Timeout(now())) {
                    break failed("connection_failed", Some(error.to_string()));
                }
                continue;
            }
            let resend = gathering.next();
            let woke = tokio::select! {
                biased;
                () = cancel.cancelled() => break End::Closed,
                () = tokio::time::sleep_until(give_up), if !served.connected => {
                    break End::TimedOut;
                }
                datagram = received.recv() => match datagram {
                    Some(datagram) => Wake::Datagram(datagram),
                    None => break failed("sockets_closed", None),
                },
                servers = &mut resolving, if !servers_known => {
                    servers_known = true;
                    // A resolver that ended without an answer found nothing.
                    let asking = gathering.start(&servers.unwrap_or_default(), &bases);
                    ask(&sockets, asking).await;
                    continue;
                }
                () = async { tokio::time::sleep_until(resend.unwrap_or_else(Instant::now)).await }, if resend.is_some() => {
                    let asking = gathering.resend();
                    ask(&sockets, asking).await;
                    continue;
                }
                said = remote.recv(), if remote_open => match said {
                    Some(Remote::Candidate(candidate)) => Wake::Candidate(candidate),
                    Some(Remote::Answer(..)) => {
                        tracing::debug!(event = "direct_answer.skipped", reason = "no_offer", "an answer to a peer that offered nothing is passed over");
                        continue;
                    }
                    None => {
                        remote_open = false;
                        continue;
                    }
                },
                () = tokio::time::sleep_until(Instant::from_std(timeout)) => Wake::Timeout,
                () = served.output_ready() => Wake::Output,
            };
            let input = match &woke {
                Wake::Candidate(candidate) => {
                    course.remote_public |= is_public(candidate);
                    match Candidate::from_sdp_string(candidate) {
                        Ok(candidate) => {
                            rtc.add_remote_candidate(candidate);
                            course.tried += 1;
                        }
                        // A candidate ICE cannot use, such as a browser's
                        // name for its address, is passed over.
                        Err(error) => tracing::debug!(event = "direct_candidate.skipped", %error, "a candidate is passed over"),
                    }
                    Input::Timeout(now())
                }
                Wake::Datagram(datagram) => {
                    if let Some(mapped) = gathering.answer(datagram.destination, &datagram.contents) {
                        course.found_public |= gathering::offer_public(mapped, datagram.destination, &found, |candidate| {
                            rtc.add_local_candidate(candidate).map(Candidate::to_sdp_string)
                        });
                        Input::Timeout(now())
                    } else {
                        let Ok(contents) = datagram.contents.as_slice().try_into() else {
                            // Not a datagram of the connection's.
                            continue;
                        };
                        Input::Receive(
                            now(),
                            Receive {
                                proto: Protocol::Udp,
                                source: datagram.source,
                                destination: datagram.destination,
                                contents,
                            },
                        )
                    }
                }
                Wake::Timeout => Input::Timeout(now()),
                Wake::Output => continue,
            };
            if let Err(error) = rtc.handle_input(input) {
                break failed("connection_failed", Some(error.to_string()));
            }
        };
        course.ended(end, None);
        // The other side hears the close at once, rather than when its
        // checks of a peer gone quiet give up.
        if rtc.is_alive() && rtc.close().is_ok() {
            // What could not be sent no longer matters.
            let _ = served.drain(&mut rtc, &sockets).await;
        }
        rtc.disconnect();
        // The channels' work ends with them: their tasks abort, and each
        // channel's drop ends what it holds.
        drop(served);
    }
}

/// What woke a peer's loop.
enum Wake {
    Datagram(Datagram),
    /// A candidate the page found after its offer.
    Candidate(String),
    Timeout,
    Output,
}

/// Sends the STUN servers' requests.
async fn ask(sockets: &[Arc<UdpSocket>], asking: Vec<Asking>) {
    for asking in asking {
        let socket = sockets.iter().find(|socket| socket.local_addr().ok() == Some(asking.base));
        if let Some(socket) = socket
            && let Err(error) = socket.send_to(&asking.bytes, asking.server).await
        {
            asking.unsent(&error);
        }
    }
}

struct Datagram {
    source: SocketAddr,
    destination: SocketAddr,
    contents: Vec<u8>,
}

/// Hands the peer each datagram its socket receives, until the peer ends.
async fn read(socket: Arc<UdpSocket>, datagrams: mpsc::Sender<Datagram>) {
    let Ok(destination) = socket.local_addr() else {
        return;
    };
    let mut buffer = vec![0; DATAGRAM_BYTES];
    loop {
        let (length, source) = match socket.recv_from(&mut buffer).await {
            Ok(received) => received,
            // An ICMP error a send provoked, as some systems report on the
            // next receive: the socket goes on.
            Err(error) => {
                tracing::debug!(event = "direct_socket.receive_failed", %error, "a direct peer's socket could not receive");
                continue;
            }
        };
        let datagram = Datagram {
            source,
            destination,
            contents: buffer[..length].to_vec(),
        };
        if datagrams.send(datagram).await.is_err() {
            return;
        }
    }
}

/// A peer's channels and the work they carry.
struct Served {
    channels: HashMap<ChannelId, Channel>,
    /// The probe channels, which echo what they carry.
    probes: HashSet<ChannelId>,
    local: crate::local::Local,
    /// Each channel's work, which aborts with the peer.
    tasks: JoinSet<()>,
    operations: Arc<dyn Operations>,
    introduction: Arc<Introduction>,
    live: bool,
    connected: bool,
    /// The `video` channels no stream claimed yet, by their number, with
    /// their channel.
    videos: HashMap<u32, (ChannelId, VideoEnds)>,
    /// The last `video` channel's number.
    next_video: u32,
}

impl Served {
    /// Sends what str0m has to send and takes its events; the time it next
    /// wants to be woken at, or none once the connection is closed.
    async fn drain(
        &mut self,
        rtc: &mut Rtc,
        sockets: &[Arc<UdpSocket>],
    ) -> Result<Option<std::time::Instant>, str0m::RtcError> {
        loop {
            if !rtc.is_alive() {
                return Ok(None);
            }
            let output = rtc.poll_output()?;
            self.local.follow(rtc);
            match output {
                RtcOutput::Timeout(timeout) => return Ok(Some(timeout)),
                RtcOutput::Transmit(transmit) => {
                    let socket = sockets
                        .iter()
                        .find(|socket| socket.local_addr().ok() == Some(transmit.source));
                    if let Some(socket) = socket
                        && let Err(error) = socket.send_to(&transmit.contents, transmit.destination).await
                    {
                        // A pair that cannot route, such as loopback to a
                        // network address, is one ICE does not pick.
                        tracing::trace!(event = "direct_datagram.send_failed", destination = %transmit.destination, %error, "a direct peer's datagram did not go");
                    }
                }
                RtcOutput::Event(event) => {
                    if !self.event(rtc, event) {
                        return Ok(None);
                    }
                }
            }
        }
    }

    /// Takes one event; false once the connection is over.
    fn event(&mut self, rtc: &mut Rtc, event: Event) -> bool {
        match event {
            Event::Connected => self.connected = true,
            Event::IceConnectionStateChange(IceConnectionState::Disconnected) => return false,
            Event::Closed => return false,
            // The other side's probe channel carries no operation: each
            // message goes back as it came (`packages/web/src/direct/measure.ts`).
            Event::ChannelOpen(id, label) if label == PROBE_LABEL => {
                self.probes.insert(id);
            }
            Event::ChannelOpen(id, _) => {
                if self.channels.len() >= MAX_CHANNELS {
                    let busy = ChannelError::new(
                        ChannelErrorCode::Busy,
                        503,
                        "The device has as many channels open as it may",
                    );
                    self.channels.insert(id, Channel::closing(refusal(busy)));
                } else {
                    self.channels.insert(id, Channel::awaiting_header());
                }
                if let Some(mut channel) = rtc.channel(id) {
                    channel.set_buffered_amount_low_threshold(QUEUE_BYTES / 2);
                }
            }
            Event::ChannelData(data) if self.probes.contains(&data.id) => {
                if let Some(mut probe) = rtc.channel(data.id) {
                    // A probe the queue cannot take now is lost, as an
                    // unanswered probe is; the page counts it so.
                    let _ = probe.write(data.binary, &data.data);
                }
            }
            Event::ChannelData(data) => self.data(rtc, data),
            // The other side closed it: its work ends.
            Event::ChannelClose(id) => {
                self.channels.remove(&id);
                self.probes.remove(&id);
                // A `video` channel no stream claimed goes with it.
                self.videos.retain(|_, (channel, _)| *channel != id);
            }
            _ => {}
        }
        true
    }

    /// One message of the other side's on a channel.
    fn data(&mut self, rtc: &mut Rtc, data: ChannelData) {
        let Some(channel) = self.channels.get_mut(&data.id) else {
            return;
        };
        if !matches!(channel.phase, Phase::Header) {
            channel.receive(data.binary, data.data);
            return;
        }
        let (input, inputs) = mpsc::unbounded_channel();
        let (outputs, output) = mpsc::channel(OUTPUT_MESSAGES);
        let cancel = channel.cancel.clone();
        let header = (!data.binary)
            .then(|| serde_json::from_slice::<ChannelHeader>(&data.data).ok())
            .flatten()
            .filter(|header| header.validate().is_ok());
        let Some(header) = header else {
            let invalid = ChannelError::new(
                ChannelErrorCode::InvalidMessage,
                400,
                "The channel's first message is no valid header",
            );
            *channel = Channel::closing(refusal(invalid));
            return;
        };
        // A live views' peer carries their `stream` and `video`
        // channels alone, and only it carries `video`.
        let carried = match header {
            ChannelHeader::Stream { .. } => true,
            ChannelHeader::Video {} => self.live,
            _ => !self.live,
        };
        if !carried {
            let elsewhere = ChannelError::new(
                ChannelErrorCode::InvalidMessage,
                400,
                "The peer does not carry this operation",
            );
            *channel = Channel::closing(refusal(elsewhere));
            return;
        }
        if let ChannelHeader::Video {} = header {
            self.next_video += 1;
            let number = self.next_video;
            let opened = VideoOpened { ok: true, id: number };
            let opened = serde_json::to_string(&opened).expect("an answer serializes");
            outputs
                .try_send(Output::Text(opened))
                .expect("a new channel has room for its answer");
            channel.run(Kind::Stream, input, output, false);
            channel.queue(VIDEO_QUEUE_BYTES);
            let ends = VideoEnds {
                chunks: outputs,
                acks: inputs,
            };
            self.videos.insert(number, (data.id, ends));
            return;
        }
        let video = match &header {
            ChannelHeader::Stream { video: Some(number), .. } => {
                match self.videos.remove(number) {
                    Some((_, ends)) => Some(ends),
                    None => {
                        let unknown = ChannelError::new(
                            ChannelErrorCode::InvalidMessage,
                            400,
                            "The stream names no video channel of the peer's",
                        );
                        *channel = Channel::closing(refusal(unknown));
                        return;
                    }
                }
            }
            _ => None,
        };
        let kind = match header {
            ChannelHeader::Write { .. } | ChannelHeader::Upload { .. } => Kind::Write,
            ChannelHeader::Control { .. } => Kind::Admitting,
            ChannelHeader::Stream { .. } => Kind::Stream,
            ChannelHeader::Watch { .. } => Kind::Watch,
            _ => Kind::Request,
        };
        let credit = matches!(header, ChannelHeader::Read { credit: true, .. });
        let local = if matches!(header, ChannelHeader::Blob { .. }) {
            match self.local.offer(rtc, data.id, self.operations.page_origin()) {
                Ok(offer) => offer,
                Err(error) => {
                    *channel = Channel::closing(refusal(error));
                    return;
                }
            }
        } else {
            None
        };
        self.tasks.spawn(operation::run(
            self.operations.clone(),
            self.introduction.clone(),
            header,
            inputs,
            outputs,
            video,
            local,
            cancel,
        ));
        channel.run(kind, input, output, credit);
    }

    /// Writes each channel's waiting messages while it has room; a channel
    /// whose work ended closes once its queue is empty. Whether it wrote or
    /// closed any, which str0m then has to send.
    fn pump(&mut self, rtc: &mut Rtc) -> bool {
        let mut wrote = false;
        let mut closed = Vec::new();
        for (id, channel) in &mut self.channels {
            let pumped = channel.pump(rtc, *id);
            wrote |= pumped.wrote;
            if pumped.done {
                closed.push(*id);
            }
        }
        // A close is sent like a message.
        let changed = wrote || !closed.is_empty();
        for id in closed {
            self.channels.remove(&id);
            rtc.direct_api().close_data_channel(id);
        }
        changed
    }

    /// Resolves once a channel with room has a message from its work, or
    /// its work ended.
    async fn output_ready(&mut self) {
        poll_fn(|context| {
            for channel in self.channels.values_mut() {
                if channel.poll_output(context).is_ready() {
                    return Poll::Ready(());
                }
            }
            Poll::Pending
        })
        .await
    }
}
