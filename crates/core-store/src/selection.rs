//! Where a conversation runs, as the core's store keeps it: the Cloud's
//! directory of a conversation, a device's home, or another directory of a
//! device.
//!
//! One rule turns a destination, a directory on a device, into one of them.
//! Every move and a conversation's creation go through [`select`], in the
//! transaction that writes the selection.
//!
//! # Directories
//!
//! A move names a directory, never a selection kind, so no conversation is
//! kept as one in a directory while it runs in its device's home.
//!
//! A directory is known by its canonical path on its device, as the device resolves it
//! when the move checks the directory: links followed, no trailing separator, the
//! spelling the file system keeps (on Windows `C:/Users/alex/` and
//! `c:\users\alex` are the one directory `C:\Users\alex`). The runner reports its
//! home the same way, so a home reached through a link is still the home. A
//! directory is kept as typed until its device names it at its first use
//! (`CoreStore::name_directory`).
//!
//! # Homes
//!
//! - A move to a device whose home was never reported is refused: a move needs the
//!   device online, which reports it.
//! - The home is kept with the device's record, so which directory is its home is
//!   known while it is offline. The Cloud's is `/home/jush` until its runner first
//!   reports.
//! - When a report changes what an execution context said, the context advances,
//!   so a node's next inference names the directory its shells really start in and
//!   never hands on a path that does not exist on its device.

use std::collections::BTreeMap;

use jush_device_paths::DevicePaths;
use jush_shared_types::Timestamp;
use jush_web_api_protocol::conversations::ConversationTarget;
use jush_web_api_protocol::devices::DeviceKind;
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use rusqlite::{Connection, params};

use super::StorageError;
use super::columns::{decode, instant};
use super::conversation_index::{ExecutionTarget, advance_context};
use super::devices::{DeviceRecord, cloud_device_in, device_in, managed_device_in, set_selection};
use super::store::CoreStore;

/// The Cloud's home directory, before its runner reports one.
pub const CLOUD_HOME: &str = "/home/jush";

/// A conversation's selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    /// On the user's Cloud, in a conversation's directory: its own,
    /// `<home>/sessions/<id>`, without `path`, or after a Fork its
    /// source's, another directory directly under `<home>/sessions`.
    Cloud { path: Option<String> },
    /// A device's home: a paired device's or the Cloud's.
    Home { device_id: DeviceId },
    /// Another directory of a device, a paired one or the Cloud. A
    /// conversation whose device was revoked keeps its directory there, and
    /// no longer runs.
    Directory { device_id: DeviceId, path: String },
}

impl Selection {
    /// The selection as a conversation's target reads, from `resolved`, what
    /// it resolves to: the Cloud's directory of a conversation as it was
    /// asked for, any other as the directory it is.
    pub fn shown(&self, resolved: &ExecutionTarget) -> ConversationTarget {
        match (self, resolved) {
            (Self::Cloud { path }, _) => ConversationTarget::Cloud { path: path.clone() },
            (_, ExecutionTarget::Cloud { path, .. }) => ConversationTarget::Cloud {
                path: Some(path.clone()),
            },
            (_, ExecutionTarget::Device { device_id, path }) => ConversationTarget::Device {
                device_id: device_id.clone(),
                path: path.clone(),
            },
        }
    }
}

/// Why a destination selects nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unselectable {
    /// The user paired no device of the id.
    DeviceNotFound,
    /// The device's runner never reported its home, so whether the
    /// directory is it is unknown.
    HomeUnknown,
}

/// The selection `to` names for the conversation `conversation`, by its
/// directory: the Cloud's directory of a conversation, the device's home, or
/// else the directory.
///
/// A Cloud directory makes the user's Cloud device when it was never made.
pub(crate) fn select(
    connection: &Connection,
    conversation: &ConversationId,
    to: &ConversationTarget,
    now: Timestamp,
) -> Result<Result<Selection, Unselectable>, StorageError> {
    match to {
        ConversationTarget::Cloud { path: None } => Ok(Ok(Selection::Cloud { path: None })),
        ConversationTarget::Cloud { path: Some(path) } => {
            let cloud = cloud_device_in(connection, now)?;
            Ok(select_directory(conversation, &cloud, path))
        }
        ConversationTarget::Device { device_id, path } => Ok(match device_in(connection, device_id)? {
            Some(device) => select_directory(conversation, &device, path),
            None => Err(Unselectable::DeviceNotFound),
        }),
    }
}

/// The selection of `path` on `device` for `conversation`: [`select`]'s
/// rule for a directory.
pub(crate) fn select_directory(
    conversation: &ConversationId,
    device: &DeviceRecord,
    path: &str,
) -> Result<Selection, Unselectable> {
    let paths = device.platform.paths();
    let path = directory(paths, path);
    let home = match device.kind {
        DeviceKind::Managed => {
            let home = device.home.as_deref().unwrap_or(CLOUD_HOME);
            let sessions = paths.join(home, "sessions");
            if paths.parent(&path).as_deref() == Some(sessions.as_str()) {
                let own = paths.join(&sessions, conversation.as_str());
                let path = (path != own).then_some(path);
                return Ok(Selection::Cloud { path });
            }
            home
        }
        DeviceKind::User => device.home.as_deref().ok_or(Unselectable::HomeUnknown)?,
    };
    if path == directory(paths, home) {
        return Ok(Selection::Home {
            device_id: device.id.clone(),
        });
    }
    Ok(Selection::Directory {
        device_id: device.id.clone(),
        path,
    })
}

/// `path` as a selection keeps it: without a separator after its last
/// component, so `/srv/app/` is the directory `/srv/app` is.
pub(crate) fn directory(paths: DevicePaths, path: &str) -> String {
    paths.trimmed(path).to_owned()
}

