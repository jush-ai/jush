//! The tree store over a conversation's database: a node's record is its
//! `nodes` row, and its checkpoint is that row's state with the node's
//! `blocks` rows. Creating, saving, closing, reopening and deleting a node
//! are each one transaction on the conversation's writer connection, where
//! rows are also serialized and decoded. Every row read is decoded and
//! checked, and corrupt data stops the read.
//!
//! Blocks hold their media by reference, and a checkpoint that holds media
//! bytes is refused; each node's session reaches the conversation owner's
//! blob namespace through its store (`crates/core-blobs/src/blobs.rs`).
//!
//! The same readings serve what the web app reads without a live session: a
//! conversation's summary facts and its history, on a read-only connection,
//! which keep the media references.
//!
//! A block's row changes only while the block is produced; once settled it
//! is never rewritten or deleted. An edit, Regenerate, a retry or an unwind
//! adds rows on a new branch and moves the node's current leaf, so `blocks`
//! is a tree of rows, each naming the row it follows. The node's current
//! path (`path`) is derived from them and stored beside them for page reads:
//! with the search index, one of the two stored copies of derived data.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::{ControlFlow, Range};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use jush_agent_store::{AgentTreeStore, RunningCommand, SessionStore, StoredCommand, StoredOutput, Switched};
use jush_agent_store::{
    ExecutionInput, ExecutionProgress, Checkpoint, CheckpointState, CheckpointUpdate, ClosePhase, EarlierRows, Kind, NodeClose, NodeRecord,
    Placement, Rows, SavedVersions, SideOf, StoreError, StoredPrefix, SwitchedBefore, Work, media::BlobStore, turn_of, work_of,
};
use jush_runner_client::decode_output;
use jush_conversation_lane_protocol::{BlockVersions, PAGE_BLOCKS, PageAt, TurnSpeed, page};
use jush_web_api_protocol::conversations::{CompactionSummary, EndedCommand, TranscriptQuery};
use jush_shared_types::{
    AgentMessage, Block, BlockId, CommandEnd, CommandId, CompletionId, ContextFacts,
    ModelSelection, NodeId, QueuedMessage, Sequence, SessionPhase, ShellToolView, ShellViewStatus, Timestamp,
    ToolCallBlock, ToolCallStatus, ToolView, TurnId, is_blank,
};
use futures_util::future::LocalBoxFuture;
use jush_web_api_protocol::ids::{ConversationId, ShareToken};
use jush_agent_store::media::block_blobs;
use crate::path::{self, PATH_LENGTH, PATH_ROWS, POSITION, Path, RUN_NODE, Segment};
use crate::shares;
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params, params_from_iter};

use super::StorageError;
use super::columns::{count, decode, instant, integer, json, to_json};
use super::command_outputs::{self, OutputRow};
use super::contents;
use super::records::{self, Codec, Stored, record_of};
use super::conversations::{ConversationDb, WriterHold};
use super::search::{IndexedAgent, IndexedMessage, TranscriptChange, searchable_text};
use super::{conversation_attachments, running, sequences};

/// What a tree store tells after each commit that writes a node's checkpoint,
/// closes, reopens or deletes a node, with that node.
///
/// A conversation's summary reads its root's checkpoint. A commit that writes the
/// root's checkpoint also tells what it changed for the search index, extracted on
/// the database's thread, where the decoded blocks stay; the others tell none.
pub type Saved = Rc<dyn Fn(&NodeId, Option<TranscriptChange>)>;

/// One conversation's agent tree in its database, with its owner's blobs.
pub struct SqliteTreeStore {
    db: ConversationDb,
    blobs: Arc<dyn BlobStore>,
    saved: Saved,
    /// A live tree keeps its store, and so its writer, while it lives.
    _writer: WriterHold,
}

impl SqliteTreeStore {
    pub fn new(db: ConversationDb, blobs: Arc<dyn BlobStore>, saved: Saved) -> Self {
        Self { _writer: db.hold(), db, blobs, saved }
    }

    /// Creates the node of `record` with its first checkpoint `initial`, its
    /// path starting as `start` says.
    async fn create(&self, record: NodeRecord, start: Start, initial: CheckpointUpdate) -> Result<(), StoreError> {
        let completions = initial.carried_completions()?;
        let node = record.id.clone();
        let started = !matches!(start, Start::Empty);
        let change = self
            .db
            .call(move |connection| {
                let attached = match &start {
                    Start::Copied(Some(file), _) => {
                        connection.execute("ATTACH DATABASE ?1 AS source", [file.to_string_lossy()])?;
                        true
                    }
                    _ => false,
                };
                let prefix = match &start {
                    Start::Empty => Prefix::None,
                    Start::Copied(file, prefix) => Prefix::Copied(if file.is_some() { "source" } else { "main" }, prefix),
                    Start::Shared(prefix) => Prefix::Shared(prefix),
                };
                let created = create_in(connection, &record, prefix, &initial, &completions);
                if attached {
                    connection.execute("DETACH DATABASE source", [])?;
                }
                // A node that starts with rows is indexed for search whole, as
                // its publication marks it.
                created.map(|created| created.map(|change| change.filter(|_| !started)))
            })
            .await
            .map_err(store_error)??;
        (self.saved)(&node, change);
        Ok(())
    }
}

/// Where a new node's path starts.
enum Start {
    /// Nowhere: the node's first blocks are `initial`'s.
    Empty,
    /// After rows copied as its own from a conversation's database file, or
    /// from this one with none.
    Copied(Option<std::path::PathBuf>, StoredPrefix),
    /// After rows of this conversation's tree that stay their node's, which
    /// the new node's path names.
    Shared(StoredPrefix),
}

/// [`Start`] inside the transaction that creates the node, a copy's rows in
/// the schema it names.
enum Prefix<'a> {
    None,
    Copied(&'a str, &'a StoredPrefix),
    Shared(&'a StoredPrefix),
}

/// Take the write lock before reading the path. Upgrading a read snapshot
/// in WAL mode can fail with SQLITE_BUSY without waiting for the writer.
fn write_transaction(connection: &mut Connection) -> rusqlite::Result<Transaction<'_>> {
    connection.transaction_with_behavior(TransactionBehavior::Immediate)
}

/// The node `record` with its first checkpoint `initial` in one
/// transaction, after the rows of `prefix`.
fn create_in(
    connection: &mut Connection,
    record: &NodeRecord,
    prefix: Prefix<'_>,
    initial: &CheckpointUpdate,
    completions: &[CompletionId],
) -> Result<Result<Option<TranscriptChange>, StoreError>, StorageError> {
    let transaction = match prefix {
        // BEGIN IMMEDIATE would also take a write lock on the attached source.
        Prefix::Copied("source", _) => connection.transaction()?,
        _ => write_transaction(connection)?,
    };
    if node_by_id(&transaction, &record.id)?.is_some() {
        return Ok(Err(StoreError::Failed(format!("node {} already exists", record.id))));
    }
    insert_node(&transaction, record, initial)?;
    let started = match prefix {
        Prefix::None => Ok(()),
        Prefix::Copied(schema, prefix) => copy_prefix(&transaction, &record.id, schema, prefix)?,
        Prefix::Shared(prefix) => share_prefix(&transaction, &record.id, prefix)?,
    };
    if let Err(refused) = started {
        return Ok(Err(refused));
    }
    if let Err(refused) = write_checkpoint(&transaction, &record.id, initial, completions)? {
        return Ok(Err(refused));
    }
    // A new node follows the empty transcript.
    let change = node_version_of(&transaction, &record.id)?.map(|(agent, version)| {
        TranscriptChange::new(agent, SavedVersion::default(), version, &initial.changed_blocks)
    });
    transaction.commit()?;
    Ok(Ok(change))
}

/// Copies the rows of `prefix`, of `schema`'s `blocks`, as the first rows
/// of `node`'s path, each following the one before, with the blobs and
/// attachments they name: the chain of rows from its leaf back to its
/// path's first, so a later switch of the source leaves it as captured.
///
/// The records are copied as they are stored, with the contents they name
/// and the dictionary they were compressed with, so no block is decoded.
fn copy_prefix(
    transaction: &Transaction<'_>,
    node: &NodeId,
    schema: &str,
    prefix: &StoredPrefix,
) -> Result<Result<(), StoreError>, StorageError> {
    let length = count(prefix.length);
    transaction.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS fork_rows (source INTEGER PRIMARY KEY, idx INTEGER NOT NULL);
         CREATE TEMP TABLE IF NOT EXISTS fork_dictionaries (source INTEGER PRIMARY KEY, id INTEGER NOT NULL);
         DELETE FROM temp.fork_rows;
         DELETE FROM temp.fork_dictionaries;",
    )?;
    transaction.execute(
        &format!(
            "WITH RECURSIVE chain (idx, follows, depth) AS (
               SELECT idx, follows, 0 FROM {schema}.blocks WHERE node_id = ?1 AND idx = ?2
               UNION ALL
               SELECT row.idx, row.follows, chain.depth + 1 FROM {schema}.blocks AS row
                 JOIN chain ON row.node_id = ?1 AND row.idx = chain.follows
             )
             INSERT INTO temp.fork_rows (source, idx) SELECT idx, ?3 - 1 - depth FROM chain"
        ),
        params![prefix.node.as_str(), integer(prefix.leaf), length],
    )?;
    let copied: i64 = transaction.query_row("SELECT count(*) FROM temp.fork_rows WHERE idx >= 0", [], |row| row.get(0))?;
    let total: i64 = transaction.query_row("SELECT count(*) FROM temp.fork_rows", [], |row| row.get(0))?;
    if copied != length || total != length {
        return Ok(Err(StoreError::Failed(format!(
            "the prefix of node {} is not {} rows",
            prefix.node, prefix.length
        ))));
    }
    // The dictionaries the copied records were compressed with, which a
    // database of its own receives as its own.
    if schema == "main" {
        transaction.execute("INSERT INTO temp.fork_dictionaries (source, id) SELECT id, id FROM main.dictionaries", [])?;
    } else {
        let used: Vec<i64> = transaction
            .prepare(&format!(
                "SELECT DISTINCT row.dictionary FROM temp.fork_rows AS copy
                   JOIN {schema}.blocks AS row ON row.node_id = ?1 AND row.idx = copy.source
                 WHERE row.dictionary IS NOT NULL ORDER BY row.dictionary"
            ))?
            .query_map([prefix.node.as_str()], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for source in used {
            let id: i64 = transaction.query_row(
                &format!("INSERT INTO main.dictionaries (bytes) SELECT bytes FROM {schema}.dictionaries WHERE id = ?1 RETURNING id"),
                [source],
                |row| row.get(0),
            )?;
            transaction.execute("INSERT INTO temp.fork_dictionaries (source, id) VALUES (?1, ?2)", params![source, id])?;
        }
        transaction.execute(
            &format!(
                "INSERT OR IGNORE INTO main.contents (hash, bytes)
                 SELECT held.hash, held.bytes FROM {schema}.contents AS held
                 WHERE held.id IN (
                   SELECT named.content FROM temp.fork_rows AS copy
                     JOIN {schema}.blocks AS row ON row.node_id = ?1 AND row.idx = copy.source
                     JOIN {schema}.block_contents AS named ON named.record = row.record
                 )"
            ),
            [prefix.node.as_str()],
        )?;
    }
    transaction.execute(
        &format!(
            "INSERT INTO blocks (node_id, idx, follows, replaces, format, type, id, turn_id, command, source, status,
               forkable, placement, created_at, outside_turn, resumed, summary_tokens, dictionary, body, left_running)
             SELECT ?1, copy.idx, CASE copy.idx WHEN 0 THEN NULL ELSE copy.idx - 1 END, NULL,
               row.format, row.type, row.id, row.turn_id, row.command, row.source, row.status, row.forkable,
               row.placement, row.created_at, row.outside_turn, row.resumed, row.summary_tokens,
               (SELECT id FROM temp.fork_dictionaries WHERE source = row.dictionary), row.body, row.left_running
             FROM temp.fork_rows AS copy JOIN {schema}.blocks AS row ON row.node_id = ?2 AND row.idx = copy.source
             ORDER BY copy.idx"
        ),
        params![node.as_str(), prefix.node.as_str()],
    )?;
    transaction.execute(
        &format!(
            "INSERT INTO block_contents (record, content)
             SELECT copied.record, held.id
             FROM temp.fork_rows AS copy
               JOIN {schema}.blocks AS row ON row.node_id = ?2 AND row.idx = copy.source
               JOIN {schema}.block_contents AS named ON named.record = row.record
               JOIN {schema}.contents AS source ON source.id = named.content
               JOIN main.contents AS held ON held.hash = source.hash
               JOIN main.blocks AS copied ON copied.node_id = ?1 AND copied.idx = copy.idx"
        ),
        params![node.as_str(), prefix.node.as_str()],
    )?;
    transaction.execute(
        &format!(
            "INSERT INTO block_blobs (node_id, idx, blob)
             SELECT ?1, copy.idx, named.blob
             FROM temp.fork_rows AS copy JOIN {schema}.block_blobs AS named ON named.node_id = ?2 AND named.idx = copy.source"
        ),
        params![node.as_str(), prefix.node.as_str()],
    )?;
    transaction.execute(
        &format!(
            "INSERT INTO block_attachments (node_id, idx, attachment)
             SELECT ?1, copy.idx, named.attachment
             FROM temp.fork_rows AS copy JOIN {schema}.block_attachments AS named ON named.node_id = ?2 AND named.idx = copy.source"
        ),
        params![node.as_str(), prefix.node.as_str()],
    )?;
    transaction.execute(
        "INSERT INTO path_runs (node_id, start, first, length) VALUES (?1, 0, 0, ?2)",
        params![node.as_str(), length],
    )?;
    transaction.execute(
        "UPDATE nodes SET leaf = ?2 WHERE id = ?1",
        params![node.as_str(), length - 1],
    )?;
    transaction.execute_batch("DELETE FROM temp.fork_rows; DELETE FROM temp.fork_dictionaries;")?;
    Ok(Ok(()))
}

/// Starts the path of `node` where `prefix` ends: its first positions name
/// the rows of the node `prefix` names, which stay that node's, and a later
/// switch of that node leaves them as captured. No row is copied, and no
/// block is read.
fn share_prefix(transaction: &Transaction<'_>, node: &NodeId, prefix: &StoredPrefix) -> Result<Result<(), StoreError>, StorageError> {
    match Path::starting_at(transaction, node.as_str(), prefix.node.as_str(), integer(prefix.leaf), count(prefix.length))? {
        Ok(path) => {
            path.write(transaction)?;
            Ok(Ok(()))
        }
        Err(reason) => Ok(Err(StoreError::Failed(reason))),
    }
}

/// The `nodes` row of `record`, with `initial`'s state, and its
/// `side_questions` row for a side question.
fn insert_node(transaction: &Transaction<'_>, record: &NodeRecord, initial: &CheckpointUpdate) -> Result<(), StorageError> {
    let (phase, closed_at, failure) = close_columns(record.closed.as_ref());
    // A side question is no agent: its number is none.
    let number = record.side.is_none().then_some(integer(record.number));
    transaction.execute(
        "INSERT INTO nodes (id, number, parent_id, description, profile, instructions, round, started_at,
           can_spawn, web_search, closed_phase, closed_at, failure, delivered, state,
           output_revision, forked_from, placement_device, placement_directory, context_limit, started_by, model)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, 0, ?16, ?17, ?18, ?19, ?20, ?21)",
        params![
            record.id.as_str(),
            number,
            record.parent.as_ref().map(NodeId::as_str),
            record.description,
            record.profile,
            record.instructions,
            integer(record.round),
            record.started_at.as_millisecond(),
            record.can_spawn_subagents,
            record.web_search,
            phase,
            closed_at,
            failure,
            record.delivered,
            to_json(&initial.state),
            record.forked_from.map(integer),
            record.placement.as_ref().and_then(|own| own.device.as_ref()),
            record.placement.as_ref().map(|own| &own.directory),
            record.context_limit,
            record.started_by.as_ref().map(BlockId::as_str),
            record.model.as_ref().map(to_json),
        ],
    )?;
    if let Some(side) = &record.side {
        transaction.execute(
            "INSERT INTO side_questions (node_id, block_id, start_offset, end_offset, quote, picture, question, asked_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                record.id.as_str(),
                side.block.as_str(),
                integer(side.start),
                integer(side.end),
                side.quote,
                side.picture.as_ref().map(|picture| serde_json::to_string(picture).expect("a media source serializes")),
                serde_json::to_string(&side.question).expect("content serializes"),
                side.asked_at.as_millisecond(),
            ],
        )?;
    }
    Ok(())
}

