//! The server's proxies, the ways out to the internet that the machines of
//! subscription accounts may reach the network through alone: each one's
//! configuration sealed as one document, which may lack a field until it is
//! complete. A page never receives its password or outbound.

use std::net::IpAddr;
use std::num::NonZeroU16;

use jush_backend_database::account_machines::AccountMachine;
use jush_backend_database::proxies::{ProxyRefusal, ProxyRow};
use jush_core_store::StorageError;
use jush_core_store::seal::Row;
use jush_machine_manager_protocol::{Hidden, ProxyConfig};
use jush_web_api_protocol::ids::ProxyId;
use jush_web_api_protocol::proxies::{ProxyChoice, ProxyDto, ProxyKind, ProxyPatch};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::CloudServices;

/// The format of the sealed document this release writes.
const PROXY_FORMAT: u32 = 1;

/// The name a new proxy takes, with a number when another has it.
const NEW_NAME: &str = "Proxy";

/// A proxy's sealed document: every field of both kinds, so that a change
/// of kind keeps what the other had.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProxyDocument {
    format: u32,
    kind: ProxyKind,
    server: Option<String>,
    port: Option<u16>,
    user: Option<String>,
    password: Option<String>,
    outbound: Option<Map<String, Value>>,
}

impl ProxyDocument {
    /// The configuration the manager gets, once it has every field its kind
    /// needs.
    fn config(&self) -> Option<ProxyConfig> {
        let config = match self.kind {
            ProxyKind::Socks5 => ProxyConfig::Socks5 {
                server: self.server.clone()?,
                port: NonZeroU16::new(self.port?)?,
                user: self.user.clone(),
                password: self.password.clone().map(Hidden),
            },
            ProxyKind::SingBox => ProxyConfig::SingBox {
                outbound: Hidden(self.outbound.clone()?),
            },
        };
        config.check().is_ok().then_some(config)
    }
}

/// Why a proxy's change was refused.
#[derive(Debug, thiserror::Error)]
pub enum ProxyEditRefusal {
    #[error("Another proxy is named {0}")]
    NameTaken(String),
    #[error("The proxy doesn't exist")]
    Missing,
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

/// What a proxy's removal did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyRemoval {
    Removed,
    Missing,
    /// Machines connect through it: those of `accounts` accounts, and else of
    /// a sign-in, or ones whose removal is under way.
    InUse { accounts: u32 },
}

/// A proxy's change, as it went: the proxy now, and whether what reaches it
/// changed, which the machines that use it start with only after a stop.
pub struct ProxyEdited {
    pub proxy: ProxyDto,
    pub reach_changed: bool,
}

impl CloudServices {
    /// Every proxy, as Settings › Proxies shows them.
    pub async fn proxies(&self) -> Result<Vec<ProxyDto>, StorageError> {
        let rows = self.control.proxies().await?;
        let mut proxies = Vec::with_capacity(rows.len());
        for row in rows {
            let accounts = self.accounts_through(&row.id).await?;
            proxies.push(self.proxy_dto(row, accounts)?);
        }
        Ok(proxies)
    }

    /// How many accounts connect through the proxy `id`.
    async fn accounts_through(&self, id: &ProxyId) -> Result<u32, StorageError> {
        let mut accounts = 0;
        for machine in self.machines_through(id) {
            let on = self.stores.of(&machine.owner).await?.account_ids_on(machine.device).await?;
            accounts += u32::try_from(on.len()).unwrap_or(u32::MAX);
        }
        Ok(accounts)
    }

    /// The machines that reach the network through the proxy.
    pub fn machines_through(&self, id: &ProxyId) -> Vec<AccountMachine> {
        self.own_machines(|machine| machine.proxy.as_ref() == Some(id))
    }

    /// The complete proxies, which an account may connect through.
    pub async fn proxy_choices(&self) -> Result<Vec<ProxyChoice>, StorageError> {
        let rows = self.control.proxies().await?;
        let mut choices = Vec::new();
        for row in rows {
            if self.open_proxy(&row.id, &row.config)?.config().is_some() {
                choices.push(ProxyChoice { id: row.id, name: row.name });
            }
        }
        Ok(choices)
    }

