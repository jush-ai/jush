//! The one socket QUIC sees, over a peer's several, which it shares with ICE.
//!
//! ```text
//!             +-- first byte below 4: STUN --> the peer's loop (ICE)
//! sockets --->|
//!             +-- the rest ----------------> QUIC, as if from [`OTHER`]
//!
//! QUIC ---------> the route ICE nominated: a socket and an address
//! ```
//!
//! QUIC knows the other runner by one address that never changes, so a route
//! ICE nominates later is no new path to it, as iroh does it. Who the other
//! runner is, its key says (`super::keys`), not where its datagrams come from.
//!
//! STUN and QUIC are told apart as RFC 9443 has it, by the first byte. QUIC may
//! clear the bit that keeps its own above STUN's, to exercise what lies between
//! (RFC 9287), so the endpoint must not agree to that: one datagram in 32 would
//! look like STUN.

use std::io::{self, IoSliceMut};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use noq::udp::{RecvMeta, Transmit};
use noq::{AsyncUdpSocket, Runtime as _, TokioRuntime, UdpSender};
use tokio::sync::mpsc;

/// The address QUIC knows the other runner by, one kept for examples
/// (RFC 5737), which no datagram is ever sent to.
pub(super) const OTHER: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)), 443);

/// STUN's first byte is below this one; QUIC's is above.
const STUN_BELOW: u8 = 4;

/// The STUN messages that wait for the peer's loop. ICE sends an unanswered one
/// again, so one past them is dropped rather than held without end.
const STUN_MESSAGES: usize = 256;

/// The buffers each socket asks the system for, as Tailscale does: the most
/// macOS grants. The defaults, 64 KB on Windows, overflow while the peer's
/// thread is busy, and what overflows is lost. A system that grants less still
/// works.
const SOCKET_BUFFER: usize = 7 * 1024 * 1024;

/// The receive errors in a row after which a socket is no longer read. One is
/// an ICMP error a send provoked, as some systems report on the next receive; a
/// socket that only fails would keep the peer's thread busy for nothing.
const RECEIVE_ERRORS: u32 = 64;

/// Where QUIC's datagrams go: the socket's place among the peer's, and the
/// other runner's address; none before one is known.
type Route = Arc<Mutex<Option<(usize, SocketAddr)>>>;

/// A STUN message one of the peer's sockets received.
pub(super) struct Stun {
    pub(super) source: SocketAddr,
    /// The socket's own address.
    pub(super) destination: SocketAddr,
    pub(super) contents: Vec<u8>,
}

/// The peer's loop's side of its sockets: ICE's messages, and the route.
pub(super) struct Wire {
    locals: Vec<SocketAddr>,
    senders: Vec<Pin<Box<dyn UdpSender>>>,
    pub(super) stun: mpsc::Receiver<Stun>,
    route: Route,
}

/// QUIC's side of the sockets.
pub(super) struct Shared {
    sockets: Vec<Box<dyn AsyncUdpSocket>>,
    locals: Vec<SocketAddr>,
    /// How many receives of each socket failed in a row.
    failed: Vec<u32>,
    stun: mpsc::Sender<Stun>,
    route: Route,
    /// The socket read first at the next receive, so that a busy one does not
    /// keep the others waiting.
    first: usize,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Shared").field("locals", &self.locals).finish_non_exhaustive()
    }
}

/// Shares `sockets`, at least one, between ICE and QUIC.
pub(super) fn share(sockets: Vec<UdpSocket>) -> io::Result<(Wire, Shared)> {
    let mut locals = Vec::new();
    let mut wrapped = Vec::new();
    for socket in sockets {
        let settings = socket2::SockRef::from(&socket);
        for (buffer, set) in [
            ("receive", settings.set_recv_buffer_size(SOCKET_BUFFER)),
            ("send", settings.set_send_buffer_size(SOCKET_BUFFER)),
        ] {
            if let Err(error) = set {
                tracing::debug!(event = "direct_socket.buffer_kept", buffer, %error, "a direct peer's socket keeps the system's buffer");
            }
        }
        locals.push(socket.local_addr()?);
        wrapped.push(TokioRuntime.wrap_udp_socket(socket)?);
    }
    let (heard, stun) = mpsc::channel(STUN_MESSAGES);
    let route = Route::default();
    let wire = Wire {
        locals: locals.clone(),
        senders: wrapped.iter().map(|socket| socket.create_sender()).collect(),
        stun,
        route: route.clone(),
    };
    let shared = Shared {
        failed: vec![0; wrapped.len()],
        sockets: wrapped,
        locals,
        stun: heard,
        route,
        first: 0,
    };
    Ok((wire, shared))
}

impl Wire {
    pub(super) fn locals(&self) -> &[SocketAddr] {
        &self.locals
    }

