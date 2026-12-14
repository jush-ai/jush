//! How a subscription account's machine reaches the network: as the
//! server's own, or only through one proxy, which the manager runs with
//! sing-box in an egress namespace of the machine's own.
//!
//! The backend checks a proxy as it is saved and the manager as it starts
//! one, each with [`ProxyConfig::check`], so a configuration neither accepts
//! never reaches sing-box.

use std::fmt;
use std::num::NonZeroU16;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// A value the wire carries whose `Debug` shows nothing, so that no log of a
/// message holds it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Hidden<T>(pub T);

impl<T> fmt::Debug for Hidden<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Hidden")
    }
}

/// How a machine reaches the network. A wake names it, so no message that
/// leaves it out reads as a direct connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MachineNetwork {
    /// The network the machine's isolation gives it.
    Direct,
    /// Only through this proxy, and none when it fails: only an account's
    /// machine takes one.
    Proxy(ProxyConfig),
}

/// A proxy, as the backend opens it from its sealed record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ProxyConfig {
    /// A SOCKS5 server, with a user and password when it asks for them.
    Socks5 {
        server: String,
        port: NonZeroU16,
        user: Option<String>,
        password: Option<Hidden<String>>,
    },
    /// One sing-box outbound, which the manager adds its tag and its
    /// resolver to.
    SingBox { outbound: Hidden<Map<String, Value>> },
}

/// What [`ProxyConfig::check`] refuses.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProxyError {
    #[error("The server is empty")]
    NoServer,
    #[error("The outbound has no type")]
    NoType,
    #[error("Outbounds of type {0} aren't supported")]
    Type(String),
    #[error("The outbound's field {0} isn't supported")]
    Field(String),
    #[error("The outbound's field {0} must be an object")]
    NotObject(String),
}

impl ProxyConfig {
    /// Whether the configuration is one sing-box gets: a server, and an
    /// outbound of a type and fields [`OUTBOUNDS`] lists, so that none
    /// chooses another way out or names a file on the server.
    pub fn check(&self) -> Result<(), ProxyError> {
        match self {
            Self::Socks5 { server, .. } if server.trim().is_empty() => Err(ProxyError::NoServer),
            Self::Socks5 { .. } => Ok(()),
            Self::SingBox { outbound } => check_outbound(&outbound.0),
        }
    }

    /// Where the proxy is, as a log or an error names it, without its user
    /// or secrets.
    pub fn server(&self) -> String {
        match self {
            Self::Socks5 { server, port, .. } => format!("{server}:{port}"),
            Self::SingBox { outbound } => {
                let server = outbound.0.get("server").and_then(Value::as_str).unwrap_or("?");
                match outbound.0.get("server_port").and_then(Value::as_u64) {
                    Some(port) => format!("{server}:{port}"),
                    None => server.to_owned(),
                }
            }
        }
    }
}

/// The outbound types a proxy may be, and the fields each may hold besides
/// the shared ones, [`SHARED`]: those of sing-box's documentation of each,
/// with the fields that choose another way out (`detour`, `bind_interface`,
/// `routing_mark`, `netns`, `domain_resolver`) and every one that names a
/// file left out.
pub const OUTBOUNDS: [(&str, &[&str]); 10] = [
    ("socks", &["version", "username", "password", "network", "udp_over_tcp"]),
    ("http", &["username", "password", "path", "headers", "tls"]),
    (
        "shadowsocks",
        &["method", "password", "plugin", "plugin_opts", "network", "udp_over_tcp", "multiplex"],
    ),
    (
        "vmess",
        &[
            "uuid",
            "security",
            "alter_id",
            "global_padding",
            "authenticated_length",
            "network",
            "tls",
            "packet_encoding",
            "transport",
            "multiplex",
        ],
    ),
    ("vless", &["uuid", "flow", "network", "tls", "packet_encoding", "multiplex", "transport"]),
    ("trojan", &["password", "network", "tls", "multiplex", "transport"]),
    (
        "hysteria",
        &[
            "server_ports",
            "hop_interval",
            "up",
            "up_mbps",
            "down",
            "down_mbps",
            "obfs",
            "auth",
            "auth_str",
            "recv_window_conn",
            "recv_window",
            "disable_mtu_discovery",
            "network",
            "tls",
        ],
    ),
    (
        "hysteria2",
        &["server_ports", "hop_interval", "up_mbps", "down_mbps", "obfs", "password", "network", "tls", "brutal_debug"],
    ),
    (
        "tuic",
        &[
            "uuid",
            "password",
            "congestion_control",
            "udp_relay_mode",
            "udp_over_stream",
            "zero_rtt_handshake",
            "heartbeat",
            "network",
            "tls",
        ],
    ),
    (
        "anytls",
        &["password", "idle_session_check_interval", "idle_session_timeout", "min_idle_session", "tls"],
    ),
];