    /// Whether the server has a proxy an account may connect through.
    pub async fn has_proxies(&self) -> Result<bool, StorageError> {
        Ok(!self.proxy_choices().await?.is_empty())
    }

    /// The configuration the manager gets for the proxy `id`; none for one
    /// that is gone or not complete.
    pub async fn proxy_config(&self, id: &ProxyId) -> Result<Option<ProxyConfig>, StorageError> {
        let Some(row) = self.control.proxy(id.clone()).await? else {
            return Ok(None);
        };
        Ok(self.open_proxy(&row.id, &row.config)?.config())
    }

    /// The name of the proxy `id`; none for one that is gone.
    pub async fn proxy_name(&self, id: &ProxyId) -> Result<Option<String>, StorageError> {
        Ok(self.control.proxy(id.clone()).await?.map(|row| row.name))
    }

    /// Adds a proxy with no settings yet, which isn't offered to accounts
    /// until it is complete.
    pub async fn create_proxy(&self) -> Result<ProxyDto, StorageError> {
        let id = ProxyId::try_from(uuid::Uuid::new_v4().to_string()).expect("a UUID is not empty");
        let document = ProxyDocument {
            format: PROXY_FORMAT,
            ..ProxyDocument::default()
        };
        let row = self
            .control
            .insert_proxy(id.clone(), NEW_NAME.to_owned(), self.seal_proxy(&id, &document))
            .await?;
        self.proxy_dto(row, 0)
    }

    /// Changes the proxy as `patch` says, on the configuration stored when
    /// it is written: a change that another stored first is made again on
    /// top of it, so neither drops the other's fields.
    pub async fn update_proxy(&self, id: ProxyId, patch: ProxyPatch) -> Result<ProxyEdited, ProxyEditRefusal> {
        let server = patch
            .server
            .map(|server| server.map(|server| server.into_string()).map(checked_server).transpose())
            .transpose()?;
        let outbound = patch
            .outbound
            .map(|outbound| outbound.as_deref().map(checked_outbound).transpose())
            .transpose()?;
        let name = patch.name.map(|name| name.into_string());
        // Counted before the change is saved: a core that can't be read then
        // refuses the change, where after the save it would leave a change
        // whose machines weren't stopped, which a second try finds made.
        let accounts = self.accounts_through(&id).await?;
        loop {
            let row = self.control.proxy(id.clone()).await?.ok_or(ProxyEditRefusal::Missing)?;
            let before = self.open_proxy(&id, &row.config)?;
            let mut document = before.clone();
            if let Some(kind) = patch.kind {
                document.kind = kind;
            }
            if let Some(server) = &server {
                document.server = server.clone();
            }
            if let Some(port) = patch.port {
                document.port = port;
            }
            if let Some(user) = &patch.user {
                document.user = user.clone();
            }
            if let Some(password) = &patch.password {
                document.password = password.clone();
            }
            if let Some(outbound) = &outbound {
                document.outbound = outbound.clone();
            }
            let reach_changed = before.config() != document.config();
            let config = Some((row.config, self.seal_proxy(&id, &document)));
            let row = match self.control.update_proxy(id.clone(), name.clone(), config).await? {
                Ok(row) => row,
                Err(ProxyRefusal::Stale) => continue,
                Err(ProxyRefusal::NameTaken(name)) => return Err(ProxyEditRefusal::NameTaken(name)),
                Err(ProxyRefusal::Missing) => return Err(ProxyEditRefusal::Missing),
            };
            return Ok(ProxyEdited {
                proxy: self.proxy_dto(row, accounts)?,
                reach_changed,
            });
        }
    }

    /// Removes the proxy unless a machine connects through it, which its
    /// removal in the database finds even when the machine came just now.
    pub async fn delete_proxy(&self, id: ProxyId) -> Result<ProxyRemoval, StorageError> {
        if self.control.delete_proxy(id.clone()).await? {
            return Ok(ProxyRemoval::Removed);
        }
        if self.control.proxy(id.clone()).await?.is_none() {
            return Ok(ProxyRemoval::Missing);
        }
        Ok(ProxyRemoval::InUse {
            accounts: self.accounts_through(&id).await?,
        })
    }

