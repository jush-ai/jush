//! The settings every database connection opens with, and the errors of a
//! connection's own thread.

use std::time::Duration;

use rusqlite::Connection;

use super::StorageError;

/// How long a statement waits for a lock another connection holds.
pub const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Keep the working set of the long-lived indexes parsed. A page reads
/// many more than the default 16 statements in turn, and parsing one can
/// cost several indexed reads. Per-conversation connections need far fewer.
pub fn configure_index(connection: &Connection) -> Result<(), StorageError> {
    const STATEMENTS_KEPT: usize = 1024;
    configure(connection)?;
    connection.set_prepared_statement_cache_capacity(STATEMENTS_KEPT);
    Ok(())
}

/// WAL, foreign keys and the busy timeout.
pub fn configure(connection: &Connection) -> Result<(), StorageError> {
    let mode: String =
        connection.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(StorageError::JournalMode(mode));
    }
    connection.pragma_update(None, "foreign_keys", true)?;
    connection.busy_timeout(BUSY_TIMEOUT)?;
    Ok(())
}

/// The error of work that ran on a connection's thread.
pub fn flatten(error: tokio_rusqlite::Error<StorageError>) -> StorageError {
    match error {
        tokio_rusqlite::Error::Error(error) => error,
        tokio_rusqlite::Error::Close((_, error)) => StorageError::Sqlite(error),
        _ => StorageError::Closed,
    }
}

/// Closes a connection and waits for its thread to close the database.
pub async fn close(connection: tokio_rusqlite::Connection) -> Result<(), StorageError> {
    match connection.close().await {
        Ok(()) => Ok(()),
        Err(tokio_rusqlite::Error::Close((_, error)) | tokio_rusqlite::Error::Error(error)) => {
            Err(StorageError::Sqlite(error))
        }
        Err(_) => Err(StorageError::Closed),
    }
}
