//! The control database's schema and its history, and the kinds of database
//! a server's upgrade asks about.
//!
//! ```text
//! schema/
//!   control.sql                     the current schema
//!   control/                        its history, oldest first:
//!     mod.rs                          the list of its steps
//!     from_<release>.sql              a schema a server may hold
//!     from_<release>.rs               the step from it to the next
//! ```
//!
//! The machinery, and the rules every step follows, are the core store's
//! (`crates/core-store/src/schema/mod.rs`). A step of this history is handed
//! the vault, which alone seals again what it re-encodes, and the data
//! directory ([`ControlSteps`]).
//!
//! The test of the crate (`tests/backend-database/`) takes every step of the
//! history from an empty database of its schema and compares the result with
//! a new database of the current one.

use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
};

use jush_backend_product_store::{PRODUCT_DATABASE, schema::PRODUCT};
use jush_core_store::StorageError;
use jush_core_store::schema::{CONVERSATION, CORE, Schema, SchemaFit, schema_fit};
use jush_core_store::store::{CONVERSATION_DATABASES, CORE_DATABASE};
use jush_web_api_protocol::ids::ProviderId;

use crate::core_stores::USER_DATA;

pub(crate) use jush_core_store::schema::{corrupt, corrupt_text};

mod control;

/// A step of the control database's history.
pub(crate) type Migration = jush_core_store::schema::Migration<dyn ControlSteps>;
/// A schema of the control database's history.
pub(crate) type Shipped = jush_core_store::schema::Shipped<dyn ControlSteps>;

/// The control database's schema. Its history holds every schema a server
/// may hold before the current one (`upgrades.md` § A development build on
/// a server).
pub const CONTROL: Schema<dyn ControlSteps> = Schema {
    initial: "",
    sql: include_str!("control.sql"),
    history: control::HISTORY,
    alternatives: control::ALTERNATIVES,
};

/// The name of the control database in the data directory.
pub const CONTROL_DATABASE: &str = "control.sqlite";

/// A kind of database, as a server's upgrade asks about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatabaseKind {
    Control,
    Core,
    /// What the server keeps of a user for the web app, beside the core's.
    Product,
    Conversation,
}

/// The databases in the data directory `data`, relative to it, with their
/// kinds: the control database, each user's, and the conversations' that a
/// release from before the users' directories keeps beside the control
/// database, which its migration moves.
pub fn databases(data: &Path) -> io::Result<Vec<(PathBuf, DatabaseKind)>> {
    let mut databases = vec![(PathBuf::from(CONTROL_DATABASE), DatabaseKind::Control)];
    for user in names(&data.join(USER_DATA))? {
        let user = Path::new(USER_DATA).join(user);
        databases.push((user.join(CORE_DATABASE), DatabaseKind::Core));
        databases.push((user.join(PRODUCT_DATABASE), DatabaseKind::Product));
        conversations(data, &user.join(CONVERSATION_DATABASES), &mut databases)?;
    }
    conversations(data, Path::new(CONVERSATION_DATABASES), &mut databases)?;
    let mut found = Vec::new();
    for entry in databases {
        if data.join(&entry.0).try_exists()? {
            found.push(entry);
        }
    }
    let mut databases = found;
    databases.sort_by(|(left, _), (right, _)| left.cmp(right));
    Ok(databases)
}

/// Adds the conversations' databases in `directory` of `data`.
fn conversations(data: &Path, directory: &Path, databases: &mut Vec<(PathBuf, DatabaseKind)>) -> io::Result<()> {
    for name in names(&data.join(directory))? {
        if Path::new(&name).extension().is_some_and(|extension| extension == "sqlite") {
            databases.push((directory.join(name), DatabaseKind::Conversation));
        }
    }
    Ok(())
}

/// The names in `directory`; none when it is not there.
fn names(directory: &Path) -> io::Result<Vec<OsString>> {
    match std::fs::read_dir(directory) {
        Ok(entries) => entries.map(|entry| Ok(entry?.file_name())).collect(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

/// What this build would do with the database of `kind` at `path` as it
/// opens it. The database is read, never written.
pub fn database_fit(path: &Path, kind: DatabaseKind) -> Result<SchemaFit, StorageError> {
    match kind {
        DatabaseKind::Control => schema_fit(path, &CONTROL),
        DatabaseKind::Core => schema_fit(path, &CORE),
        DatabaseKind::Product => schema_fit(path, &PRODUCT),
        DatabaseKind::Conversation => schema_fit(path, &CONVERSATION),
    }
}

/// What the control migrations work with: the data directory, and the vault,
/// which alone holds the key sealed values are sealed under and knows their
/// format.
pub trait ControlSteps: Send + Sync {
    /// The directory the control database is in, and the users' data with it.
    fn data_directory(&self) -> &Path;

    /// Entry `id` of `family`'s configuration `sealed`, opened, decoded and
    /// checked in the format the schema before names, and sealed again in
    /// the format of the schema after it; an error, which never quotes the
    /// configuration, says why it cannot be read.
    fn provider_config(&self, id: &ProviderId, family: &str, sealed: &[u8]) -> Result<Vec<u8>, String>;

    /// The URL secret `sealed` for the automation `id`, opened and sealed
    /// again for the schedule of the same id; an error, which never quotes
    /// the secret, says why it cannot be opened.
    fn schedule_secret(&self, id: &str, sealed: &[u8]) -> Result<Vec<u8>, String>;

    /// Entry `id`'s configuration `sealed`, opened: when its endpoint's host
    /// is a device's id that `owned` accepts, that device and the
    /// configuration sealed again with the endpoint on the device itself
    /// (`schema/control/from_0_1_5860.rs`); none for any other endpoint. An
    /// error, which never quotes the configuration, says why it cannot be
    /// read.
    fn provider_endpoint_on_device(
        &self,
        id: &ProviderId,
        sealed: &[u8],
        owned: &dyn Fn(&str) -> bool,
    ) -> Result<Option<(String, Vec<u8>)>, String>;

    /// Entry `id`'s configuration `sealed`, opened: one of format 2 sealed
    /// again in format 3, without its image and video shapes and a
    /// compatible entry's image and video models
    /// (`schema/control/from_0_1_5979_reply_block_shares.rs`); none for one of format 3. An
    /// error, which never quotes the configuration, says why it cannot be
    /// read.
    fn provider_config_format_3(&self, id: &ProviderId, sealed: &[u8]) -> Result<Option<Vec<u8>>, String>;

    /// The values `sealed` of the credential `id` of `user`, named `name`,
    /// opened and sealed again as the credentials plugin's secret `id`
    /// (`schema/control/from_0_1_65_one_core_per_user.rs`); an error, which
    /// never quotes the values, says why they cannot be opened.
    fn credential_values(&self, user: &str, name: &str, id: &str, sealed: &[u8]) -> Result<Vec<u8>, String>;

    /// The URL secret `sealed` of the schedule `id` of `user`, opened and
    /// sealed again as the schedules plugin's secret `name`
    /// (`schema/control/from_0_1_65_one_core_per_user.rs`); an error, which
    /// never quotes the secret, says why it cannot be opened.
    fn schedule_plugin_secret(&self, user: &str, id: &str, name: &str, sealed: &[u8]) -> Result<Vec<u8>, String>;

    /// Keeps `bytes` as a blob of `user`'s in the object store and answers
    /// its name, which a value of a plugin's names
    /// (`schema/control/from_0_1_65_one_core_per_user.rs`); an error says
    /// why it cannot be kept.
    fn put_blob(&self, user: &str, bytes: Vec<u8>) -> Result<String, String>;
}