    /// The configuration of the proxy `id` that a test connects through,
    /// whether or not accounts may use it yet: none until it is complete.
    pub async fn proxy_to_test(&self, id: &ProxyId) -> Result<Option<(String, ProxyConfig)>, StorageError> {
        let Some(row) = self.control.proxy(id.clone()).await? else {
            return Ok(None);
        };
        let config = self.open_proxy(&row.id, &row.config)?.config();
        Ok(config.map(|config| (row.name, config)))
    }

    /// The proxy of `row` as a page shows it, with how many `accounts`
    /// connect through it.
    fn proxy_dto(&self, row: ProxyRow, accounts: u32) -> Result<ProxyDto, StorageError> {
        let document = self.open_proxy(&row.id, &row.config)?;
        let complete = document.config().is_some();
        let outbound = document.outbound.as_ref().map(|outbound| {
            let config = ProxyConfig::SingBox {
                outbound: Hidden(outbound.clone()),
            };
            let kind = outbound.get("type").and_then(Value::as_str).unwrap_or("?");
            format!("{kind} {}", config.server())
        });
        Ok(ProxyDto {
            id: row.id,
            name: row.name,
            kind: document.kind,
            server: document.server,
            port: document.port,
            user: document.user,
            has_password: document.password.is_some(),
            outbound,
            complete,
            accounts,
            created_at: row.created_at,
        })
    }

    fn seal_proxy(&self, id: &ProxyId, document: &ProxyDocument) -> Vec<u8> {
        // A document is strings, numbers and JSON objects, which always
        // serialize.
        let text = serde_json::to_vec(document).expect("a proxy's document serializes");
        self.stores.key().seal(Row::Proxy(id), &text)
    }

    /// The document sealed for the proxy `id`: it must open and be of this
    /// release's format. A failure never names a value, which may be the
    /// password.
    fn open_proxy(&self, id: &ProxyId, sealed: &[u8]) -> Result<ProxyDocument, StorageError> {
        let corrupt = |reason: String| StorageError::Corrupt {
            table: "proxies",
            column: "config",
            reason,
        };
        let text = self
            .stores
            .key()
            .open(Row::Proxy(id), sealed)
            .map_err(|error| corrupt(error.to_string()))?;
        let document: ProxyDocument =
            serde_json::from_slice(&text).map_err(|error| corrupt(format!("the document doesn't read: line {}", error.line())))?;
        if document.format != PROXY_FORMAT {
            return Err(corrupt(format!("the document's format {} is not {PROXY_FORMAT}", document.format)));
        }
        Ok(document)
    }
}

/// `server` when it is a host name or an address, which a SOCKS5 server is
/// reached by.
fn checked_server(server: String) -> Result<String, ProxyEditRefusal> {
    let name = |label: &str| {
        !label.is_empty()
            && label.len() <= 63
            && label.chars().all(|character| character.is_ascii_alphanumeric() || character == '-')
            && !label.starts_with('-')
            && !label.ends_with('-')
    };
    if server.parse::<IpAddr>().is_ok() || server.trim_end_matches('.').split('.').all(name) {
        Ok(server)
    } else {
        Err(ProxyEditRefusal::Invalid(format!("{server} is no host name or address")))
    }
}

/// The sing-box outbound `text` holds, when it is one JSON object that
/// [`ProxyConfig::check`] accepts.
fn checked_outbound(text: &str) -> Result<Map<String, Value>, ProxyEditRefusal> {
    let outbound: Map<String, Value> = serde_json::from_str(text)
        .map_err(|error| ProxyEditRefusal::Invalid(format!("The outbound isn't one JSON object: {error}")))?;
    let config = ProxyConfig::SingBox {
        outbound: Hidden(outbound),
    };
    config
        .check()
        .map_err(|error| ProxyEditRefusal::Invalid(error.to_string()))?;
    let ProxyConfig::SingBox { outbound } = config else {
        unreachable!("the configuration was just made a sing-box outbound")
    };
    Ok(outbound.0)
}
