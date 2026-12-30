//! The users' plugin choices and plugin values
//! (`crates/plugin-host/src/lib.rs`).
//!
//! The module stores:
//!
//! - whether a user has each plugin on, a plugin with no row being on, and
//!   each of its features, one with no row taking its default;
//! - each plugin's JSON documents for a user, by key, each with the revision a
//!   conditional write names and the blobs it names;
//! - each plugin's device directories for a user.
//!
//! The control database decodes a document only as JSON; its plugin decodes it
//! into its own type.

use std::collections::BTreeMap;

use jush_plugin_interface::{COMMAND_SETTINGS, DirectoryFile, DeviceDirectory, ValueChange};
use jush_plugin_host::store::{Changed, PluginValue};
use jush_shared_types::BlobRef;
use jush_web_api_protocol::ids::{UserId, WorkspaceId};
use rusqlite::{Connection, OptionalExtension, params};

use super::StorageError;
use super::columns::decode;
use super::control::ControlService;

const TABLE: &str = "plugin_values";
const DIRECTORIES: &str = "plugin_directories";

impl ControlService {
    /// Each plugin `user` turned on or off, by id; one the user never
    /// switched is on.
    pub async fn user_plugins(&self, user: UserId) -> Result<BTreeMap<String, bool>, StorageError> {
        self.call(move |connection, _| {
            let mut statement = connection
                .prepare_cached("SELECT plugin, enabled FROM user_plugins WHERE user_id = ?1")?;
            let mut rows = statement.query([user.as_str()])?;
            let mut choices = BTreeMap::new();
            while let Some(row) = rows.next()? {
                choices.insert(row.get::<_, String>(0)?, row.get::<_, bool>(1)?);
            }
            Ok(choices)
        })
        .await
    }

    /// Records that `user` has `plugin` on or off.
    pub async fn set_user_plugin(
        &self,
        user: UserId,
        plugin: String,
        enabled: bool,
    ) -> Result<(), StorageError> {
        self.call(move |connection, _| {
            connection.execute(
                "INSERT INTO user_plugins (user_id, plugin, enabled) VALUES (?1, ?2, ?3)
                 ON CONFLICT (user_id, plugin) DO UPDATE SET enabled = excluded.enabled",
                params![user.as_str(), plugin, enabled],
            )?;
            Ok(())
        })
        .await
    }

    /// Each plugin's feature `user` turned on or off, by the plugin's id and
    /// the feature's.
    pub async fn user_plugin_features(
        &self,
        user: UserId,
    ) -> Result<BTreeMap<(String, String), bool>, StorageError> {
        self.call(move |connection, _| {
            let mut statement = connection.prepare_cached(
                "SELECT plugin, feature, enabled FROM user_plugin_features WHERE user_id = ?1",
            )?;
            let mut rows = statement.query([user.as_str()])?;
            let mut choices = BTreeMap::new();
            while let Some(row) = rows.next()? {
                choices.insert((row.get::<_, String>(0)?, row.get::<_, String>(1)?), row.get::<_, bool>(2)?);
            }
            Ok(choices)
        })
        .await
    }

    /// Records that `user` has `plugin`'s `feature` on or off.
    pub async fn set_user_plugin_feature(
        &self,
        user: UserId,
        plugin: String,
        feature: String,
        enabled: bool,
    ) -> Result<(), StorageError> {
        self.call(move |connection, _| {
            connection.execute(
                "INSERT INTO user_plugin_features (user_id, plugin, feature, enabled) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (user_id, plugin, feature) DO UPDATE SET enabled = excluded.enabled",
                params![user.as_str(), plugin, feature, enabled],
            )?;
            Ok(())
        })
        .await
    }

