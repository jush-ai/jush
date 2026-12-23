//! Device records.
//!
//! A device is an id that whoever runs the core chose, with three settings of
//! its program (its name, what it says about the device and its route) and
//! what the device's runner last reported. Naming one makes its record
//! ([`CoreStore::add_device`]). What else a program keeps of a device, such as
//! when a person paired it, is the program's.
//!
//! Whether a device is online is its runner connection's, not a record's.

use jush_runner_protocol::pairs::PairRoute;
use jush_runner_protocol::wire::{AutostartUnavailable, DeviceArtifact, Elevation, Hardware, OperatingSystem, RunnerPlatform};
use jush_shared_types::Timestamp;
use jush_web_api_protocol::devices::DeviceRoute;
use jush_web_api_protocol::ids::{ConversationId, DeviceId, ProxyId};
use jush_web_api_protocol::storage::DeviceStorageReport;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

use rusqlite::{Connection, OptionalExtension, Row, params};

use super::StorageError;
use super::tokens::TokenHash;
use super::columns::{decode, instant, json, to_json};
use super::store::CoreStore;
use super::conversation_index::{advance_context, raise_devices_revision};
use super::selection::settle_home;

/// What a device's deletion removed with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceRemoval {
    /// The conversations the device's removal changed: those that ran on
    /// it, which keep their directories there, where they no longer run,
    /// and those it was attached to, each once.
    pub conversations: Vec<ConversationId>,
    /// The conversations that recorded commands running on the device, which
    /// the removal's cascade forgot in the control database's index of them.
    pub running: Vec<ConversationId>,
}

/// A device as a change left it, and the conversations whose execution
/// context the change advanced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedDevice {
    pub device: DeviceRecord,
    pub conversations: Vec<ConversationId>,
}

/// A `devices` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceRecord {
    pub id: DeviceId,
    /// The name its agents and its user call it by, its id until the program
    /// names it.
    pub name: String,
    /// What the program says about it beside its system, a sentence the
    /// agents that work there read.
    pub about: Option<String>,
    /// How bytes between it and another device, or a page, may go.
    pub route: DeviceRoute,
    pub added_at: Timestamp,
    pub last_seen_at: Option<Timestamp>,
    /// The platform its runner last reported; Linux until its runner first
    /// connected, unless whoever added it knows another.
    pub platform: RunnerPlatform,
    /// The home its runner last reported, or the one whoever added it knows
    /// it has; none before (`crates/core-store/src/selection.rs`).
    pub home: Option<String>,
    /// What its runner last reported its artifact cache holds
    /// (`crates/runner-command-packages/src/cache.rs`).
    pub installed: Vec<DeviceArtifact>,
    /// What its runner last reported as it connected; none before its runner
    /// first connected.
    pub report: Option<RunnerReport>,
    /// Which machine that runs subscription accounts it is; none for a
    /// device a conversation may run on.
    pub machine: Option<ManagedMachine>,
    /// The proxy an account's machine reaches the network through alone;
    /// none for one that connects from the server, and for every other
    /// device.
    pub proxy: Option<ProxyId>,
}

/// What a device's runner reports of its machine and of itself as it
/// connects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, garde::Validate)]
#[serde(rename_all = "camelCase")]
#[garde(allow_unvalidated)]
pub struct RunnerReport {
    pub os: OperatingSystem,
    /// The runner release, such as `0.1.16`.
    pub version: String,
    /// The instance the runner named: a number each start of the runner draws
    /// (`crates/runner/src/connection/kept.rs`). None from a runner that
    /// connected last before it named one.
    pub instance: Option<u64>,
    /// The machine; none from a runner that connected last before it
    /// reported it.
    pub hardware: Option<Hardware>,
    /// Why the device will not start its runner by itself after a restart
    /// (`crates/runner/src/autostart.rs`); none when it does.
    pub autostart_unavailable: Option<AutostartUnavailable>,
    /// Whether its Windows runner runs elevated
    /// (`crates/runner/src/elevation.rs`); none on another system.
    pub elevation: Option<Elevation>,
}

impl DeviceRecord {
    /// Whether a conversation may run on the device: neither the
    /// Subscriptions machine nor an account's, whose records are a user's
    /// though they are in no one's devices (`crates/backend-cloud/src/lib.rs`).
    pub fn is_device(&self) -> bool {
        self.machine.is_none()
    }

