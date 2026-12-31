//! The free pages of idle conversations. A read of the current database
//! (including the background reads at startup) or a write can find them.
//! The free list and the file's size reveal unfinished work after a crash.

use std::path::Path;
use std::sync::Weak;
use std::time::Duration;

use rusqlite::{Connection, ErrorCode, OpenFlags};
use tokio::sync::watch;
use tokio::time::Instant;

use super::{DatabaseFile, Stores, holding};
use crate::sqlite::Reclaim;
use crate::{StorageError, schema, sqlite};

/// About 1 MiB with the usual pages. Leave smaller gaps for the next save
/// to reuse, and never make a new writer wait for a whole file to shrink.
const BATCH: i64 = 256;
/// Give foreground work time between rounds, including when a reader keeps
/// a checkpoint from finishing.
const PAUSE: Duration = Duration::from_millis(100);

impl Stores {
    /// Maintenance must never turn a successful read or commit into a failure.
    pub(super) fn notice_space(&self, file: &DatabaseFile, connection: &Connection, file_bytes: Option<u64>) {
        if sqlite::free_pages(connection).is_ok_and(|pages| pages >= BATCH)
            || file_bytes.is_some_and(|bytes| needs_checkpoint(connection, bytes).unwrap_or(false))
        {
            let mut writers = self.lock();
            if !writers.closed && writers.pending.insert(file.clone()) && !writers.held.contains_key(file) {
                self.wake.send_replace(());
            }
        }
    }

    /// A writer can open or the conversation disappear between rounds. Take
    /// the file's turn anew and recheck the request under it. A new call on
    /// a cached writer needn't take the turn: serialize with it on its thread.
    async fn reclaim(&self, file: &DatabaseFile) -> Result<Reclaim, StorageError> {
        let Some(turn) = self.opening.try_acquire(file.clone()) else {
            return Ok(Reclaim::Busy);
        };
        let writer = {
            let mut writers = self.lock();
            if writers.closed || writers.held.contains_key(file) || !writers.pending.remove(file) {
                return Ok(Reclaim::Done);
            }
            writers.open.peek(file).cloned()
        };
        if let Some(writer) = writer {
            return writer.call(|connection| sqlite::reclaim(connection, BATCH)).await.map_err(sqlite::flatten);
        }
        let path = file.path(&self.directory);
        holding(turn, move || on_disk(&path)).await.map(|(result, _)| result)
    }
}

/// One batch per eligible file per round. A new request wakes an idle task,
/// but does not shorten the pause for a file that is still busy.
pub(super) async fn run(stores: Weak<Stores>, mut wake: watch::Receiver<()>) {
    let mut next = None;
    loop {
        if let Some(at) = next {
            tokio::select! {
                () = tokio::time::sleep_until(at) => {}
                _ = wake.changed() => {
                    if stores.upgrade().is_none_or(|owner| owner.lock().closed) { return; }
                    continue;
                }
            }
        } else if wake.changed().await.is_err() {
            return;
        }
        let Some(owner) = stores.upgrade() else { return };
        let files: Vec<_> = {
            let writers = owner.lock();
            if writers.closed { return; }
            writers.pending.iter().filter(|file| !writers.held.contains_key(*file)).cloned().collect()
        };
        next = None;
        for file in files {
            if owner.lock().closed { return; }
            match owner.reclaim(&file).await {
                Ok(Reclaim::Done) => continue,
                Ok(Reclaim::More | Reclaim::Busy) => {}
                Err(StorageError::Sqlite(error)) if matches!(error.sqlite_error_code(),
                    Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)) => {}
                Err(error) => {
                    tracing::warn!(event = "conversation.reclaim_failed", conversation = %file.0, %error,
                        "the conversation's free pages could not be returned");
                    continue;
                }
            }
            owner.lock().pending.insert(file);
            next = Some(Instant::now() + PAUSE);
        }
    }
}

fn on_disk(path: &Path) -> Result<Reclaim, StorageError> {
    if !path.try_exists()? {
        return Ok(Reclaim::Done);
    }
    let connection = Connection::open_with_flags(
        path, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(Duration::ZERO)?;
    let version: i32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if !schema::CONVERSATION.opens_as_is(version) {
        return Ok(Reclaim::Done);
    }
    sqlite::reclaim(&connection, BATCH)
}

/// The last batch can be committed only in the write-ahead log at a crash.
/// A read-only connection sees no free pages and won't shrink the main file
/// on close. Its snapshot already includes the new size.
fn needs_checkpoint(connection: &Connection, file_bytes: u64) -> rusqlite::Result<bool> {
    let pages: u32 = connection.query_row("PRAGMA main.page_count", [], |row| row.get(0))?;
    let size: u32 = connection.query_row("PRAGMA main.page_size", [], |row| row.get(0))?;
    Ok(u64::from(pages) * u64::from(size) < file_bytes)
}