    /// `plugin`'s value `key` for `user`.
    pub async fn plugin_value(
        &self,
        user: UserId,
        plugin: String,
        key: String,
    ) -> Result<Option<PluginValue>, StorageError> {
        self.call(move |connection, _| {
            let mut statement = connection.prepare_cached(
                "SELECT document, revision FROM plugin_values
                 WHERE user_id = ?1 AND plugin = ?2 AND key = ?3",
            )?;
            let row = statement
                .query_row(params![user.as_str(), plugin, key], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })
                .optional()?;
            row.map(|(document, revision)| plugin_value(&document, revision))
                .transpose()
        })
        .await
    }

    /// What `user` set of each plugin's commands, by the plugin's id
    /// ([`COMMAND_SETTINGS`]).
    pub async fn command_settings(&self, user: UserId) -> Result<BTreeMap<String, serde_json::Value>, StorageError> {
        self.call(move |connection, _| {
            let mut statement = connection.prepare_cached(
                "SELECT plugin, document, revision FROM plugin_values
                 WHERE user_id = ?1 AND key = ?2",
            )?;
            let mut rows = statement.query(params![user.as_str(), COMMAND_SETTINGS])?;
            let mut settings = BTreeMap::new();
            while let Some(row) = rows.next()? {
                let value = plugin_value(&row.get::<_, String>(1)?, row.get(2)?)?;
                settings.insert(row.get(0)?, value.document);
            }
            Ok(settings)
        })
        .await
    }

    /// The values of `plugin`'s for `user` whose keys start with `prefix`, by
    /// key.
    pub async fn plugin_values(
        &self,
        user: UserId,
        plugin: String,
        prefix: String,
    ) -> Result<BTreeMap<String, PluginValue>, StorageError> {
        self.call(move |connection, _| {
            // The primary key's range from the prefix on, read until the
            // first key without it: a plugin's other values, such as the
            // history of what these are now, are never read.
            let mut statement = connection.prepare_cached(
                "SELECT key, document, revision FROM plugin_values
                 WHERE user_id = ?1 AND plugin = ?2 AND key >= ?3 ORDER BY key",
            )?;
            let mut rows = statement.query(params![user.as_str(), plugin, prefix])?;
            let mut values = BTreeMap::new();
            while let Some(row) = rows.next()? {
                let key: String = row.get(0)?;
                if !key.starts_with(&prefix) {
                    break;
                }
                let value = plugin_value(&row.get::<_, String>(1)?, row.get(2)?)?;
                values.insert(key, value);
            }
            Ok(values)
        })
        .await
    }

    /// Makes every one of `changes` of `plugin`'s values for `user`, or none
    /// of them when one of the values is no longer at the revision its change
    /// names, in one transaction, so two writes never build on the same
    /// revision and a crash leaves no change half made.
    pub async fn change_plugin_values(
        &self,
        user: UserId,
        plugin: String,
        changes: Vec<ValueChange>,
    ) -> Result<Changed, StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            for change in &changes {
                let (key, expected) = match change {
                    ValueChange::Write { key, revision, .. } => (key, *revision),
                    ValueChange::Remove { key, revision } => (key, Some(*revision)),
                };
                let stored: Option<i64> = transaction
                    .query_row(
                        "SELECT revision FROM plugin_values
                         WHERE user_id = ?1 AND plugin = ?2 AND key = ?3",
                        params![user.as_str(), plugin, key],
                        |row| row.get(0),
                    )
                    .optional()?;
                let stored = stored
                    .map(|revision| decode(TABLE, "revision", u64::try_from(revision)))
                    .transpose()?;
                // Dropping the transaction takes back the changes before it.
                if stored != expected {
                    return Ok(Changed::Conflict);
                }
                match change {
                    ValueChange::Write { value, blobs, .. } => {
                        let revision = expected.map_or(1, |revision| revision + 1);
                        transaction.execute(
                            "INSERT INTO plugin_values (user_id, plugin, key, document, revision, blobs)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                             ON CONFLICT (user_id, plugin, key) DO UPDATE SET
                               document = excluded.document,
                               revision = excluded.revision,
                               blobs = excluded.blobs",
                            params![
                                user.as_str(),
                                plugin,
                                key,
                                value.to_string(),
                                i64::try_from(revision).unwrap_or(i64::MAX),
                                blob_list(blobs),
                            ],
                        )?;
                    }
                    ValueChange::Remove { .. } => {
                        transaction.execute(
                            "DELETE FROM plugin_values WHERE user_id = ?1 AND plugin = ?2 AND key = ?3",
                            params![user.as_str(), plugin, key],
                        )?;
                    }
                }
            }
            transaction.commit()?;
            Ok(Changed::All)
        })
        .await
    }

    /// Every device directory of each of `user`'s plugins, by plugin id, each
    /// set in name order.
    pub async fn plugin_directories(
        &self,
        user: UserId,
    ) -> Result<BTreeMap<String, Vec<DeviceDirectory>>, StorageError> {
        self.call(move |connection, _| {
            let mut statement = connection.prepare_cached(
                "SELECT plugin, name, files, workspace_id FROM plugin_directories
                 WHERE user_id = ?1 ORDER BY plugin, name, digest",
            )?;
            let mut rows = statement.query([user.as_str()])?;
            let mut sets: BTreeMap<String, Vec<DeviceDirectory>> = BTreeMap::new();
            while let Some(row) = rows.next()? {
                let files: String = row.get(2)?;
                let workspace: Option<String> = row.get(3)?;
                let directory = DeviceDirectory {
                    name: row.get(1)?,
                    files: decode(DIRECTORIES, "files", serde_json::from_str(&files))?,
                    workspace: workspace
                        .map(|workspace| decode(DIRECTORIES, "workspace_id", WorkspaceId::try_from(workspace)))
                        .transpose()?,
                };
                sets.entry(row.get(0)?).or_default().push(directory);
            }
            Ok(sets)
        })
        .await
    }

    /// Replaces `plugin`'s device directories for `user` whole, in one
    /// transaction. A directory of a workspace that no longer exists is
    /// dropped, as the workspace's deletion drops those it had.
    pub async fn set_plugin_directories(
        &self,
        user: UserId,
        plugin: String,
        directories: Vec<DeviceDirectory>,
    ) -> Result<(), StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            transaction.execute(
                "DELETE FROM plugin_directories WHERE user_id = ?1 AND plugin = ?2",
                params![user.as_str(), plugin],
            )?;
            for directory in &directories {
                let files = serde_json::to_string(&directory.files)
                    .expect("a directory's files encode as JSON");
                transaction.execute(
                    "INSERT INTO plugin_directories (user_id, plugin, name, digest, files, workspace_id)
                     SELECT ?1, ?2, ?3, ?4, ?5, ?6
                     WHERE ?6 IS NULL OR EXISTS (SELECT 1 FROM workspaces WHERE id = ?6 AND user_id = ?1)",
                    params![
                        user.as_str(),
                        plugin,
                        directory.name,
                        directory.digest(),
                        files,
                        directory.workspace.as_ref().map(WorkspaceId::as_str)
                    ],
                )?;
            }
            transaction.commit()?;
            Ok(())
        })
        .await
    }
}