    /// The operating system its runner last reported.
    pub fn os(&self) -> Option<&OperatingSystem> {
        self.report.as_ref().map(|report| &report.os)
    }

    /// How its runner and `other`'s may talk (`crates/runner-direct/src/pairs.rs`):
    /// through the relay only when either is Relay Only; directly unmeasured
    /// when either prefers P2P; otherwise directly once a measurement finds
    /// it no worse.
    pub fn pair_route(&self, other: &DeviceRecord) -> PairRoute {
        let both = [self.route, other.route];
        if both.contains(&DeviceRoute::Server) {
            PairRoute::Relay
        } else if both.contains(&DeviceRoute::Direct) {
            PairRoute::Direct
        } else {
            PairRoute::Automatic
        }
    }
}

/// A machine that runs subscription accounts
/// (`crates/backend-cloud/src/lib.rs`): the Subscriptions machine, whose
/// record belongs to the instance's master; or the machine of one account,
/// whose record belongs to the user who signed it in. Neither is in a user's
/// devices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ManagedMachine {
    Subscriptions,
    Account,
}

impl ManagedMachine {
    /// Its name in the `devices.machine` column.
    pub fn as_str(self) -> &'static str {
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

/// What a new device's record starts with beside its id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewDevice {
    /// Its name; none for its id.
    pub name: Option<String>,
    pub about: Option<String>,
    pub route: Option<DeviceRoute>,
    pub platform: Option<RunnerPlatform>,
    /// The home it is expected to have until its runner reports one.
    pub home: Option<String>,
}

/// What a change of a device sets: each field that is present.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceChange {
    pub name: Option<String>,
    /// The sentence about it, or none for no sentence.
    pub about: Option<Option<String>>,
    pub route: Option<DeviceRoute>,
}

/// A text the program told the agents of a conversation about one of its
/// devices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceNotice {
    pub device: DeviceId,
    pub text: String,
    /// The execution-context revision it made: a node that read a block of
    /// that revision or a later one was told.
    pub revision: u64,
}

const DEVICE_COLUMNS: &str =
    "id, name, about, route, added_at, last_seen_at, platform, home, installed, report, machine, proxy_id";

/// The name of the Subscriptions machine's record, which no page shows.
const SUBSCRIPTIONS_NAME: &str = "Subscriptions";
/// The name of an account's machine's record, which no page shows.
const ACCOUNT_NAME: &str = "Account";

/// A new device's id, for a program that has none of its own for it.
pub fn new_device_id() -> DeviceId {
    DeviceId::try_from(uuid::Uuid::new_v4().to_string()).expect("a UUID is not empty")
}

impl CoreStore {
    /// Keeps what Jush keeps on `device`, as its runner just measured.
    pub async fn set_device_storage(&self, device: DeviceId, report: DeviceStorageReport) -> Result<(), StorageError> {
        self.call(move |connection, _| {
            connection.execute(
                "UPDATE devices SET storage = ?1 WHERE id = ?2",
                params![to_json(&report), device.as_str()],
            )?;
            Ok(())
        })
        .await
    }

    /// What each device that measured keeps, as its runner last measured.
    pub async fn device_storage(&self) -> Result<Vec<(DeviceId, DeviceStorageReport)>, StorageError> {
        self.call(move |connection, _| {
            let mut statement =
                connection.prepare("SELECT id, storage FROM devices WHERE storage IS NOT NULL AND machine IS NULL")?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut reports = Vec::new();
            for row in rows {
                let (id, text) = row?;
                let id = decode("devices", "id", DeviceId::try_from(id))?;
                reports.push((id, json("devices", "storage", &text)?));
            }
            Ok(reports)
        })
        .await
    }

    /// The device `id`, whose record starts as `new` when the core has none
    /// of it: a program's id is a device from its first use. One the core has
    /// stays as it is.
    pub async fn add_device(&self, id: DeviceId, new: NewDevice) -> Result<DeviceRecord, StorageError> {
        self.call(move |connection, now| add_in(connection, &id, &new, None, now)).await
    }