/// One node's checkpoint in its conversation's database.
struct SqliteSessionStore {
    db: ConversationDb,
    blobs: Arc<dyn BlobStore>,
    node: NodeId,
    saved: Saved,
}

/// A store failure as the agent sees it: corrupt data, or an operation that
/// failed.
fn store_error(error: StorageError) -> StoreError {
    match error {
        StorageError::Corrupt { .. } => StoreError::Corrupt(error.to_string()),
        other => StoreError::Failed(other.to_string()),
    }
}

fn missing(node: &NodeId) -> StoreError {
    StoreError::Failed(format!("no node {node}"))
}

impl AgentTreeStore for SqliteTreeStore {
    fn node<'a>(
        &'a self,
        id: &'a NodeId,
    ) -> LocalBoxFuture<'a, Result<Option<NodeRecord>, StoreError>> {
        let id = id.clone();
        Box::pin(async move {
            self.db
                .call(move |connection| node_by_id(connection, &id))
                .await
                .map_err(store_error)
        })
    }

    fn sides(&self) -> LocalBoxFuture<'_, Result<Vec<NodeRecord>, StoreError>> {
        Box::pin(async move { self.db.call(|connection| sides(connection)).await.map_err(store_error) })
    }

    fn saved_versions(&self) -> LocalBoxFuture<'_, Result<SavedVersions, StoreError>> {
        Box::pin(async move { self.db.call(|connection| saved_versions(connection)).await.map_err(store_error) })
    }

    fn create_node(
        &self,
        record: NodeRecord,
        initial: CheckpointUpdate,
    ) -> LocalBoxFuture<'_, Result<(), StoreError>> {
        Box::pin(self.create(record, Start::Empty, initial))
    }

    fn create_node_after<'a>(
        &'a self,
        record: NodeRecord,
        root: Option<&'a NodeId>,
        prefix: &'a StoredPrefix,
        initial: CheckpointUpdate,
    ) -> LocalBoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            // Another conversation's rows are read from its file, attached
            // to this one's writer for the copy; this tree's own are named
            // where they are.
            let start = match root {
                Some(root) => {
                    let source = ConversationId::try_from(root.as_str()).map_err(|error| StoreError::Failed(error.to_string()))?;
                    Start::Copied(self.db.file_of(&source).await.map_err(store_error)?, prefix.clone())
                }
                None => Start::Shared(prefix.clone()),
            };
            self.create(record, start, initial).await
        })
    }

    fn session_store(&self, id: &NodeId) -> Rc<dyn SessionStore> {
        Rc::new(SqliteSessionStore {
            db: self.db.clone(),
            blobs: self.blobs.clone(),
            node: id.clone(),
            saved: self.saved.clone(),
        })
    }

    fn close_node<'a>(
        &'a self,
        id: &'a NodeId,
        close: NodeClose,
    ) -> LocalBoxFuture<'a, Result<(), StoreError>> {
        let node = id.clone();
        Box::pin(async move {
            let (phase, closed_at, failure) = close_columns(Some(&close));
            let changed = self
                .db
                .call(move |connection| {
                    let changed = connection.execute(
                        "UPDATE nodes SET closed_phase = ?2, closed_at = ?3, failure = ?4, delivered = 0
                         WHERE id = ?1",
                        params![node.as_str(), phase, closed_at, failure],
                    )?;
                    Ok(changed)
                })
                .await
                .map_err(store_error)?;
            if changed == 0 {
                return Err(missing(id));
            }
            (self.saved)(id, None);
            Ok(())
        })
    }

    fn delete_node<'a>(&'a self, id: &'a NodeId) -> LocalBoxFuture<'a, Result<(), StoreError>> {
        let node = id.clone();
        Box::pin(async move {
            // Only a side question's node: a wrong id deletes no other. The
            // node's rows go with it, each table that names it deleting by
            // cascade.
            let changed = self
                .db
                .call(move |connection| {
                    let transaction = write_transaction(connection)?;
                    let named: Vec<i64> = transaction
                        .prepare(
                            "SELECT DISTINCT named.content FROM blocks JOIN block_contents AS named ON named.record = blocks.record
                             WHERE blocks.node_id = ?1",
                        )?
                        .query_map([node.as_str()], |row| row.get(0))?
                        .collect::<rusqlite::Result<_>>()?;
                    let changed = transaction.execute(
                        "DELETE FROM nodes WHERE id = ?1 AND id IN (SELECT node_id FROM side_questions)",
                        [node.as_str()],
                    )?;
                    contents::remove_unnamed(&transaction, named)?;
                    transaction.commit()?;
                    Ok(changed)
                })
                .await
                .map_err(store_error)?;
            if changed == 0 {
                return Err(missing(id));
            }
            (self.saved)(id, None);
            Ok(())
        })
    }

    fn reopen_node<'a>(
        &'a self,
        id: &'a NodeId,
        round: u64,
        started_at: Timestamp,
        message: Option<QueuedMessage>,
    ) -> LocalBoxFuture<'a, Result<(), StoreError>> {
        let node = id.clone();
        Box::pin(async move {
            let found = self
                .db
                .call(move |connection| {
                    let transaction = write_transaction(connection)?;
                    let Some(state) = node_state(&transaction, &node)? else {
                        return Ok(false);
                    };
                    let state = match message {
                        Some(message) => CheckpointState {
                            queue: vec![message],
                            ..state
                        },
                        None => state,
                    };
                    transaction.execute(
                        "UPDATE nodes SET round = ?2, started_at = ?3, closed_phase = NULL, closed_at = NULL,
                           failure = NULL, delivered = 0, state = ?4
                         WHERE id = ?1",
                        params![node.as_str(), integer(round), started_at.as_millisecond(), to_json(&state)],
                    )?;
                    transaction.commit()?;
                    Ok(true)
                })
                .await
                .map_err(store_error)?;
            if !found {
                return Err(missing(id));
            }
            (self.saved)(id, None);
            Ok(())
        })
    }

    fn next_number(&self, sequence: Sequence) -> LocalBoxFuture<'_, Result<u64, StoreError>> {
        Box::pin(async move {
            self.db
                .call(move |connection| sequences::next(connection, sequence))
                .await
                .map_err(store_error)
        })
    }

    fn command_end<'a>(
        &'a self,
        command: &'a CommandId,
    ) -> LocalBoxFuture<'a, Result<Option<CommandEnd>, StoreError>> {
        Box::pin(async move {
            let wanted = command.clone();
            let row = self
                .db
                .read(move |connection| command_outputs::read(connection, &wanted))
                .await
                .map_err(store_error)?
                .flatten();
            Ok(row.map(|row| row.end))
        })
    }

    fn running_commands<'a>(
        &'a self,
        node: &'a NodeId,
    ) -> LocalBoxFuture<'a, Result<Vec<RunningCommand>, StoreError>> {
        Box::pin(async move {
            let wanted = node.clone();
            let rows = self
                .db
                .read(move |connection| running::of_node(connection, &wanted))
                .await
                .map_err(store_error)?
                .unwrap_or_default();
            Ok(rows
                .into_iter()
                .map(|mut row| RunningCommand {
                    place: row.places.remove(node).unwrap_or_default(),
                    command: row.command,
                    device: row.device.to_string(),
                    job: row.job,
                    tool_use_id: row.tool_use_id,
                    turn: row.turn,
                    labels: row.labels,
                    assignment_id: row.assignment_id,
                    title: row.title,
                    script: row.script,
                    service: row.service,
                    started: row.started,
                })
                .collect())
        })
    }

    fn running_nodes(&self) -> LocalBoxFuture<'_, Result<BTreeSet<NodeId>, StoreError>> {
        Box::pin(async move {
            Ok(self
                .db
                .read(running::nodes)
                .await
                .map_err(store_error)?
                .unwrap_or_default())
        })
    }

    fn record_place<'a>(
        &'a self,
        command: &'a CommandId,
        node: &'a NodeId,
        seen: jush_device_interface::Seen,
    ) -> LocalBoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            let (command, node) = (command.clone(), node.clone());
            self.db
                .call(move |connection| running::set_place(connection, &command, &node, seen))
                .await
                .map_err(store_error)
        })
    }

    fn place<'a>(
        &'a self,
        command: &'a CommandId,
        node: &'a NodeId,
    ) -> LocalBoxFuture<'a, Result<Option<jush_device_interface::Seen>, StoreError>> {
        Box::pin(async move {
            let (command, node) = (command.clone(), node.clone());
            Ok(self
                .db
                .read(move |connection| running::place(connection, &command, &node))
                .await
                .map_err(store_error)?
                .flatten())
        })
    }

    fn command_output<'a>(
        &'a self,
        command: &'a CommandId,
    ) -> LocalBoxFuture<'a, Result<Option<StoredCommand>, StoreError>> {
        Box::pin(stored_command(&self.db, self.blobs.as_ref(), command))
    }
}

/// What the conversation of `db` keeps of the ended command `command`: its
/// row, read on a read-only connection, then its output's blob in `blobs`,
/// decoded on the blocking pool, as a stored output takes up to 16 MiB.
/// None when the conversation has no row of it.
pub async fn stored_command(
    db: &ConversationDb,
    blobs: &dyn BlobStore,
    command: &CommandId,
) -> Result<Option<StoredCommand>, StoreError> {
    let wanted = command.clone();
    let row = db
        .read(move |connection| command_outputs::read(connection, &wanted))
        .await
        .map_err(store_error)?
        .flatten();
    let Some(row) = row else {
        return Ok(None);
    };
    let (blob, missing) = match row.output {
        OutputRow::Stored { blob, missing } => (blob, missing),
        OutputRow::NotStored(reason) => {
            return Ok(Some(StoredCommand {
                title: row.title,
                labels: row.labels,
                assignment_id: row.assignment_id,
                end: row.end,
                output: StoredOutput::NotStored(reason),
                media: row.media,
            }));
        }
    };
    let bytes = blobs.get(&blob).await?.ok_or_else(|| {
        StoreError::Failed(format!("the blob {blob} of the output of {command} is missing"))
    })?;
    let output = tokio::task::spawn_blocking(move || decode_output(bytes.as_bytes(), missing))
        .await
        .map_err(|error| StoreError::Failed(error.to_string()))?
        .map_err(|error| StoreError::Corrupt(format!("the output of {command} does not decode: {error}")))?;
    Ok(Some(StoredCommand {
        title: row.title,
        labels: row.labels,
        assignment_id: row.assignment_id,
        end: row.end,
        output: StoredOutput::Stored { output },
        media: row.media,
    }))
}

impl SessionStore for SqliteSessionStore {
    fn save(&self, update: CheckpointUpdate) -> LocalBoxFuture<'_, Result<(), StoreError>> {
        let node = self.node.clone();
        Box::pin(async move {
            let completions = update.carried_completions()?;
            let started = Instant::now();
            let change = self
                .db
                .call(move |connection| {
                    let transaction = write_transaction(connection)?;
                    let before = node_version_of(&transaction, &node)?;
                    if let Err(refused) =
                        write_checkpoint(&transaction, &node, &update, &completions)?
                    {
                        return Ok(Err(refused));
                    }
                    let change = match (before, node_version_of(&transaction, &node)?) {
                        (Some((agent, before)), Some((_, version))) => {
                            Some(TranscriptChange::new(agent, before, version, &update.changed_blocks))
                        }
                        _ => None,
                    };
                    transaction.commit()?;
                    Ok(Ok(change))
                })
                .await
                .inspect_err(|error| {
                    if let StorageError::Sqlite(error) = error {
                        tracing::warn!(
                            event = "checkpoint.save_failed",
                            node = %self.node,
                            ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                            sqlite_code = error.sqlite_extended_error_code(),
                            %error,
                            "SQLite could not save a checkpoint"
                        );
                    }
                })
                .map_err(store_error)??;
            (self.saved)(&self.node, change);
            Ok(())
        })
    }

    fn load(&self) -> LocalBoxFuture<'_, Result<Option<Checkpoint>, StoreError>> {
        let node = self.node.clone();
        Box::pin(async move {
            self.db
                .call(move |connection| {
                    let transaction = connection.transaction()?;
                    checkpoint(&transaction, &node)
                })
                .await
                .map_err(store_error)
        })
    }

    fn blocks(&self, range: Range<usize>) -> LocalBoxFuture<'_, Result<Rows, StoreError>> {
        let node = self.node.clone();
        Box::pin(async move {
            self.db
                .call(move |connection| {
                    let path = Path::read(connection, node.as_str())?;
                    let range = count(range.start)..count(range.end);
                    if range.end > path.len() {
                        return Err(gap(&node, decode("path_runs", "length", usize::try_from(path.len()))?));
                    }
                    Ok(Rows {
                        blocks: path_blocks(connection, &node, &path, range.clone())?,
                        versions: path_versions(connection, &path, range)?,
                    })
                })
                .await
                .map_err(store_error)
        })
    }

    fn received_input<'a>(&'a self, id: &'a BlockId) -> LocalBoxFuture<'a, Result<Option<Block>, StoreError>> {
        let node = self.node.clone();
        let id = id.clone();
        Box::pin(async move {
            self.db.call(move |db| received_input(db, &node, id.as_str())).await.map_err(store_error)
        })
    }

    fn position<'a>(&'a self, id: &'a BlockId) -> LocalBoxFuture<'a, Result<Option<usize>, StoreError>> {
        let node = self.node.clone();
        let id = id.clone();
        Box::pin(async move {
            self.db
                .call(move |connection| {
                    let path = Path::read(connection, node.as_str())?;
                    let length = decode("path_runs", "length", usize::try_from(path.len()))?;
                    Transcript::Agent(node).block_index(connection, &id, length)
                })
                .await
                .map_err(store_error)
        })
    }

    fn last_of(&self, kind: Kind, end: usize) -> LocalBoxFuture<'_, Result<Option<usize>, StoreError>> {
        let node = self.node.clone();
        Box::pin(async move {
            self.db
                .call(move |connection| {
                    let path = Path::read(connection, node.as_str())?;
                    last_of(connection, &node, &path, kind, count(end))
                })
                .await
                .map_err(store_error)
        })
    }

    fn blocks_of(&self, kinds: Vec<Kind>, range: Range<usize>) -> LocalBoxFuture<'_, Result<Vec<(usize, Block)>, StoreError>> {
        let node = self.node.clone();
        Box::pin(async move {
            self.db
                .call(move |connection| {
                    let path = Path::read(connection, node.as_str())?;
                    blocks_of(connection, &node, &path, &kinds, count(range.start)..count(range.end))
                })
                .await
                .map_err(store_error)
        })
    }

    fn turn_position<'a>(&'a self, turn: &'a TurnId) -> LocalBoxFuture<'a, Result<Option<usize>, StoreError>> {
        let node = self.node.clone();
        let turn = turn.clone();
        Box::pin(async move {
            self.db
                .call(move |connection| turn_position(connection, &node, &turn))
                .await
                .map_err(store_error)
        })
    }

    fn earlier(&self, end: usize) -> LocalBoxFuture<'_, Result<EarlierRows, StoreError>> {
        let node = self.node.clone();
        Box::pin(async move {
            self.db
                .call(move |connection| {
                    let transaction = connection.transaction()?;
                    let path = Path::read(&transaction, node.as_str())?;
                    earlier_rows(&transaction, &node, &path, count(end))
                })
                .await
                .map_err(store_error)
        })
    }

    fn prefix(&self, length: usize) -> LocalBoxFuture<'_, Result<Option<StoredPrefix>, StoreError>> {
        let node = self.node.clone();
        Box::pin(async move {
            self.db
                .call(move |connection| {
                    let path = Path::read(connection, node.as_str())?;
                    if count(length) > path.len() {
                        return Err(gap(&node, length));
                    }
                    let Some(last) = count(length).checked_sub(1).filter(|last| *last >= 0) else {
                        return Ok(None);
                    };
                    let leaf = path.row_at(last).ok_or_else(|| gap(&node, length))?;
                    Ok(Some(StoredPrefix {
                        node: node.clone(),
                        leaf: decode("path_runs", "first", u64::try_from(leaf))?,
                        length,
                    }))
                })
                .await
                .map_err(store_error)
        })
    }

    fn switch(&self, position: usize, version: u32, held_from: usize) -> LocalBoxFuture<'_, Result<Switched, StoreError>> {
        let node = self.node.clone();
        Box::pin(async move {
            let switched = self
                .db
                .call(move |connection| {
                    let transaction = write_transaction(connection)?;
                    let before = node_version_of(&transaction, &node)?;
                    let mut path = Path::read(&transaction, node.as_str())?;
                    let Some(at) = path.switch(&transaction, count(position), version)? else {
                        return Ok(Err(StoreError::Failed(format!(
                            "position {position} of node {node} holds no version {version}"
                        ))));
                    };
                    let from = decode("path_runs", "start", usize::try_from(at))?;
                    path.write(&transaction)?;
                    // A change of the path is output.
                    transaction.execute(
                        "UPDATE nodes SET cut = NULL, output_revision = output_revision + 1 WHERE id = ?1",
                        [node.as_str()],
                    )?;
                    let blocks = path_blocks(&transaction, &node, &path, at..path.len())?;
                    let versions = path
                        .versions(&transaction, at..path.len())?
                        .into_iter()
                        .map(|(position, versions)| {
                            Ok((decode("path_runs", "start", usize::try_from(position))?, versions))
                        })
                        .collect::<Result<_, StorageError>>()?;
                    // The search index holds the agent's path: the blocks
                    // from the switched position replace its rows from there.
                    let change = match (before, node_version_of(&transaction, &node)?) {
                        (Some((agent, before)), Some((_, version))) => {
                            let written: Vec<(usize, Block)> = (from..).zip(blocks.iter().cloned()).collect();
                            Some(TranscriptChange::new(agent, before, version, &written))
                        }
                        _ => None,
                    };
                    // What the caller's window lacks before the place is
                    // read in the same transaction, so nothing after the
                    // commit can fail.
                    let before = if from < held_from {
                        let start = last_of(&transaction, &node, &path, Kind::WindowStart, at + 1)?.unwrap_or(0);
                        let range = count(start)..at;
                        Some(SwitchedBefore {
                            start,
                            rows: Rows {
                                blocks: path_blocks(&transaction, &node, &path, range.clone())?,
                                versions: path_versions(&transaction, &path, range)?,
                            },
                            earlier: earlier_rows(&transaction, &node, &path, count(start))?,
                        })
                    } else {
                        None
                    };
                    transaction.commit()?;
                    Ok(Ok((Switched { from, blocks, versions, before }, change)))
                })
                .await
                .map_err(store_error)??;
            let (switched, change) = switched;
            (self.saved)(&self.node, change);
            Ok(switched)
        })
    }

    fn blobs(&self) -> &dyn BlobStore {
        &*self.blobs
    }
}