/// The fields every outbound may hold: its type and tag, which the manager
/// replaces, its server, and the dial fields that only tune a connection.
pub const SHARED: [&str; 10] = [
    "type",
    "tag",
    "server",
    "server_port",
    "connect_timeout",
    "tcp_fast_open",
    "tcp_multi_path",
    "udp_fragment",
    "disable_tcp_keep_alive",
    "tcp_keep_alive",
];

/// The fields of the objects an outbound's fields hold, by the field: none
/// names a file. A field of one that isn't listed refuses the outbound.
const NESTED: [(&str, &[&str]); 9] = [
    (
        "tls",
        &[
            "enabled",
            "disable_sni",
            "server_name",
            "insecure",
            "alpn",
            "min_version",
            "max_version",
            "cipher_suites",
            "certificate",
            "fragment",
            "fragment_fallback_delay",
            "record_fragment",
            "ech",
            "utls",
            "reality",
        ],
    ),
    ("tls.ech", &["enabled", "config"]),
    ("tls.utls", &["enabled", "fingerprint"]),
    ("tls.reality", &["enabled", "public_key", "short_id"]),
    (
        "transport",
        &[
            "type",
            "host",
            "path",
            "method",
            "headers",
            "idle_timeout",
            "ping_timeout",
            "max_early_data",
            "early_data_header_name",
            "service_name",
            "permit_without_stream",
        ],
    ),
    ("multiplex", &["enabled", "protocol", "max_connections", "min_streams", "max_streams", "padding", "brutal"]),
    ("multiplex.brutal", &["enabled", "up_mbps", "down_mbps"]),
    ("obfs", &["type", "password"]),
    ("headers", &[]),
];

fn check_outbound(outbound: &Map<String, Value>) -> Result<(), ProxyError> {
    let kind = outbound.get("type").and_then(Value::as_str).ok_or(ProxyError::NoType)?;
    let (_, fields) = OUTBOUNDS
        .iter()
        .find(|(name, _)| *name == kind)
        .ok_or_else(|| ProxyError::Type(kind.to_owned()))?;
    if outbound.get("server").and_then(Value::as_str).is_none_or(|server| server.trim().is_empty()) {
        return Err(ProxyError::NoServer);
    }
    for (field, value) in outbound {
        if !SHARED.contains(&field.as_str()) && !fields.contains(&field.as_str()) {
            return Err(ProxyError::Field(field.clone()));
        }
        check_nested(field, value)?;
    }
    Ok(())
}

/// Checks the object at `path` against [`NESTED`]; a value that isn't an
/// object needs no check, but one [`NESTED`] lists must be one, except
/// Hysteria's `obfs`, which is its password. `headers` holds any names.
fn check_nested(path: &str, value: &Value) -> Result<(), ProxyError> {
    let Some((_, fields)) = NESTED.iter().find(|(name, _)| *name == path) else {
        return Ok(());
    };
    let object = match value {
        Value::Object(object) => object,
        Value::String(_) if path == "obfs" => return Ok(()),
        _ => return Err(ProxyError::NotObject(path.to_owned())),
    };
    if path == "headers" {
        return Ok(());
    }
    for (field, value) in object {
        let nested = format!("{path}.{field}");
        if !fields.contains(&field.as_str()) {
            return Err(ProxyError::Field(nested));
        }
        check_nested(&nested, value)?;
    }
    Ok(())
}