    /// Sends `contents` to `destination` from the socket at `source`.
    pub(super) async fn send(&mut self, source: SocketAddr, destination: SocketAddr, contents: &[u8]) -> io::Result<()> {
        let socket = self.locals.iter().position(|local| *local == source);
        // ICE pairs every address with every other; the loopback reaches only
        // itself.
        let reaches = source.ip().is_loopback() == destination.ip().is_loopback();
        let Some(socket) = socket.filter(|_| reaches) else {
            return Err(io::Error::new(io::ErrorKind::AddrNotAvailable, "no socket of the peer's reaches the address"));
        };
        let transmit = Transmit {
            destination,
            ecn: None,
            contents,
            segment_size: None,
            src_ip: None,
        };
        let sender = &mut self.senders[socket];
        std::future::poll_fn(|context| sender.as_mut().poll_send(&transmit, context)).await
    }

    /// QUIC's datagrams go to `destination` from the socket at `source` from
    /// now on.
    pub(super) fn take(&self, source: SocketAddr, destination: SocketAddr) {
        if let Some(socket) = self.locals.iter().position(|local| *local == source) {
            *self.route.lock().expect("the route is whole") = Some((socket, destination));
        }
    }
}

impl Shared {
    /// Hands the STUN among the first `count` datagrams, which `socket`
    /// received, to the peer's loop, and moves QUIC's to the front: how many
    /// there are.
    fn sort(&self, socket: usize, count: usize, buffers: &mut [IoSliceMut<'_>], metas: &mut [RecvMeta]) -> usize {
        let mut kept = 0;
        for at in 0..count {
            let mut meta = metas[at];
            let mut quic = false;
            // The system may hand over several datagrams of one sender in one
            // buffer.
            for datagram in buffers[at][..meta.len].chunks(meta.stride.max(1)) {
                if datagram[0] < STUN_BELOW {
                    // One past what the loop holds is lost, as one on the way.
                    let _ = self.stun.try_send(Stun {
                        source: meta.addr,
                        destination: self.locals[socket],
                        contents: datagram.to_vec(),
                    });
                } else {
                    quic = true;
                }
            }
            // QUIC passes over the STUN that came in one buffer with its own.
            if quic {
                // The runner that offered nominates a route first. The other
                // one answers its first datagrams the way they came, instead
                // of leaving them to be sent again.
                self.route.lock().expect("the route is whole").get_or_insert((socket, meta.addr));
                meta.addr = OTHER;
                meta.dst_ip = None;
                buffers.swap(kept, at);
                metas[kept] = meta;
                kept += 1;
            }
        }
        kept
    }
}

impl AsyncUdpSocket for Shared {
    fn create_sender(&self) -> Pin<Box<dyn UdpSender>> {
        Box::pin(SharedSender {
            senders: self.sockets.iter().map(|socket| socket.create_sender()).collect(),
            route: self.route.clone(),
        })
    }

    fn poll_recv(
        &mut self,
        context: &mut Context<'_>,
        buffers: &mut [IoSliceMut<'_>],
        metas: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let sockets = self.sockets.len();
        loop {
            let mut received = false;
            for turn in 0..sockets {
                let socket = (self.first + turn) % sockets;
                if self.failed[socket] >= RECEIVE_ERRORS {
                    continue;
                }
                match self.sockets[socket].poll_recv(context, buffers, metas) {
                    Poll::Ready(Ok(count)) => {
                        received = true;
                        self.failed[socket] = 0;
                        let kept = self.sort(socket, count, buffers, metas);
                        if kept > 0 {
                            self.first = (socket + 1) % sockets;
                            return Poll::Ready(Ok(kept));
                        }
                    }
                    // An error answered here would end QUIC on all of them.
                    Poll::Ready(Err(error)) => {
                        self.failed[socket] += 1;
                        tracing::debug!(event = "direct_socket.receive_failed", %error, "a direct peer's socket could not receive");
                        context.waker().wake_by_ref();
                    }
                    Poll::Pending => {}
                }
            }
            if !received {
                return Poll::Pending;
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.locals[0])
    }

    fn max_receive_segments(&self) -> NonZeroUsize {
        self.sockets
            .iter()
            .map(|socket| socket.max_receive_segments())
            .max()
            .unwrap_or(NonZeroUsize::MIN)
    }

    fn may_fragment(&self) -> bool {
        self.sockets.iter().any(|socket| socket.may_fragment())
    }
}

/// One task's way to send QUIC's datagrams.
struct SharedSender {
    senders: Vec<Pin<Box<dyn UdpSender>>>,
    route: Route,
}

impl std::fmt::Debug for SharedSender {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("SharedSender").finish_non_exhaustive()
    }
}

impl UdpSender for SharedSender {
    fn poll_send(mut self: Pin<&mut Self>, transmit: &Transmit<'_>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        let route = *self.route.lock().expect("the route is whole");
        // Without a route there is no one to send to; QUIC sends again.
        let Some((socket, destination)) = route else {
            return Poll::Ready(Ok(()));
        };
        let routed = Transmit {
            destination,
            src_ip: None,
            ..transmit.clone()
        };
        self.senders[socket].as_mut().poll_send(&routed, context)
    }

    fn max_transmit_segments(&self) -> NonZeroUsize {
        self.senders
            .iter()
            .map(|sender| sender.max_transmit_segments())
            .min()
            .unwrap_or(NonZeroUsize::MIN)
    }
}
