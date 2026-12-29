//! The connection to OpenAI: one WebRTC peer of one task's session.
//!
//! The peer:
//!
//! - offers a video track for the screen's pictures, an audio track, which the
//!   service demands and gets silence on, and the data channel of the
//!   session's events;
//! - connects by UDP, or by TCP to the service's own addresses, such as port
//!   443, where UDP is blocked;
//! - does its work only while [`Peer::next`] is awaited, so its owner's loop is
//!   the one place it moves.

use std::{
    collections::{HashMap, VecDeque},
    io,
    net::{IpAddr, SocketAddr},
    num::NonZeroU32,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use bytes::Bytes;
use str0m::{
    Candidate, Event as RtcEvent, IceConnectionState, Input, Output, Rtc, RtcError,
    change::{SdpAnswer, SdpPendingOffer},
    channel::{ChannelConfig, ChannelId},
    media::{Direction, MediaKind, MediaTime, Mid},
    net::{Protocol, Receive, Transmit},
};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{TcpStream, UdpSocket},
    sync::mpsc,
    task::JoinSet,
};

/// H.264 Constrained Baseline, level 3.1, which the service names the track by
/// whatever its pictures' size.
const VIDEO_PROFILE: u32 = 0x42_e01f;
/// How often the audio track carries a frame: Opus's usual 20 ms.
const AUDIO_EVERY: Duration = Duration::from_millis(20);
/// The samples of one audio frame at Opus's 48 kHz.
const AUDIO_SAMPLES: u64 = 960;
/// An Opus frame of silence.
const SILENCE: [u8; 3] = [0xf8, 0xff, 0xfe];
/// How long a TCP address of the service may take to answer.
const DIAL_TIMEOUT: Duration = Duration::from_secs(3);
/// The most bytes the channel holds, and so the most of one message.
const MESSAGE_BYTES: usize = 128 * 1024;
/// The most bytes of one datagram.
const DATAGRAM_BYTES: usize = 65_536;
/// Packets that wait for a TCP connection to take them: past it the newest is
/// lost, as a full UDP path loses it, and WebRTC sends it again.
const TCP_PACKETS: usize = 256;
/// NTP counts seconds from 1900.
const NTP_UNIX_SECONDS: u64 = 0x83aa_7e80;

