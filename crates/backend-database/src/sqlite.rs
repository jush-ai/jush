//! Settings, space reclamation and the errors of a connection's own thread.

use std::time::Duration;

use rusqlite::Connection;

use super::StorageError;

/// How long a statement waits for a lock another connection holds.
pub(crate) const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// WAL, foreign keys and the busy timeout.
pub(crate) fn configure(connection: &Connection) -> Result<(), StorageError> {
    let mode: String =
        connection.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(StorageError::JournalMode(mode));
    }
    connection.pragma_update(None, "foreign_keys", true)?;
    connection.busy_timeout(BUSY_TIMEOUT)?;
    Ok(())
}

/// The number of pages SQLite can reuse without growing the file.
pub(crate) fn free_pages(connection: &Connection) -> rusqlite::Result<i64> {
    connection.prepare_cached("PRAGMA main.freelist_count")?.query_row([], |row| row.get(0))
}

/// Whether to run another batch now, later, or not at all.
pub(crate) enum Reclaim {
    More,
    Busy,
    Done,
}

/// Give foreground traffic its usual lock timeout, but never wait for a
/// reader or writer in maintenance. A migration runs alone and uses
/// `give_back` directly.
pub(crate) fn reclaim(connection: &Connection, pages: i64) -> Result<Reclaim, StorageError> {
    connection.busy_timeout(Duration::ZERO)?;
    let result = reclaim_batch(connection, pages);
    connection.busy_timeout(BUSY_TIMEOUT)?;
    result
}

fn reclaim_batch(connection: &Connection, pages: i64) -> Result<Reclaim, StorageError> {
    // Copying every frame isn't enough: a reader of the latest snapshot can
    // still force the next batch to append to the log instead of reusing it.
    let busy = |sql| connection.query_row(sql, [], |row| row.get::<_, bool>(0));
    if busy("PRAGMA main.wal_checkpoint(RESTART)")? {
        return Ok(Reclaim::Busy);
    }
    if give_back(connection, pages)? {
        return Ok(Reclaim::More);
    }
    // A writer may stay open long after the last batch. Give back the log too.
    if busy("PRAGMA main.wal_checkpoint(TRUNCATE)")? {
        return Ok(Reclaim::Busy);
    }
    Ok(Reclaim::Done)
}

/// Returns up to `pages` free pages to the file system. Only another batch
/// that can make progress is worth asking for: a database made without
/// incremental vacuum can have free pages but give none back.
pub(crate) fn give_back(connection: &Connection, pages: i64) -> Result<bool, StorageError> {
    let before = free_pages(connection)?;
    if before == 0 {
        return Ok(false);
    }
    vacuum(connection, &format!("PRAGMA main.incremental_vacuum({pages})"))?;
    let left = free_pages(connection)?;
    Ok(left > 0 && left < before)
}

pub(crate) fn vacuum(connection: &Connection, pragma: &str) -> Result<(), StorageError> {
    // Each step frees one page. execute_batch stops at the first row.
    let mut vacuum = connection.prepare_cached(pragma)?;
    let mut steps = vacuum.query([])?;
    while steps.next()?.is_some() {}
    Ok(())
}

/// The error of work that ran on a connection's thread.
pub(crate) fn flatten(error: tokio_rusqlite::Error<StorageError>) -> StorageError {
    match error {
        tokio_rusqlite::Error::Error(error) => error,
        tokio_rusqlite::Error::Close((_, error)) => StorageError::Sqlite(error),
        _ => StorageError::Closed,
    }
}

/// Closes a connection and waits for its thread to close the database.
pub(crate) async fn close(connection: tokio_rusqlite::Connection) -> Result<(), StorageError> {
    match connection.close().await {
        Ok(()) => Ok(()),
        Err(tokio_rusqlite::Error::Close((_, error)) | tokio_rusqlite::Error::Error(error)) => {
            Err(StorageError::Sqlite(error))
        }
        Err(_) => Err(StorageError::Closed),
    }
}
