//! Workflow-defined task boards stored in the control database
//! (`crates/backend-user-shard/src/conversation/board.rs`).
//!
//! Each `board_set_row` runs inside one SQLite transaction that merges only the
//! specified column patches onto the existing row's `cells_json` and records
//! the active schema snapshot in `conversation_boards`, so concurrent subagents
//! updating different rows or different columns of the same row never overwrite
//! one another. Deleting a conversation cascades to both tables; forking a
//! conversation leaves the destination board empty.

use std::collections::{BTreeMap, HashSet};

use jush_shared_types::{
    BoardAutoStamp, BoardCellValue, BoardColumnType, BoardRow, BoardSchema, NodeId, WorkflowChoice,
};
use jush_web_api_protocol::ids::ConversationId;
use rusqlite::{OptionalExtension as _, Transaction, params};

use super::StorageError;
use super::columns::{instant, json, to_json, workflow_choice};
use super::control::ControlService;

const BOARDS_TABLE: &str = "conversation_boards";
const ROWS_TABLE: &str = "conversation_board_rows";

/// What the control database holds for a conversation's task board.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredBoard {
    pub schema: BoardSchema,
    pub rows: Vec<BoardRow>,
}

/// One column-level mutation applied by [`ControlService::board_set_row`].
#[derive(Debug, Clone, PartialEq)]
pub enum BoardCellPatch {
    /// Writes a typed value to the cell.
    Set(BoardCellValue),
    /// Clears the cell.
    Clear,
    /// Freezes an existing `elapsed` timer at the transaction's `now`.
    StopElapsed,
}

/// Outcome of [`ControlService::board_set_row`].
#[derive(Debug, Clone, PartialEq)]
pub enum BoardSetOutcome {
    Created(BoardRow),
    Updated(BoardRow),
    /// `StopElapsed` was requested for a column that has no `elapsed` timer yet.
    NoTimer { column: String },
    /// The conversation's workflow changed before the transaction committed.
    WorkflowChanged,
    /// The conversation no longer exists.
    Gone,
}

/// Outcome of [`ControlService::board_remove_rows`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoardRemoveOutcome {
    /// Each requested key paired with whether a row was deleted.
    Applied(Vec<(String, bool)>),
    /// The conversation's workflow changed before the transaction committed.
    WorkflowChanged,
    /// The conversation no longer exists.
    Gone,
}

/// Outcome of [`ControlService::board_clear`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoardClearOutcome {
    /// Count of rows deleted.
    Cleared(u64),
    /// The conversation's workflow changed before the transaction committed.
    WorkflowChanged,
    /// The conversation no longer exists.
    Gone,
}

enum WorkflowGuard {
    Matches,
    Changed,
    Gone,
}