/// Why a connection failed.
#[derive(Debug, thiserror::Error)]
pub enum PeerError {
    #[error("this device has no network connection: {0}")]
    Network(io::Error),
    #[error("{0}")]
    Rtc(#[from] RtcError),
    #[error("the answer to the offer does not read: {0}")]
    Answer(String),
    #[error("the connection was lost")]
    Lost,
    #[error("a message of {0} bytes is more than the connection takes, {MESSAGE_BYTES}")]
    Long(usize),
}

/// What the peer hears.
pub enum Event {
    Connected,
    /// An event of the session, its JSON.
    Message(Bytes),
    /// The service closed the session's channel.
    Closed,
}

/// Now, as the service names the time of a picture: milliseconds of NTP time.
pub fn ntp_ms() -> u64 {
    let unix = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    u64::try_from(unix.as_millis()).unwrap_or(u64::MAX) + NTP_UNIX_SECONDS * 1000
}

/// What a TCP connection hands to the peer.
enum FromTcp {
    Connected {
        local: SocketAddr,
        remote: SocketAddr,
        packets: mpsc::Sender<Vec<u8>>,
    },
    Packet {
        local: SocketAddr,
        remote: SocketAddr,
        data: Vec<u8>,
    },
}

pub struct Peer {
    started: Instant,
    rtc: Rtc,
    channel: ChannelId,
    audio: Mid,
    video: Mid,
    udp: UdpSocket,
    local: SocketAddr,
    /// This side's offer, which the answer completes.
    offered: Option<SdpPendingOffer>,
    tcp: HashMap<(SocketAddr, SocketAddr), mpsc::Sender<Vec<u8>>>,
    from_tcp: (mpsc::Sender<FromTcp>, mpsc::Receiver<FromTcp>),
    /// The TCP connections, which end with the peer.
    connections: JoinSet<()>,
    connected: bool,
    audio_due: Instant,
    audio_sent: u64,
    /// Messages the channel has no room for yet, each with whether it is
    /// binary.
    unsent: VecDeque<(bool, Vec<u8>)>,
    buffer: Vec<u8>,
}

impl Peer {
    /// A peer and its offer.
    pub async fn offer() -> Result<(Self, String), PeerError> {
        let udp = bind().await.map_err(PeerError::Network)?;
        let local = udp.local_addr().map_err(PeerError::Network)?;
        let started = Instant::now();
        let mut builder =
            Rtc::builder().clear_codecs().enable_opus(true, false).set_sctp_max_buffered_amount(MESSAGE_BYTES);
        builder.codec_config().add_h264(102.into(), None, true, VIDEO_PROFILE);
        let mut rtc = builder.build(started);
        rtc.add_local_candidate(Candidate::host(local, Protocol::Udp).map_err(RtcError::from)?);
        let mut sdp = rtc.sdp_api();
        let audio = sdp.add_media(MediaKind::Audio, Direction::SendRecv, None, None, None);
        let video = sdp.add_media(MediaKind::Video, Direction::SendOnly, None, None, None);
        // Both sides open channel 0 without announcing it.
        let channel = sdp.add_channel_with_config(ChannelConfig {
            label: String::new(),
            negotiated: Some(0),
            ordered: true,
            ..Default::default()
        });
        let (offer, pending) = sdp.apply().expect("an offer with new tracks changes something");
        let peer = Self {
            started,
            rtc,
            channel,
            audio,
            video,
            udp,
            local,
            offered: Some(pending),
            tcp: HashMap::new(),
            from_tcp: mpsc::channel(TCP_PACKETS),
            connections: JoinSet::new(),
            connected: false,
            audio_due: started,
            audio_sent: 0,
            unsent: VecDeque::new(),
            buffer: vec![0; DATAGRAM_BYTES],
        };
        Ok((peer, offer.to_sdp_string()))
    }

    /// Takes the service's answer to the offer, and starts connecting.
    pub fn answered(&mut self, sdp: &str) -> Result<(), PeerError> {
        let Some(pending) = self.offered.take() else {
            return Ok(());
        };
        let answer = SdpAnswer::from_sdp_string(sdp).map_err(|error| PeerError::Answer(error.to_string()))?;
        for remote in tcp_addresses(sdp) {
            self.connections.spawn(connect(remote, self.from_tcp.0.clone()));
        }
        self.rtc.sdp_api().accept_answer(pending, answer)?;
        Ok(())
    }

    /// Microseconds since the peer started, the clock its pictures and the
    /// results of its commands are timed by.
    pub fn clock_us(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_micros()).unwrap_or(u64::MAX)
    }

    /// Sends `text`, an event's JSON.
    pub fn send(&mut self, text: String) {
        self.unsent.push_back((false, text.into_bytes()));
    }

    /// Sends the binary message `bytes`.
    pub fn send_binary(&mut self, bytes: Vec<u8>) {
        self.unsent.push_back((true, bytes));
    }

    /// Sends one picture, an Annex B access unit, as the screen was at
    /// `captured`; none before the peer connected.
    pub fn picture(&mut self, coded: &[u8], captured: Instant) -> Result<(), PeerError> {
        if !self.connected {
            return Ok(());
        }
        let now = self.clock_us();
        let captured = u64::try_from(captured.saturating_duration_since(self.started).as_micros()).unwrap_or(u64::MAX);
        let mut data = timing(now, captured);
        data.extend_from_slice(coded);
        // The video clock runs at 90 kHz.
        let at = MediaTime::new(captured * 9 / 100, NonZeroU32::new(90_000).expect("not zero").into());
        self.write(self.video, at, data)
    }