    /// Forgets what the runner that served `device` before reported of its
    /// machine and its caches, and which commands it ran, as another runner,
    /// on `platform`, takes its place. Its id, name, route, home,
    /// conversations and forwards stay. Answers the conversations whose
    /// commands ran there, which are lost.
    pub async fn clear_device_report(
        &self,
        device: DeviceId,
        platform: RunnerPlatform,
    ) -> Result<Vec<ConversationId>, StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            transaction.execute(
                "UPDATE devices SET platform = ?2, last_seen_at = NULL, installed = '[]', report = NULL, storage = NULL
                 WHERE id = ?1",
                params![device.as_str(), platform.to_string()],
            )?;
            let running = running_on(&transaction, &device)?;
            transaction.execute("DELETE FROM running_jobs WHERE device_id = ?1", [device.as_str()])?;
            transaction.commit()?;
            Ok(running)
        })
        .await
    }

    /// Has the runner that dials the core with the token of `token` serve
    /// `device`, and no other: an earlier one reaches nothing.
    pub async fn set_device_token(&self, device: DeviceId, token: TokenHash) -> Result<(), StorageError> {
        self.call(move |connection, _| {
            connection.execute(
                "UPDATE devices SET token_hash = ?2 WHERE id = ?1",
                params![device.as_str(), token.as_str()],
            )?;
            Ok(())
        })
        .await
    }

    /// The id of every device, the machines that run accounts included.
    pub async fn device_ids(&self) -> Result<BTreeSet<DeviceId>, StorageError> {
        self.call(|connection, _| {
            connection
                .prepare_cached("SELECT id FROM devices")?
                .query_map([], |row| row.get::<_, String>(0))?
                .map(|id| decode("devices", "id", DeviceId::try_from(id?)))
                .collect()
        })
        .await
    }

    pub async fn device(&self, id: DeviceId) -> Result<Option<DeviceRecord>, StorageError> {
        self.call(move |connection, _| one(connection, "id = ?1", id.as_str()))
            .await
    }

    /// The device whose runner's token is `token`.
    pub async fn device_by_token(&self, token: TokenHash) -> Result<Option<DeviceRecord>, StorageError> {
        self.call(move |connection, _| one(connection, "token_hash = ?1", token.as_str()))
            .await
    }

    /// The devices a conversation may run on, the first added first.
    pub async fn devices(&self) -> Result<Vec<DeviceRecord>, StorageError> {
        self.call(move |connection, _| {
            let mut statement = connection.prepare_cached(&format!(
                "SELECT {DEVICE_COLUMNS} FROM devices WHERE machine IS NULL ORDER BY added_at, id"
            ))?;
            let mut rows = statement.query([])?;
            let mut devices = Vec::new();
            while let Some(row) = rows.next()? {
                devices.push(device_row(row)?);
            }
            Ok(devices)
        })
        .await
    }

    /// The Subscriptions machine, whose record is made on its first use. Its
    /// token is issued when it boots.
    pub async fn subscriptions_machine_or_create(&self) -> Result<DeviceRecord, StorageError> {
        self.call(move |connection, now| {
            let transaction = connection.transaction()?;
            let found = one_of(&transaction, "machine = 'subscriptions'", [])?;
            let device = match found {
                Some(device) => device,
                None => {
                    let new = NewDevice {
                        name: Some(SUBSCRIPTIONS_NAME.to_owned()),
                        ..NewDevice::default()
                    };
                    add_in(&transaction, &new_device_id(), &new, Some((ManagedMachine::Subscriptions, None)), now)?
                }
            };
            transaction.commit()?;
            Ok(device)
        })
        .await
    }

    /// Stores, as `id`, the machine of a subscription account of the user's,
    /// which reaches the network through `proxy`, none for the server's. Its
    /// token is issued when it boots.
    pub async fn create_account_machine(
        &self,
        id: DeviceId,
        proxy: Option<ProxyId>,
    ) -> Result<DeviceRecord, StorageError> {
        self.call(move |connection, now| {
            let new = NewDevice {
                name: Some(ACCOUNT_NAME.to_owned()),
                ..NewDevice::default()
            };
            add_in(connection, &id, &new, Some((ManagedMachine::Account, proxy.as_ref())), now)
        })
        .await
    }

    /// Has the account machine `device` reach the network through `proxy`
    /// from its next start, none for the server's; false for a device that
    /// isn't an account's machine.
    pub async fn set_machine_proxy(&self, device: DeviceId, proxy: Option<ProxyId>) -> Result<bool, StorageError> {
        self.call(move |connection, _| {
            let changed = connection.execute(
                "UPDATE devices SET proxy_id = ?2 WHERE id = ?1 AND machine = 'account'",
                params![device.as_str(), proxy.as_ref().map(ProxyId::as_str)],
            )?;
            Ok(changed == 1)
        })
        .await
    }

    /// The machines of the user's accounts that no account names.
    pub async fn unnamed_account_machines(&self) -> Result<Vec<DeviceId>, StorageError> {
        self.call(move |connection, _| {
            connection
                .prepare_cached(
                    "SELECT id FROM devices d WHERE machine = 'account'
                       AND NOT EXISTS (SELECT 1 FROM provider_credentials c WHERE c.machine_id = d.id)",
                )?
                .query_map([], |row| row.get::<_, String>(0))?
                .map(|id| decode("devices", "id", DeviceId::try_from(id?)))
                .collect()
        })
        .await
    }

    /// Whether an account names the machine `device`.
    pub async fn machine_named(&self, device: DeviceId) -> Result<bool, StorageError> {
        self.call(move |connection, _| {
            Ok(connection.query_row(
                "SELECT EXISTS (SELECT 1 FROM provider_credentials WHERE machine_id = ?1)",
                [device.as_str()],
                |row| row.get(0),
            )?)
        })
        .await
    }

    /// Deletes the device with its attachments to conversations and the port
    /// forwards it is an end of, one transaction. The conversations that ran
    /// on it keep their directories there, one in its home the directory the
    /// home was, and no longer run.
    pub async fn delete_device(&self, device: DeviceId) -> Result<DeviceRemoval, StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            let mut conversations = {
                let mut statement = transaction.prepare_cached(
                    "UPDATE conversations
                     SET target_path = COALESCE(target_path, (SELECT home FROM devices WHERE id = ?1))
                     WHERE target_device_id = ?1
                     RETURNING id",
                )?;
                let mut rows = statement.query([device.as_str()])?;
                let mut conversations = Vec::new();
                while let Some(row) = rows.next()? {
                    conversations.push(decode(
                        "conversations",
                        "id",
                        ConversationId::try_from(row.get::<_, String>("id")?),
                    )?);
                }
                conversations
            };
            let detached = {
                let mut statement = transaction.prepare_cached(
                    "DELETE FROM conversation_devices WHERE device_id = ?1 RETURNING conversation_id",
                )?;
                let mut rows = statement.query([device.as_str()])?;
                let mut detached = Vec::new();
                while let Some(row) = rows.next()? {
                    detached.push(decode(
                        "conversation_devices",
                        "conversation_id",
                        ConversationId::try_from(row.get::<_, String>("conversation_id")?),
                    )?);
                }
                detached
            };
            // As a detach: its agents hear on their next call that it went.
            for conversation in detached {
                super::conversation_index::advance_context(&transaction, &conversation)?;
                raise_devices_revision(&transaction, &conversation)?;
                if !conversations.contains(&conversation) {
                    conversations.push(conversation);
                }
            }
            let running = running_on(&transaction, &device)?;
            // A forward of which the device was an end goes with it. A
            // provider entry that connects through it keeps naming it, and
            // fails until another is chosen.
            transaction.execute(
                "DELETE FROM port_forwards WHERE listen_device_id = ?1 OR connect_device_id = ?1",
                [device.as_str()],
            )?;
            transaction.execute("DELETE FROM devices WHERE id = ?1", [device.as_str()])?;
            transaction.commit()?;
            Ok(DeviceRemoval {
                conversations,
                running,
            })
        })
        .await
    }

    /// Records what `device`'s runner reported its artifact cache holds.
    pub async fn set_device_installed(
        &self,
        device: DeviceId,
        installed: Vec<DeviceArtifact>,
    ) -> Result<(), StorageError> {
        self.call(move |connection, _| {
            connection.execute(
                "UPDATE devices SET installed = ?1 WHERE id = ?2",
                params![to_json(&installed), device.as_str()],
            )?;
            Ok(())
        })
        .await
    }

    /// Records `home` as the home of `device`, whose runner, on `platform`, is
    /// the first to report one, before any work starts there: a directory
    /// that was named from the home before it was known (`~/work`), or that
    /// lies in the home the program expected ([`NewDevice::home`]), takes its
    /// place under it. Nothing for a device whose runner reported before.
    /// Answers the conversations whose directory is now named otherwise.
    pub async fn settle_first_home(
        &self,
        device: DeviceId,
        platform: RunnerPlatform,
        home: String,
    ) -> Result<Vec<ConversationId>, StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            let Some(record) = device_in(&transaction, &device)?.filter(|record| record.report.is_none()) else {
                return Ok(Vec::new());
            };
            if record.home.as_ref() == Some(&home) {
                return Ok(Vec::new());
            }
            transaction.execute(
                "UPDATE devices SET platform = ?2, home = ?3 WHERE id = ?1",
                params![device.as_str(), platform.to_string(), home],
            )?;
            let moved = settle_home(&transaction, &device, platform.paths(), record.home.as_deref(), &home)?;
            transaction.commit()?;
            Ok(moved)
        })
        .await
    }

    /// Records what `device`'s runner reported in its hello, on `platform`
    /// with the home `home`, and advances the execution context of each
    /// conversation whose context the report changes
    /// (`crates/core-store/src/selection.rs`).
    ///
    /// The execution context advances, never for the machine, which no context
    /// names:
    ///
    /// - When the system changed, for the conversations whose primary device the
    ///   device is.
    /// - When the home changed, for the conversations whose context names it:
    ///   one that works in the device's home, and one the device is attached
    ///   to without a directory of its own.
    pub async fn set_device_runner(
        &self,
        device: DeviceId,
        platform: RunnerPlatform,
        report: RunnerReport,
        home: String,
    ) -> Result<(), StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            let Some(record) = one(&transaction, "id = ?1", device.as_str())? else {
                return Ok(());
            };
            transaction.execute(
                "UPDATE devices SET platform = ?2, report = ?3, home = ?4 WHERE id = ?1",
                params![device.as_str(), platform.to_string(), to_json(&report), home],
            )?;
            let system_changed = record.os() != Some(&report.os);
            let home_changed = record.home.as_ref() != Some(&home);
            if system_changed || home_changed {
                transaction.execute(
                    "UPDATE conversations SET context_version = context_version + 1
                     WHERE (?2 AND target_device_id = ?1)
                       OR (?3 AND (
                         (target_device_id = ?1 AND target_path IS NULL)
                         OR id IN (SELECT conversation_id FROM conversation_devices
                                   WHERE device_id = ?1 AND cwd IS NULL)))",
                    params![device.as_str(), system_changed, home_changed],
                )?;
            }
            transaction.commit()?;
            Ok(())
        })
        .await
    }

    /// Tells the agents of each conversation that reaches `device`, as its
    /// primary device or an attached one, `text` once, before their next
    /// request: their execution contexts advance. `id` names the notice, and
    /// telling it again tells nobody. The same text of an earlier notice goes,
    /// so a device that says one thing many times keeps one row of it in each
    /// conversation. Answers the conversations.
    pub async fn announce_device(
        &self,
        device: DeviceId,
        id: String,
        text: String,
    ) -> Result<Vec<ConversationId>, StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            let told: Vec<String> = transaction
                .prepare_cached(
                    "INSERT INTO device_notices (conversation_id, device_id, text, id, revision)
                     SELECT id, ?1, ?3, ?2, context_version + 1 FROM conversations
                     WHERE target_device_id = ?1
                       OR id IN (SELECT conversation_id FROM conversation_devices WHERE device_id = ?1)
                     ON CONFLICT (conversation_id, device_id, text)
                       DO UPDATE SET id = excluded.id, revision = excluded.revision WHERE id <> excluded.id
                     RETURNING conversation_id",
                )?
                .query_map(params![device.as_str(), id, text], |row| row.get(0))?
                .collect::<Result<_, _>>()?;
            let conversations = told
                .into_iter()
                .map(|id| decode("device_notices", "conversation_id", ConversationId::try_from(id)))
                .collect::<Result<Vec<_>, _>>()?;
            for conversation in &conversations {
                advance_context(&transaction, conversation)?;
            }
            transaction.commit()?;
            Ok(conversations)
        })
        .await
    }

    /// What the agents of the conversation were told of its devices, in the
    /// order it was told.
    pub async fn device_notices(&self, conversation: ConversationId) -> Result<Vec<DeviceNotice>, StorageError> {
        const TABLE: &str = "device_notices";
        self.call(move |connection, _| {
            let mut statement = connection.prepare_cached(
                "SELECT device_id, text, revision FROM device_notices WHERE conversation_id = ?1 ORDER BY revision",
            )?;
            let mut rows = statement.query([conversation.as_str()])?;
            let mut notices = Vec::new();
            while let Some(row) = rows.next()? {
                notices.push(DeviceNotice {
                    device: decode(TABLE, "device_id", DeviceId::try_from(row.get::<_, String>("device_id")?))?,
                    text: row.get("text")?,
                    revision: decode(TABLE, "revision", u64::try_from(row.get::<_, i64>("revision")?))?,
                });
            }
            Ok(notices)
        })
        .await
    }

    /// Sets what `change` names of `device`; none when there is no such device.
    ///
    /// A conversation that reaches the device, as an attached device or as its
    /// primary one, calls it by its name, which its attached devices' names count, so
    /// a new name advances the execution context and the attached devices' revision
    /// of each. A new sentence about it advances the context of each conversation
    /// that runs on it. The answer names those conversations.
    pub async fn change_device(
        &self,
        device: DeviceId,
        change: DeviceChange,
    ) -> Result<Option<ChangedDevice>, StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            let Some(before) = one(&transaction, "id = ?1", device.as_str())? else {
                return Ok(None);
            };
            let about = change.about.unwrap_or_else(|| before.about.clone());
            let changed = transaction
                .prepare_cached(&format!(
                    "UPDATE devices SET name = coalesce(?1, name), route = coalesce(?2, route), about = ?4
                     WHERE id = ?3 RETURNING {DEVICE_COLUMNS}"
                ))?
                .query_row(
                    params![change.name, change.route.map(|route| route.to_string()), device.as_str(), about],
                    |row| Ok(device_row(row)),
                )??;
            let conversations = if changed.name == before.name && changed.about == before.about {
                Vec::new()
            } else {
                transaction
                    .prepare_cached(
                        "UPDATE conversations SET context_version = context_version + 1,
                           devices_revision = devices_revision + ?2
                         WHERE target_device_id = ?1
                           OR (?2 AND id IN (SELECT conversation_id FROM conversation_devices WHERE device_id = ?1))
                         RETURNING id",
                    )?
                    .query_map(params![device.as_str(), changed.name != before.name], |row| row.get::<_, String>(0))?
                    .map(|id| decode("conversations", "id", ConversationId::try_from(id?.as_str())))
                    .collect::<Result<Vec<_>, _>>()?
            };
            transaction.commit()?;
            Ok(Some(ChangedDevice {
                device: changed,
                conversations,
            }))
        })
        .await
    }

    /// Records that the backend's shutdown ended the connections of
    /// `devices` (`crates/runner-client/src/device_jobs.rs`).
    pub async fn set_devices_ended_by_shutdown(
        &self,
        devices: Vec<DeviceId>,
    ) -> Result<(), StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            {
                let mut statement = transaction
                    .prepare_cached("UPDATE devices SET ended_by_shutdown = 1 WHERE id = ?1")?;
                for device in &devices {
                    statement.execute([device.as_str()])?;
                }
            }
            transaction.commit()?;
            Ok(())
        })
        .await
    }

    /// The devices whose connections the backend's last shutdown ended, for
    /// the start that follows it, which takes them: none is recorded after.
    pub async fn take_devices_ended_by_shutdown(&self) -> Result<Vec<DeviceId>, StorageError> {
        self.call(|connection, _| {
            let mut statement = connection.prepare_cached(
                "UPDATE devices SET ended_by_shutdown = 0 WHERE ended_by_shutdown = 1 RETURNING id",
            )?;
            let ids = statement
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            ids.into_iter()
                .map(|id| decode("devices", "id", DeviceId::try_from(id)))
                .collect()
        })
        .await
    }

    /// Records that the device's runner was connected just now.
    pub async fn touch_device_seen(&self, device: DeviceId) -> Result<(), StorageError> {
        self.call(move |connection, now| {
            connection.execute(
                "UPDATE devices SET last_seen_at = ?1 WHERE id = ?2",
                params![now.as_millisecond(), device.as_str()],
            )?;
            Ok(())
        })
        .await
    }
}