/// Writes one save of `node` in `transaction`.
///
/// - From the cut, the rows the path held leave it and stay as they are, and each
///   block from there is a new row following the one before it.
/// - Below the cut, a changed block updates its row.
/// - The rows carry the blobs and attachments each names, and the state row and
///   the path's runs go with them.
/// - The child completions it carries are marked delivered.
///
/// Changed output, or a path cut, advances the node's output revision; input
/// alone does not. A refusal leaves the transaction uncommitted.
fn write_checkpoint(
    transaction: &Transaction<'_>,
    node: &NodeId,
    update: &CheckpointUpdate,
    completions: &[CompletionId],
) -> Result<Result<(), StoreError>, StorageError> {
    let stored_cut: Option<Option<i64>> = transaction
        .query_row("SELECT cut FROM nodes WHERE id = ?1", [node.as_str()], |row| row.get(0))
        .optional()?;
    let Some(mut replaced) = stored_cut else {
        return Ok(Err(missing(node)));
    };
    let mut path = Path::read(transaction, node.as_str())?;
    let stored = path.len();
    let cut = update
        .moved_from
        .map_or(i64::MAX, count)
        .min(count(update.block_count))
        .min(stored);
    // The rows the node starts from are settled and another node's.
    if cut < path.base() {
        return Ok(Err(StoreError::Failed(format!(
            "a save of node {node} cuts its path at position {cut}, inside the rows it starts from"
        ))));
    }
    // A block the save carries to the new branch under its id, as a
    // compaction inside a turn does, replaces its row there, whose
    // versions it keeps.
    let mut moved = HashMap::new();
    if cut < stored {
        replaced = path.row_at(cut);
        let mut ids = transaction.prepare_cached(
            "SELECT idx, id FROM blocks WHERE node_id = ?1 AND idx >= ?2 AND idx < ?3",
        )?;
        for segment in path.segments(node.as_str(), cut..stored) {
            let found = ids
                .query_map(params![segment.node, segment.rows.start, segment.rows.end], |row| {
                    Ok((row.get::<_, String>(1)?, row.get::<_, i64>(0)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            moved.extend(found);
        }
        path.truncate(cut);
    }
    // An edit's or a Regenerate's next row is a version of its own.
    if update.version {
        replaced = None;
    }
    let mut next = path::next_row(transaction, node.as_str())?;
    let codec = Codec::new(transaction);
    for (position, block) in &update.changed_blocks {
        let position = count(*position);
        if position < cut {
            let Some(row) = path.row_at(position) else {
                return Ok(Err(StoreError::Failed(format!(
                    "a save of node {node} rewrites position {position}, which is in the rows it starts from"
                ))));
            };
            shares::keep_rewritten(transaction, &codec, node, row)?;
            records::update(transaction, &codec, node.as_str(), row, block)?;
            name_block(transaction, node.as_str(), row, block)?;
            continue;
        }
        if position != path.len() {
            return Ok(Err(StoreError::Failed(format!(
                "a save of node {node} skips position {}",
                path.len()
            ))));
        }
        let replaces = match moved.remove(block.id().as_str()) {
            Some(row) => {
                replaced = None;
                Some(row)
            }
            None => replaced.take(),
        };
        records::insert(transaction, &codec, node.as_str(), next, path.leaf(), replaces, block)?;
        name_block(transaction, node.as_str(), next, block)?;
        path.push(next);
        next += 1;
    }
    if path.len() != count(update.block_count) {
        return Ok(Err(StoreError::Failed(format!(
            "a save of node {node} leaves {} of its {} blocks on its path",
            path.len(),
            update.block_count
        ))));
    }
    drop(codec);
    records::train_when_due(transaction)?;
    path.write(transaction)?;
    let output = cut < stored
        || update
            .changed_blocks
            .iter()
            .any(|(_, block)| is_output(block));
    let written = transaction.execute(
        "UPDATE nodes SET state = ?2, cut = ?3, output_revision = output_revision + ?4 WHERE id = ?1",
        params![node.as_str(), to_json(&update.state), replaced, i64::from(output)],
    )?;
    if written != 1 {
        return Ok(Err(StoreError::Failed(format!("the checkpoint of node {node} was not saved"))));
    }
    for input in &update.withdrawn_schedules {
        transaction.execute(
            "INSERT INTO schedule_withdrawals (node_id, input_id) VALUES (?1, ?2) ON CONFLICT DO NOTHING",
            params![node.as_str(), input.as_str()],
        )?;
    }
    for round in completions {
        transaction.execute(
            "UPDATE nodes SET delivered = 1 WHERE id = ?1 AND parent_id = ?2 AND round = ?3",
            params![round.child.as_str(), node.as_str(), integer(round.round)],
        )?;
    }
    Ok(Ok(()))
}

/// Lists what the block at `index` of `node` names, in place of what its
/// row named: the blobs, in `block_blobs`, and for a text the attachments,
/// in `block_attachments`, so neither is found by reading block text.
pub(crate) fn name_block(
    transaction: &Transaction<'_>,
    node: &str,
    index: i64,
    block: &Block,
) -> Result<(), rusqlite::Error> {
    transaction
        .prepare_cached("DELETE FROM block_blobs WHERE node_id = ?1 AND idx = ?2")?
        .execute(params![node, index])?;
    transaction
        .prepare_cached("DELETE FROM block_attachments WHERE node_id = ?1 AND idx = ?2")?
        .execute(params![node, index])?;
    let mut blob = transaction
        .prepare_cached("INSERT OR IGNORE INTO block_blobs (node_id, idx, blob) VALUES (?1, ?2, ?3)")?;
    for named in block_blobs(block) {
        blob.execute(params![node, index, named.as_str()])?;
    }
    if let Block::Text(text) = block {
        let named = shares::block_attachments(text);
        if !named.is_empty() {
            let mut attachment = transaction.prepare_cached(
                "INSERT OR IGNORE INTO block_attachments (node_id, idx, attachment) VALUES (?1, ?2, ?3)",
            )?;
            for number in named {
                let number = i64::try_from(number.0).expect("a parsed attachment number fits the column");
                attachment.execute(params![node, index, number])?;
            }
        }
    }
    Ok(())
}

/// Whether a block is output, which the user has not seen until the page
/// shows it: anything but the input blocks, the user's messages and steers
/// and the inputs the session and the tree write.
fn is_output(block: &Block) -> bool {
    !matches!(
        block,
        Block::User(_)
            | Block::Context(_)
            | Block::ReasoningUpdate(_)
            | Block::Wakeup(_)
            | Block::Steer(_)
            | Block::AgentMessage(_)
            | Block::Resume(_)
    )
}

/// A node's checkpoint: its state row and its window, the blocks of its
/// current path from the last `compaction_boundary` or `clear` on with the
/// versions there; none when the node does not exist. No row before the
/// window is read.
fn checkpoint(connection: &Connection, node: &NodeId) -> Result<Option<Checkpoint>, StorageError> {
    let row: Option<String> = connection
        .query_row("SELECT state FROM nodes WHERE id = ?1", [node.as_str()], |row| row.get(0))
        .optional()?;
    let Some(state) = row else {
        return Ok(None);
    };
    let path = Path::read(connection, node.as_str())?;
    let start = last_of(connection, node, &path, Kind::WindowStart, path.len())?.unwrap_or(0);
    let window = count(start)..path.len();
    let mut transcript = path_blocks(connection, node, &path, window.clone())?;
    // An older start named only the provider's call ID. A model can
    // reuse one, so never take a command another block already names.
    for block in &mut transcript {
        let Block::ToolCall(call) = block else { continue };
        if call.status != ToolCallStatus::Executing || call.view.is_some() { continue }
        let unbound = connection.prepare_cached(
            "SELECT command_id FROM running_commands WHERE node_id = ?1 AND tool_use_id = ?2
             AND NOT EXISTS (SELECT 1 FROM blocks WHERE command = running_commands.command_id)
             ORDER BY started_at DESC LIMIT 1",
        )?.query_row(params![node.as_str(), call.tool_use_id], |row| row.get::<_, String>(0)).optional()?;
        if let Some(command) = unbound {
            let command = decode("running_commands", "command_id", CommandId::try_from(command))?;
            call.view = Some(ToolView::Shell(ShellToolView::named(command, ShellViewStatus::Running)));
        }
    }
    Ok(Some(Checkpoint {
        state: json("nodes", "state", &state)?,
        start,
        transcript,
        versions: path_versions(connection, &path, window)?,
    }))
}

/// The versions at the positions `range` of `path`, by position.
fn path_versions(
    connection: &Connection,
    path: &Path,
    range: Range<i64>,
) -> Result<BTreeMap<usize, jush_conversation_lane_protocol::Versions>, StorageError> {
    path.versions(connection, range)?
        .into_iter()
        .map(|(position, versions)| Ok((decode("path_runs", "start", usize::try_from(position))?, versions)))
        .collect()
}

/// What a block of one of `kind`'s types must also hold, as an SQL condition
/// on the columns of its row.
fn condition(kind: Kind) -> &'static str {
    match kind {
        Kind::ExecutingCall => "status = 'executing'",
        Kind::CompletedText => "forkable = 1",
        Kind::Record => "outside_turn = 0 AND (type != 'wakeup' OR placement != 'steer')",
        // A report read inside a running turn hands no work.
        Kind::Work => "(type != 'wakeup' OR placement != 'steer')",
        Kind::TurnEnd => "outside_turn = 0 AND resumed = 0",
        _ => "1",
    }
}

/// The position of the last block of `kind` on `node`'s `path` before
/// `end`, found through the index of block types from the path's last run
/// back, so no block is decoded.
fn last_of(
    connection: &Connection,
    node: &NodeId,
    path: &Path,
    kind: Kind,
    end: i64,
) -> Result<Option<usize>, StorageError> {
    let types = serde_json::to_string(kind.types()).expect("type names serialize");
    let mut statement = connection.prepare_cached(&format!(
        "SELECT max(idx) FROM blocks INDEXED BY blocks_by_type
         WHERE node_id = ?1 AND type IN (SELECT value FROM json_each(?2))
           AND idx >= ?3 AND idx < ?4 AND ({})",
        condition(kind)
    ))?;
    for Segment { start, node: holder, rows } in path.segments(node.as_str(), 0..end.min(path.len())).into_iter().rev() {
        let found: Option<i64> =
            statement.query_row(params![holder, types, rows.start, rows.end], |row| row.get(0))?;
        if let Some(row) = found {
            return Ok(Some(decode("path_runs", "start", usize::try_from(start + row - rows.start))?));
        }
    }
    Ok(None)
}

/// The position of the first block of `kind` on `node`'s `path` at or
/// after `from`, found through the index of block types from that run on.
fn next_of(
    connection: &Connection,
    node: &NodeId,
    path: &Path,
    kind: Kind,
    from: i64,
) -> Result<Option<usize>, StorageError> {
    let types = serde_json::to_string(kind.types()).expect("type names serialize");
    let mut statement = connection.prepare_cached(&format!(
        "SELECT min(idx) FROM blocks INDEXED BY blocks_by_type
         WHERE node_id = ?1 AND type IN (SELECT value FROM json_each(?2))
           AND idx >= ?3 AND idx < ?4 AND ({})",
        condition(kind)
    ))?;
    for Segment { start, node: holder, rows } in path.segments(node.as_str(), from..path.len()) {
        let found: Option<i64> =
            statement.query_row(params![holder, types, rows.start, rows.end], |row| row.get(0))?;
        if let Some(row) = found {
            return Ok(Some(decode("path_runs", "start", usize::try_from(start + row - rows.start))?));
        }
    }
    Ok(None)
}

/// The blocks of `kinds` at the positions `range` of `node`'s `path`, each
/// with its position, found through the index of block types: only they
/// are read and decoded.
fn blocks_of(
    connection: &Connection,
    node: &NodeId,
    path: &Path,
    kinds: &[Kind],
    range: Range<i64>,
) -> Result<Vec<(usize, Block)>, StorageError> {
    let types: Vec<&str> = kinds.iter().flat_map(|kind| kind.types().iter().copied()).collect();
    let types = serde_json::to_string(&types).expect("type names serialize");
    let mut statement = connection.prepare_cached(
        "SELECT idx, format, dictionary, body FROM blocks INDEXED BY blocks_by_type
         WHERE node_id = ?1 AND type IN (SELECT value FROM json_each(?2))
           AND idx >= ?3 AND idx < ?4
         ORDER BY idx",
    )?;
    let codec = Codec::new(connection);
    let mut found = Vec::new();
    for Segment { start, node: holder, rows } in path.segments(node.as_str(), range.start..range.end.min(path.len())) {
        let mut read = statement.query(params![holder, types, rows.start, rows.end])?;
        while let Some(row) = read.next()? {
            let idx: i64 = row.get(0)?;
            let block = codec.block("blocks", &Stored::of(row, 1)?)?;
            if kinds.iter().any(|kind| kind.holds(&block)) {
                found.push((decode("path_runs", "start", usize::try_from(start + idx - rows.start))?, block));
            }
        }
    }
    Ok(found)
}

/// The position of the `user` block that opened `turn` on `node`'s
/// current path, found through the index of block types.
fn turn_position(connection: &Connection, node: &NodeId, turn: &TurnId) -> Result<Option<usize>, StorageError> {
    let position: Option<i64> = connection
        .prepare_cached(&format!(
            "SELECT min({POSITION}) FROM path_runs AS run CROSS JOIN blocks INDEXED BY blocks_by_type
               ON blocks.node_id = {RUN_NODE} AND blocks.type = 'user'
                 AND blocks.idx >= run.first AND blocks.idx < run.first + run.length
             WHERE run.node_id = ?1 AND blocks.turn_id = ?2"
        ))?
        .query_row(params![node.as_str(), turn.as_str()], |row| row.get(0))?;
    position.map(|position| decode("path_runs", "start", usize::try_from(position))).transpose()
}

/// What a session keeps of the blocks of `node`'s `path` before `end`
/// ([`SessionStore::earlier`]).
fn earlier_rows(connection: &Connection, node: &NodeId, path: &Path, end: i64) -> Result<EarlierRows, StorageError> {
    let (user_turns, calls, steers) = earlier_ids(connection, node, end)?;
    // The type index includes every agent message. Work and user input
    // also depend on the event inside it, so skip nonmatching messages.
    let last_before = |kind: Kind, mut before: i64| -> Result<Option<(i64, Block)>, StorageError> {
        while let Some(at) = last_of(connection, node, path, kind, before)? {
            let at = count(at);
            let block = block_at(connection, node, path, at)?;
            if kind.holds(&block) {
                return Ok(Some((at, block)));
            }
            before = at;
        }
        Ok(None)
    };
    let last = |kind: Kind| Ok::<_, StorageError>(last_before(kind, end)?.map(|(_, block)| block));
    // The last block that says whose work its turn does.
    let mut asked = false;
    let mut at = end;
    while let Some((position, block)) = last_before(Kind::Asking, at)? {
        match work_of(&block) {
            Some(Work::Is(is)) => {
                asked = is;
                break;
            }
            Some(Work::OthersIfOpening) => {
                let before = last_before(Kind::Input, position)?;
                if before.as_ref().and_then(|(_, before)| turn_of(before)) != turn_of(&block) {
                    break;
                }
            }
            None => {}
        }
        at = position;
    }
    Ok(EarlierRows {
        user_turns,
        calls,
        steers,
        last_input: last(Kind::Input)?,
        last_user_input: last(Kind::UserInput)?,
        last_work: last(Kind::Work)?,
        asked,
        last_record: last(Kind::Record)?,
    })
}

/// The turns of the `user` blocks and the ids of the tool calls and the
/// steers on `node`'s current path before `end`, read from the index of
/// block types without decoding a block.
fn earlier_ids(connection: &Connection, node: &NodeId, end: i64) -> Result<(Vec<TurnId>, Vec<BlockId>, Vec<BlockId>), StorageError> {
    let mut statement = connection.prepare_cached(&format!(
        "SELECT blocks.type, CASE blocks.type WHEN 'user' THEN blocks.turn_id ELSE blocks.id END
         FROM path_runs AS run CROSS JOIN blocks INDEXED BY blocks_by_type
           ON blocks.node_id = {RUN_NODE} AND blocks.type IN ('user', 'tool_call', 'steer')
             AND blocks.idx >= run.first AND blocks.idx < run.first + run.length
         WHERE run.node_id = ?1 AND {POSITION} < ?2
         ORDER BY run.start, blocks.idx"
    ))?;
    let mut rows = statement.query(params![node.as_str(), end])?;
    let mut ids = (Vec::new(), Vec::new(), Vec::new());
    while let Some(row) = rows.next()? {
        let kind: String = row.get(0)?;
        let id: String = row.get(1)?;
        match kind.as_str() {
            "user" => ids.0.push(decode("blocks", "block", TurnId::try_from(id))?),
            "steer" => ids.2.push(decode("blocks", "block", BlockId::try_from(id))?),
            _ => ids.1.push(decode("blocks", "block", BlockId::try_from(id))?),
        }
    }
    Ok(ids)
}

/// The blocks at the positions `range` of `node`'s path, which it holds.
pub(crate) fn path_blocks(
    connection: &Connection,
    node: &NodeId,
    path: &Path,
    range: Range<i64>,
) -> Result<Vec<Block>, StorageError> {
    let mut blocks = Vec::new();
    each_block(connection, node, path, range, |_, block| {
        blocks.push(block);
        ControlFlow::Continue(())
    })?;
    Ok(blocks)
}

/// The end named by the execution, not a later end on the same path.
pub fn saved_turn(db: &Connection, node: &NodeId, id: &BlockId) -> Result<Option<EndedTurn>, StorageError> {
    let Some(at) = block_position(db, node, id)? else { return Ok(None) };
    let (_, turn) = path_end(db, node.as_str(), 0..count(at + 1), SessionPhase::Idle)?;
    Ok(turn.filter(|turn| turn.id == *id && turn.executed()))
}

fn block_position(db: &Connection, node: &NodeId, id: &BlockId) -> Result<Option<usize>, StorageError> {
    Transcript::Agent(node.clone()).block_index(db, id, i64::MAX as usize)
}

/// What a saved path and its checkpoint prove about an admitted input.
pub enum InputResult {
    Pending,
    Missing,
    Ended(EndedTurn),
}

/// Compare a requested message and its recipient's end in one snapshot.
/// A request kept after rest, or recovered without a bound end, also
/// needs evidence that the checkpoint has no work left. A message to a
/// former child node has no position in the root's path.
pub fn message_result(
    db: &Connection, root: &NodeId, child: Option<&NodeId>, message: &BlockId, end: Option<&BlockId>,
) -> Result<InputResult, StorageError> {
    let node = child.unwrap_or(root);
    let Some(at) = block_position(db, node, message)? else {
        let waiting = node_state(db, node)?.is_some_and(|state| {
            state.agent_inputs.iter().any(|input| input.message.id == *message)
        });
        return Ok(if waiting { InputResult::Pending } else { InputResult::Missing });
    };
    let turn = match end {
        // A named end was already saved. If it is gone, waiting for
        // another answer cannot put that version back.
        Some(id) => match saved_turn(db, root, id)? {
            Some(turn) => turn,
            None => return Ok(InputResult::Missing),
        },
        None => {
            let facts = summary(db)?;
            if facts.has_pending_work { return Ok(InputResult::Pending) }
            let Some(turn) = facts.saved_end() else { return Ok(InputResult::Pending) };
            turn.clone()
        }
    };
    if child.is_some() { return Ok(InputResult::Ended(turn)) }
    let Some(last) = block_position(db, root, &turn.id)?.filter(|last| *last > at) else {
        return Ok(InputResult::Pending);
    };
    // Only a live rest can group several questions. Without a binding, a
    // restart must stop at the next independent question. Even a live rest
    // can't make an interruption before that question an answer.
    let path = Path::read(db, root.as_str())?;
    let later = count(at + 1);
    if end.is_none() || next_of(db, root, &path, Kind::Error, later)?.is_some_and(|error| error < last) {
        let mut asking = blocks_of(db, root, &path, &[Kind::Asking], count(at)..count(last))?.into_iter();
        let Some((_, message)) = asking.next() else { return Ok(InputResult::Pending) };
        for (position, block) in asking {
            if turn_of(&block) == turn_of(&message) || work_of(&block).is_none() { continue }
            let (_, prior) = path_end(db, root.as_str(), count(at)..count(position), SessionPhase::Idle)?;
            if let Some(prior) = prior {
                if !prior.executed() { return Ok(InputResult::Pending) }
                if end.is_none() { return Ok(InputResult::Ended(prior)) }
            }
            break;
        }
    }
    Ok(InputResult::Ended(turn))
}

/// An input can have a receipt on a replaced branch. Only an end on
/// the selected path can supply a result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SavedInput {
    Missing,
    Queued,
    Written,
    Withdrawn,
    Conflict,
}

pub fn saved_input(db: &Connection, node: &NodeId, input: &QueuedMessage) -> Result<SavedInput, StorageError> {
    receipt(db, node, &input.id, input.sent_by.as_ref(), Some(input))
}

/// A plugin can check its original delivery before reconstructing a body
/// that requires a device or files that may have since gone away.
pub fn received_from(
    db: &Connection, node: &NodeId, id: &TurnId, sender: &jush_shared_types::SentBy,
) -> Result<SavedInput, StorageError> {
    receipt(db, node, id, Some(sender), None)
}

fn received_input(db: &Connection, node: &NodeId, id: &str) -> Result<Option<Block>, StorageError> {
    let args = params![node.as_str(), id];
    let stored = db.query_row(
        "SELECT format, dictionary, body FROM blocks
          WHERE node_id = ?1 AND ((type = 'user' AND turn_id = ?2) OR id = ?2) ORDER BY idx LIMIT 1",
        args, |row| Stored::of(row, 0),
    ).optional()?;
    stored.map(|row| Codec::new(db).block("blocks", &row)).transpose()
}

fn receipt(
    db: &Connection, node: &NodeId, id: &TurnId, sender: Option<&jush_shared_types::SentBy>, input: Option<&QueuedMessage>,
) -> Result<SavedInput, StorageError> {
    if let Some(block) = received_input(db, node, id.as_str())? {
        let same = match block {
            Block::User(user) => user.turn_id == *id && user.sent_by.as_ref() == sender && input.is_none_or(|input| {
                user.content == input.content && user.comments == input.comments
                    && user.labels == input.labels && user.assignment_id == input.assignment_id
            }),
            // A steer inherits the running turn's assignment at consumption.
            Block::Steer(steer) => steer.sent_by.as_ref() == sender && input.is_none_or(|input| {
                steer.content == input.content && steer.comments == input.comments && steer.labels == input.labels
            }),
            _ => false,
        };
        return Ok(if same { SavedInput::Written } else { SavedInput::Conflict });
    }
    if let Some(state) = node_state(db, node)? {
        if let Some(saved) = state.queue.iter().find(|m| m.id == *id) {
            let same = saved.sent_by.as_ref() == sender && input.is_none_or(|input| input == saved);
            return Ok(if same { SavedInput::Queued } else { SavedInput::Conflict });
        }
        if state.agent_inputs.iter().any(|i| i.message.id.as_str() == id.as_str()) {
            return Ok(SavedInput::Conflict);
        }
    }
    let withdrawn = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM schedule_withdrawals WHERE node_id = ?1 AND input_id = ?2)",
        params![node.as_str(), id.as_str()], |row| row.get::<_, bool>(0),
    )?;
    Ok(if withdrawn { SavedInput::Withdrawn } else { SavedInput::Missing })
}

