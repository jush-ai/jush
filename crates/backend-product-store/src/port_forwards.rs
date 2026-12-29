//! The user's port forwards, which the server gives the user's core to run
//! (`crates/core/src/port_forwards.rs`).
//!
//! A record holds a forward's:
//!
//! - Listen On device and port;
//! - Connect To device, none until chosen, and address;
//! - switch.
//!
//! What a forward does now is its Listen On runner's to say, not a record's.
//! A forward goes with either of its devices.

use std::collections::BTreeSet;

use jush_core_store::StorageError;
use jush_core_store::columns::{decode, instant};
use jush_shared_types::Timestamp;
use jush_web_api_protocol::ids::{DeviceId, PortForwardId};
use jush_web_api_protocol::port_forwards::{DEFAULT_ADDRESS, DEFAULT_PORT, ForwardAddress, PortForwardPatch};
use rusqlite::{Connection, OptionalExtension as _, Row, params};

use crate::store::ProductStore;

const TABLE: &str = "port_forwards";

/// A `port_forwards` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortForwardRecord {
    pub id: PortForwardId,
    pub listen_device: DeviceId,
    pub listen_port: u16,
    pub connect_device: Option<DeviceId>,
    pub connect_address: ForwardAddress,
    pub enabled: bool,
    pub created_at: Timestamp,
}

/// Why a forward was not stored.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PortForwardRefusal {
    #[error("No such port forward")]
    NotFound,
    /// A device that is not one of the user's devices.
    #[error("No such device")]
    NoSuchDevice,
    /// It would listen on a restricted device, whose programs would then
    /// reach another one.
    #[error("Restricted devices cannot listen on port forwards")]
    RestrictedListenDevice,
}

/// What a change answers: the forward as stored, or why it was not.
pub type Stored = Result<PortForwardRecord, PortForwardRefusal>;

const COLUMNS: &str = "id, listen_device_id, listen_port, connect_device_id, connect_address, enabled, created_at";

impl ProductStore {
    /// The user's forwards, oldest first.
    pub async fn port_forwards(&self) -> Result<Vec<PortForwardRecord>, StorageError> {
        self.call(|connection, _| {
            connection
                .prepare_cached(&format!("SELECT {COLUMNS} FROM port_forwards ORDER BY created_at, id"))?
                .query_map([], |row| Ok(record(row)))?
                .map(|row| row?)
                .collect()
        })
        .await
    }

