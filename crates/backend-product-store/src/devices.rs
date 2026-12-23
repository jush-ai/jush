//! What the server keeps of each of a user's devices beside the core's record
//! of it: how the device came to be, the mark its page draws it by, whether it
//! is revoked once it stays offline, and when a machine the server runs last
//! booted.
//!
//! The core knows a device by its id alone, and every device of a server's
//! core has its row here. A row is written before the core's record and goes
//! before it, and [`ProductStore::settle`] puts right what a crash between the
//! two left. The row without a record of a paired computer or an account's
//! machine goes; the user's Cloud keeps its id, and gets its record at its next
//! use. A record without a row is of a device being removed, and goes.

use std::collections::BTreeSet;

use jush_core_store::StorageError;
use jush_core_store::columns::{decode, instant};
use jush_core_store::devices::new_device_id;
use jush_shared_types::Timestamp;
use jush_web_api_protocol::devices::{DeviceLogo, DeviceMark};
use jush_web_api_protocol::ids::DeviceId;
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::store::ProductStore;

/// How a device came to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceOrigin {
    /// A computer the user paired.
    Paired,
    /// The user's Cloud.
    Cloud,
    /// The Subscriptions machine, in the core of the instance's master
    /// (`crates/backend-cloud/src/lib.rs`).
    Subscriptions,
    /// The machine of one of the user's subscription accounts.
    Account,
}

impl DeviceOrigin {
    /// Its name in the `devices.origin` column.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Paired => "paired",
            Self::Cloud => "cloud",
            Self::Subscriptions => "subscriptions",
            Self::Account => "account",
        }
    }

    fn parse(text: &str) -> Result<Self, String> {
        match text {
            "paired" => Ok(Self::Paired),
            "cloud" => Ok(Self::Cloud),
            "subscriptions" => Ok(Self::Subscriptions),
            "account" => Ok(Self::Account),
            other => Err(format!("unknown device origin {other}")),
        }
    }
}

/// A `devices` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProductDevice {
    pub id: DeviceId,
    pub origin: DeviceOrigin,
    /// When a paired device's runner was paired, a new runner in the place of
    /// another included; when another device was first used.
    pub added_at: Timestamp,
    /// The logo a paired device's number was drawn for and that number; none
    /// before its runner first connected, and for a device nobody paired.
    pub mark: Option<DeviceMark>,
    /// Whether it is revoked once it has been offline for a while.
    pub ephemeral: bool,
    /// When its machine last completed a boot, which its lifetime cap counts
    /// from; none for a paired device.
    pub booted_at: Option<Timestamp>,
}

const DEVICE_COLUMNS: &str = "id, origin, added_at, logo, mark_number, ephemeral, booted_at";

impl ProductStore {
    /// The device `id`.
    pub async fn device(&self, id: DeviceId) -> Result<Option<ProductDevice>, StorageError> {
        self.call(move |connection, _| device_by_id(connection, &id)).await
    }

    /// The user's devices, each by its row: the paired ones, that paired first
    /// first, then the Cloud. The machines that run subscription accounts are
    /// in no one's devices.
    pub async fn devices(&self) -> Result<Vec<ProductDevice>, StorageError> {
        self.call(|connection, _| {
            connection
                .prepare_cached(&format!(
                    "SELECT {DEVICE_COLUMNS} FROM devices WHERE origin IN ('paired', 'cloud')
                     ORDER BY origin = 'cloud', added_at, id"
                ))?
                .query_map([], |row| Ok(device_row(row)))?
                .map(|row| row?)
                .collect()
        })
        .await
    }

    /// The user's Cloud, known without a read: none before its first use.
    pub fn cloud(&self) -> Option<DeviceId> {
        self.cloud.get().cloned()
    }

    /// The user's Cloud, whose id is drawn on its first use: concurrent first
    /// uses find the same one.
    pub async fn cloud_or_new(&self) -> Result<DeviceId, StorageError> {
        if let Some(cloud) = self.cloud() {
            return Ok(cloud);
        }
        let cloud = self
            .call(|connection, now| {
                connection.execute(
                    "INSERT INTO devices (id, origin, added_at) VALUES (?1, 'cloud', ?2) ON CONFLICT DO NOTHING",
                    params![new_device_id().as_str(), now.as_millisecond()],
                )?;
                Ok(cloud(connection)?.expect("the Cloud was just inserted, or was there"))
            })
            .await?;
        Ok(self.cloud.get_or_init(|| cloud).clone())
    }