/// An input only gets text written after its message, through the end
/// of the turn that took it. Another turn can already be running.
pub fn input_result(db: &Connection, node: &NodeId, input: &TurnId) -> Result<InputResult, StorageError> {
    let Some(state) = node_state(db, node)? else { return Ok(InputResult::Missing) };
    if state.queue.iter().any(|item| item.id == *input) { return Ok(InputResult::Pending) }
    let (at, turn) = match turn_position(db, node, input)? {
        Some(at) => (at, input.clone()),
        None => {
            let id = decode("blocks", "id", BlockId::try_from(input.as_str().to_owned()))?;
            let Some(at) = block_position(db, node, &id)? else { return Ok(InputResult::Missing) };
            let Some(Block::Steer(steer)) = agent_blocks(db, node, at..at + 1)?.pop() else {
                return Ok(InputResult::Missing);
            };
            (at, steer.turn_id)
        }
    };
    let through = after_turn(db, node, count(at), &turn)?;
    if through.is_none() && state.phase != SessionPhase::Idle { return Ok(InputResult::Pending) }
    let range = count(at)..through.unwrap_or(i64::MAX);
    let (_, end) = path_end(db, node.as_str(), range, SessionPhase::Idle)?;
    Ok(match end {
        Some(end) => InputResult::Ended(end),
        None => InputResult::Missing,
    })
}

/// The first input of different work. A Resume after a tool call has a
/// fresh turn ID, but the response before that call isn't its answer.
fn after_turn(db: &Connection, node: &NodeId, at: i64, turn: &TurnId) -> Result<Option<i64>, StorageError> {
    let mut next = db.prepare_cached(&format!(
        "SELECT {POSITION}, blocks.turn_id, blocks.type = 'resume' FROM {PATH_ROWS}
          WHERE run.node_id = ?1 AND run.start + run.length > ?2
            AND blocks.idx > run.first + (?2 - run.start) AND blocks.turn_id != ?3
          ORDER BY run.start, blocks.idx LIMIT 1"
    ))?;
    let (mut cursor, mut current) = (at, turn.to_string());
    loop {
        let row = next.query_row(params![node.as_str(), cursor, current], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get::<_, bool>(2)?))
        }).optional()?;
        match row {
            None => return Ok(None),
            Some((position, _, false)) => return Ok(Some(position)),
            Some((position, resumed, true)) => (cursor, current) = (position, resumed),
        }
    }
}

/// Whether `node`'s current path holds the block `id`, read from the store,
/// as an agent that has ended has it (`SessionStore::position` reads a live
/// one's).
pub fn holds_block(connection: &Connection, node: &NodeId, id: &BlockId) -> Result<bool, StorageError> {
    Ok(block_position(connection, node, id)?.is_some())
}

/// The blocks at the positions `range` of `node`'s current path, all of
/// which it holds.
pub fn agent_blocks(connection: &Connection, node: &NodeId, range: Range<usize>) -> Result<Vec<Block>, StorageError> {
    let path = Path::read(connection, node.as_str())?;
    path_blocks(connection, node, &path, count(range.start)..count(range.end))
}

/// The last `limit` blocks of `node`'s current path, in order.
pub fn agent_tail_blocks(connection: &Connection, node: &NodeId, limit: usize) -> Result<Vec<Block>, StorageError> {
    let path = Path::read(connection, node.as_str())?;
    let end = path.len();
    let start = end.saturating_sub(count(limit));
    path_blocks(connection, node, &path, start..end)
}

// A failed turn can go on in a new execution without changing its turn
// ID. In that case the opening names the first input taken after the error.
const EXECUTION_INPUT: &str = "(blocks.turn_id = ?2 OR (blocks.id = ?2 AND blocks.type IN ('agent_message', 'wakeup')))";

/// What the selected path proves about the work that started at an input.
/// Only older records without an input ID use the time boundary.
pub struct RestEvidence {
    pub facts: SummaryFacts,
    pub written: String,
    pub started: bool,
}

pub fn rest_evidence(
    db: &Connection, node: &NodeId, opening: Option<&ExecutionInput>, started_at: Timestamp, commands: &running::CommandEvidence,
    belongs: impl FnOnce(&jush_shared_types::InputGuard) -> Result<bool, StorageError>,
) -> Result<RestEvidence, StorageError> {
    let (mut facts, progress) = summary_waiting_on(db, |command| commands.belongs(command))?;
    let path = Path::read(db, node.as_str())?;
    let input = opening.map(ExecutionInput::id);
    let mut from = match input {
        Some(input) => execution_start(db, node, input)?,
        None => Some(0),
    };
    // A resume can reuse a turn ID. Admission alone can't make the old
    // failure the next execution's result.
    if let Some(saved) = progress && facts.last_turn.as_ref().is_some_and(|end| saved.end() == Some(&end.id)) {
        if !belongs(&saved.guard)? {
            facts.last_turn = None;
        } else if from.is_none() && let Some(ExecutionInput::Planned(planned)) = opening && planned != &saved.first {
            // A crash can leave only the queue to run after admission.
            // Never replace an opening edited off the selected path.
            let written: bool = db.query_row(
                &format!("SELECT EXISTS(SELECT 1 FROM blocks WHERE node_id = ?1 AND {EXECUTION_INPUT})"),
                params![node.as_str(), planned.as_str()], |row| row.get(0),
            )?;
            if !written { from = execution_start(db, node, &saved.first)? }
        }
    }
    // Replacing an input on the current path doesn't undo its delivery.
    let started = match (input, from) {
        (Some(input), None) => db.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM blocks WHERE node_id = ?1 AND {EXECUTION_INPUT}
               AND type IN ('user', 'resume', 'agent_message', 'wakeup'))"),
            params![node.as_str(), input.as_str()], |row| row.get(0),
        )?,
        _ => true,
    };
    let end = match (&facts.last_turn, from) {
        (Some(turn), Some(first)) if input.is_some() || turn.created_at >= started_at => {
            let transcript = Transcript::Agent(node.clone());
            transcript.block_index(db, &turn.id, path.len() as usize)?
                .map(|at| count(at)).filter(|&at| at >= first)
        }
        _ => None,
    };
    // A turn that failed before it could ask the model may have input but
    // no terminal block. Never present the preceding answer as its result.
    let end = match end {
        Some(at) if facts.last_turn.as_ref().is_some_and(|last| last.outcome == Terminal::Response)
            && next_of(db, node, &path, Kind::Input, at + 1)?.is_some() => None,
        other => other,
    };
    let written = if let (Some(first), Some(end)) = (from, end) {
        report_text(db, node, &path, first..end, input.is_none().then_some(started_at))?
    } else {
        facts.last_turn = None;
        String::new()
    };
    Ok(RestEvidence { facts, written, started })
}

