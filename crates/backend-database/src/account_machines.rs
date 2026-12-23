//! The machines the server runs for the CLIs of subscription accounts
//! (`crates/backend-cloud/src/lib.rs`): which they are, whose core holds each,
//! and the proxy one connects through.

use jush_shared_types::Timestamp;
use jush_web_api_protocol::ids::{DeviceId, ProxyId, UserId};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};

use super::StorageError;
use super::columns::{decode, instant};
use super::control::ControlService;

/// Which machine of accounts it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AccountMachineKind {
    /// The Subscriptions machine, which any user's account may be on.
    Subscriptions,
    /// The machine of one account.
    Account,
}

impl AccountMachineKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Subscriptions => "subscriptions",
            Self::Account => "account",
        }
    }

    fn parse(text: &str) -> Result<Self, String> {
        match text {
            "subscriptions" => Ok(Self::Subscriptions),
            "account" => Ok(Self::Account),
            other => Err(format!("unknown machine {other}")),
        }
    }
}

/// An `account_machines` row, with the user whose core holds its device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountMachine {
    pub device: DeviceId,
    pub owner: UserId,
    pub kind: AccountMachineKind,
    /// The proxy it reaches the network through alone, from its next start;
    /// none for one that connects from the server.
    pub proxy: Option<ProxyId>,
    /// When it last completed a boot, which its lifetime cap counts from.
    pub booted_at: Option<Timestamp>,
}

const MACHINES: &str = "SELECT m.device_id, o.user_id, m.kind, m.proxy_id, m.booted_at
  FROM account_machines m JOIN device_owners o ON o.device_id = m.device_id";

impl ControlService {
    /// Every machine of accounts.
    pub async fn account_machines(&self) -> Result<Vec<AccountMachine>, StorageError> {
        self.call(move |connection, _| {
            connection
                .prepare_cached(&format!("{MACHINES} ORDER BY m.device_id"))?
                .query_map([], |row| Ok(machine_row(row)))?
                .map(|row| row?)
                .collect()
        })
        .await
    }

    /// The Subscriptions machine, which is `device`, in `master`'s core, when
    /// there was none. It has no token until it boots.
    pub async fn subscriptions_machine_or_add(
        &self,
        device: DeviceId,
        master: UserId,
    ) -> Result<AccountMachine, StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            let found = one(&transaction, "m.kind = 'subscriptions'", [])?;
            let machine = match found {
                Some(machine) => machine,
                None => add(&transaction, device, master, AccountMachineKind::Subscriptions, None)?,
            };
            transaction.commit()?;
            Ok(machine)
        })
        .await
    }

    /// Adds `device` as the machine of an account of `owner`'s that connects
    /// through `proxy`, none for the server; none when that proxy is gone. It
    /// has no token until it boots.
    pub async fn add_account_machine(
        &self,
        device: DeviceId,
        owner: UserId,
        proxy: Option<ProxyId>,
    ) -> Result<Option<AccountMachine>, StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            if !stands(&transaction, proxy.as_ref())? {
                return Ok(None);
            }
            let machine = add(&transaction, device, owner, AccountMachineKind::Account, proxy)?;
            transaction.commit()?;
            Ok(Some(machine))
        })
        .await
    }

    /// Has the account's machine `device` connect through `proxy` from its next
    /// start, none for the server; false when that proxy or the machine is
    /// gone.
    pub async fn set_account_machine_proxy(
        &self,
        device: DeviceId,
        proxy: Option<ProxyId>,
    ) -> Result<bool, StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            if !stands(&transaction, proxy.as_ref())? {
                return Ok(false);
            }
            let changed = transaction.execute(
                "UPDATE account_machines SET proxy_id = ?2 WHERE device_id = ?1 AND kind = 'account'",
                params![device.as_str(), proxy.as_ref().map(ProxyId::as_str)],
            )?;
            transaction.commit()?;
            Ok(changed == 1)
        })
        .await
    }

    /// The machine `device` completed a boot now. Answers when.
    pub async fn record_account_machine_boot(&self, device: DeviceId) -> Result<Timestamp, StorageError> {
        self.call(move |connection, now| {
            connection.execute(
                "UPDATE account_machines SET booted_at = ?2 WHERE device_id = ?1",
                params![device.as_str(), now.as_millisecond()],
            )?;
            Ok(now)
        })
        .await
    }

    /// Forgets the machine `device`, whose token opens nothing from then on.
    pub async fn remove_account_machine(&self, device: DeviceId) -> Result<(), StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            transaction.execute("DELETE FROM account_machines WHERE device_id = ?1", [device.as_str()])?;
            transaction.execute("DELETE FROM device_owners WHERE device_id = ?1", [device.as_str()])?;
            transaction.commit()?;
            Ok(())
        })
        .await
    }
}

/// Whether `proxy` is there to connect through; the server always is.
fn stands(connection: &Connection, proxy: Option<&ProxyId>) -> Result<bool, StorageError> {
    let Some(proxy) = proxy else {
        return Ok(true);
    };
    Ok(connection.query_row("SELECT EXISTS (SELECT 1 FROM proxies WHERE id = ?1)", [proxy.as_str()], |row| {
        row.get(0)
    })?)
}

fn add(
    transaction: &Transaction<'_>,
    device: DeviceId,
    owner: UserId,
    kind: AccountMachineKind,
    proxy: Option<ProxyId>,
) -> Result<AccountMachine, StorageError> {
    transaction.execute(
        "INSERT INTO device_owners (device_id, user_id) VALUES (?1, ?2)",
        params![device.as_str(), owner.as_str()],
    )?;
    transaction.execute(
        "INSERT INTO account_machines (device_id, kind, proxy_id) VALUES (?1, ?2, ?3)",
        params![device.as_str(), kind.as_str(), proxy.as_ref().map(ProxyId::as_str)],
    )?;
    Ok(AccountMachine {
        device,
        owner,
        kind,
        proxy,
        booted_at: None,
    })
}

fn one(
    connection: &Connection,
    condition: &str,
    values: impl rusqlite::Params,
) -> Result<Option<AccountMachine>, StorageError> {
    connection
        .prepare_cached(&format!("{MACHINES} WHERE {condition}"))?
        .query_row(values, |row| Ok(machine_row(row)))
        .optional()?
        .transpose()
}

fn machine_row(row: &Row<'_>) -> Result<AccountMachine, StorageError> {
    const TABLE: &str = "account_machines";
    Ok(AccountMachine {
        device: decode(TABLE, "device_id", DeviceId::try_from(row.get::<_, String>("device_id")?))?,
        owner: decode("device_owners", "user_id", UserId::try_from(row.get::<_, String>("user_id")?))?,
        kind: decode(TABLE, "kind", AccountMachineKind::parse(&row.get::<_, String>("kind")?))?,
        proxy: row
            .get::<_, Option<String>>("proxy_id")?
            .map(|id| decode(TABLE, "proxy_id", ProxyId::try_from(id)))
            .transpose()?,
        booted_at: match row.get::<_, Option<i64>>("booted_at")? {
            Some(_) => Some(instant(row, TABLE, "booted_at")?),
            None => None,
        },
    })
}
