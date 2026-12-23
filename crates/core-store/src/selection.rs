//! Where a conversation runs, as the core's store keeps it: a device and a
//! directory there, none for the device's home.
//!
//! One rule turns a directory a move or a creation names into the one kept:
//! [`select`], in the transaction that writes it.
//!
//! # Directories
//!
//! - The device's home is kept as no directory, however it was named, so a
//!   conversation in it follows the home its runner reports.
//! - A directory is known by its canonical path on its device, as the device
//!   resolves it: links followed, no trailing separator, the spelling the file
//!   system keeps (on Windows `C:/Users/alex/` and `c:\users\alex` are the one
//!   directory `C:\Users\alex`). It is kept as typed until its device names it
//!   at its first use (`CoreStore::name_directory`).
//! - A directory named from the home, such as `~/work`, is kept under it. While
//!   the device never reported a home, it is kept as typed, and
//!   [`settle_home`] puts it under the first one its runner reports.
//!
//! # Homes
//!
//! The home is kept with the device's record, so which directory is its home is
//! known while it is offline. When a report changes what an execution context
//! said, the context advances, so a node's next inference names the directory
//! its shells really start in.

use std::collections::BTreeMap;

use jush_device_paths::DevicePaths;
use jush_shared_types::Timestamp;
use jush_web_api_protocol::conversations::ConversationTarget;
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use rusqlite::{Connection, params};

use super::StorageError;
use super::columns::{decode, instant};
use super::conversation_index::{ExecutionTarget, advance_context};
use super::devices::device_in;
use super::store::CoreStore;

/// The home of a device that never reported one, as a path names it.
const HOME: &str = "~";

/// Why a destination selects nothing: the core has no device of the id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceUnknown;

/// `to` as a conversation keeps it: its directory trimmed, under the device's
/// home when it is named from it, and none when it is the home.
pub(crate) fn select(
    connection: &Connection,
    to: &ConversationTarget,
) -> Result<Result<ConversationTarget, DeviceUnknown>, StorageError> {
    let Some(device) = device_in(connection, &to.device)? else {
        return Ok(Err(DeviceUnknown));
    };
    Ok(Ok(ConversationTarget {
        device: device.id,
        path: to
            .path
            .as_deref()
            .and_then(|path| directory(device.platform.paths(), device.home.as_deref(), path)),
    }))
}

/// The directory `path` names on a device whose home is `home`, as a
/// conversation keeps it; none for the home.
fn directory(paths: DevicePaths, home: Option<&str>, path: &str) -> Option<String> {
    let path = match home {
        Some(home) => paths.from_home(home, path),
        None => path.to_owned(),
    };
    let path = paths.trimmed(&path);
    let home = home.map_or(HOME, |home| paths.trimmed(home));
    (path != home).then(|| path.to_owned())
}