/// What the conversation `conversation` with `selection` resolves
/// to: its device and the directory its work starts in. The Cloud's home is
/// the one its runner last reported, `/home/jush` before it did.
pub(crate) fn execution_target(
    connection: &Connection,
    conversation: &ConversationId,
    selection: &Selection,
) -> Result<ExecutionTarget, StorageError> {
    Ok(match selection {
        Selection::Cloud { path } => {
            let cloud = managed_device_in(connection)?;
            let path = match path {
                Some(path) => path.clone(),
                None => {
                    let home = cloud
                        .as_ref()
                        .and_then(|cloud| cloud.home.as_deref())
                        .unwrap_or(CLOUD_HOME);
                    DevicePaths::Posix.join(&DevicePaths::Posix.join(home, "sessions"), conversation.as_str())
                }
            };
            ExecutionTarget::Cloud {
                device_id: cloud.map(|cloud| cloud.id),
                path,
            }
        }
        Selection::Home { device_id } => {
            let device = device_in(connection, device_id)?.ok_or_else(|| StorageError::Corrupt {
                table: "conversations",
                column: "target_device_id",
                reason: format!("the home of device {device_id}, which is gone"),
            })?;
            match device.kind {
                DeviceKind::Managed => ExecutionTarget::Cloud {
                    path: device.home.unwrap_or_else(|| CLOUD_HOME.to_owned()),
                    device_id: Some(device.id),
                },
                DeviceKind::User => ExecutionTarget::Device {
                    path: device.home.ok_or_else(|| StorageError::Corrupt {
                        table: "conversations",
                        column: "target_kind",
                        reason: format!("the home of device {device_id}, which never reported one"),
                    })?,
                    device_id: device.id,
                },
            }
        }
        Selection::Directory { device_id, path } => ExecutionTarget::Device {
            device_id: device_id.clone(),
            path: path.clone(),
        },
    })
}

/// The directory a conversation's target stores as typed, which its device
/// names on its first use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypedDirectory {
    /// A directory on a device, which every conversation that works in it
    /// shares.
    Device { device: DeviceId, path: String },
    /// A conversation's directory on the Cloud, the conversation's own
    /// selection.
    Cloud(String),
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
    /// Replaces the directory `typed` with `canonical`, as its device names
    /// it: for each conversation that works in it, or for `conversation`
    /// alone when it is its own selection on the Cloud. A directory that is
    /// the device's home stays as typed. Answers the conversations whose
    /// directory is now spelled otherwise, which their pages and agents
    /// learn.
    pub async fn name_directory(
        &self,
        conversation: ConversationId,
        typed: TypedDirectory,
        canonical: String,
    ) -> Result<Vec<ConversationId>, StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            let named = match typed {
                TypedDirectory::Cloud(path) => {
                    let Some(record) = super::conversation_index::conversation_by_id(&transaction, &conversation)? else {
                        return Ok(Vec::new());
                    };
                    let current = matches!(&record.target, Selection::Cloud { path: Some(current) } if *current == path);
                    let canonical = DevicePaths::Posix.trimmed(&canonical).to_owned();
                    if !current || canonical == path {
                        return Ok(Vec::new());
                    }
                    set_selection(&transaction, &conversation, &Selection::Cloud { path: Some(canonical) })?;
                    advance_context(&transaction, &conversation)?;
                    vec![conversation]
                }
                TypedDirectory::Device { device, path } => {
                    let Some(device) = device_in(&transaction, &device)? else {
                        return Ok(Vec::new());
                    };
                    let paths = device.platform.paths();
                    let canonical = paths.trimmed(&canonical).to_owned();
                    let home = device.home.as_deref().map(|home| paths.trimmed(home));
                    if canonical == path || home == Some(canonical.as_str()) {
                        return Ok(Vec::new());
                    }
                    rename_directory(&transaction, &device.id, &path, &canonical)?
                }
            };
            transaction.commit()?;
            Ok(named)
        })
        .await
    }

    /// Where each conversation that works in a directory of a device other
    /// than its home does, by its id, or `of` alone: what groups the
    /// conversations of one directory. One whose device was revoked has no
    /// place.
    pub async fn conversation_directories(
        &self,
        of: Option<ConversationId>,
    ) -> Result<BTreeMap<ConversationId, WorkPlace>, StorageError> {
        self.call(move |connection, _| {
            let mut statement = connection.prepare_cached(
                "SELECT id, target_device_id, target_path, updated_at FROM conversations
                 WHERE target_kind = 'device' AND target_device_id IN (SELECT id FROM devices)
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
            let paths = device.platform.paths();
            let home = match device.kind {
                DeviceKind::Managed => Some(device.home.as_deref().unwrap_or(CLOUD_HOME)),
                DeviceKind::User => device.home.as_deref(),
            };
            Ok(home.map(|home| directory(paths, home) == directory(paths, &path)))
        })
        .await
    }
}

/// Spells the directory `from` on `device` as `to`, for each conversation that
/// works in it, whose agents read it named anew; answers them.
pub(crate) fn rename_directory(
    connection: &Connection,
    device: &DeviceId,
    from: &str,
    to: &str,
) -> Result<Vec<ConversationId>, StorageError> {
    connection
        .prepare_cached(
            "UPDATE conversations SET target_path = ?3, context_version = context_version + 1
             WHERE target_kind = 'device' AND target_device_id = ?1 AND target_path = ?2
             RETURNING id",
        )?
        .query_map(params![device.as_str(), from, to], |row| row.get::<_, String>(0))?
        .map(|id| decode("conversations", "id", ConversationId::try_from(id?)))
        .collect()
}
