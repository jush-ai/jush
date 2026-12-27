//! TCP connections a program makes itself, for bytes that are no HTTP request,
//! such as a WebSocket's.
//!
//! They are made as reqwest makes its own: every address of a name is tried,
//! IPv6 and IPv4 side by side, small messages wait for no other, and a peer
//! that is gone is noticed within a minute.

use std::error::Error;
use std::io;
use std::net::Ipv6Addr;
use std::time::Duration;

use http::Uri;
use hyper_util::client::legacy::connect::HttpConnector;
use tokio::net::TcpStream;
use tower_service::Service as _;

/// Connects to `host`, a name or an address, at `port`.
pub async fn connect(host: &str, port: u16) -> io::Result<TcpStream> {
    // A URI writes an IPv6 address in brackets.
    let authority = match host.parse::<Ipv6Addr>() {
        Ok(address) => format!("[{address}]:{port}"),
        Err(_) => format!("{host}:{port}"),
    };
    let to = Uri::builder()
        .scheme("http")
        .authority(authority)
        .path_and_query("/")
        .build()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    let connected = connector().call(to).await;
    connected.map(|connection| connection.into_inner()).map_err(|error| io::Error::other(cause(&error)))
}

/// What makes such connections, for a caller that wraps it, such as in a
/// proxy's tunnel.
pub fn connector() -> HttpConnector {
    let mut connector = HttpConnector::new();
    connector.enforce_http(false);
    connector.set_nodelay(true);
    connector.set_keepalive(Some(Duration::from_secs(15)));
    connector.set_keepalive_interval(Some(Duration::from_secs(15)));
    connector.set_keepalive_retries(Some(3));
    #[cfg(target_os = "linux")]
    connector.set_tcp_user_timeout(Some(Duration::from_secs(30)));
    connector
}

/// The words of the error at the end of `error`'s chain, which says why where
/// the ones before it say only that a connection failed.
pub fn cause(error: &dyn Error) -> String {
    let mut last = error;
    while let Some(source) = last.source() {
        last = source;
    }
    last.to_string()
}
