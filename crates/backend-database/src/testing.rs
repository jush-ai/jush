//! What the crate's test reads of each database's schemas, behind the
//! `testing` feature: the control database's, a core's and a conversation's,
//! whose schemas are the core store's, and the product store's.

use jush_backend_product_store::schema::PRODUCT;
use jush_core_store::schema::{CONVERSATION, CORE, NoBlobs, Schema};
use jush_web_api_protocol::ids::ProviderId;
use rusqlite::Connection;

use super::StorageError;
use super::schema::{CONTROL, ControlSteps};
use super::DatabaseKind;

/// The text of `kind`'s current schema.
pub fn current(kind: DatabaseKind) -> &'static str {
    match kind {
        DatabaseKind::Control => CONTROL.sql,
        DatabaseKind::Core => CORE.sql,
        DatabaseKind::Product => PRODUCT.sql,
        DatabaseKind::Conversation => CONVERSATION.sql,
    }
}

/// The text of each schema in `kind`'s history, oldest first.
pub fn history(kind: DatabaseKind) -> Vec<&'static str> {
    match kind {
        DatabaseKind::Control => CONTROL.history_sql().collect(),
        DatabaseKind::Core => CORE.history_sql().collect(),
        DatabaseKind::Product => PRODUCT.history_sql().collect(),
        DatabaseKind::Conversation => CONVERSATION.history_sql().collect(),
    }
}

/// The version a database of the schema `sql` records.
pub fn version_of(sql: &str) -> i32 {
    jush_core_store::schema::version_of(sql)
}

/// Gives the database of `connection` `kind`'s current schema, as an open
/// does, with no blob to read and no vault to seal again.
pub fn migrate(kind: DatabaseKind, connection: &mut Connection) -> Result<(), StorageError> {
    let path = std::path::Path::new("test");
    match kind {
        DatabaseKind::Control => CONTROL.apply(connection, path, &NoSeals),
        DatabaseKind::Core => CORE.apply(connection, path, &()),
        DatabaseKind::Product => PRODUCT.apply(connection, path, &()),
        DatabaseKind::Conversation => CONVERSATION.apply(connection, path, &NoBlobs),
    }
}

/// Gives the control database of `connection` its current schema, as an
/// open does, with `seals` sealing again what its steps re-encode.
pub fn migrate_control(connection: &mut Connection, seals: &(dyn ControlSteps + 'static)) -> Result<(), StorageError> {
    CONTROL.apply(connection, std::path::Path::new("test"), seals)
}

/// Gives the control database of `connection` the schema `to`, one of the
/// control history's, by the steps before it, with `seals` sealing again what
/// they re-encode, or none: a test of a step reads what it left in a table
/// a later step moves out of the control database.
pub fn migrate_control_to(
    connection: &mut Connection,
    to: &'static str,
    seals: Option<&(dyn ControlSteps + 'static)>,
) -> Result<(), StorageError> {
    let end = CONTROL
        .history
        .iter()
        .position(|shipped| shipped.sql == to)
        .expect("the schema is one of the control history's");
    let schema = Schema {
        sql: to,
        initial: CONTROL.initial,
        history: &CONTROL.history[..end],
        alternatives: &[],
    };
    schema.apply(connection, std::path::Path::new("test"), seals.unwrap_or(&NoSeals))
}

/// No vault: a step that re-encodes a sealed value fails.
struct NoSeals;

impl ControlSteps for NoSeals {
    fn data_directory(&self) -> &std::path::Path {
        std::path::Path::new("test")
    }

    fn provider_config(&self, id: &ProviderId, _: &str, _: &[u8]) -> Result<Vec<u8>, String> {
        Err(format!("no key opens the configuration of entry {id} here"))
    }

    fn schedule_secret(&self, id: &str, _: &[u8]) -> Result<Vec<u8>, String> {
        Err(format!("no key opens the secret of schedule {id} here"))
    }

    fn provider_endpoint_on_device(
        &self,
        id: &ProviderId,
        _: &[u8],
        _: &dyn Fn(&str) -> bool,
    ) -> Result<Option<(String, Vec<u8>)>, String> {
        Err(format!("no key opens the configuration of entry {id} here"))
    }

    fn provider_config_format_3(&self, id: &ProviderId, _: &[u8]) -> Result<Option<Vec<u8>>, String> {
        Err(format!("no key opens the configuration of entry {id} here"))
    }

    fn credential_values(&self, _: &str, _: &str, id: &str, _: &[u8]) -> Result<Vec<u8>, String> {
        Err(format!("no key opens the values of credential {id} here"))
    }

    fn schedule_plugin_secret(&self, _: &str, id: &str, _: &str, _: &[u8]) -> Result<Vec<u8>, String> {
        Err(format!("no key opens the secret of schedule {id} here"))
    }

    fn put_blob(&self, _: &str, _: Vec<u8>) -> Result<String, String> {
        Err("no object store keeps a blob here".to_owned())
    }
}