    fn write(&mut self, track: Mid, at: MediaTime, data: Vec<u8>) -> Result<(), PeerError> {
        let now = Instant::now();
        let Some(writer) = self.rtc.writer(track) else { return Ok(()) };
        let kind = writer.payload_params().next().map(|params| params.pt());
        let Some(kind) = kind else { return Ok(()) };
        writer.write(kind, now, at, data)?;
        self.rtc.handle_input(Input::Timeout(now))?;
        Ok(())
    }

    /// Moves the connection until it hears something. Dropped before that, it
    /// lost nothing: the next call goes on.
    pub async fn next(&mut self) -> Result<Event, PeerError> {
        loop {
            self.flush()?;
            let timeout = loop {
                match self.rtc.poll_output()? {
                    Output::Timeout(at) => break at,
                    Output::Transmit(packet) => self.transmit(packet),
                    Output::Event(event) => {
                        if let Some(event) = self.heard(event)? {
                            return Ok(event);
                        }
                    }
                }
            };
            let now = Instant::now();
            if self.connected && now >= self.audio_due {
                let at = MediaTime::new(self.audio_sent * AUDIO_SAMPLES, NonZeroU32::new(48_000).expect("not zero").into());
                self.audio_sent += 1;
                self.audio_due = (self.audio_due + AUDIO_EVERY).max(now);
                self.write(self.audio, at, SILENCE.to_vec())?;
                continue;
            }
            let wake = if self.connected { timeout.min(self.audio_due) } else { timeout };
            tokio::select! {
                received = self.udp.recv_from(&mut self.buffer) => {
                    // An address that refused a packet says so here on some
                    // systems; the others still answer.
                    if let Ok((count, remote)) = received {
                        let data = self.buffer[..count].to_vec();
                        self.receive(Protocol::Udp, remote, self.local, &data)?;
                    }
                }
                Some(from) = self.from_tcp.1.recv() => match from {
                    FromTcp::Connected { local, remote, packets } => {
                        self.tcp.insert((local, remote), packets);
                        self.rtc.add_local_candidate(Candidate::host(local, Protocol::Tcp).map_err(RtcError::from)?);
                    }
                    FromTcp::Packet { local, remote, data } => self.receive(Protocol::Tcp, remote, local, &data)?,
                },
                () = tokio::time::sleep_until(wake.into()) => {
                    self.rtc.handle_input(Input::Timeout(Instant::now()))?;
                }
            }
        }
    }

    /// Hands the channel what it has room for.
    fn flush(&mut self) -> Result<(), PeerError> {
        let mut wrote = false;
        while let Some((binary, message)) = self.unsent.front() {
            if message.len() > MESSAGE_BYTES {
                return Err(PeerError::Long(message.len()));
            }
            let Some(mut channel) = self.rtc.channel(self.channel) else { break };
            if !channel.write(*binary, message)? {
                break;
            }
            self.unsent.pop_front();
            wrote = true;
        }
        if wrote {
            self.rtc.handle_input(Input::Timeout(Instant::now()))?;
        }
        Ok(())
    }

    fn heard(&mut self, event: RtcEvent) -> Result<Option<Event>, PeerError> {
        Ok(match event {
            RtcEvent::Connected => {
                self.connected = true;
                self.audio_due = Instant::now();
                Some(Event::Connected)
            }
            RtcEvent::ChannelData(data) if data.id == self.channel => Some(Event::Message(data.data.into())),
            RtcEvent::ChannelClose(id) if id == self.channel => Some(Event::Closed),
            RtcEvent::IceConnectionStateChange(IceConnectionState::Disconnected) => return Err(PeerError::Lost),
            _ => None,
        })
    }

    fn transmit(&self, packet: Transmit) {
        match packet.proto {
            // A packet the system does not take now is lost, as on the way.
            Protocol::Udp => drop(self.udp.try_send_to(&packet.contents, packet.destination)),
            _ => {
                if let Some(connection) = self.tcp.get(&(packet.source, packet.destination)) {
                    let _lost = connection.try_send(packet.contents.to_vec());
                }
            }
        }
    }

