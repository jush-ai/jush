//! Settings › Proxies, the ways out to the internet that subscription
//! accounts' machines may reach the network through alone, and how an
//! account connects. No body the backend answers carries a proxy's password
//! or outbound.

use garde::Validate;
use jush_shared_types::{MAX_SAFE_INTEGER, Nullable, Timestamp};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::rust::{double_option, unwrap_or_skip};

use crate::ids::ProxyId;
use crate::text::Trimmed;

/// What a proxy is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProxyKind {
    /// A SOCKS5 server.
    #[default]
    Socks5,
    /// One sing-box outbound, as JSON.
    SingBox,
}

/// A proxy as Settings › Proxies shows it, to the master and administrators.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProxyDto {
    pub id: ProxyId,
    pub name: String,
    pub kind: ProxyKind,
    /// A SOCKS5 proxy's server, a name or an address; null until it is
    /// given, and for a sing-box outbound.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    pub server: Option<String>,
    /// A SOCKS5 proxy's port; null until it is given.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<u16>")]
    pub port: Option<u16>,
    /// The user a SOCKS5 proxy asks for; null when it asks for none.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    pub user: Option<String>,
    /// Whether a SOCKS5 proxy's password is saved. The password itself is
    /// never sent.
    pub has_password: bool,
    /// A sing-box outbound's type and server, such as `vless
    /// 192.0.2.10:443`, while its outbound, which may hold secrets, is never
    /// sent; null when none is saved.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    pub outbound: Option<String>,
    /// Whether it has what it needs to be used: only a complete proxy is
    /// offered to accounts.
    pub complete: bool,
    /// How many accounts connect through it.
    pub accounts: u32,
    pub created_at: Timestamp,
}

/// `GET /proxies`: the server's proxies in the order of their names, and
/// why the server can't run a machine behind one, null when it can or while
/// its machine manager has not been reached.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Proxies {
    pub proxies: Vec<ProxyDto>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    pub unavailable: Option<String>,
}

/// A proxy an account may connect through, as any user sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProxyChoice {
    pub id: ProxyId,
    pub name: String,
}

/// `GET /proxies/choices`: the complete proxies, in the order of their
/// names, which Connect Through offers beside the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProxyChoices {
    pub proxies: Vec<ProxyChoice>,
}

/// `{ proxy }`: the answer of a create and an edit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProxyAnswer {
    pub proxy: ProxyDto,
}

/// `PATCH /proxies/:id`: each field present changes, a null clears it. A
/// change of what reaches the proxy stops the machines of the accounts that
/// use it, which start with it at their next request.
#[derive(Debug, Default, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProxyPatch {
    #[serde(default, with = "unwrap_or_skip")]
    #[schemars(with = "Trimmed")]
    #[garde(length(chars, min = 1, max = 100))]
    pub name: Option<Trimmed>,
    #[serde(default, with = "unwrap_or_skip")]
    #[schemars(with = "ProxyKind")]
    #[garde(skip)]
    pub kind: Option<ProxyKind>,
    #[serde(default, with = "double_option")]
    #[schemars(with = "Option<Nullable<Trimmed>>")]
    #[garde(inner(inner(length(chars, min = 1, max = 253))))]
    pub server: Option<Option<Trimmed>>,
    #[serde(default, with = "double_option")]
    #[schemars(with = "Option<Nullable<u16>>")]
    #[garde(inner(inner(range(min = 1))))]
    pub port: Option<Option<u16>>,
    #[serde(default, with = "double_option")]
    #[schemars(with = "Option<Nullable<String>>")]
    #[garde(inner(inner(length(min = 1, max = 255))))]
    pub user: Option<Option<String>>,
    #[serde(default, with = "double_option")]
    #[schemars(with = "Option<Nullable<String>>")]
    #[garde(inner(inner(length(min = 1, max = 255))))]
    pub password: Option<Option<String>>,
    /// The sing-box outbound, one JSON object.
    #[serde(default, with = "double_option")]
    #[schemars(with = "Option<Nullable<String>>")]
    #[garde(inner(inner(length(min = 1, max = 65536))))]
    pub outbound: Option<Option<String>>,
}

/// `POST /proxies/:id/test`: where a connection through the proxy came out,
/// and how long it took.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProxyTested {
    pub address: String,
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub ms: u64,
}

/// How a subscription account's CLI reaches the network: as the server's
/// own, or only through one proxy, on a machine of the account's own.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Through {
    Server,
    Proxy { id: ProxyId },
}

/// Where an account of a family whose CLI runs on the server's machines
/// is, as its account shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AccountPlace {
    pub through: Through,
    /// Whether its sign-in is on a machine of its own, which a proxy can be
    /// chosen for at once; one on the Subscriptions machine signs in again
    /// to connect through a proxy.
    pub own_machine: bool,
}

/// `PUT /providers/:id/accounts/:credentialId/through`: an account on a
/// machine of its own connects through `through` from its machine's next
/// start, and its machine stops now.
#[derive(Debug, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetAccountThrough {
    #[garde(skip)]
    pub through: Through,
}