/// The device of `id`, in the caller's transaction.
pub(crate) fn device_in(connection: &Connection, id: &DeviceId) -> Result<Option<DeviceRecord>, StorageError> {
    one(connection, "id = ?1", id.as_str())
}

/// The device `id`, its record made now as `new` when there is none of it,
/// `machine` with the proxy it goes through when it runs accounts.
fn add_in(
    connection: &Connection,
    id: &DeviceId,
    new: &NewDevice,
    machine: Option<(ManagedMachine, Option<&ProxyId>)>,
    now: Timestamp,
) -> Result<DeviceRecord, StorageError> {
    connection.execute(
        "INSERT INTO devices (id, name, about, route, added_at, platform, home, machine, proxy_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT (id) DO NOTHING",
        params![
            id.as_str(),
            new.name.as_deref().unwrap_or(id.as_str()),
            new.about,
            new.route.unwrap_or(DeviceRoute::Automatic).to_string(),
            now.as_millisecond(),
            new.platform.unwrap_or(RunnerPlatform::Linux).to_string(),
            new.home,
            machine.map(|(machine, _)| machine.as_str()),
            machine.and_then(|(_, proxy)| proxy).map(ProxyId::as_str),
        ],
    )?;
    device_in(connection, id)?.ok_or(StorageError::Corrupt {
        table: "devices",
        column: "id",
        reason: "a device was neither found nor added".into(),
    })
}

