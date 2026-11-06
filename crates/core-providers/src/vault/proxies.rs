//! Proxies (`crates/core-store/src/proxies.rs`): each one's configuration
//! sealed as one document, which may lack a field until it is complete. A
//! page never receives its password or outbound.
//!
//! The server keeps the proxies, and each user's core the account machines
//! that connect through one, so what uses a proxy is read from every core.

use std::net::IpAddr;
use std::num::NonZeroU16;

use std::collections::HashMap;

use jush_core_store::StorageError;
use jush_core_store::proxies::{ProxyRefusal, ProxyRow, ProxyUse};
use jush_machine_manager_protocol::{Hidden, ProxyConfig};
use jush_web_api_protocol::ids::{DeviceId, ProxyId, UserId};
use jush_web_api_protocol::proxies::{ProxyChoice, ProxyDto, ProxyKind, ProxyPatch};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::entries::Vault;
use jush_core_store::seal::{Row, VaultKey};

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
    /// Machines still name it: `accounts` of them are accounts', and the
    /// rest a sign-in's, or one whose removal is under way.
    InUse { accounts: u32, machines: u32 },
}

/// A proxy's change, as it went: the proxy now, and whether what reaches it
/// changed, which the machines that use it start with only after a stop.
pub struct ProxyEdited {
    pub proxy: ProxyDto,
    pub reach_changed: bool,
}

impl Vault {
    /// Every proxy, as Settings › Proxies shows them.
    pub async fn proxies(&self) -> Result<Vec<ProxyDto>, StorageError> {
        let rows = self.stores().proxies().await?;
        let uses = self.proxy_uses().await?;
        rows.into_iter()
            .map(|row| {
                let accounts = uses.get(&row.id).map_or(0, |used| used.accounts);
                self.proxy_dto(row, accounts)
            })
            .collect()
    }

    /// How every user's machines use each proxy one of them names.
    async fn proxy_uses(&self) -> Result<HashMap<ProxyId, ProxyUse>, StorageError> {
        let stores = self.stores();
        let mut uses: HashMap<ProxyId, ProxyUse> = HashMap::new();
        for user in stores.users().await? {
            for (proxy, used) in stores.store_of(&user).await?.proxy_uses().await? {
                let total = uses.entry(proxy).or_default();
                total.machines += used.machines;
                total.accounts += used.accounts;
            }
        }
        Ok(uses)
    }

    /// The machines of every user that reach the network through the proxy,
    /// with their owners.
    pub async fn proxy_machines(&self, id: &ProxyId) -> Result<Vec<(DeviceId, UserId)>, StorageError> {
        let stores = self.stores();
        let mut machines = Vec::new();
        for user in stores.users().await? {
            for device in stores.store_of(&user).await?.proxy_machines(id.clone()).await? {
                machines.push((device, user.clone()));
            }
        }
        Ok(machines)
    }

    /// The complete proxies, which an account may connect through.
    pub async fn proxy_choices(&self) -> Result<Vec<ProxyChoice>, StorageError> {
        let rows = self.stores().proxies().await?;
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
        let Some(row) = self.stores().proxy(id.clone()).await? else {
            return Ok(None);
        };
        Ok(self.open_proxy(&row.id, &row.config)?.config())
    }

    /// Runs `name`, which makes a machine connect through the proxy `id`,
    /// unless the proxy is gone or isn't complete, when it answers none. A
    /// removal of the proxy waits for it, and it for a removal, so that no
    /// machine names a proxy that is gone.
    pub async fn naming_proxy<T>(
        &self,
        id: &ProxyId,
        name: impl Future<Output = Result<T, StorageError>>,
    ) -> Result<Option<T>, StorageError> {
        let _naming = self.proxy_names().read().await;
        if self.proxy_config(id).await?.is_none() {
            return Ok(None);
        }
        name.await.map(Some)
    }

    /// The name of the proxy `id`; none for one that is gone.
    pub async fn proxy_name(&self, id: &ProxyId) -> Result<Option<String>, StorageError> {
        Ok(self.stores().proxy(id.clone()).await?.map(|row| row.name))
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
            .stores()
            .insert_proxy(id.clone(), NEW_NAME.to_owned(), self.seal_proxy(&id, &document)?)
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
        let accounts = self.proxy_uses().await?.get(&id).map_or(0, |used| used.accounts);
        loop {
            let row = self.stores().proxy(id.clone()).await?.ok_or(ProxyEditRefusal::Missing)?;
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
            let config = Some((row.config, self.seal_proxy(&id, &document)?));
            let row = match self.stores().update_proxy(id.clone(), name.clone(), config).await? {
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

    /// Removes the proxy unless a machine still names it.
    ///
    /// The machines are in their users' cores and the proxy in the server's
    /// records, which no one transaction holds: the removal waits for each
    /// machine that comes to name the proxy through
    /// [`naming_proxy`](Self::naming_proxy), and they for it.
    pub async fn delete_proxy(&self, id: ProxyId) -> Result<ProxyRemoval, StorageError> {
        let _removing = self.proxy_names().write().await;
        if self.stores().proxy(id.clone()).await?.is_none() {
            return Ok(ProxyRemoval::Missing);
        }
        if let Some(used) = self.proxy_uses().await?.get(&id) {
            return Ok(ProxyRemoval::InUse {
                accounts: used.accounts,
                machines: used.machines,
            });
        }
        Ok(match self.stores().delete_proxy(id).await? {
            true => ProxyRemoval::Removed,
            false => ProxyRemoval::Missing,
        })
    }

    /// The configuration of the proxy `id` that a test connects through,
    /// whether or not accounts may use it yet: none until it is complete.
    pub async fn proxy_to_test(&self, id: &ProxyId) -> Result<Option<(String, ProxyConfig)>, StorageError> {
        let Some(row) = self.stores().proxy(id.clone()).await? else {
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

    fn seal_proxy(&self, id: &ProxyId, document: &ProxyDocument) -> Result<Vec<u8>, StorageError> {
        // A document is strings, numbers and JSON objects, which always
        // serialize.
        let text = serde_json::to_vec(document).expect("a proxy's document serializes");
        Ok(self.proxy_key()?.seal(Row::Proxy(id), &text))
    }

    /// The key of the stores' proxies. Stores without one keep no proxy, so
    /// none is sealed or opened under it.
    fn proxy_key(&self) -> Result<&VaultKey, StorageError> {
        self.stores().proxy_key().ok_or(StorageError::Closed)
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
            .proxy_key()?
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