/// Puts each directory that conversations keep on `device` where its first
/// home, `home`, says it is, in place of the home `expected` until then, and
/// advances the context of each conversation that works there or in the home,
/// and of each the device is attached to without a directory of its own.
/// Answers those that work on the device.
pub(crate) fn settle_home(
    connection: &Connection,
    device: &DeviceId,
    paths: DevicePaths,
    expected: Option<&str>,
    home: &str,
) -> Result<Vec<ConversationId>, StorageError> {
    let settle = |path: &str| {
        let typed = expected.map_or_else(|| path.to_owned(), |expected| paths.written_from_home(expected, path));
        directory(paths, Some(home), &typed)
    };
    let kept = connection
        .prepare("SELECT id, target_path FROM conversations WHERE target_device_id = ?1")?
        .query_map([device.as_str()], |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut moved = Vec::new();
    for (id, path) in kept {
        let settled = path.as_deref().and_then(settle);
        // One in the home names it from now on.
        if settled.is_some() && settled == path {
            continue;
        }
        connection.execute("UPDATE conversations SET target_path = ?2 WHERE id = ?1", params![id, settled])?;
        let id = decode("conversations", "id", ConversationId::try_from(id))?;
        advance_context(connection, &id)?;
        moved.push(id);
    }
    let attached = connection
        .prepare("SELECT conversation_id, cwd FROM conversation_devices WHERE device_id = ?1")?
        .query_map([device.as_str()], |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (conversation, cwd) in attached {
        let settled = cwd.as_deref().and_then(settle);
        if settled.is_some() && settled == cwd {
            continue;
        }
        connection.execute(
            "UPDATE conversation_devices SET cwd = ?3 WHERE conversation_id = ?1 AND device_id = ?2",
            params![conversation, device.as_str(), settled],
        )?;
        advance_context(connection, &decode("conversation_devices", "conversation_id", ConversationId::try_from(conversation))?)?;
    }
    Ok(moved)
}

/// The device and the directory that work of a conversation with the target
/// `target` starts in: the device's home as its runner last reported it, `~`
/// before it did.
pub(crate) fn execution_target(
    connection: &Connection,
    target: &ConversationTarget,
) -> Result<ExecutionTarget, StorageError> {
    let path = match &target.path {
        Some(path) => path.clone(),
        None => device_in(connection, &target.device)?
            .and_then(|device| device.home)
            .unwrap_or_else(|| HOME.to_owned()),
    };
    Ok(ExecutionTarget {
        device: target.device.clone(),
        path,
    })
}

/// Where a conversation works, for one in a directory of a device other than
/// the device's home.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkPlace {
    pub device: DeviceId,
    pub path: String,
    /// When something last happened in the conversation.
    pub updated_at: Timestamp,
}

impl CoreStore {
    /// Replaces the directory `typed` on `device` with `canonical`, as the
    /// device names it, for each conversation that works in it. A directory
    /// that is the device's home stays as typed. Answers the conversations
    /// whose directory is now spelled otherwise, which their pages and agents
    /// learn.
    pub async fn name_directory(
        &self,
        device: DeviceId,
        typed: String,
        canonical: String,
    ) -> Result<Vec<ConversationId>, StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            let Some(device) = device_in(&transaction, &device)? else {
                return Ok(Vec::new());
            };
            let paths = device.platform.paths();
            let canonical = paths.trimmed(&canonical);
            let home = device.home.as_deref().map(|home| paths.trimmed(home));
            if canonical == typed || home == Some(canonical) {
                return Ok(Vec::new());
            }
            let named = transaction
                .prepare_cached(
                    "UPDATE conversations SET target_path = ?3, context_version = context_version + 1
                     WHERE target_device_id = ?1 AND target_path = ?2
                     RETURNING id",
                )?
                .query_map(params![device.id.as_str(), typed, canonical], |row| row.get::<_, String>(0))?
                .map(|id| decode("conversations", "id", ConversationId::try_from(id?)))
                .collect::<Result<_, _>>()?;
            transaction.commit()?;
            Ok(named)
        })
        .await
    }

    /// Where each conversation that works in a directory of a device other
    /// than its home does, by its id, or `of` alone: what groups the
    /// conversations of one directory. One whose device was removed has no
    /// place.
    pub async fn conversation_directories(
        &self,
        of: Option<ConversationId>,
    ) -> Result<BTreeMap<ConversationId, WorkPlace>, StorageError> {
        self.call(move |connection, _| {
            let mut statement = connection.prepare_cached(
                "SELECT id, target_device_id, target_path, updated_at FROM conversations
                 WHERE target_path IS NOT NULL AND target_device_id IN (SELECT id FROM devices)
                   AND (?1 IS NULL OR id = ?1)",
            )?;
            let mut rows = statement.query([of.as_ref().map(ConversationId::as_str)])?;
            let mut directories = BTreeMap::new();
            while let Some(row) = rows.next()? {
                let id = decode("conversations", "id", ConversationId::try_from(row.get::<_, String>(0)?))?;
                let place = WorkPlace {
                    device: decode("conversations", "target_device_id", DeviceId::try_from(row.get::<_, String>(1)?))?,
                    path: row.get(2)?,
                    updated_at: instant(row, "conversations", "updated_at")?,
                };
                directories.insert(id, place);
            }
            Ok(directories)
        })
        .await
    }

    /// Whether `path` on the device `device` is its home, as far as the store
    /// knows it; none for a device that is not there or never reported one.
    pub async fn is_home(&self, device: DeviceId, path: String) -> Result<Option<bool>, StorageError> {
        self.call(move |connection, _| {
            let Some(device) = device_in(connection, &device)? else {
                return Ok(None);
            };
            let Some(home) = &device.home else {
                return Ok(None);
            };
            Ok(Some(directory(device.platform.paths(), Some(home), &path).is_none()))
        })
        .await
    }
}