fn check_workflow(
    transaction: &Transaction<'_>,
    conversation: &ConversationId,
    expected: &WorkflowChoice,
) -> Result<WorkflowGuard, StorageError> {
    let row: Option<(String, Option<String>, bool)> = transaction
        .prepare_cached(
            "SELECT workflow_kind, workflow_id, workflow_worktree
             FROM conversations WHERE id = ?1",
        )?
        .query_row(params![conversation.as_str()], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()?;
    let Some((kind, id, worktree)) = row else {
        return Ok(WorkflowGuard::Gone);
    };
    let current = workflow_choice("conversations", "workflow_kind", &kind, id, worktree)?;
    if current != *expected {
        return Ok(WorkflowGuard::Changed);
    }
    Ok(WorkflowGuard::Matches)
}

impl ControlService {
    /// Returns the stored board snapshot and rows for `conversation` (in
    /// insertion order), or `None` when no board rows have ever been written.
    pub async fn board(&self, conversation: ConversationId) -> Result<Option<StoredBoard>, StorageError> {
        self.call(move |connection, _| {
            let schema_raw: Option<String> = connection
                .prepare_cached("SELECT schema_json FROM conversation_boards WHERE conversation_id = ?1")?
                .query_row(params![conversation.as_str()], |row| row.get(0))
                .optional()?;
            let Some(schema_raw) = schema_raw else {
                return Ok(None);
            };
            let schema: BoardSchema = json(BOARDS_TABLE, "schema_json", &schema_raw)?;
            let mut statement = connection.prepare_cached(
                "SELECT row_key, cells_json, updated_at
                 FROM conversation_board_rows
                 WHERE conversation_id = ?1
                 ORDER BY position ASC",
            )?;
            let mut rows_cursor = statement.query(params![conversation.as_str()])?;
            let mut rows = Vec::new();
            while let Some(row) = rows_cursor.next()? {
                let key: String = row.get("row_key")?;
                let cells_raw: String = row.get("cells_json")?;
                let cells: BTreeMap<String, BoardCellValue> = json(ROWS_TABLE, "cells_json", &cells_raw)?;
                let updated_at = instant(row, ROWS_TABLE, "updated_at")?;
                rows.push(BoardRow {
                    key,
                    cells,
                    updated_at,
                });
            }
            Ok(Some(StoredBoard { schema, rows }))
        })
        .await
    }

    /// Atomically creates or patches row `row_key` of `conversation`'s board,
    /// verifying that `conversation` still runs `expected_workflow`,
    /// snapshotting `schema`, and applying any `auto` timestamp rules.
    pub async fn board_set_row(
        &self,
        conversation: ConversationId,
        expected_workflow: WorkflowChoice,
        row_key: String,
        patches: Vec<(String, BoardCellPatch)>,
        schema: BoardSchema,
        updated_by: Option<NodeId>,
    ) -> Result<BoardSetOutcome, StorageError> {
        self.call(move |connection, now| {
            let transaction = connection.transaction()?;
            match check_workflow(&transaction, &conversation, &expected_workflow)? {
                WorkflowGuard::Matches => {}
                WorkflowGuard::Changed => return Ok(BoardSetOutcome::WorkflowChanged),
                WorkflowGuard::Gone => return Ok(BoardSetOutcome::Gone),
            }
            let schema_json = to_json(&schema);
            transaction
                .prepare_cached(
                    "INSERT INTO conversation_boards (conversation_id, schema_json, updated_at)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT (conversation_id) DO UPDATE SET
                       schema_json = excluded.schema_json,
                       updated_at = excluded.updated_at",
                )?
                .execute(params![conversation.as_str(), schema_json, now.as_millisecond()])?;

            let existing: Option<String> = transaction
                .prepare_cached(
                    "SELECT cells_json FROM conversation_board_rows
                     WHERE conversation_id = ?1 AND row_key = ?2",
                )?
                .query_row(params![conversation.as_str(), row_key], |row| row.get(0))
                .optional()?;

            let is_new = existing.is_none();
            let mut cells: BTreeMap<String, BoardCellValue> = match existing {
                Some(raw) => json(ROWS_TABLE, "cells_json", &raw)?,
                None => BTreeMap::new(),
            };

            let mut touched = HashSet::with_capacity(patches.len());
            for (column_id, patch) in patches {
                touched.insert(column_id.clone());
                match patch {
                    BoardCellPatch::Set(value) => {
                        cells.insert(column_id, value);
                    }
                    BoardCellPatch::Clear => {
                        cells.remove(&column_id);
                    }
                    BoardCellPatch::StopElapsed => match cells.get_mut(&column_id) {
                        Some(BoardCellValue::Elapsed { since, until }) => {
                            if until.is_none() {
                                let stop_at = if now < *since { *since } else { now };
                                *until = Some(stop_at);
                            }
                        }
                        _ => {
                            return Ok(BoardSetOutcome::NoTimer { column: column_id });
                        }
                    },
                }
            }

            // Apply automatic timestamp columns that the caller did not set explicitly.
            for column in &schema.columns {
                if touched.contains(&column.id) {
                    continue;
                }
                match (column.kind, column.auto) {
                    (BoardColumnType::Datetime, Some(BoardAutoStamp::Created)) if is_new => {
                        cells.insert(column.id.clone(), BoardCellValue::Datetime { at: now });
                    }
                    (BoardColumnType::Datetime, Some(BoardAutoStamp::Updated)) => {
                        cells.insert(column.id.clone(), BoardCellValue::Datetime { at: now });
                    }
                    (BoardColumnType::Elapsed, Some(BoardAutoStamp::Created)) if is_new => {
                        cells.insert(
                            column.id.clone(),
                            BoardCellValue::Elapsed {
                                since: now,
                                until: None,
                            },
                        );
                    }
                    _ => {}
                }
            }

            let cells_json = to_json(&cells);
            let updated_by_str = updated_by.as_ref().map(NodeId::as_str);
            if is_new {
                let next_pos: i64 = transaction
                    .prepare_cached(
                        "SELECT COALESCE(MAX(position), 0) + 1
                         FROM conversation_board_rows
                         WHERE conversation_id = ?1",
                    )?
                    .query_row(params![conversation.as_str()], |row| row.get(0))?;
                transaction
                    .prepare_cached(
                        "INSERT INTO conversation_board_rows
                           (conversation_id, row_key, position, cells_json, updated_at, updated_by_node)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    )?
                    .execute(params![
                        conversation.as_str(),
                        row_key,
                        next_pos,
                        cells_json,
                        now.as_millisecond(),
                        updated_by_str,
                    ])?;
            } else {
                transaction
                    .prepare_cached(
                        "UPDATE conversation_board_rows
                         SET cells_json = ?3, updated_at = ?4, updated_by_node = ?5
                         WHERE conversation_id = ?1 AND row_key = ?2",
                    )?
                    .execute(params![
                        conversation.as_str(),
                        row_key,
                        cells_json,
                        now.as_millisecond(),
                        updated_by_str,
                    ])?;
            }
            transaction.commit()?;

            let row = BoardRow {
                key: row_key,
                cells,
                updated_at: now,
            };
            Ok(if is_new {
                BoardSetOutcome::Created(row)
            } else {
                BoardSetOutcome::Updated(row)
            })
        })
        .await
    }

    /// Atomically deletes `row_keys` from `conversation`'s board while
    /// verifying that `conversation` still runs `expected_workflow`.
    pub async fn board_remove_rows(
        &self,
        conversation: ConversationId,
        expected_workflow: WorkflowChoice,
        row_keys: Vec<String>,
    ) -> Result<BoardRemoveOutcome, StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            match check_workflow(&transaction, &conversation, &expected_workflow)? {
                WorkflowGuard::Matches => {}
                WorkflowGuard::Changed => return Ok(BoardRemoveOutcome::WorkflowChanged),
                WorkflowGuard::Gone => return Ok(BoardRemoveOutcome::Gone),
            }
            let mut results = Vec::with_capacity(row_keys.len());
            for key in row_keys {
                let changed = transaction
                    .prepare_cached(
                        "DELETE FROM conversation_board_rows
                         WHERE conversation_id = ?1 AND row_key = ?2",
                    )?
                    .execute(params![conversation.as_str(), key])?;
                results.push((key, changed > 0));
            }
            transaction.commit()?;
            Ok(BoardRemoveOutcome::Applied(results))
        })
        .await
    }

    /// Atomically removes all rows from `conversation`'s board while verifying
    /// that `conversation` still runs `expected_workflow`.
    pub async fn board_clear(
        &self,
        conversation: ConversationId,
        expected_workflow: WorkflowChoice,
    ) -> Result<BoardClearOutcome, StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            match check_workflow(&transaction, &conversation, &expected_workflow)? {
                WorkflowGuard::Matches => {}
                WorkflowGuard::Changed => return Ok(BoardClearOutcome::WorkflowChanged),
                WorkflowGuard::Gone => return Ok(BoardClearOutcome::Gone),
            }
            let changed = transaction
                .prepare_cached("DELETE FROM conversation_board_rows WHERE conversation_id = ?1")?
                .execute(params![conversation.as_str()])?;
            transaction.commit()?;
            Ok(BoardClearOutcome::Cleared(changed as u64))
        })
        .await
    }
}
