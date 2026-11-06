//! The server's proxies, the ways out to the internet that subscription
//! accounts' machines may reach the network through alone.
//!
//! - A proxy's row, with its configuration still sealed, as the server's
//!   control database keeps it (`crates/backend-database/src/proxies.rs`)
//!   and the vault reads it through its stores
//!   (`crates/core-providers/src/vault/proxies.rs`).
//! - What a user's core holds of them: its account machines, each naming
//!   the proxy it connects through.

use std::collections::HashMap;

use jush_shared_types::Timestamp;
use jush_web_api_protocol::ids::{DeviceId, ProxyId};

use super::StorageError;
use super::columns::decode;
use super::store::CoreStore;

/// A `proxies` row, with its configuration still sealed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyRow {
    pub id: ProxyId,
    pub name: String,
    pub config: Vec<u8>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// Why a proxy's change was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyRefusal {
    /// Another proxy has the name, in any case.
    NameTaken(String),
    /// No proxy has the id.
    Missing,
    /// The configuration is no longer the one the change was made from:
    /// another change stored first.
    Stale,
}

/// The user's machines that connect through proxies: how many of them name
/// each, and how many of those an account names.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProxyUse {
    pub machines: u32,
    pub accounts: u32,
}

impl CoreStore {
    /// How the user's machines use each proxy one of them names.
    pub async fn proxy_uses(&self) -> Result<HashMap<ProxyId, ProxyUse>, StorageError> {
        self.call(move |connection, _| {
            let mut statement = connection.prepare_cached(
                "SELECT d.proxy_id, count(*),
                   (SELECT count(*) FROM provider_credentials c JOIN devices a ON a.id = c.machine_id
                      WHERE a.proxy_id = d.proxy_id)
                 FROM devices d WHERE d.proxy_id IS NOT NULL GROUP BY d.proxy_id",
            )?;
            let mut rows = statement.query([])?;
            let mut uses = HashMap::new();
            while let Some(row) = rows.next()? {
                let proxy = decode("devices", "proxy_id", ProxyId::try_from(row.get::<_, String>(0)?))?;
                uses.insert(
                    proxy,
                    ProxyUse {
                        machines: row.get(1)?,
                        accounts: row.get(2)?,
                    },
                );
            }
            Ok(uses)
        })
        .await
    }

    /// The user's machines that reach the network through the proxy.
    pub async fn proxy_machines(&self, id: ProxyId) -> Result<Vec<DeviceId>, StorageError> {
        self.call(move |connection, _| {
            connection
                .prepare_cached("SELECT id FROM devices WHERE proxy_id = ?1")?
                .query_map([id.as_str()], |row| row.get::<_, String>(0))?
                .map(|id| decode("devices", "id", DeviceId::try_from(id?)))
                .collect()
        })
        .await
    }
}