    /// A runner was paired as `id`, a new device or the one whose runner it
    /// takes the place of: it is paired now, and has no number until it
    /// connected.
    pub async fn pair_device(&self, id: DeviceId, ephemeral: bool) -> Result<(), StorageError> {
        self.call(move |connection, now| {
            connection.execute(
                "INSERT OR REPLACE INTO devices (id, origin, added_at, ephemeral) VALUES (?1, 'paired', ?2, ?3)",
                params![id.as_str(), now.as_millisecond(), ephemeral],
            )?;
            Ok(())
        })
        .await
    }

    /// The runner paired as the new device `id` went away before it held its
    /// token: the row goes.
    pub async fn unpair_device(&self, id: DeviceId) -> Result<(), StorageError> {
        self.call(move |connection, _| {
            connection.execute("DELETE FROM devices WHERE id = ?1", [id.as_str()])?;
            Ok(())
        })
        .await
    }

    /// The runner of `device` reported a system whose logo is `logo`: a paired
    /// device draws one more than the highest number among the user's others of
    /// that logo, unless its number was drawn for it already. Answers whether
    /// its mark changed.
    pub async fn mark_device(&self, device: DeviceId, logo: DeviceLogo) -> Result<bool, StorageError> {
        self.call(move |connection, _| {
            let changed = connection.execute(
                "UPDATE devices SET logo = ?2, mark_number =
                   (SELECT COALESCE(MAX(mark_number), 0) + 1 FROM devices WHERE id <> ?1 AND logo = ?2)
                 WHERE id = ?1 AND origin = 'paired' AND logo IS NOT ?2",
                params![device.as_str(), logo.to_string()],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    /// The machine `device`, of `origin`, completed a boot now.
    pub async fn record_device_boot(&self, device: DeviceId, origin: DeviceOrigin) -> Result<(), StorageError> {
        self.call(move |connection, now| {
            connection.execute(
                "INSERT INTO devices (id, origin, added_at, booted_at) VALUES (?1, ?2, ?3, ?3)
                 ON CONFLICT (id) DO UPDATE SET booted_at = excluded.booted_at",
                params![device.as_str(), origin.as_str(), now.as_millisecond()],
            )?;
            Ok(())
        })
        .await
    }
}

/// The user's Cloud, once its first use drew its id.
pub(crate) fn cloud(connection: &Connection) -> Result<Option<DeviceId>, StorageError> {
    connection
        .query_row("SELECT id FROM devices WHERE origin = 'cloud'", [], |row| row.get::<_, String>(0))
        .optional()?
        .map(|id| decode("devices", "id", DeviceId::try_from(id)))
        .transpose()
}

/// Drops the row of each paired computer and each account's machine that is
/// none of `devices`, the core's, with its port forwards.
pub(crate) fn settle(connection: &Connection, devices: &BTreeSet<DeviceId>) -> Result<(), StorageError> {
    let kept: Vec<String> = connection
        .prepare("SELECT id FROM devices WHERE origin IN ('paired', 'account')")?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    for id in kept {
        if !devices.iter().any(|device| device.as_str() == id) {
            crate::port_forwards::remove_device(connection, &id)?;
            connection.execute("DELETE FROM devices WHERE id = ?1", [&id])?;
        }
    }
    Ok(())
}

fn device_by_id(connection: &Connection, id: &DeviceId) -> Result<Option<ProductDevice>, StorageError> {
    connection
        .prepare_cached(&format!("SELECT {DEVICE_COLUMNS} FROM devices WHERE id = ?1"))?
        .query_row([id.as_str()], |row| Ok(device_row(row)))
        .optional()?
        .transpose()
}

fn device_row(row: &Row<'_>) -> Result<ProductDevice, StorageError> {
    const TABLE: &str = "devices";
    let logo = row
        .get::<_, Option<String>>("logo")?
        .map(|logo| decode(TABLE, "logo", logo.parse::<DeviceLogo>()))
        .transpose()?;
    let number: Option<u32> = row.get("mark_number")?;
    Ok(ProductDevice {
        id: decode(TABLE, "id", DeviceId::try_from(row.get::<_, String>("id")?))?,
        origin: decode(TABLE, "origin", DeviceOrigin::parse(&row.get::<_, String>("origin")?))?,
        added_at: instant(row, TABLE, "added_at")?,
        mark: logo.map(|logo| DeviceMark { logo, number }),
        ephemeral: row.get("ephemeral")?,
        booted_at: match row.get::<_, Option<i64>>("booted_at")? {
            Some(_) => Some(instant(row, TABLE, "booted_at")?),
            None => None,
        },
    })
}
