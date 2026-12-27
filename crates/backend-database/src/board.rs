//! Workflow-defined task boards stored in the control database
//! (`crates/backend-user-shard/src/conversation/board.rs`).
//!
//! Each `board_set_row` runs inside one SQLite transaction that merges only the
//! specified column patches onto the existing row's `cells_json` and records
//! the active schema snapshot in `conversation_boards`, so concurrent subagents
//! updating different rows or different columns of the same row never overwrite
//! one another. The board's record also holds how the user sorted it, which
//! outlives its rows. Deleting a conversation cascades to both tables; forking
//! a conversation leaves the destination board empty.

use std::collections::{BTreeMap, HashSet};

use jush_shared_types::{
    BoardAutoStamp, BoardCellValue, BoardColumnType, BoardRow, BoardSchema, BoardSort, NodeId,
    Timestamp, WorkflowChoice,
};
use jush_web_api_protocol::ids::{ConversationId, ProjectId};
use rusqlite::{Connection, OptionalExtension as _, Transaction, params};

use super::StorageError;
use super::columns::{instant, json, to_json, workflow_choice};
use super::control::ControlService;

const BOARDS_TABLE: &str = "conversation_boards";
const ROWS_TABLE: &str = "conversation_board_rows";
const PROJECT_BOARDS_TABLE: &str = "project_boards";
const PROJECT_ROWS_TABLE: &str = "project_board_rows";

/// What the control database holds for a conversation's task board.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredBoard {
    pub schema: BoardSchema,
    pub rows: Vec<BoardRow>,
    /// How the user sorted it; none for the order of `rows`.
    pub sort: Option<BoardSort>,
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
    let row: Option<(String, Option<String>, bool, Option<String>)> = transaction
        .prepare_cached(
            "SELECT c.workflow_kind, c.workflow_id, c.workflow_worktree,
                    (SELECT p.pool_workflow_id FROM projects p
                     WHERE p.id = c.target_project_id AND p.deleted_at IS NULL)
             FROM conversations c WHERE c.id = ?1",
        )?
        .query_row(params![conversation.as_str()], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .optional()?;
    let Some((kind, id, worktree, pool_wf)) = row else {
        return Ok(WorkflowGuard::Gone);
    };
    if pool_wf.is_some() {
        return Ok(WorkflowGuard::Changed);
    }
    let current = workflow_choice("conversations", "workflow_kind", &kind, id, worktree)?;
    if current != *expected {
        return Ok(WorkflowGuard::Changed);
    }
    Ok(WorkflowGuard::Matches)
}

fn check_project_pool_workflow(
    transaction: &Transaction<'_>,
    project: &ProjectId,
    expected_workflow_id: &str,
) -> Result<WorkflowGuard, StorageError> {
    let row: Option<(Option<String>, Option<i64>)> = transaction
        .prepare_cached("SELECT pool_workflow_id, deleted_at FROM projects WHERE id = ?1")?
        .query_row(params![project.as_str()], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    let Some((current, deleted_at)) = row else {
        return Ok(WorkflowGuard::Gone);
    };
    if deleted_at.is_some() {
        return Ok(WorkflowGuard::Gone);
    }
    if current.as_deref() != Some(expected_workflow_id) {
        return Ok(WorkflowGuard::Changed);
    }
    Ok(WorkflowGuard::Matches)
}

fn apply_cell_patches(
    cells: &mut BTreeMap<String, BoardCellValue>,
    patches: Vec<(String, BoardCellPatch)>,
    schema: &BoardSchema,
    is_new: bool,
    now: Timestamp,
) -> Result<(), String> {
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
                    return Err(column_id);
                }
            },
        }
    }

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
    Ok(())
}