fn execution_start(db: &Connection, node: &NodeId, input: &TurnId) -> Result<Option<i64>, StorageError> {
    if let Some(at) = turn_position(db, node, input)? { return Ok(Some(count(at))) }
    // An explicit wake or resume need not have a user block.
    Ok(db.query_row(
        &format!("SELECT min({POSITION}) FROM {PATH_ROWS} WHERE run.node_id = ?1 AND {EXECUTION_INPUT}"),
        params![node.as_str(), input.as_str()], |row| row.get(0),
    )?)
}

/// The old tree kept the end in the node's record, not necessarily in a
/// terminal block of its path. Read the work it had already closed.
pub fn legacy_report(db: &Connection, node: &NodeId, since: Timestamp) -> Result<String, StorageError> {
    let path = Path::read(db, node.as_str())?;
    report_text(db, node, &path, 0..path.len(), Some(since))
}

fn report_text(
    db: &Connection, node: &NodeId, path: &Path, range: Range<i64>, since: Option<Timestamp>,
) -> Result<String, StorageError> {
    let mut written = String::new();
    for (_, block) in blocks_of(db, node, path, &[Kind::Text], range)? {
        if let Block::Text(text) = block && !text.text.trim().is_empty()
            && since.is_none_or(|start| text.created_at >= start)
        {
            if !written.is_empty() {
                written.push_str("\n\n");
            }
            written.push_str(&text.text);
        }
    }
    Ok(written)
}

/// A saved input still needs a session to process it. A block on any
/// branch is a receipt, even if the user later edited it away.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    Absent,
    Queued,
    Written,
    Conflict,
}

pub fn delivery(
    db: &Connection, node: &NodeId, message: &BlockId, report: Option<&AgentMessage>,
) -> Result<Delivery, StorageError> {
    checked_delivery(db, node, message, |saved| report.is_none_or(|expected| same_message(saved, expected)))
}

pub fn same_message(mut saved: AgentMessage, expected: &AgentMessage) -> bool {
    // Old receipts kept the dispatch site. New ones omit it: the
    // block belongs to the caller, not the author of the report.
    if saved.origin.is_none() && matches!(saved.event, jush_shared_types::AgentMessageEvent::Completion { .. }) {
        saved.origin.clone_from(&expected.origin);
    }
    saved == *expected
}

/// Check a later receipt without keeping the entire input alive while a
/// conversation is busy. The copy of the envelope never holds the body.
pub struct ExpectedMessage {
    fields: AgentMessage,
    content: crate::contents::Hash,
}

impl ExpectedMessage {
    pub fn new(message: &mut AgentMessage) -> Self {
        let text = std::mem::take(&mut message.content);
        let fields = message.clone();
        message.content = text;
        Self { fields, content: crate::contents::Hash::of(message.content.as_bytes()) }
    }

    pub fn matches(&self, mut saved: AgentMessage) -> bool {
        let text = std::mem::take(&mut saved.content);
        same_message(saved, &self.fields) && crate::contents::Hash::of(text.as_bytes()) == self.content
    }
}

pub fn checked_delivery(
    db: &Connection, node: &NodeId, message: &BlockId, matches: impl FnOnce(AgentMessage) -> bool,
) -> Result<Delivery, StorageError> {
    let receipt = |saved, delivery| if matches(saved) { delivery } else { Delivery::Conflict };
    let stored = db.query_row(
        "SELECT format, dictionary, body FROM blocks WHERE node_id = ?1 AND id = ?2 LIMIT 1",
        params![node.as_str(), message.as_str()], |row| Stored::of(row, 0),
    ).optional()?;
    if let Some(stored) = stored {
        return Ok(match Codec::new(db).block("blocks", &stored)? {
            Block::AgentMessage(block) => receipt(block.message, Delivery::Written),
            _ => Delivery::Conflict,
        });
    }
    let state: Option<String> = db.query_row("SELECT state FROM nodes WHERE id = ?1", [node.as_str()], |row| row.get(0)).optional()?;
    let Some(state) = state else { return Ok(Delivery::Absent) };
    let state: CheckpointState = json("nodes", "state", &state)?;
    Ok(match state.agent_inputs.into_iter().find(|input| input.message.id == *message) {
        Some(input) => receipt(input.message, Delivery::Queued),
        None => Delivery::Absent,
    })
}

/// Hands each block at the positions `range` of `node`'s path to `take` in
/// order, with its position, decoded one at a time: exactly one row for each
/// position of the range, until `take` breaks, after which no row is read.
fn each_block(
    connection: &Connection,
    node: &NodeId,
    path: &Path,
    range: Range<i64>,
    mut take: impl FnMut(usize, Block) -> ControlFlow<()>,
) -> Result<(), StorageError> {
    let mut statement = connection
        .prepare_cached("SELECT idx, format, dictionary, body FROM blocks WHERE node_id = ?1 AND idx >= ?2 AND idx < ?3 ORDER BY idx")?;
    let codec = Codec::new(connection);
    let first = decode("path_runs", "start", usize::try_from(range.start))?;
    let mut position = first;
    for Segment { node: holder, rows, .. } in path.segments(node.as_str(), range.clone()) {
        let mut found = statement.query(params![holder, rows.start, rows.end])?;
        let mut expected = rows.start;
        while let Some(row) = found.next()? {
            if row.get::<_, i64>(0)? != expected {
                return Err(gap(node, position));
            }
            if take(position, codec.block("blocks", &Stored::of(row, 1)?)?).is_break() {
                return Ok(());
            }
            position += 1;
            expected += 1;
        }
        if expected != rows.end {
            return Err(gap(node, position));
        }
    }
    if count(position - first) != range.end - range.start {
        return Err(gap(node, position));
    }
    Ok(())
}

fn gap(node: &NodeId, index: usize) -> StorageError {
    StorageError::Corrupt {
        table: "blocks",
        column: "idx",
        reason: format!("node {node} has no block row at position {index} of its path"),
    }
}

/// The state row of `node`, decoded.
fn node_state(
    connection: &Connection,
    node: &NodeId,
) -> Result<Option<CheckpointState>, StorageError> {
    let state: Option<String> = connection
        .query_row(
            "SELECT state FROM nodes WHERE id = ?1",
            [node.as_str()],
            |row| row.get(0),
        )
        .optional()?;
    state
        .map(|state| json("nodes", "state", &state))
        .transpose()
}

/// The columns of a node's record, from [`NODES`].
const NODE_COLUMNS: &str =
    "id, number, parent_id, description, profile, instructions, round, started_at, can_spawn, web_search,
     closed_phase, closed_at, failure, delivered, forked_from, placement_device, placement_directory,
     context_limit, model, started_by, side_questions.block_id AS side_block, start_offset, end_offset, quote, picture,
     question, asked_at";

/// The nodes with what a side question's node asks about.
const NODES: &str = "nodes LEFT JOIN side_questions ON side_questions.node_id = nodes.id";

fn node_by_id(connection: &Connection, id: &NodeId) -> Result<Option<NodeRecord>, StorageError> {
    let mut statement =
        connection.prepare(&format!("SELECT {NODE_COLUMNS} FROM {NODES} WHERE id = ?1"))?;
    let mut rows = statement.query([id.as_str()])?;
    rows.next()?.map(node_row).transpose()
}

/// The versions of the tree's stored state: each node's transcript at its
/// output revision with its path's length, and the agents at a hash of the rows
/// that decide their entries. A save that changes what a page shows of either
/// changes its version, so a page compares what it read with what the store
/// holds now; a tree with no row has the empty one.
pub fn saved_versions(connection: &Connection) -> Result<SavedVersions, StorageError> {
    // Revisions and lengths stay below these bounds, so the pair is one
    // number a page holds exactly.
    const LENGTH_BITS: u32 = 26;
    const SAFE: u64 = (1 << 53) - 1;
    let mut statement = connection.prepare(&format!(
        "SELECT id, output_revision, {PATH_LENGTH}, round, closed_phase, closed_at, delivered, number \
         FROM nodes ORDER BY id"
    ))?;
    let mut rows = statement.query([])?;
    let mut nodes = BTreeMap::new();
    // FNV-1a over the rows' columns.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for byte in bytes.iter().chain(&[0xff]) {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    };
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let revision: i64 = row.get(1)?;
        let length: i64 = row.get(2)?;
        feed(id.as_bytes());
        feed(&revision.to_le_bytes());
        feed(&length.to_le_bytes());
        feed(&row.get::<_, i64>(3)?.to_le_bytes());
        feed(row.get::<_, Option<String>>(4)?.unwrap_or_default().as_bytes());
        feed(&row.get::<_, Option<i64>>(5)?.unwrap_or(-1).to_le_bytes());
        feed(&row.get::<_, i64>(6)?.to_le_bytes());
        feed(&row.get::<_, Option<i64>>(7)?.unwrap_or(-1).to_le_bytes());
        let version = (u64::try_from(revision).unwrap_or(0) << LENGTH_BITS) | u64::try_from(length).unwrap_or(0);
        nodes.insert(decode("nodes", "id", NodeId::try_from(id))?, version & SAFE);
    }
    Ok(SavedVersions { agents: hash & SAFE, nodes })
}

/// The tree's side questions, in the order they were asked.
fn sides(connection: &Connection) -> Result<Vec<NodeRecord>, StorageError> {
    let mut statement = connection.prepare(&format!(
        "SELECT {NODE_COLUMNS} FROM {NODES} WHERE side_questions.node_id IS NOT NULL ORDER BY asked_at, id"
    ))?;
    let mut rows = statement.query([])?;
    let mut sides = Vec::new();
    while let Some(row) = rows.next()? {
        sides.push(node_row(row)?);
    }
    Ok(sides)
}

/// What a side question's node asks about, from its `side_questions` row;
/// none for an agent, which has no number only if its row is missing.
fn side_of(row: &Row<'_>) -> Result<Option<SideOf>, StorageError> {
    const TABLE: &str = "side_questions";
    let Some(block) = row.get::<_, Option<String>>("side_block")? else {
        return Ok(None);
    };
    Ok(Some(SideOf {
        block: decode(TABLE, "block_id", BlockId::try_from(block))?,
        start: decode(TABLE, "start_offset", u64::try_from(row.get::<_, i64>("start_offset")?))?,
        end: decode(TABLE, "end_offset", u64::try_from(row.get::<_, i64>("end_offset")?))?,
        quote: row.get("quote")?,
        picture: super::side_questions::picture(row, TABLE)?,
        question: super::side_questions::question_content(row, TABLE)?,
        asked_at: instant(row, TABLE, "asked_at")?,
    }))
}

/// A `nodes` row with its side question's, read from its columns in
/// `NODE_COLUMNS`.
fn node_row(row: &Row<'_>) -> Result<NodeRecord, StorageError> {
    const TABLE: &str = "nodes";
    let parent: Option<String> = row.get("parent_id")?;
    let side = side_of(row)?;
    // A side question takes no number, and every agent has one.
    let number = match (row.get::<_, Option<i64>>("number")?, &side) {
        (Some(number), None) => decode(TABLE, "number", u64::try_from(number))?,
        (None, Some(_)) => 0,
        _ => {
            return Err(StorageError::Corrupt {
                table: TABLE,
                column: "number",
                reason: "a node is an agent with a number or a side question without one".into(),
            });
        }
    };
    let phase: Option<String> = row.get("closed_phase")?;
    let closed = match phase {
        None => None,
        Some(phase) => {
            let phase = match phase.as_str() {
                "completed" => ClosePhase::Completed,
                "aborted" => ClosePhase::Aborted,
                "error" => ClosePhase::Error {
                    failure: required(row, "failure")?,
                },
                other => {
                    return Err(StorageError::Corrupt {
                        table: TABLE,
                        column: "closed_phase",
                        reason: format!("unknown close phase {other}"),
                    });
                }
            };
            let at: Option<i64> = row.get("closed_at")?;
            let at = at.ok_or_else(|| StorageError::Corrupt {
                table: TABLE,
                column: "closed_at",
                reason: "a closed node has no close time".into(),
            })?;
            Some(NodeClose {
                phase,
                at: decode(TABLE, "closed_at", Timestamp::from_millisecond(at))?,
            })
        }
    };
    // A child works at a placement of its own; the root where the
    // conversation does, which no row holds.
    let device: Option<String> = row.get("placement_device")?;
    let placement = match row.get::<_, Option<String>>("placement_directory")? {
        Some(directory) => Some(Placement { device, directory }),
        None if device.is_none() => None,
        None => {
            return Err(StorageError::Corrupt {
                table: TABLE,
                column: "placement_directory",
                reason: "a placement's device without its directory".into(),
            });
        }
    };
    // A child runs on a model of its own; the root's the conversation's record
    // holds, and a side question's its checkpoint does.
    let model = match row.get::<_, Option<String>>("model")? {
        Some(model) => Some(json::<ModelSelection>(TABLE, "model", &model)?),
        None => None,
    };
    if model.is_some() != (parent.is_some() && side.is_none()) {
        return Err(StorageError::Corrupt {
            table: TABLE,
            column: "model",
            reason: "a child has a model, and the root and a side question none".into(),
        });
    }
    // A side question works where the conversation does, as the root.
    if placement.is_some() != (parent.is_some() && side.is_none()) {
        return Err(StorageError::Corrupt {
            table: TABLE,
            column: "placement_directory",
            reason: "a child has a placement, and the root and a side question none".into(),
        });
    }
    Ok(NodeRecord {
        id: decode(TABLE, "id", NodeId::try_from(row.get::<_, String>("id")?))?,
        number,
        parent: parent
            .map(|parent| decode(TABLE, "parent_id", NodeId::try_from(parent)))
            .transpose()?,
        description: row.get("description")?,
        profile: row.get("profile")?,
        instructions: row.get("instructions")?,
        context_limit: row
            .get::<_, Option<i64>>("context_limit")?
            .map(|tokens| decode(TABLE, "context_limit", u32::try_from(tokens)))
            .transpose()?,
        model,
        round: decode(TABLE, "round", u64::try_from(row.get::<_, i64>("round")?))?,
        started_at: instant(row, TABLE, "started_at")?,
        can_spawn_subagents: row.get("can_spawn")?,
        web_search: row.get("web_search")?,
        closed,
        delivered: row.get("delivered")?,
        forked_from: row
            .get::<_, Option<i64>>("forked_from")?
            .map(|number| decode(TABLE, "forked_from", u64::try_from(number)))
            .transpose()?,
        started_by: row
            .get::<_, Option<String>>("started_by")?
            .map(|block| decode(TABLE, "started_by", BlockId::try_from(block)))
            .transpose()?,
        placement,
        side,
    })
}

/// A text column its row's close phase requires.
fn required(row: &Row<'_>, column: &'static str) -> Result<String, StorageError> {
    let value: Option<String> = row.get(column)?;
    value.ok_or_else(|| StorageError::Corrupt {
        table: "nodes",
        column,
        reason: "the close phase requires it".into(),
    })
}

/// A close as its columns: the phase, the time, and the failure a failed
/// phase carries.
fn close_columns(close: Option<&NodeClose>) -> (Option<&'static str>, Option<i64>, Option<String>) {
    let Some(close) = close else {
        return (None, None, None);
    };
    let at = Some(close.at.as_millisecond());
    match &close.phase {
        ClosePhase::Completed => (Some("completed"), at, None),
        ClosePhase::Aborted => (Some("aborted"), at, None),
        ClosePhase::Error { failure } => (Some("error"), at, Some(failure.clone())),
    }
}

