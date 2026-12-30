//! A peer's UDP sockets, one on each of the addresses the runner is offered
//! on, whoever the peer is with.

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};

use str0m::Candidate;

/// Why no peer was made.
#[derive(Debug, thiserror::Error)]
pub(crate) enum OfferError {
    #[error("the offer is not one the runner can answer: {0}")]
    Invalid(String),
    #[error("no socket could be bound: {0}")]
    Sockets(std::io::Error),
}

/// A socket on each of `addresses`, on a port the system picks, that does not
/// block, with the candidate the other side finds it by.
pub(crate) fn bind(addresses: Vec<Ipv4Addr>) -> Result<Vec<(UdpSocket, Candidate)>, OfferError> {
    let mut sockets = Vec::new();
    let mut unbound = None;
    for address in addresses {
        match UdpSocket::bind(SocketAddr::from((address, 0))) {
            Ok(socket) => {
                socket.set_nonblocking(true).map_err(OfferError::Sockets)?;
                let local = socket.local_addr().map_err(OfferError::Sockets)?;
                match Candidate::host(local, "udp") {
                    Ok(candidate) => sockets.push((socket, candidate)),
                    // An address ICE does not take, such as a link-local
                    // one, is not offered.
                    Err(error) => tracing::debug!(
                        event = "direct_address.not_offered",
                        address = %local,
                        %error,
                        "an address is not offered"
                    ),
                }
            }
            // An address that went away meanwhile is not offered.
            Err(error) => unbound = Some(error),
        }
    }
    if sockets.is_empty() {
        let error = unbound.unwrap_or_else(|| std::io::Error::other("no address to bind"));
        return Err(OfferError::Sockets(error));
    }
    Ok(sockets)
}

/// Whether an SDP candidate names an address the internet sees its side at.
pub(crate) fn is_public(candidate: &str) -> bool {
    candidate.contains(" typ srflx")
}