    /// Makes a forward from its defaults, on, listening on `first_device` on
    /// port 8080 or the next port none of the user's forwards there uses,
    /// connecting to `localhost:11434` on no device yet, with `patch` over
    /// them. None of `restricted` may listen.
    pub async fn create_port_forward(
        &self,
        first_device: DeviceId,
        patch: PortForwardPatch,
        restricted: BTreeSet<DeviceId>,
    ) -> Result<Stored, StorageError> {
        self.call(move |connection, now| {
            let transaction = connection.transaction()?;
            let listen_device = patch.listen_device.unwrap_or(first_device);
            let listen_port = match patch.listen_port {
                Some(port) => port,
                None => {
                    let used: Vec<i64> = transaction
                        .prepare_cached("SELECT listen_port FROM port_forwards WHERE listen_device_id = ?1")?
                        .query_map([listen_device.as_str()], |row| row.get(0))?
                        .collect::<Result<_, _>>()?;
                    (DEFAULT_PORT..=u16::MAX)
                        .find(|port| !used.contains(&i64::from(*port)))
                        .unwrap_or(DEFAULT_PORT)
                }
            };
            let forward = PortForwardRecord {
                id: PortForwardId::try_from(format!("fwd-{}", uuid::Uuid::new_v4().simple())).expect("a generated id is nonempty"),
                listen_device,
                listen_port,
                connect_device: patch.connect_device.flatten(),
                connect_address: patch.connect_address.unwrap_or_else(|| {
                    ForwardAddress::try_from(DEFAULT_ADDRESS.to_owned()).expect("the default address is one")
                }),
                enabled: patch.enabled.unwrap_or(true),
                created_at: now,
            };
            if !has_devices(&transaction, &forward)? {
                return Ok(Err(PortForwardRefusal::NoSuchDevice));
            }
            if restricted.contains(&forward.listen_device) {
                return Ok(Err(PortForwardRefusal::RestrictedListenDevice));
            }
            transaction.execute(
                "INSERT INTO port_forwards (id, listen_device_id, listen_port, connect_device_id, connect_address, enabled, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    forward.id.as_str(),
                    forward.listen_device.as_str(),
                    forward.listen_port,
                    forward.connect_device.as_ref().map(DeviceId::as_str),
                    forward.connect_address.as_str(),
                    forward.enabled,
                    forward.created_at.as_millisecond(),
                ],
            )?;
            transaction.commit()?;
            Ok(Ok(forward))
        })
        .await
    }

    /// Changes the forward `id` by `patch`. One that listens on a device of
    /// `restricted` can only be turned off, or changed while it is off.
    pub async fn change_port_forward(
        &self,
        id: PortForwardId,
        patch: PortForwardPatch,
        restricted: BTreeSet<DeviceId>,
    ) -> Result<Stored, StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            let Some(kept) = by_id(&transaction, &id)? else {
                return Ok(Err(PortForwardRefusal::NotFound));
            };
            let listens_elsewhere = patch.listen_device.is_some();
            let forward = PortForwardRecord {
                listen_device: patch.listen_device.unwrap_or(kept.listen_device),
                listen_port: patch.listen_port.unwrap_or(kept.listen_port),
                connect_device: patch.connect_device.unwrap_or(kept.connect_device),
                connect_address: patch.connect_address.unwrap_or(kept.connect_address),
                enabled: patch.enabled.unwrap_or(kept.enabled),
                id: kept.id,
                created_at: kept.created_at,
            };
            if !has_devices(&transaction, &forward)? {
                return Ok(Err(PortForwardRefusal::NoSuchDevice));
            }
            if (forward.enabled || listens_elsewhere) && restricted.contains(&forward.listen_device) {
                return Ok(Err(PortForwardRefusal::RestrictedListenDevice));
            }
            transaction.execute(
                "UPDATE port_forwards SET listen_device_id = ?2, listen_port = ?3, connect_device_id = ?4,
                   connect_address = ?5, enabled = ?6
                 WHERE id = ?1",
                params![
                    forward.id.as_str(),
                    forward.listen_device.as_str(),
                    forward.listen_port,
                    forward.connect_device.as_ref().map(DeviceId::as_str),
                    forward.connect_address.as_str(),
                    forward.enabled,
                ],
            )?;
            transaction.commit()?;
            Ok(Ok(forward))
        })
        .await
    }

    /// Turns off the forwards that listen on `device`; whether any was on.
    pub async fn turn_off_port_forwards(&self, device: DeviceId) -> Result<bool, StorageError> {
        self.call(move |connection, _| {
            let off = "UPDATE port_forwards SET enabled = 0 WHERE listen_device_id = ?1 AND enabled = 1";
            Ok(connection.execute(off, [device.as_str()])? > 0)
        })
        .await
    }

    /// Removes the forward `id`; false when the user has none of that id.
    pub async fn remove_port_forward(&self, id: PortForwardId) -> Result<bool, StorageError> {
        self.call(move |connection, _| Ok(connection.execute("DELETE FROM port_forwards WHERE id = ?1", [id.as_str()])? > 0))
            .await
    }
}

/// Removes the forwards of which `device`, which is being removed, is an end.
pub(crate) fn remove_device(connection: &Connection, device: &str) -> Result<(), StorageError> {
    connection.execute(
        "DELETE FROM port_forwards WHERE listen_device_id = ?1 OR connect_device_id = ?1",
        [device],
    )?;
    Ok(())
}

fn by_id(connection: &Connection, id: &PortForwardId) -> Result<Option<PortForwardRecord>, StorageError> {
    connection
        .prepare_cached(&format!("SELECT {COLUMNS} FROM port_forwards WHERE id = ?1"))?
        .query_row([id.as_str()], |row| Ok(record(row)))
        .optional()?
        .transpose()
}

/// Whether the ends of `forward` are devices the user's pages list, never a
/// machine that runs subscription accounts.
fn has_devices(connection: &Connection, forward: &PortForwardRecord) -> Result<bool, StorageError> {
    for device in std::iter::once(&forward.listen_device).chain(forward.connect_device.as_ref()) {
        let listed: bool = connection
            .prepare_cached("SELECT EXISTS (SELECT 1 FROM devices WHERE id = ?1 AND origin IN ('paired', 'cloud'))")?
            .query_row([device.as_str()], |row| row.get(0))?;
        if !listed {
            return Ok(false);
        }
    }
    Ok(true)
}

fn record(row: &Row<'_>) -> Result<PortForwardRecord, StorageError> {
    Ok(PortForwardRecord {
        id: decode(TABLE, "id", PortForwardId::try_from(row.get::<_, String>("id")?))?,
        listen_device: decode(TABLE, "listen_device_id", DeviceId::try_from(row.get::<_, String>("listen_device_id")?))?,
        listen_port: decode(TABLE, "listen_port", u16::try_from(row.get::<_, i64>("listen_port")?))?,
        connect_device: row
            .get::<_, Option<String>>("connect_device_id")?
            .map(|id| decode(TABLE, "connect_device_id", DeviceId::try_from(id)))
            .transpose()?,
        connect_address: decode(TABLE, "connect_address", ForwardAddress::try_from(row.get::<_, String>("connect_address")?))?,
        enabled: row.get("enabled")?,
        created_at: instant(row, TABLE, "created_at")?,
    })
}