/// What a conversation's summary is built from: the root's phase and output
/// revision, the kind of its latest terminal block and its latest ended
/// turn, read without loading the transcript, the speed its checkpoint
/// keeps, and the number of its latest attachment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryFacts {
    pub phase: SessionPhase,
    pub revision: u64,
    pub last: Option<Terminal>,
    pub last_turn: Option<EndedTurn>,
    pub turn_speed: Option<TurnSpeed>,
    pub last_attachment: u64,
    /// Whether the root's saved checkpoint still holds pending messages,
    /// agent inputs, turn-opening reports, or non-service command watches.
    pub has_pending_work: bool,
}

impl SummaryFacts {
    /// An interruption marks an unfinished turn. Restore can write that
    /// marker even before a reader gets to the old checkpoint.
    pub fn saved_end(&self) -> Option<&EndedTurn> {
        self.last_turn.as_ref().filter(|end| self.phase == SessionPhase::Idle && end.executed())
    }

    /// The facts of a conversation that has no tree yet: idle, revision 0,
    /// no attachment.
    pub const EMPTY: Self = Self {
        phase: SessionPhase::Idle,
        revision: 0,
        last: None,
        last_turn: None,
        turn_speed: None,
        last_attachment: 0,
        has_pending_work: false,
    };
}

/// The checkpoint facts a list needs, without retaining an answer or an
/// error message for every conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListFacts {
    pub phase: SessionPhase,
    pub revision: u64,
    pub last: Option<Terminal>,
}

impl From<SummaryFacts> for ListFacts {
    fn from(facts: SummaryFacts) -> Self {
        Self { phase: facts.phase, revision: facts.revision, last: facts.last }
    }
}

/// How the root's latest finished request ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Terminal {
    Response,
    Error,
    Abort,
}

impl Terminal {
    /// How the block `end`, of [`Kind::TurnEnd`], ended its turn.
    pub fn of(end: &Block) -> Self {
        match end {
            Block::Response(_) => Self::Response,
            Block::Error(_) => Self::Error,
            Block::Abort(_) => Self::Abort,
            _ => unreachable!("only a response, an error or a stop ends a turn"),
        }
    }
}

/// A terminal block and its answer, read together on one saved path.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct EndedTurn {
    /// The terminal block that ended it: a turn that a Resume continues
    /// ends anew, with another block.
    pub id: BlockId,
    /// The turn, which its input blocks name.
    pub turn: TurnId,
    pub outcome: Terminal,
    /// When that terminal block was written.
    pub created_at: Timestamp,
    /// Error code when `outcome == Terminal::Error`.
    pub error_code: Option<String>,
    /// Error message when `outcome == Terminal::Error`.
    pub error_message: Option<String>,
    /// The Markdown of its last text that is not blank; none when it gave
    /// none.
    pub answer: Option<String>,
}

impl EndedTurn {
    fn executed(&self) -> bool {
        self.error_code.as_deref() != Some(jush_agent_store::INTERRUPTED_CODE)
    }
}

/// Where a turn of an agent stands ([`turn`]).
#[derive(Debug, Clone, PartialEq)]
pub enum TurnState {
    /// Its message waits for the agent to take it, or in a failed turn that
    /// may go on.
    Queued,
    /// The agent runs it.
    Running,
    /// It ended at the block `end`, of [`Kind::TurnEnd`], and its last text
    /// that is not blank is `answer`; none when it wrote none.
    Ended { end: Block, answer: Option<String> },
}

/// One block row as the summary walks the transcript back: its position on
/// the path, its kind, its turn when it is a block of a turn's input,
/// whether it is a terminal block that ends a turn, and its text when it is
/// a text block.
struct WalkRow {
    position: i64,
    kind: String,
    turn: Option<String>,
    ends_turn: bool,
    text: Option<String>,
}

/// What the walk found: the kind of the latest terminal block, and the
/// position of the block that ended the latest ended turn with that turn's
/// last text that is not blank.
struct Walk {
    last: Option<Terminal>,
    end: Option<i64>,
    answer: Option<String>,
}

/// How far the walk has read the ended turn back from its end.
#[derive(Default)]
struct EndSearch {
    end: Option<i64>,
    /// The ended turn, once the walk reached one of its input blocks.
    turn: Option<String>,
    /// The last text before the input block the walk reached last: the
    /// ended turn's when another of its input blocks comes before it.
    candidate: Option<String>,
    answer: Option<String>,
}

impl EndSearch {
    /// Reads the next row back; true once it knows the end and the answer.
    fn step(&mut self, row: WalkRow) -> bool {
        if self.end.is_none() {
            if row.ends_turn {
                self.end = Some(row.position);
            }
            return false;
        }
        match (row.turn, row.text) {
            (Some(input), _) => {
                if self.turn.as_ref().is_some_and(|turn| *turn != input) {
                    // The input of an earlier turn: the ended one gave no text.
                    return true;
                }
                if self.candidate.is_some() {
                    self.answer = self.candidate.take();
                    return true;
                }
                self.turn = Some(input);
                false
            }
            (None, Some(text)) if !is_blank(&text) => {
                if self.turn.is_none() {
                    // After the turn's last input block, so the turn's.
                    self.answer = Some(text);
                    return true;
                }
                self.candidate.get_or_insert(text);
                false
            }
            (None, _) => false,
        }
    }
}

/// The root's output revision, 0 for a conversation that has no tree yet: what
/// a read acknowledgement is checked against, read alone.
pub fn output_revision(connection: &Connection) -> Result<u64, StorageError> {
    let revision: Option<i64> = connection
        .prepare_cached("SELECT output_revision FROM nodes WHERE parent_id IS NULL")?
        .query_row([], |row| row.get(0))
        .optional()?;
    revision
        .map(|revision| decode("nodes", "output_revision", u64::try_from(revision)))
        .transpose()
        .map(Option::unwrap_or_default)
}

/// The summary facts of the tree `connection` holds; the empty facts when it
/// has no root yet.
pub fn summary(connection: &Connection) -> Result<SummaryFacts, StorageError> {
    summary_waiting_on(connection, |_| true).map(|(facts, _)| facts)
}

fn summary_waiting_on(
    connection: &Connection, waits: impl Fn(&CommandId) -> bool,
) -> Result<(SummaryFacts, Option<ExecutionProgress>), StorageError> {
    let root: Option<(String, String, i64)> = connection
        .query_row(
            "SELECT id, state, output_revision FROM nodes WHERE parent_id IS NULL",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let last_attachment = conversation_attachments::last(connection)?;
    let Some((id, state, revision)) = root else {
        return Ok((SummaryFacts {
            last_attachment,
            ..SummaryFacts::EMPTY
        }, None));
    };
    let state: CheckpointState = json("nodes", "state", &state)?;
    let (last, last_turn) = path_end(connection, &id, 0..i64::MAX, state.phase)?;
    let has_pending_work = !state.queue.is_empty()
        || !state.agent_inputs.is_empty()
        || state.reports.iter().any(|report| waits(&report.command_id))
        || state
            .watches
            .iter()
            .any(|watch| watch.watch != jush_agent_store::Watch::Service && waits(&watch.command_id));
    Ok((SummaryFacts {
        phase: state.phase,
        revision: decode("nodes", "output_revision", u64::try_from(revision))?,
        last,
        last_turn,
        turn_speed: state.turn_speed,
        last_attachment,
        has_pending_work,
    }, state.progress))
}

/// Bound the same walk by the end an execution named or by the input a
/// caller is waiting for. Later turns and inactive branches cannot supply
/// either the outcome or the text.
fn path_end(
    connection: &Connection, id: &str, range: Range<i64>, phase: SessionPhase,
) -> Result<(Option<Terminal>, Option<EndedTurn>), StorageError> {
    // A failed `compact` ends no turn, and a stop that a Resume continued
    // ended the turn only until the Resume.
    let mut rows = connection.prepare_cached(&format!(
        "SELECT {POSITION}, blocks.type, blocks.turn_id, {},
                blocks.format, blocks.dictionary, CASE blocks.type WHEN 'text' THEN blocks.body END
           FROM {PATH_ROWS} WHERE run.node_id = ?1 AND run.start < ?3 AND run.start + run.length > ?2
             AND blocks.idx >= run.first + (?2 - run.start)
             AND blocks.idx < run.first + min(run.length, ?3 - run.start)
           ORDER BY run.start DESC, blocks.idx DESC",
        holds(Kind::TurnEnd)
    ))?;
    let codec = Codec::new(connection);
    // A text is joined only when the walk reaches it.
    let rows = rows.query_map(params![id, range.start, range.end], |row| {
        let body: Option<Vec<u8>> = row.get(6)?;
        Ok((
            WalkRow {
                position: row.get(0)?,
                kind: row.get(1)?,
                turn: row.get(2)?,
                ends_turn: row.get(3)?,
                text: None,
            },
            match body {
                Some(body) => Some(Stored {
                    format: row.get(4)?,
                    dictionary: row.get(5)?,
                    body,
                }),
                None => None,
            },
        ))
    })?;
    let rows = rows.map(|row| {
        let (mut walked, stored) = row?;
        if let Some(stored) = stored {
            walked.text = match codec.block("blocks", &stored)? {
                Block::Text(text) => Some(text.text),
                _ => None,
            };
        }
        Ok(walked)
    });
    let walk = walk(rows, phase)?;
    let last_turn = match walk.end {
        Some(end) => {
            let node = decode("nodes", "id", NodeId::try_from(id.to_owned()))?;
            let path = Path::read(connection, id)?;
            ended_turn(connection, &node, &path, end, walk.answer)?
        }
        None => None,
    };
    Ok((walk.last, last_turn))
}

/// Walks the root's block rows back from its last one, until it knows the latest
/// terminal block and the latest ended turn with its last text.
///
/// A turn's input blocks carry its id, and the turn lasts until a block of another
/// turn's input, so a text belongs to the ended turn when it comes after one of
/// that turn's input blocks.
///
/// While the root is in a turn (`phase` is not idle) that turn has not ended, so
/// what the walk read of it, such as the responses of its earlier requests, counts
/// for nothing. An action that has written no block of its own yet, such as a
/// `compact` or a send before its message is written, cannot be told from the turn
/// before it, which is then passed over too until the action writes one.
fn walk(
    rows: impl Iterator<Item = Result<WalkRow, StorageError>>,
    phase: SessionPhase,
) -> Result<Walk, StorageError> {
    let mut last = None;
    // The running turn, while the walk is still inside it.
    let mut running: Option<Option<String>> = (phase != SessionPhase::Idle).then_some(None);
    let mut search = EndSearch::default();
    let mut found = false;
    for row in rows {
        let row = row?;
        if last.is_none() {
            last = match row.kind.as_str() {
                // A clear gives up the turn before it, which then stands as
                // finished, as the page shows it.
                "response" | "clear" => Some(Terminal::Response),
                "error" => Some(Terminal::Error),
                "abort" => Some(Terminal::Abort),
                _ => None,
            };
        }
        if let Some(turn) = &running
            && let Some(input) = &row.turn
        {
            if turn.as_ref().is_none_or(|turn| turn == input) {
                running = Some(Some(input.clone()));
                search = EndSearch::default();
                found = false;
                continue;
            }
            running = None;
        }
        if !found {
            found = search.step(row);
        }
        if found && running.is_none() {
            break;
        }
    }
    Ok(Walk {
        last,
        end: search.end,
        answer: search.answer,
    })
}

/// The turn the terminal block at the position `end` of `node`'s `path`
/// ended, whose last text is `answer`: the turn of the last input block
/// before it, found through the index of block types. None when no input
/// block comes before it.
fn ended_turn(
    connection: &Connection,
    node: &NodeId,
    path: &Path,
    end: i64,
    answer: Option<String>,
) -> Result<Option<EndedTurn>, StorageError> {
    let Some(input) = last_of(connection, node, path, Kind::Input, end)? else {
        return Ok(None);
    };
    let turn = turn_at(connection, node, path, count(input))?;
    let block = block_at(connection, node, path, end)?;
    let (error_code, error_message) = match &block {
        Block::Error(error) => (error.code.clone(), Some(error.message.clone())),
        _ => (None, None),
    };
    Ok(Some(EndedTurn {
        id: block.id().clone(),
        turn,
        outcome: Terminal::of(&block),
        created_at: block.created_at(),
        error_code,
        error_message,
        answer,
    }))
}

/// Where the turn `turn` of the agent `node` stands as the store holds it:
/// from the `user` block that opened it on the agent's current path until
/// an input block of another turn, it ended at its last block of
/// [`Kind::TurnEnd`]. Each block is found through the index of block types.
///
/// A message no `user` block holds yet is queued while the checkpoint's
/// queue holds it, as a restored session's is until the session takes it
/// back, and the agent has not ended: one that ended never reads it, and
/// the message that makes it go on takes the queue's place. `live` when a
/// session holds the agent, which tells a running turn: otherwise a turn no
/// input of another turn follows runs while the agent has not ended and the
/// checkpoint's phase is not idle, as the summary's walk takes it.
///
/// None when the agent holds no turn of it: no `user` block opened it, as
/// for a message taken out of the queue, or it never ended, as a message
/// stopped before its turn wrote anything.
///
/// A message that joined a turn, as an agent's or a plugin's does, stands as
/// the turn whose input it is, as it goes on after the message. One written
/// into a turn that had failed waits there until the turn goes on, and stands
/// as the next turn once another follows.
///
/// `running` is the turn a session that holds the agent runs.
pub fn turn(
    connection: &Connection,
    node: &NodeId,
    turn: &TurnId,
    live: bool,
    running: Option<&TurnId>,
) -> Result<Option<TurnState>, StorageError> {
    let row: Option<(String, bool)> = connection
        .query_row("SELECT state, closed_phase IS NOT NULL FROM nodes WHERE id = ?1", [node.as_str()], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?;
    let Some((state, ended)) = row else {
        return Ok(None);
    };
    let state: CheckpointState = json("nodes", "state", &state)?;
    let path = Path::read(connection, node.as_str())?;
    let Some(start) = turn_position(connection, node, turn)? else {
        let Some(joined) = joined_position(connection, node, &path, turn)? else {
            return Ok((!ended && waits(&state, turn)).then_some(TurnState::Queued));
        };
        // The turn the message is an input of, or the next one that ended
        // after it.
        let mut from = count(joined);
        return Ok(Some(loop {
            let reading = turn_at(connection, node, &path, from)?;
            let next = next_turn(connection, node, &path, &reading, from + 1)?;
            let works = !live && !ended && next.is_none() && state.phase != SessionPhase::Idle;
            if works || running == Some(&reading) {
                break TurnState::Running;
            }
            let until = next.unwrap_or_else(|| path.len());
            match (last_of(connection, node, &path, Kind::TurnEnd, until)?.filter(|end| *end > joined), next) {
                (Some(end), _) => break turn_ended(connection, node, &path, joined, end)?,
                (None, Some(next)) => from = next,
                (None, None) => break TurnState::Queued,
            }
        }));
    };
    let next = next_turn(connection, node, &path, turn, count(start) + 1)?;
    if !live && !ended && next.is_none() && state.phase != SessionPhase::Idle {
        return Ok(Some(TurnState::Running));
    }
    let until = next.unwrap_or_else(|| path.len());
    let Some(end) = last_of(connection, node, &path, Kind::TurnEnd, until)?.filter(|end| *end > start) else {
        return Ok(None);
    };
    Ok(Some(turn_ended(connection, node, &path, start, end)?))
}

/// Whether the agent `node` has taken input under `id`: a message that waits
/// for it, or one its current path holds, whatever became of its turn.
pub fn took(connection: &Connection, node: &NodeId, id: &TurnId) -> Result<bool, StorageError> {
    let state: Option<String> = connection
        .query_row("SELECT state FROM nodes WHERE id = ?1", [node.as_str()], |row| row.get(0))
        .optional()?;
    let Some(state) = state else {
        return Ok(false);
    };
    let path = Path::read(connection, node.as_str())?;
    Ok(waits(&json("nodes", "state", &state)?, id)
        || turn_position(connection, node, id)?.is_some()
        || joined_position(connection, node, &path, id)?.is_some())
}

/// Whether the message `id` waits in the checkpoint `state`.
fn waits(state: &CheckpointState, id: &TurnId) -> bool {
    state.queue.iter().any(|queued| queued.id == *id)
        || state.agent_inputs.iter().any(|input| input.message.id.as_str() == id.as_str())
}

/// The position of the message `id` that joined a turn on `node`'s `path`.
fn joined_position(connection: &Connection, node: &NodeId, path: &Path, id: &TurnId) -> Result<Option<usize>, StorageError> {
    let message = BlockId::try_from(id.as_str()).expect("a turn id is not empty");
    let length = decode("path_runs", "length", usize::try_from(path.len()))?;
    let Some(at) = Transcript::Agent(node.clone()).block_index(connection, &message, length)? else {
        return Ok(None);
    };
    Ok(matches!(block_at(connection, node, path, count(at))?, Block::AgentMessage(_)).then_some(at))
}

/// The position of the first input at or after `from` of another turn than
/// `turn`.
fn next_turn(connection: &Connection, node: &NodeId, path: &Path, turn: &TurnId, mut from: i64) -> Result<Option<i64>, StorageError> {
    while let Some(at) = next_of(connection, node, path, Kind::Input, from)? {
        if turn_at(connection, node, path, count(at))? != *turn {
            return Ok(Some(count(at)));
        }
        from = count(at) + 1;
    }
    Ok(None)
}

/// A turn that ended at the position `end` of `node`'s `path`, with its last
/// text after its message at `start`.
fn turn_ended(connection: &Connection, node: &NodeId, path: &Path, start: usize, end: usize) -> Result<TurnState, StorageError> {
    // The last text before the end that is not blank, read back one at a
    // time through the index: a blank one is rare.
    let mut answer = None;
    let mut before = count(end);
    while let Some(at) = last_of(connection, node, path, Kind::Text, before)?.filter(|at| *at > start) {
        if let Block::Text(text) = block_at(connection, node, path, count(at))?
            && !is_blank(&text.text)
        {
            answer = Some(text.text);
            break;
        }
        before = count(at);
    }
    Ok(TurnState::Ended {
        end: block_at(connection, node, path, count(end))?,
        answer,
    })
}

/// The turn of the input block at the position `at` of `node`'s `path`.
fn turn_at(connection: &Connection, node: &NodeId, path: &Path, at: i64) -> Result<TurnId, StorageError> {
    let mut statement = connection.prepare_cached("SELECT turn_id FROM blocks WHERE node_id = ?1 AND idx = ?2")?;
    let Some(Segment { node: holder, rows, .. }) = path.segments(node.as_str(), at..at + 1).into_iter().next() else {
        unreachable!("a position found on the path is on it");
    };
    let turn: Option<String> = statement.query_row(params![holder, rows.start], |row| row.get(0))?;
    decode("blocks", "turn_id", TurnId::try_from(turn.unwrap_or_default()))
}

/// The block at the position `at` of `node`'s `path`.
fn block_at(connection: &Connection, node: &NodeId, path: &Path, at: i64) -> Result<Block, StorageError> {
    let block = path_blocks(connection, node, path, at..at + 1)?.pop();
    Ok(block.unwrap_or_else(|| unreachable!("a position found on the path is on it")))
}

/// The SQL that tells whether a row of `blocks` is of `kind`, as
/// [`Kind::holds`] tells a block.
fn holds(kind: Kind) -> String {
    let types: Vec<String> = kind.types().iter().map(|tag| format!("'{tag}'")).collect();
    format!("(blocks.type IN ({}) AND {})", types.join(", "), condition(kind))
}

/// Which saved state of the root's transcript a reader saw: its output revision
/// and its block count.
///
/// Every save that changes the transcript changes one of them: a save of output,
/// or one that removes rows, advances the revision, and a save of input alone adds
/// blocks. The transcript's own version, its epoch and revision, lives only in the
/// running session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SavedVersion {
    pub revision: u64,
    pub blocks: u64,
}

/// The node's number, 0 for the root, and the saved version of its
/// transcript, its current path's length as its block count; none when the
/// tree has no such agent, as for a side question, which the search index
/// leaves out.
fn node_version_of(transaction: &Transaction<'_>, node: &NodeId) -> Result<Option<(u64, SavedVersion)>, StorageError> {
    let row: Option<(i64, i64, i64)> = transaction
        .prepare_cached(&format!(
            "SELECT number, output_revision, {PATH_LENGTH} FROM nodes WHERE id = ?1 AND number IS NOT NULL"
        ))?
        .query_row([node.as_str()], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .optional()?;
    row.map(|(number, revision, blocks)| {
        Ok((
            decode("nodes", "number", u64::try_from(number))?,
            SavedVersion {
                revision: decode("nodes", "output_revision", u64::try_from(revision))?,
                blocks: decode("path_runs", "length", u64::try_from(blocks))?,
            },
        ))
    })
    .transpose()
}

/// The node's number, 0 for the root: the agent the search index keys its
/// rows by; none when the tree has no such agent, as for a side question.
pub fn agent_number(connection: &Connection, node: &NodeId) -> Result<Option<u64>, StorageError> {
    let number: Option<i64> = connection
        .query_row("SELECT number FROM nodes WHERE id = ?1 AND number IS NOT NULL", [node.as_str()], |row| row.get(0))
        .optional()?;
    number.map(|number| decode("nodes", "number", u64::try_from(number))).transpose()
}

/// The record of the node `node`, live or ended; none when the tree has no
/// such node.
pub fn node_record(connection: &Connection, node: &NodeId) -> Result<Option<NodeRecord>, StorageError> {
    let mut statement = connection.prepare_cached(&format!("SELECT {NODE_COLUMNS} FROM {NODES} WHERE id = ?1"))?;
    let mut rows = statement.query([node.as_str()])?;
    rows.next()?.map(node_row).transpose()
}

/// The agent numbered `number`, 0 for the root; none when the tree has no
/// such agent, as for a side question, which has no number.
pub fn node_numbered(connection: &Connection, number: u64) -> Result<Option<NodeId>, StorageError> {
    let Ok(number) = i64::try_from(number) else {
        return Ok(None);
    };
    let id: Option<String> = connection
        .query_row("SELECT id FROM nodes WHERE number = ?1", [number], |row| row.get(0))
        .optional()?;
    id.map(|id| decode("nodes", "id", NodeId::try_from(id))).transpose()
}

/// The saved version of each agent's transcript, by the agent's number,
/// which the search index compares with what it holds.
pub fn search_versions(connection: &Connection) -> Result<BTreeMap<u64, SavedVersion>, StorageError> {
    Ok(saved_nodes(connection)?
        .into_iter()
        .map(|(_, agent, version)| (agent, version))
        .collect())
}

/// Each agent's id, number and the saved version of its transcript; a side
/// question is no agent, and nobody searches it.
fn saved_nodes(connection: &Connection) -> Result<Vec<(NodeId, u64, SavedVersion)>, StorageError> {
    let mut statement = connection.prepare(&format!(
        "SELECT id, number, output_revision, {PATH_LENGTH} FROM nodes WHERE number IS NOT NULL"
    ))?;
    let mut rows = statement.query([])?;
    let mut nodes = Vec::new();
    while let Some(row) = rows.next()? {
        nodes.push((
            decode("nodes", "id", NodeId::try_from(row.get::<_, String>(0)?))?,
            decode("nodes", "number", u64::try_from(row.get::<_, i64>(1)?))?,
            SavedVersion {
                revision: decode("nodes", "output_revision", u64::try_from(row.get::<_, i64>(2)?))?,
                blocks: decode("path_runs", "length", u64::try_from(row.get::<_, i64>(3)?))?,
            },
        ));
    }
    Ok(nodes)
}

/// The searchable text of every agent's current path with the saved
/// version it makes, read together; each block is decoded and dropped in
/// turn, so no transcript is held whole.
pub fn search_texts(connection: &Connection) -> Result<Vec<IndexedAgent>, StorageError> {
    let mut agents = Vec::new();
    for (node, agent, version) in saved_nodes(connection)? {
        let path = Path::read(connection, node.as_str())?;
        let mut messages = Vec::new();
        each_block(connection, &node, &path, 0..path.len(), |position, block| {
            if let Some(text) = searchable_text(&block) {
                messages.push(IndexedMessage {
                    block: block.id().clone(),
                    position,
                    text,
                });
            }
            ControlFlow::Continue(())
        })?;
        agents.push(IndexedAgent { agent, version, messages });
    }
    Ok(agents)
}

/// Whether the tree `connection` holds has its root; a Fork's destination
/// is committed once it does.
pub fn has_root(connection: &Connection) -> Result<bool, StorageError> {
    let exists = connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM nodes WHERE parent_id IS NULL)",
        [],
        |row| row.get(0),
    )?;
    Ok(exists)
}