/// The blobs `user`'s plugins name: each value's list, and the files of each
/// device directory.
pub(crate) fn plugin_blobs(
    connection: &Connection,
    user: &UserId,
) -> Result<Vec<BlobRef>, StorageError> {
    let mut blobs = Vec::new();
    let mut values = connection.prepare_cached("SELECT blobs FROM plugin_values WHERE user_id = ?1")?;
    let mut rows = values.query([user.as_str()])?;
    while let Some(row) = rows.next()? {
        let named: Vec<BlobRef> =
            decode(TABLE, "blobs", serde_json::from_str(&row.get::<_, String>(0)?))?;
        blobs.extend(named);
    }
    let mut directories =
        connection.prepare_cached("SELECT files FROM plugin_directories WHERE user_id = ?1")?;
    let mut rows = directories.query([user.as_str()])?;
    while let Some(row) = rows.next()? {
        let files: Vec<DirectoryFile> =
            decode(DIRECTORIES, "files", serde_json::from_str(&row.get::<_, String>(0)?))?;
        blobs.extend(files.into_iter().map(|file| file.blob));
    }
    Ok(blobs)
}

/// `blobs` as their column holds them.
fn blob_list(blobs: &[BlobRef]) -> String {
    let names: Vec<&str> = blobs.iter().map(BlobRef::as_str).collect();
    serde_json::to_string(&names).expect("names encode as JSON")
}

fn plugin_value(document: &str, revision: i64) -> Result<PluginValue, StorageError> {
    Ok(PluginValue {
        document: decode(TABLE, "document", serde_json::from_str(document))?,
        revision: decode(TABLE, "revision", u64::try_from(revision))?,
    })
}