    fn receive(&mut self, proto: Protocol, source: SocketAddr, destination: SocketAddr, data: &[u8]) -> Result<(), PeerError> {
        // What is no packet of WebRTC's is somebody else's.
        if let Ok(contents) = data.try_into() {
            let packet = Receive { proto, source, destination, contents };
            self.rtc.handle_input(Input::Receive(Instant::now(), packet))?;
        }
        Ok(())
    }
}

/// A UDP socket on the address this device reaches the internet from.
async fn bind() -> io::Result<UdpSocket> {
    let probe = UdpSocket::bind("0.0.0.0:0").await?;
    // Connecting a datagram socket sends nothing: it only picks the route.
    probe.connect("8.8.8.8:443").await?;
    UdpSocket::bind(SocketAddr::new(probe.local_addr()?.ip(), 0)).await
}

/// The addresses the answer offers to be connected to by TCP
/// (RFC 6544's passive candidates).
fn tcp_addresses(sdp: &str) -> Vec<SocketAddr> {
    let mut addresses = Vec::new();
    for line in sdp.lines().filter(|line| line.contains("tcptype passive")) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let (Some(Ok(ip)), Some(Ok(port))) = (
            fields.get(4).map(|ip| ip.parse::<IpAddr>()),
            fields.get(5).map(|port| port.parse::<u16>()),
        ) else {
            continue;
        };
        let address = SocketAddr::new(ip, port);
        if !addresses.contains(&address) {
            addresses.push(address);
        }
    }
    addresses
}

/// One TCP connection to `remote`, whose packets each follow their length
/// (RFC 4571), until either side ends it.
async fn connect(remote: SocketAddr, peer: mpsc::Sender<FromTcp>) {
    let Ok(Ok(stream)) = tokio::time::timeout(DIAL_TIMEOUT, TcpStream::connect(remote)).await else {
        return;
    };
    let Ok(local) = stream.local_addr() else { return };
    let _slower = stream.set_nodelay(true);
    let (mut reader, mut writer) = stream.into_split();
    let (packets, mut outbound) = mpsc::channel::<Vec<u8>>(TCP_PACKETS);
    if peer.send(FromTcp::Connected { local, remote, packets }).await.is_err() {
        return;
    }
    let read = async {
        while let Ok(length) = reader.read_u16().await {
            let mut data = vec![0; usize::from(length)];
            if reader.read_exact(&mut data).await.is_err()
                || peer.send(FromTcp::Packet { local, remote, data }).await.is_err()
            {
                break;
            }
        }
    };
    let write = async {
        while let Some(packet) = outbound.recv().await {
            let Ok(length) = u16::try_from(packet.len()) else { continue };
            if writer.write_u16(length).await.is_err() || writer.write_all(&packet).await.is_err() {
                break;
            }
        }
    };
    tokio::select! {
        () = read => {}
        () = write => {}
    }
}

/// The message in front of every picture that says when it was captured, a
/// `user_data_unregistered` SEI the service demands: the capture's NTP time,
/// then this clock now and at the capture, in microseconds.
fn timing(now: u64, captured: u64) -> Vec<u8> {
    const UUID: [u8; 16] = [
        0x76, 0x8b, 0xb5, 0x8b, 0x6d, 0x65, 0x47, 0x3f, 0xa6, 0x8d, 0x53, 0x54, 0x49, 0x4d, 0x45, 0x03,
    ];
    let age = Duration::from_micros(now.saturating_sub(captured));
    let unix = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().saturating_sub(age);
    let fraction = (u64::from(unix.subsec_nanos()) << 32) / 1_000_000_000;
    let ntp = ((unix.as_secs() + NTP_UNIX_SECONDS) << 32) | fraction;
    // Payload type 5, 40 bytes.
    let mut payload = vec![5, 40];
    payload.extend_from_slice(&UUID);
    payload.extend_from_slice(&ntp.to_be_bytes());
    payload.extend_from_slice(&now.to_be_bytes());
    payload.extend_from_slice(&captured.to_be_bytes());
    payload.push(0x80);
    let mut unit = vec![0, 0, 0, 1, 6];
    jush_shared_h264::bitstream::escape(&payload, &mut unit);
    unit
}