/// A transcript a page is read from: an agent's in the tree, or what a share's list
/// shows of one. The pages, their light form and a block read whole are the same for
/// both; only the rows they come from differ.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transcript {
    /// The transcript of the node, the blocks below its block count.
    Agent(NodeId),
    /// The share's list of the token: each entry at its position on the
    /// list, a block read from the row the entry names or from the share's
    /// copy, or a run of steps not shared. The list is the whole of what it
    /// reads: no read reaches a row the list does not name.
    Shared { token: ShareToken },
}

/// What a transcript holds at an index: a block, or, on a share's list only, the number
/// of steps not shared in a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    Block(Block),
    StepsNotShared(u64),
}

impl Entry {
    /// Its block; none for a run of steps.
    pub fn block(&self) -> Option<&Block> {
        match self {
            Self::Block(block) => Some(block),
            Self::StepsNotShared(_) => None,
        }
    }

    /// The id of its block; none for a run of steps.
    pub fn id(&self) -> Option<&BlockId> {
        self.block().map(Block::id)
    }
}

/// The entries of a share's list, as the `FROM` of a query that names them
/// `entry`, `row` and `copy`: each entry with the block it shows, its row's
/// or its copy's, or neither for a run of steps. `?1` is the token.
const LISTED: &str = "share_entries AS entry
  LEFT JOIN blocks AS row ON row.node_id = entry.node_id AND row.idx = entry.idx
  LEFT JOIN share_blocks AS copy
    ON entry.node_id IS NULL AND copy.token = entry.token AND copy.idx = entry.position";

/// The columns of the record an entry of [`LISTED`] shows, its row's or its
/// copy's, which [`listed`] reads.
fn listed_record() -> String {
    format!("{}, {}", record_of("row"), record_of("copy"))
}

/// The record an entry of [`LISTED`] shows, from the columns
/// [`listed_record`] selected at `first`; none for an entry whose row or
/// copy is gone, or a run of steps.
fn listed(row: &Row<'_>, first: usize) -> rusqlite::Result<Option<Stored>> {
    let own: Option<Vec<u8>> = row.get(first + 2)?;
    if own.is_some() {
        return Stored::of(row, first).map(Some);
    }
    let copy: Option<Vec<u8>> = row.get(first + 5)?;
    copy.map(|_| Stored::of(row, first + 3)).transpose()
}

impl Transcript {
    /// How many entries the transcript holds; none when there is no such
    /// transcript: a node the tree lacks. A share always holds its list.
    pub fn length(&self, connection: &Connection) -> Result<Option<usize>, StorageError> {
        let length: Option<i64> = match self {
            Self::Agent(node) => connection
                .query_row(
                    &format!("SELECT {PATH_LENGTH} FROM nodes WHERE id = ?1"),
                    [node.as_str()],
                    |row| row.get(0),
                )
                .optional()?,
            Self::Shared { token } => Some(connection.query_row(
                "SELECT COUNT(*) FROM share_entries WHERE token = ?1",
                [token.as_str()],
                |row| row.get(0),
            )?),
        };
        length
            .map(|length| decode("path_runs", "length", usize::try_from(length)))
            .transpose()
    }

    /// Its entries at the indices `range`, all of which it holds.
    pub fn entries_in(&self, connection: &Connection, range: Range<usize>) -> Result<Vec<Entry>, StorageError> {
        let mut entries = Vec::with_capacity(range.len());
        self.each_entry(connection, range, |entry| {
            entries.push(entry);
            ControlFlow::Continue(())
        })?;
        Ok(entries)
    }

    /// Hands its entries at the indices `range`, all of which it holds, to
    /// `take` in order, decoded one at a time, until `take` breaks, after
    /// which no entry is read.
    fn each_entry(
        &self,
        connection: &Connection,
        range: Range<usize>,
        mut take: impl FnMut(Entry) -> ControlFlow<()>,
    ) -> Result<(), StorageError> {
        let token = match self {
            Self::Agent(node) => {
                let path = Path::read(connection, node.as_str())?;
                return each_block(connection, node, &path, count(range.start)..count(range.end), |_, block| {
                    take(Entry::Block(block))
                });
            }
            Self::Shared { token } => token,
        };
        let mut statement = connection.prepare(&format!(
            "SELECT entry.position, entry.steps, {} FROM {LISTED}
             WHERE entry.token = ?1 AND entry.position >= ?2 AND entry.position < ?3
             ORDER BY entry.position",
            listed_record()
        ))?;
        let codec = Codec::new(connection);
        let mut rows = statement.query(params![token.as_str(), count(range.start), count(range.end)])?;
        let mut at = range.start;
        while let Some(row) = rows.next()? {
            let index: i64 = row.get(0)?;
            // A share's entry whose row or copy is gone holds no block.
            let entry = match (index == count(at), listed(row, 2)?, row.get::<_, Option<i64>>(1)?) {
                (true, Some(stored), None) => Entry::Block(codec.block(self.table(), &stored)?),
                (true, None, Some(steps)) => {
                    Entry::StepsNotShared(decode("share_entries", "steps", u64::try_from(steps))?)
                }
                _ => return Err(self.gap(at)),
            };
            at += 1;
            if take(entry).is_break() {
                return Ok(());
            }
        }
        if at != range.end {
            return Err(self.gap(at));
        }
        Ok(())
    }

    /// The type, the id and the summary size of the block of its entry at
    /// `index`, which it holds, read from the columns of its row without
    /// decoding the block: NULL for what the block lacks, and for each of
    /// a run of steps. A share's copy, always a text, has no summary size.
    fn columns_at(&self, connection: &Connection, index: usize) -> Result<[Value; 3], StorageError> {
        let (sql, key) = match self {
            Self::Agent(node) => {
                let path = Path::read(connection, node.as_str())?;
                let Some(Segment { node: holder, rows, .. }) =
                    path.segments(node.as_str(), count(index)..count(index) + 1).pop()
                else {
                    return Err(self.gap(index));
                };
                (
                    "SELECT type, id, summary_tokens FROM blocks WHERE node_id = ?1 AND idx = ?2".to_owned(),
                    [Value::Text(holder.to_owned()), Value::Integer(rows.start)],
                )
            }
            Self::Shared { token } => (
                // An entry whose row or copy is gone, which holds no block,
                // reads as missing.
                format!(
                    "SELECT coalesce(row.type, copy.type), coalesce(row.id, copy.id), row.summary_tokens
                     FROM {LISTED} WHERE entry.token = ?1 AND entry.position = ?2
                       AND (row.record IS NOT NULL OR copy.copy IS NOT NULL OR entry.steps IS NOT NULL)"
                ),
                [Value::Text(token.as_str().to_owned()), Value::Integer(count(index))],
            ),
        };
        connection
            .query_row(&sql, params_from_iter(key), |row| Ok([row.get(0)?, row.get(1)?, row.get(2)?]))
            .optional()?
            .ok_or_else(|| self.gap(index))
    }