/// Merges `project_boards` and `project_board_rows` from `from_project` into
/// `into_project` inside an existing project-merge transaction. Existing boards
/// and colliding `row_key`s in `into_project` take precedence.
pub(crate) fn merge_project_boards_in(
    connection: &Connection,
    from_project: &ProjectId,
    into_project: &ProjectId,
) -> Result<(), StorageError> {
    if from_project == into_project {
        return Ok(());
    }
    let boards: Vec<(String, String, i64, Option<String>)> = connection
        .prepare_cached(
            "SELECT workflow_id, schema_json, updated_at, sort_json
             FROM project_boards WHERE project_id = ?1",
        )?
        .query_map([from_project.as_str()], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<Result<_, _>>()?;

    for (workflow_id, schema_json, updated_at, sort_json) in boards {
        connection.execute(
            "INSERT OR IGNORE INTO project_boards (project_id, workflow_id, schema_json, updated_at, sort_json)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![into_project.as_str(), workflow_id, schema_json, updated_at, sort_json],
        )?;
        let mut next_pos: i64 = connection
            .prepare_cached(
                "SELECT COALESCE(MAX(position), 0) + 1
                 FROM project_board_rows
                 WHERE project_id = ?1 AND workflow_id = ?2",
            )?
            .query_row(params![into_project.as_str(), workflow_id], |row| row.get(0))?;

        let rows: Vec<(String, String, i64, Option<String>)> = connection
            .prepare_cached(
                "SELECT row_key, cells_json, updated_at, updated_by_node
                 FROM project_board_rows
                 WHERE project_id = ?1 AND workflow_id = ?2
                 ORDER BY position ASC",
            )?
            .query_map(params![from_project.as_str(), workflow_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?
            .collect::<Result<_, _>>()?;

        for (row_key, cells_json, row_updated_at, updated_by_node) in rows {
            let inserted = connection.execute(
                "INSERT OR IGNORE INTO project_board_rows
                   (project_id, workflow_id, row_key, position, cells_json, updated_at, updated_by_node)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    into_project.as_str(),
                    workflow_id,
                    row_key,
                    next_pos,
                    cells_json,
                    row_updated_at,
                    updated_by_node,
                ],
            )?;
            if inserted > 0 {
                next_pos += 1;
            }
        }
    }
    Ok(())
}

/// If `project_boards(project_id, workflow_id)` does not exist yet when
/// entering pool mode for `workflow_id`, carries over any existing
/// per-conversation board rows for `workflow_id` from non-archived
/// conversations in `project_id`.
pub(crate) fn carry_over_conversation_boards_in(
    connection: &Connection,
    project_id: &ProjectId,
    workflow_id: &str,
) -> Result<(), StorageError> {
    let exists: bool = connection
        .prepare_cached(
            "SELECT 1 FROM project_boards WHERE project_id = ?1 AND workflow_id = ?2",
        )?
        .query_row(params![project_id.as_str(), workflow_id], |_| Ok(true))
        .optional()?
        .unwrap_or(false);
    if exists {
        return Ok(());
    }

    let source_boards: Vec<(String, String, i64, Option<String>)> = connection
        .prepare_cached(
            "SELECT cb.conversation_id, cb.schema_json, cb.updated_at, cb.sort_json
             FROM conversation_boards cb
             JOIN conversations c ON c.id = cb.conversation_id
             WHERE c.target_project_id = ?1
               AND c.archived_at IS NULL
               AND cb.workflow_id = ?2
               AND EXISTS (
                 SELECT 1 FROM conversation_board_rows r
                 WHERE r.conversation_id = cb.conversation_id AND r.workflow_id = cb.workflow_id
               )
             ORDER BY cb.updated_at DESC",
        )?
        .query_map(params![project_id.as_str(), workflow_id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<Result<_, _>>()?;

    let Some((_, newest_schema, newest_updated_at, newest_sort)) = source_boards.first() else {
        return Ok(());
    };
    connection.execute(
        "INSERT INTO project_boards (project_id, workflow_id, schema_json, updated_at, sort_json)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![project_id.as_str(), workflow_id, newest_schema, newest_updated_at, newest_sort],
    )?;

    let mut next_pos: i64 = 1;
    let mut used_keys: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (conv_id, _, _, _) in &source_boards {
        let rows: Vec<(String, String, i64, Option<String>)> = connection
            .prepare_cached(
                "SELECT row_key, cells_json, updated_at, updated_by_node
                 FROM conversation_board_rows
                 WHERE conversation_id = ?1 AND workflow_id = ?2
                 ORDER BY position ASC",
            )?
            .query_map(params![conv_id, workflow_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?
            .collect::<Result<_, _>>()?;
        let short_conv: String = conv_id.chars().take(8).collect();
        for (row_key, cells_json, updated_at, updated_by_node) in rows {
            // Preserve colliding row keys (such as two conversations each
            // carrying a `0` self row) by suffixing with the conversation prefix.
            let mut key = row_key.clone();
            if !used_keys.insert(key.clone()) {
                key = format!("{row_key}-{short_conv}");
                let mut suffix = 2u32;
                while !used_keys.insert(key.clone()) {
                    key = format!("{row_key}-{short_conv}-{suffix}");
                    suffix += 1;
                }
            }
            connection.execute(
                "INSERT INTO project_board_rows
                   (project_id, workflow_id, row_key, position, cells_json, updated_at, updated_by_node)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    project_id.as_str(),
                    workflow_id,
                    key,
                    next_pos,
                    cells_json,
                    updated_at,
                    updated_by_node,
                ],
            )?;
            next_pos += 1;
        }
    }
    Ok(())
}

impl ControlService {
    /// Adopts a pre-migration unlabelled board (`workflow_id = ''`) into
    /// `workflow_id` when `(conversation, workflow_id)` has no board yet, so
    /// rows from a conversation that was on Default at upgrade time return on
    /// first use of a board-enabled workflow.
    pub async fn adopt_legacy_conversation_board(
        &self,
        conversation: ConversationId,
        workflow_id: String,
    ) -> Result<bool, StorageError> {
        if workflow_id.is_empty() {
            return Ok(false);
        }
        self.call(move |connection, _| {
            let tx = connection.transaction()?;
            let has_target: bool = tx
                .query_row(
                    "SELECT 1 FROM conversation_boards WHERE conversation_id = ?1 AND workflow_id = ?2 LIMIT 1",
                    params![conversation.as_str(), workflow_id],
                    |_| Ok(true),
                )
                .optional()?
                .unwrap_or(false);
            if has_target {
                return Ok(false);
            }
            let legacy: Option<(String, i64)> = tx
                .query_row(
                    "SELECT schema_json, updated_at FROM conversation_boards WHERE conversation_id = ?1 AND workflow_id = ''",
                    [conversation.as_str()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let Some((schema_json, updated_at)) = legacy else {
                return Ok(false);
            };
            tx.execute(
                "INSERT INTO conversation_boards (conversation_id, workflow_id, schema_json, updated_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![conversation.as_str(), workflow_id, schema_json, updated_at],
            )?;
            tx.execute(
                "INSERT INTO conversation_board_rows
                   (conversation_id, workflow_id, row_key, position, cells_json, updated_at, updated_by_node)
                 SELECT conversation_id, ?2, row_key, position, cells_json, updated_at, updated_by_node
                 FROM conversation_board_rows
                 WHERE conversation_id = ?1 AND workflow_id = ''",
                params![conversation.as_str(), workflow_id],
            )?;
            tx.execute(
                "DELETE FROM conversation_boards WHERE conversation_id = ?1 AND workflow_id = ''",
                [conversation.as_str()],
            )?;
            tx.commit()?;
            Ok(true)
        })
        .await
    }
    /// Returns the stored board snapshot and rows for `(conversation, workflow_id)`
    /// (in insertion order), or `None` when no board rows have ever been written.
    pub async fn board(
        &self,
        conversation: ConversationId,
        workflow_id: String,
    ) -> Result<Option<StoredBoard>, StorageError> {
        self.call(move |connection, _| {
            let stored: Option<(String, Option<String>)> = connection
                .prepare_cached(
                    "SELECT schema_json, sort_json FROM conversation_boards
                     WHERE conversation_id = ?1 AND workflow_id = ?2",
                )?
                .query_row(params![conversation.as_str(), workflow_id], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .optional()?;
            let Some((schema_raw, sort_raw)) = stored else {
                return Ok(None);
            };
            let schema: BoardSchema = json(BOARDS_TABLE, "schema_json", &schema_raw)?;
            let sort: Option<BoardSort> = sort_raw
                .map(|raw| json(BOARDS_TABLE, "sort_json", &raw))
                .transpose()?;
            let mut statement = connection.prepare_cached(
                "SELECT row_key, cells_json, updated_at
                 FROM conversation_board_rows
                 WHERE conversation_id = ?1 AND workflow_id = ?2
                 ORDER BY position ASC",
            )?;
            let mut rows_cursor = statement.query(params![conversation.as_str(), workflow_id])?;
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
            Ok(Some(StoredBoard { schema, rows, sort }))
        })
        .await
    }

    /// Stores how the user sorted `(conversation, workflow_id)`'s board. A
    /// board no row was ever written to has no record and keeps no sort.
    pub async fn sort_board(
        &self,
        conversation: ConversationId,
        workflow_id: String,
        sort: Option<BoardSort>,
    ) -> Result<(), StorageError> {
        self.call(move |connection, _| {
            connection
                .prepare_cached(
                    "UPDATE conversation_boards SET sort_json = ?3
                     WHERE conversation_id = ?1 AND workflow_id = ?2",
                )?
                .execute(params![conversation.as_str(), workflow_id, sort.as_ref().map(to_json)])?;
            Ok(())
        })
        .await
    }

    /// Atomically creates or patches row `row_key` of `(conversation, workflow_id)`'s
    /// board, verifying that `conversation` still runs `expected_workflow`,
    /// snapshotting `schema`, and applying any `auto` timestamp rules.
    pub async fn board_set_row(
        &self,
        conversation: ConversationId,
        expected_workflow: WorkflowChoice,
        workflow_id: String,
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
                    "INSERT INTO conversation_boards (conversation_id, workflow_id, schema_json, updated_at)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT (conversation_id, workflow_id) DO UPDATE SET
                       schema_json = excluded.schema_json,
                       updated_at = excluded.updated_at",
                )?
                .execute(params![conversation.as_str(), workflow_id, schema_json, now.as_millisecond()])?;

            let existing: Option<String> = transaction
                .prepare_cached(
                    "SELECT cells_json FROM conversation_board_rows
                     WHERE conversation_id = ?1 AND workflow_id = ?2 AND row_key = ?3",
                )?
                .query_row(params![conversation.as_str(), workflow_id, row_key], |row| row.get(0))
                .optional()?;

            let is_new = existing.is_none();
            let mut cells: BTreeMap<String, BoardCellValue> = match existing {
                Some(raw) => json(ROWS_TABLE, "cells_json", &raw)?,
                None => BTreeMap::new(),
            };

            if let Err(column) = apply_cell_patches(&mut cells, patches, &schema, is_new, now) {
                return Ok(BoardSetOutcome::NoTimer { column });
            }

            let cells_json = to_json(&cells);
            let updated_by_str = updated_by.as_ref().map(NodeId::as_str);
            if is_new {
                let next_pos: i64 = transaction
                    .prepare_cached(
                        "SELECT COALESCE(MAX(position), 0) + 1
                         FROM conversation_board_rows
                         WHERE conversation_id = ?1 AND workflow_id = ?2",
                    )?
                    .query_row(params![conversation.as_str(), workflow_id], |row| row.get(0))?;
                transaction
                    .prepare_cached(
                        "INSERT INTO conversation_board_rows
                           (conversation_id, workflow_id, row_key, position, cells_json, updated_at, updated_by_node)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    )?
                    .execute(params![
                        conversation.as_str(),
                        workflow_id,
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
                         SET cells_json = ?4, updated_at = ?5, updated_by_node = ?6
                         WHERE conversation_id = ?1 AND workflow_id = ?2 AND row_key = ?3",
                    )?
                    .execute(params![
                        conversation.as_str(),
                        workflow_id,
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

    /// Atomically deletes `row_keys` from `(conversation, workflow_id)`'s board
    /// while verifying that `conversation` still runs `expected_workflow`.
    pub async fn board_remove_rows(
        &self,
        conversation: ConversationId,
        expected_workflow: WorkflowChoice,
        workflow_id: String,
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
                         WHERE conversation_id = ?1 AND workflow_id = ?2 AND row_key = ?3",
                    )?
                    .execute(params![conversation.as_str(), workflow_id, key])?;
                results.push((key, changed > 0));
            }
            transaction.commit()?;
            Ok(BoardRemoveOutcome::Applied(results))
        })
        .await
    }

    /// Atomically removes all rows from `(conversation, workflow_id)`'s board
    /// while verifying that `conversation` still runs `expected_workflow`.
    pub async fn board_clear(
        &self,
        conversation: ConversationId,
        expected_workflow: WorkflowChoice,
        workflow_id: String,
    ) -> Result<BoardClearOutcome, StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            match check_workflow(&transaction, &conversation, &expected_workflow)? {
                WorkflowGuard::Matches => {}
                WorkflowGuard::Changed => return Ok(BoardClearOutcome::WorkflowChanged),
                WorkflowGuard::Gone => return Ok(BoardClearOutcome::Gone),
            }
            let changed = transaction
                .prepare_cached(
                    "DELETE FROM conversation_board_rows
                     WHERE conversation_id = ?1 AND workflow_id = ?2",
                )?
                .execute(params![conversation.as_str(), workflow_id])?;
            transaction.commit()?;
            Ok(BoardClearOutcome::Cleared(changed as u64))
        })
        .await
    }

    /// Returns the shared project task board for `(project, workflow_id)`.
    pub async fn project_board(
        &self,
        project: ProjectId,
        workflow_id: String,
    ) -> Result<Option<StoredBoard>, StorageError> {
        self.call(move |connection, _| {
            let stored: Option<(String, Option<String>)> = connection
                .prepare_cached(
                    "SELECT schema_json, sort_json FROM project_boards
                     WHERE project_id = ?1 AND workflow_id = ?2",
                )?
                .query_row(params![project.as_str(), workflow_id], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .optional()?;
            let Some((schema_raw, sort_raw)) = stored else {
                return Ok(None);
            };
            let schema: BoardSchema = json(PROJECT_BOARDS_TABLE, "schema_json", &schema_raw)?;
            let sort: Option<BoardSort> = sort_raw
                .map(|raw| json(PROJECT_BOARDS_TABLE, "sort_json", &raw))
                .transpose()?;
            let mut statement = connection.prepare_cached(
                "SELECT row_key, cells_json, updated_at
                 FROM project_board_rows
                 WHERE project_id = ?1 AND workflow_id = ?2
                 ORDER BY position ASC",
            )?;
            let mut rows_cursor = statement.query(params![project.as_str(), workflow_id])?;
            let mut rows = Vec::new();
            while let Some(row) = rows_cursor.next()? {
                let key: String = row.get("row_key")?;
                let cells_raw: String = row.get("cells_json")?;
                let cells: BTreeMap<String, BoardCellValue> =
                    json(PROJECT_ROWS_TABLE, "cells_json", &cells_raw)?;
                let updated_at = instant(row, PROJECT_ROWS_TABLE, "updated_at")?;
                rows.push(BoardRow {
                    key,
                    cells,
                    updated_at,
                });
            }
            Ok(Some(StoredBoard { schema, rows, sort }))
        })
        .await
    }

    /// Stores how the user sorted `(project, workflow_id)`'s shared board, as
    /// `sort_board` does a conversation's.
    pub async fn sort_project_board(
        &self,
        project: ProjectId,
        workflow_id: String,
        sort: Option<BoardSort>,
    ) -> Result<(), StorageError> {
        self.call(move |connection, _| {
            connection
                .prepare_cached(
                    "UPDATE project_boards SET sort_json = ?3
                     WHERE project_id = ?1 AND workflow_id = ?2",
                )?
                .execute(params![project.as_str(), workflow_id, sort.as_ref().map(to_json)])?;
            Ok(())
        })
        .await
    }

    /// Atomically creates or patches row `row_key` on `(project, workflow_id)`'s
    /// shared project board while verifying `projects.pool_workflow_id = workflow_id`.
    pub async fn project_board_set_row(
        &self,
        project: ProjectId,
        workflow_id: String,
        row_key: String,
        patches: Vec<(String, BoardCellPatch)>,
        schema: BoardSchema,
        updated_by: Option<NodeId>,
    ) -> Result<BoardSetOutcome, StorageError> {
        self.call(move |connection, now| {
            let transaction = connection.transaction()?;
            match check_project_pool_workflow(&transaction, &project, &workflow_id)? {
                WorkflowGuard::Matches => {}
                WorkflowGuard::Changed => return Ok(BoardSetOutcome::WorkflowChanged),
                WorkflowGuard::Gone => return Ok(BoardSetOutcome::Gone),
            }
            let schema_json = to_json(&schema);
            transaction
                .prepare_cached(
                    "INSERT INTO project_boards (project_id, workflow_id, schema_json, updated_at)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT (project_id, workflow_id) DO UPDATE SET
                       schema_json = excluded.schema_json,
                       updated_at = excluded.updated_at",
                )?
                .execute(params![project.as_str(), workflow_id, schema_json, now.as_millisecond()])?;

            let existing: Option<String> = transaction
                .prepare_cached(
                    "SELECT cells_json FROM project_board_rows
                     WHERE project_id = ?1 AND workflow_id = ?2 AND row_key = ?3",
                )?
                .query_row(params![project.as_str(), workflow_id, row_key], |row| row.get(0))
                .optional()?;

            let is_new = existing.is_none();
            let mut cells: BTreeMap<String, BoardCellValue> = match existing {
                Some(raw) => json(PROJECT_ROWS_TABLE, "cells_json", &raw)?,
                None => BTreeMap::new(),
            };

            if let Err(column) = apply_cell_patches(&mut cells, patches, &schema, is_new, now) {
                return Ok(BoardSetOutcome::NoTimer { column });
            }

            let cells_json = to_json(&cells);
            let updated_by_str = updated_by.as_ref().map(NodeId::as_str);
            if is_new {
                let next_pos: i64 = transaction
                    .prepare_cached(
                        "SELECT COALESCE(MAX(position), 0) + 1
                         FROM project_board_rows
                         WHERE project_id = ?1 AND workflow_id = ?2",
                    )?
                    .query_row(params![project.as_str(), workflow_id], |row| row.get(0))?;
                transaction
                    .prepare_cached(
                        "INSERT INTO project_board_rows
                           (project_id, workflow_id, row_key, position, cells_json, updated_at, updated_by_node)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    )?
                    .execute(params![
                        project.as_str(),
                        workflow_id,
                        row_key,
                        next_pos,
                        cells_json,
                        now.as_millisecond(),
                        updated_by_str,
                    ])?;
            } else {
                transaction
                    .prepare_cached(
                        "UPDATE project_board_rows
                         SET cells_json = ?4, updated_at = ?5, updated_by_node = ?6
                         WHERE project_id = ?1 AND workflow_id = ?2 AND row_key = ?3",
                    )?
                    .execute(params![
                        project.as_str(),
                        workflow_id,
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

    /// Atomically deletes `row_keys` from `(project, workflow_id)`'s shared
    /// project board while verifying `projects.pool_workflow_id = workflow_id`.
    pub async fn project_board_remove_rows(
        &self,
        project: ProjectId,
        workflow_id: String,
        row_keys: Vec<String>,
    ) -> Result<BoardRemoveOutcome, StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            match check_project_pool_workflow(&transaction, &project, &workflow_id)? {
                WorkflowGuard::Matches => {}
                WorkflowGuard::Changed => return Ok(BoardRemoveOutcome::WorkflowChanged),
                WorkflowGuard::Gone => return Ok(BoardRemoveOutcome::Gone),
            }
            let mut results = Vec::with_capacity(row_keys.len());
            for key in row_keys {
                let changed = transaction
                    .prepare_cached(
                        "DELETE FROM project_board_rows
                         WHERE project_id = ?1 AND workflow_id = ?2 AND row_key = ?3",
                    )?
                    .execute(params![project.as_str(), workflow_id, key])?;
                results.push((key, changed > 0));
            }
            transaction.commit()?;
            Ok(BoardRemoveOutcome::Applied(results))
        })
        .await
    }

    /// Atomically removes all rows from `(project, workflow_id)`'s shared
    /// project board while verifying `projects.pool_workflow_id = workflow_id`.
    pub async fn project_board_clear(
        &self,
        project: ProjectId,
        workflow_id: String,
    ) -> Result<BoardClearOutcome, StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            match check_project_pool_workflow(&transaction, &project, &workflow_id)? {
                WorkflowGuard::Matches => {}
                WorkflowGuard::Changed => return Ok(BoardClearOutcome::WorkflowChanged),
                WorkflowGuard::Gone => return Ok(BoardClearOutcome::Gone),
            }
            let changed = transaction
                .prepare_cached(
                    "DELETE FROM project_board_rows
                     WHERE project_id = ?1 AND workflow_id = ?2",
                )?
                .execute(params![project.as_str(), workflow_id])?;
            transaction.commit()?;
            Ok(BoardClearOutcome::Cleared(changed as u64))
        })
        .await
    }
}