/// The conversations that recorded commands running on `device`.
fn running_on(connection: &Connection, device: &DeviceId) -> Result<Vec<ConversationId>, StorageError> {
    connection
        .prepare_cached("SELECT DISTINCT conversation_id FROM running_jobs WHERE device_id = ?1")?
        .query_map([device.as_str()], |row| row.get::<_, String>(0))?
        .map(|id| decode("running_jobs", "conversation_id", ConversationId::try_from(id?)))
        .collect()
}

/// The one device `condition` selects with `value`.
fn one(
    connection: &Connection,
    condition: &str,
    value: &str,
) -> Result<Option<DeviceRecord>, StorageError> {
    one_of(connection, condition, [value])
}

/// The device `condition` finds with the values `values`.
fn one_of(
    connection: &Connection,
    condition: &str,
    values: impl rusqlite::Params,
) -> Result<Option<DeviceRecord>, StorageError> {
    let mut statement = connection.prepare_cached(&format!(
        "SELECT {DEVICE_COLUMNS} FROM devices WHERE {condition}"
    ))?;
    statement
        .query_row(values, |row| Ok(device_row(row)))
        .optional()?
        .transpose()
}

/// A `devices` row, read from its columns in `DEVICE_COLUMNS`.
fn device_row(row: &Row<'_>) -> Result<DeviceRecord, StorageError> {
    const TABLE: &str = "devices";
    Ok(DeviceRecord {
        id: decode(TABLE, "id", DeviceId::try_from(row.get::<_, String>("id")?))?,
        name: row.get("name")?,
        about: row.get("about")?,
        route: decode(TABLE, "route", row.get::<_, String>("route")?.parse::<DeviceRoute>())?,
        added_at: instant(row, TABLE, "added_at")?,
        last_seen_at: row
            .get::<_, Option<i64>>("last_seen_at")?
            .map(|millisecond| decode(TABLE, "last_seen_at", Timestamp::from_millisecond(millisecond)))
            .transpose()?,
        platform: decode(TABLE, "platform", row.get::<_, String>("platform")?.parse::<RunnerPlatform>())?,
        home: row.get("home")?,
        installed: json(TABLE, "installed", &row.get::<_, String>("installed")?)?,
        report: row
            .get::<_, Option<String>>("report")?
            .map(|text| json(TABLE, "report", &text))
            .transpose()?,
        machine: row
            .get::<_, Option<String>>("machine")?
            .map(|text| decode(TABLE, "machine", ManagedMachine::parse(&text)))
            .transpose()?,
        proxy: row
            .get::<_, Option<String>>("proxy_id")?
            .map(|id| decode(TABLE, "proxy_id", ProxyId::try_from(id)))
            .transpose()?,
    })
}
