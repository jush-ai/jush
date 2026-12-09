//! Read-only SQLite queries (`subscription-cli.query-sqlite`).
//!
//! Opens a database on the machine in read-only mode, verifies that the
//! prepared statement makes no writes, binds its parameters, and returns the
//! resulting rows. It knows nothing about any CLI or schema.

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use jush_command_package_subscription_cli_protocol::{SqliteQueryRequest, SqliteRows, SqliteValue};
use rusqlite::types::{Value, ValueRef};
use rusqlite::{Connection, OpenFlags};

use crate::install::OperationError;

/// How long a read waits for a concurrent writer before failing: long enough
/// to outlast a short WAL commit without holding a turn for good.
const BUSY_TIMEOUT: Duration = Duration::from_millis(2_000);

/// Parses and executes a read-only SQLite query request off the async runtime.
pub async fn query(input: &[u8]) -> Result<SqliteRows, OperationError> {
    let request = SqliteQueryRequest::parse(input)
        .map_err(|error| OperationError::InvalidRequest(error.to_string()))?;
    tokio::task::spawn_blocking(move || run(&request))
        .await
        .map_err(|error| OperationError::QueryFailed(error.to_string()))?
}

fn run(request: &SqliteQueryRequest) -> Result<SqliteRows, OperationError> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let connection = Connection::open_with_flags(&request.path, flags)
        .map_err(|error| OperationError::QueryFailed(error.to_string()))?;
    connection
        .busy_timeout(BUSY_TIMEOUT)
        .map_err(|error| OperationError::QueryFailed(error.to_string()))?;
    let mut statement = connection
        .prepare(&request.sql)
        .map_err(|error| OperationError::InvalidRequest(error.to_string()))?;
    if !statement.readonly() {
        return Err(OperationError::InvalidRequest(
            "only read-only SQLite queries are allowed".into(),
        ));
    }
    let params: Vec<Value> = request
        .params
        .iter()
        .map(to_rusqlite)
        .collect::<Result<_, _>>()?;
    let columns = statement.column_count();
    let mut cursor = statement
        .query(rusqlite::params_from_iter(params))
        .map_err(|error| OperationError::QueryFailed(error.to_string()))?;
    let mut rows = Vec::new();
    while let Some(row) = cursor
        .next()
        .map_err(|error| OperationError::QueryFailed(error.to_string()))?
    {
        let mut cells = Vec::with_capacity(columns);
        for index in 0..columns {
            let cell = row
                .get_ref(index)
                .map_err(|error| OperationError::QueryFailed(error.to_string()))?;
            cells.push(from_rusqlite(cell));
        }
        rows.push(cells);
    }
    Ok(SqliteRows { rows })
}

fn to_rusqlite(value: &SqliteValue) -> Result<Value, OperationError> {
    Ok(match value {
        SqliteValue::Null => Value::Null,
        SqliteValue::Integer(number) => Value::Integer(*number),
        SqliteValue::Real(number) => Value::Real(*number),
        SqliteValue::Text(text) => Value::Text(text.clone()),
        SqliteValue::Blob(encoded) => {
            let bytes = STANDARD
                .decode(encoded.as_bytes())
                .map_err(|error| OperationError::InvalidRequest(format!("invalid base64 blob: {error}")))?;
            Value::Blob(bytes)
        }
    })
}

fn from_rusqlite(value: ValueRef<'_>) -> SqliteValue {
    match value {
        ValueRef::Null => SqliteValue::Null,
        ValueRef::Integer(number) => SqliteValue::Integer(number),
        ValueRef::Real(number) => SqliteValue::Real(number),
        ValueRef::Text(bytes) => SqliteValue::Text(String::from_utf8_lossy(bytes).into_owned()),
        ValueRef::Blob(bytes) => SqliteValue::Blob(STANDARD.encode(bytes)),
    }
}