    /// The index of the block `id` among its first `length` blocks. A
    /// share's is the position of the entry that names the very row the id
    /// is found in, or the copy: a block of the same id elsewhere is not one
    /// it holds.
    pub fn block_index(
        &self,
        connection: &Connection,
        id: &BlockId,
        length: usize,
    ) -> Result<Option<usize>, StorageError> {
        let wanted = [Value::Text(id.as_str().to_owned()), Value::Integer(count(length))];
        let agent_sql = format!(
            "SELECT {POSITION} FROM blocks INDEXED BY blocks_by_id CROSS JOIN path_runs AS run
               ON run.node_id = ?1 AND {RUN_NODE} = blocks.node_id
                 AND blocks.idx >= run.first AND blocks.idx < run.first + run.length
             WHERE blocks.id = ?2 AND {POSITION} < ?3"
        );
        let (sql, parameters): (&str, Vec<Value>) = match self {
            Self::Agent(node) => (
                // The id of a block that a rewrite moved is on its old
                // branch too; the path holds it once.
                &agent_sql,
                [&[Value::Text(node.as_str().to_owned())][..], &wanted].concat(),
            ),
            Self::Shared { token } => (
                // From the rows of that id to the entry that names one.
                "SELECT entry.position FROM blocks AS row INDEXED BY blocks_by_id
                   CROSS JOIN share_entries AS entry INDEXED BY share_entries_by_row
                     ON entry.token = ?1 AND entry.node_id = row.node_id AND entry.idx = row.idx
                 WHERE row.id = ?2 AND entry.position < ?3
                 UNION ALL
                 SELECT entry.position FROM share_blocks AS copy
                   JOIN share_entries AS entry ON entry.token = copy.token AND entry.position = copy.idx
                 WHERE copy.token = ?1 AND copy.id = ?2
                   AND entry.node_id IS NULL AND entry.position < ?3
                 LIMIT 1",
                [&[Value::Text(token.as_str().to_owned())][..], &wanted].concat(),
            ),
        };
        let index: Option<i64> = connection
            .query_row(sql, params_from_iter(parameters), |row| row.get(0))
            .optional()?;
        index
            .map(|index| decode(self.table(), "idx", usize::try_from(index)))
            .transpose()
    }

    /// The facts of each source's newest context block among its first
    /// `length` blocks, by source, for the sources whose newest block has
    /// some; none in a share, which shows no `context` block.
    pub fn context_facts(
        &self,
        connection: &Connection,
        length: usize,
    ) -> Result<ContextFacts, StorageError> {
        let Self::Agent(node) = self else {
            return Ok(ContextFacts::new());
        };
        let codec = Codec::new(connection);
        let mut statement = connection.prepare_cached(&format!(
            "SELECT {}, max({POSITION}) FROM path_runs AS run CROSS JOIN blocks INDEXED BY blocks_by_type
               ON blocks.node_id = {RUN_NODE} AND blocks.type = 'context'
                 AND blocks.idx >= run.first AND blocks.idx < run.first + run.length
             WHERE run.node_id = ?1 AND {POSITION} < ?2
             GROUP BY blocks.source",
            record_of("blocks")
        ))?;
        let newest = statement
            .query_map(params![node.as_str(), count(length)], |row| Stored::of(row, 0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut facts = ContextFacts::new();
        for stored in &newest {
            match codec.block("blocks", stored)? {
                Block::Context(context) => {
                    if let Some(told) = context.facts {
                        facts.insert(context.source, told);
                    }
                }
                _ => unreachable!("the query selects context blocks"),
            }
        }
        Ok(facts)
    }

    fn table(&self) -> &'static str {
        match self {
            Self::Agent(_) => "blocks",
            Self::Shared { .. } => "share_entries",
        }
    }

    fn gap(&self, index: usize) -> StorageError {
        match self {
            Self::Agent(node) => gap(node, index),
            Self::Shared { token } => StorageError::Corrupt {
                table: "share_entries",
                column: "position",
                reason: format!("share {token} has no entry {index}"),
            },
        }
    }
}

/// What a page read found.
pub enum PageRead {
    /// The page: its first block's index, the transcript's length, its
    /// blocks whole, the facts of each context source, and the
    /// summary size of each compaction marker's boundary.
    Page {
        start: usize,
        length: usize,
        blocks: Vec<Entry>,
        context_facts: ContextFacts,
        summaries: Vec<CompactionSummary>,
        /// The versions of the page's blocks that have others; none in a
        /// share, which shows one path.
        versions: Vec<BlockVersions>,
    },
    NoNode,
    NoBlock,
    /// `before` or `after` an index the transcript does not reach.
    Outside,
    Changed,
    Invalid(&'static str),
}

/// Where a page is read from, as its query asks: none, the latest, with how
/// many of its last `blocks`; `before` or `after` with its `edge`; or `around`.
#[derive(Debug, Clone, Copy)]
pub struct PageQuery<'a> {
    pub blocks: Option<u32>,
    pub before: Option<u32>,
    pub after: Option<u32>,
    pub around: Option<&'a BlockId>,
    pub edge: Option<&'a BlockId>,
}

impl<'a> From<&'a TranscriptQuery> for PageQuery<'a> {
    fn from(query: &'a TranscriptQuery) -> Self {
        Self {
            blocks: query.blocks,
            before: query.before,
            after: query.after,
            around: query.around.as_ref(),
            edge: query.edge.as_ref(),
        }
    }
}

/// The page `query` asks of `transcript`, its blocks whole: a thousand of them,
/// wherever requests begin and end ([`page`]).
pub fn read_page(
    connection: &Connection,
    transcript: &Transcript,
    query: PageQuery<'_>,
) -> Result<PageRead, StorageError> {
    let Some(length) = transcript.length(connection)? else {
        return Ok(PageRead::NoNode);
    };
    // The index a page extends from, while the block there is still the
    // `edge` the page holds; otherwise why the read is refused. The block
    // is outside the page, so only its id is read.
    let edge_at = |index: u32| -> Result<Result<usize, PageRead>, StorageError> {
        let Some(edge) = query.edge else {
            return Ok(Err(PageRead::Invalid("`before` and `after` take an `edge`")));
        };
        let index = usize::try_from(index).unwrap_or(usize::MAX);
        if index >= length {
            return Ok(Err(PageRead::Outside));
        }
        let held = transcript.columns_at(connection, index)?;
        Ok(if matches!(&held[1], Value::Text(id) if id == edge.as_str()) {
            Ok(index)
        } else {
            Err(PageRead::Changed)
        })
    };
    if query.blocks.is_some() && (query.before.is_some() || query.after.is_some() || query.around.is_some()) {
        return Ok(PageRead::Invalid("`blocks` reads the latest page alone"));
    }
    let at = match (query.before, query.after, query.around) {
        (None, None, None) => PageAt::Latest(query.blocks.map_or(PAGE_BLOCKS, |blocks| usize::try_from(blocks).unwrap_or(usize::MAX))),
        (Some(index), None, None) => match edge_at(index)? {
            Ok(index) => PageAt::Before(index),
            Err(refusal) => return Ok(refusal),
        },
        (None, Some(index), None) => match edge_at(index)? {
            Ok(index) => PageAt::After(index),
            Err(refusal) => return Ok(refusal),
        },
        (None, None, Some(block)) => match transcript.block_index(connection, block, length)? {
            Some(index) => PageAt::Around(index),
            None => return Ok(PageRead::NoBlock),
        },
        _ => return Ok(PageRead::Invalid("one of `before`, `after` and `around`")),
    };
    let range = page(length, at);
    let blocks = if range.is_empty() {
        Vec::new()
    } else {
        transcript.entries_in(connection, range.clone())?
    };
    let summaries = summaries_of(
        connection,
        transcript,
        length,
        blocks.iter().filter_map(|entry| match entry {
            Entry::Block(block) => Some(block),
            Entry::StepsNotShared(_) => None,
        }),
    )?;
    let versions = match transcript {
        Transcript::Agent(node) => {
            let path = Path::read(connection, node.as_str())?;
            let held = path.versions(connection, count(range.start)..count(range.start + blocks.len()))?;
            held.into_iter()
                .map(|(position, versions)| {
                    let at = decode("path_runs", "start", usize::try_from(position))?;
                    // An agent's transcript holds blocks alone.
                    let id = blocks[at - range.start].id().ok_or_else(|| gap(node, at))?;
                    Ok(BlockVersions::new(id.clone(), versions))
                })
                .collect::<Result<_, StorageError>>()?
        }
        Transcript::Shared { .. } => Vec::new(),
    };
    Ok(PageRead::Page {
        start: range.start,
        length,
        blocks,
        context_facts: transcript.context_facts(connection, length)?,
        summaries,
        versions,
    })
}

/// The summary size of each compaction marker's boundary among `blocks`, a
/// transcript of `length` blocks holding them: a marker's boundary may be on
/// another page, so only its size is read.
fn summaries_of<'a>(
    connection: &Connection,
    transcript: &Transcript,
    length: usize,
    blocks: impl IntoIterator<Item = &'a Block>,
) -> Result<Vec<CompactionSummary>, StorageError> {
    let mut summaries = Vec::new();
    for block in blocks {
        if let Block::CompactionMarker(marker) = block
            && let Some(index) = transcript.block_index(connection, &marker.boundary_id, length)?
            && let [Value::Text(kind), _, tokens] = &transcript.columns_at(connection, index)?
            && kind == "compaction_boundary"
        {
            let tokens = match tokens {
                Value::Integer(tokens) => decode(transcript.table(), "block", u64::try_from(*tokens))?,
                _ => {
                    return Err(StorageError::Corrupt {
                        table: transcript.table(),
                        column: "block",
                        reason: format!("compaction boundary {} has no summary size", marker.boundary_id),
                    });
                }
            };
            summaries.push(CompactionSummary {
                marker: marker.id.clone(),
                summary_tokens: tokens,
            });
        }
    }
    Ok(summaries)
}

/// What a page of `blocks` of `transcript` carries beside them, read from the
/// store alone: the facts of each context source ([`Transcript::context_facts`]) and
/// the summary size of each compaction marker's boundary among `blocks`. It is
/// what a page read from a live window lacks.
pub fn read_context(
    connection: &Connection,
    transcript: &Transcript,
    blocks: &[Block],
) -> Result<(ContextFacts, Vec<CompactionSummary>), StorageError> {
    let Some(length) = transcript.length(connection)? else {
        return Ok((ContextFacts::new(), Vec::new()));
    };
    Ok((
        transcript.context_facts(connection, length)?,
        summaries_of(connection, transcript, length, blocks)?,
    ))
}

/// What a read of one block whole found.
pub enum BlockRead {
    Block(Block),
    NoNode,
    NoBlock,
}

/// The block `id` of `transcript`, whole.
pub fn read_block(
    connection: &Connection,
    transcript: &Transcript,
    id: &BlockId,
) -> Result<BlockRead, StorageError> {
    let Some(length) = transcript.length(connection)? else {
        return Ok(BlockRead::NoNode);
    };
    let Some(index) = transcript.block_index(connection, id, length)? else {
        return Ok(BlockRead::NoBlock);
    };
    match transcript.entries_in(connection, index..index + 1)?.remove(0) {
        Entry::Block(block) => Ok(BlockRead::Block(block)),
        // An entry found by a block's id holds that block.
        Entry::StepsNotShared(_) => Ok(BlockRead::NoBlock),
    }
}

/// Whether the call that started the node `nodes` names is on its parent's
/// current path.
const STARTED_ON_PATH: &str = "(nodes.started_by IS NULL OR EXISTS (
     SELECT 1 FROM blocks AS start INDEXED BY blocks_by_id CROSS JOIN path_runs AS run
       ON run.node_id = start.node_id AND start.idx >= run.first AND start.idx < run.first + run.length
     WHERE start.id = nodes.started_by AND start.node_id = nodes.parent_id
   ))";

/// The query [`ended_commands`] runs: the agents of the conversation's
/// current path, the root and the subagents its calls started, and the
/// rows of their own current paths that left a command running, through
/// the index of such rows, each with the command's end.
fn ended_commands_sql() -> String {
    format!(
        "WITH RECURSIVE on_path (id) AS (
           SELECT id FROM nodes WHERE parent_id IS NULL
           UNION ALL
           SELECT nodes.id FROM nodes JOIN on_path ON nodes.parent_id = on_path.id WHERE {STARTED_ON_PATH}
         )
         SELECT call.node_id, call.command, call.left_running, call.created_at,
           kept.started_at, kept.ended_at, kept.ending, kept.title
         FROM on_path
         JOIN nodes AS agent ON agent.id = on_path.id AND (agent.parent_id IS NULL OR agent.number IS NOT NULL)
         JOIN path_runs AS own ON own.node_id = agent.id AND own.source IS NULL
         JOIN blocks AS call INDEXED BY blocks_left_running
           ON call.node_id = own.node_id AND call.idx >= own.first AND call.idx < own.first + own.length
         JOIN command_outputs AS kept ON kept.command_id = call.command
         WHERE call.left_running IS NOT NULL
         ORDER BY kept.ended_at DESC, kept.command_id"
    )
}

/// The commands the calls on the conversation's current path left running
/// that ended, the root's and those of the subagents on that path, newest
/// first, each once.
pub fn ended_commands(connection: &Connection) -> Result<Vec<EndedCommand>, StorageError> {
    let mut statement = connection.prepare_cached(&ended_commands_sql())?;
    let mut rows = statement.query([])?;
    let mut ended: Vec<EndedCommand> = Vec::new();
    let mut listed = BTreeSet::new();
    while let Some(row) = rows.next()? {
        let command: String = row.get("command")?;
        // A command whose call a fork copied is listed once.
        if !listed.insert(command.clone()) {
            continue;
        }
        let command_id = decode("blocks", "command", CommandId::try_from(command))?;
        let ending: Option<String> = row.get("ending")?;
        // A row from before rows kept the start falls back on its call's.
        let started = match row.get::<_, Option<i64>>("started_at")? {
            Some(millis) => Some(decode("command_outputs", "started_at", Timestamp::from_millisecond(millis))?),
            None => row
                .get::<_, Option<String>>("created_at")?
                .map(|text| decode("blocks", "created_at", text.parse::<Timestamp>()))
                .transpose()?,
        };
        ended.push(EndedCommand {
            command_id,
            node: decode("blocks", "node_id", NodeId::try_from(row.get::<_, String>("node_id")?))?,
            title: row.get("title")?,
            service: row.get::<_, String>("left_running")? == "service",
            started_at: started,
            ended_at: instant(row, "command_outputs", "ended_at")?,
            end: match ending {
                Some(text) => json("command_outputs", "ending", &text)?,
                None => CommandEnd::Unrecorded,
            },
        });
    }
    Ok(ended)
}

/// A live job may outlast the session's in-memory transcript window.
/// Its command still identifies the original call, including after an edit.
pub fn job_call(db: &Connection, node: &NodeId, job: &str) -> Result<Option<BlockId>, StorageError> {
    let command = db.query_row(
        "SELECT command_id FROM running_commands WHERE node_id = ?1 AND job_id = ?2",
        params![node.as_str(), job], |row| row.get::<_, String>(0),
    ).optional()?;
    let Some(command) = command else { return Ok(None) };
    let command = decode("running_commands", "command_id", CommandId::try_from(command))?;
    Ok(command_call(db, &command)?.filter(|(owner, _)| owner == node).map(|(_, call)| call.id))
}

/// The call that started the command `command`, with the node that ran it, on
/// whatever branch it is, since the command ran.
///
/// The call is chosen from the calls whose view names the command:
///
/// - The first, since a stored look at a command, from before such looks were
///   removed, came after it.
/// - Of calls equally early, the oldest agent's, since a fork's copy of its
///   source's call keeps the call's time, and a side question's
///   copy comes after every agent's.
pub fn command_call(
    connection: &Connection,
    command: &CommandId,
) -> Result<Option<(NodeId, ToolCallBlock)>, StorageError> {
    let row: Option<(String, Stored)> = connection
        .query_row(
            "SELECT blocks.node_id, blocks.format, blocks.dictionary, blocks.body FROM blocks JOIN nodes ON nodes.id = blocks.node_id
             WHERE blocks.command = ?1
             ORDER BY blocks.created_at, nodes.number IS NULL, nodes.number LIMIT 1",
            [command.as_str()],
            |row| Ok((row.get(0)?, Stored::of(row, 1)?)),
        )
        .optional()?;
    let Some((node, stored)) = row else {
        return Ok(None);
    };
    match Codec::new(connection).block("blocks", &stored)? {
        Block::ToolCall(call) => Ok(Some((decode("blocks", "node_id", NodeId::try_from(node))?, call))),
        _ => Err(StorageError::Corrupt {
            table: "blocks",
            column: "block",
            reason: format!("a block that is not a call names command {command}"),
        }),
    }
}
