//! The server's proxies, the ways out to the internet that subscription
//! accounts' machines may reach the network through alone, each with its
//! configuration sealed. The account machines that connect through one are
//! in their users' records, so no row here knows them.

use jush_shared_types::Timestamp;
use jush_web_api_protocol::ids::ProxyId;
use rusqlite::{Connection, OptionalExtension, Row, params};

use super::StorageError;
use super::columns::{decode, instant};
use super::control::ControlService;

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

const PROXY_COLUMNS: &str = "id, name, config, created_at, updated_at";

impl ControlService {
    /// Every proxy, in the order of their names.
    pub async fn proxies(&self) -> Result<Vec<ProxyRow>, StorageError> {
        self.call(move |connection, _| {
            let mut statement =
                connection.prepare_cached(&format!("SELECT {PROXY_COLUMNS} FROM proxies ORDER BY name, id"))?;
            let mut rows = statement.query([])?;
            let mut proxies = Vec::new();
            while let Some(row) = rows.next()? {
                proxies.push(proxy_row(row)?);
            }
            Ok(proxies)
        })
        .await
    }

    pub async fn proxy(&self, id: ProxyId) -> Result<Option<ProxyRow>, StorageError> {
        self.call(move |connection, _| proxy_in(connection, &id)).await
    }

    /// Stores a new proxy, sealed for `id`, named `name` or, when another has
    /// that name, `name` with the first number from 2 that makes it unique.
    pub async fn insert_proxy(&self, id: ProxyId, name: String, config: Vec<u8>) -> Result<ProxyRow, StorageError> {
        self.call(move |connection, now| {
            let transaction = connection.transaction()?;
            let mut chosen = name.clone();
            let mut number = 2;
            while taken(&transaction, &chosen, &id)? {
                chosen = format!("{name} {number}");
                number += 1;
            }
            transaction.execute(
                "INSERT INTO proxies (id, name, config, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?4)",
                params![id.as_str(), chosen, config, now.as_millisecond()],
            )?;
            let row = proxy_in(&transaction, &id)?.ok_or(StorageError::Corrupt {
                table: "proxies",
                column: "id",
                reason: "a proxy just stored was not found".into(),
            })?;
            transaction.commit()?;
            Ok(row)
        })
        .await
    }

    /// Changes the proxy's name and its sealed configuration, each when
    /// given. The configuration is a `(read, new)` pair: it is replaced only
    /// while the row still holds `read`, as every seal has a nonce of its
    /// own, so a change made from a configuration another change has since
    /// replaced is refused rather than dropping that other change.
    pub async fn update_proxy(
        &self,
        id: ProxyId,
        name: Option<String>,
        config: Option<(Vec<u8>, Vec<u8>)>,
    ) -> Result<Result<ProxyRow, ProxyRefusal>, StorageError> {
        self.call(move |connection, now| {
            let transaction = connection.transaction()?;
            if proxy_in(&transaction, &id)?.is_none() {
                return Ok(Err(ProxyRefusal::Missing));
            }
            if let Some(name) = &name {
                if taken(&transaction, name, &id)? {
                    return Ok(Err(ProxyRefusal::NameTaken(name.clone())));
                }
                transaction.execute("UPDATE proxies SET name = ?2 WHERE id = ?1", params![id.as_str(), name])?;
            }
            if let Some((read, config)) = &config {
                let replaced = transaction.execute(
                    "UPDATE proxies SET config = ?2 WHERE id = ?1 AND config = ?3",
                    params![id.as_str(), config, read],
                )?;
                if replaced == 0 {
                    return Ok(Err(ProxyRefusal::Stale));
                }
            }
            transaction.execute(
                "UPDATE proxies SET updated_at = ?2 WHERE id = ?1",
                params![id.as_str(), now.as_millisecond()],
            )?;
            let row = proxy_in(&transaction, &id)?.ok_or(ProxyRefusal::Missing);
            transaction.commit()?;
            Ok(row)
        })
        .await
    }

    /// Removes the proxy; false when there was none.
    pub async fn delete_proxy(&self, id: ProxyId) -> Result<bool, StorageError> {
        self.call(move |connection, _| {
            Ok(connection.execute(
                "DELETE FROM proxies WHERE id = ?1
                   AND NOT EXISTS (SELECT 1 FROM account_machines WHERE proxy_id = ?1)",
                [id.as_str()],
            )? == 1)
        })
        .await
    }
}

/// Whether a proxy other than `id` has `name`, in any case.
fn taken(connection: &Connection, name: &str, id: &ProxyId) -> Result<bool, StorageError> {
    Ok(connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM proxies WHERE name = ?1 AND id <> ?2)",
        params![name, id.as_str()],
        |row| row.get(0),
    )?)
}

fn proxy_in(connection: &Connection, id: &ProxyId) -> Result<Option<ProxyRow>, StorageError> {
    connection
        .prepare_cached(&format!("SELECT {PROXY_COLUMNS} FROM proxies WHERE id = ?1"))?
        .query_row([id.as_str()], |row| Ok(proxy_row(row)))
        .optional()?
        .transpose()
}

fn proxy_row(row: &Row<'_>) -> Result<ProxyRow, StorageError> {
    Ok(ProxyRow {
        id: decode("proxies", "id", ProxyId::try_from(row.get::<_, String>("id")?))?,
        name: row.get("name")?,
        config: row.get("config")?,
        created_at: instant(row, "proxies", "created_at")?,
        updated_at: instant(row, "proxies", "updated_at")?,
    })
}
