//! Fork creation attempts in the control store.
//!
//! Each attempt reserves its destination's id with its owner, source, where
//! its history ends and creation metadata. A control transaction publishes
//! the destination into the conversation index once its root is committed in
//! its own database.
//!
//! Publication is the public conversation row; a reservation without one stays
//! hidden.

use std::collections::BTreeMap;

use jush_shared_types::{BlockId, ModelSelection, Timestamp, TurnId};
use jush_web_api_protocol::conversations::ConversationTarget;
use jush_web_api_protocol::ids::{BrowserProfileName, ConversationId};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use super::StorageError;
use super::columns::{decode, json, to_json};
use super::store::CoreStore;
use super::selection::{execution_target, select};
use super::conversation_index::{
    ConversationRecord, ExecutionTarget, NewConversation, TargetSwitch, conversation_by_id, insert_conversation,
};

/// One creation attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForkOperation {
    /// The destination's id, which the attempt reserves.
    pub id: ConversationId,
    pub source: ConversationId,
    pub end: ForkPoint,
    pub metadata: ForkMetadata,
}

/// Where a Fork's history ends, as its request names it: an attempt is its
/// source and this, whatever the source's history became since.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForkPoint {
    /// Through a completed text of the source's main agent.
    Through(BlockId),
    /// Before a turn of the source's main agent, by the id of the message
    /// that started it: the history ends where the turn before it ended.
    Before(TurnId),
}

/// What the destination is published with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ForkMetadata {
    #[garde(dive)]
    pub target: ConversationTarget,
    /// Where the source worked, for a destination that works elsewhere: its
    /// agent reads of the switch before its first request. Absent for one that
    /// works where the source does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub switched_from: Option<ExecutionTarget>,
    /// The model selection the source's record held, which the destination
    /// inherits; none when the source had none.
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub model: Option<ModelSelection>,
    /// The browser profile the source names, which the destination keeps
    /// as it keeps the model; absent for a profile of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub browser_profile: Option<BrowserProfileName>,
    /// The source's system prompt and the commands it names, which the
    /// destination keeps as it keeps the model; absent for Jush's and for
    /// every command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub system_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub commands: Option<Vec<String>>,
    /// The versions the source names of the program's plugins, which the
    /// destination keeps as it keeps the commands.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[garde(skip)]
    pub plugin_versions: BTreeMap<String, String>,
    /// The source's context limit, which the destination keeps as it keeps
    /// the model; absent for none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub context_limit: Option<u32>,
    #[garde(skip)]
    pub created_at: Timestamp,
    /// The source's execution-context revision at the Fork, which the
    /// destination starts at, so the context blocks it copies are older
    /// than any it is announced.
    #[garde(skip)]
    pub context_version: u64,
}

impl ForkOperation {
    /// Whether `other` is this same creation attempt: its source and end.
    pub fn same_attempt(&self, source: &ConversationId, end: &ForkPoint) -> bool {
        same_id(&self.source, source) && self.end == *end
    }
}

/// Conversation ids compare without case.
fn same_id(one: &ConversationId, other: &ConversationId) -> bool {
    one.as_str().eq_ignore_ascii_case(other.as_str())
}

const OPERATION_COLUMNS: &str = "id, source_id, block_id, before_turn, metadata";

impl CoreStore {
    /// The creation attempt that reserved `id`, in whichever case it is
    /// spelled.
    pub async fn fork_operation(
        &self,
        id: ConversationId,
    ) -> Result<Option<ForkOperation>, StorageError> {
        self.call(move |connection, _| operation_by_id(connection, &id))
            .await
    }

    /// Reserves `operation`'s destination: the attempt that already holds
    /// it when it is this one, none when another attempt or a conversation
    /// holds the id.
    pub async fn reserve_fork(
        &self,
        operation: ForkOperation,
    ) -> Result<Option<ForkOperation>, StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            if let Some(existing) = operation_by_id(&transaction, &operation.id)? {
                let same = existing.same_attempt(&operation.source, &operation.end);
                return Ok(same.then_some(existing));
            }
            if conversation_by_id(&transaction, &operation.id)?.is_some()
                || super::conversation_index::reserved(&transaction, &operation.id)?
            {
                return Ok(None);
            }
            let (block, turn) = match &operation.end {
                ForkPoint::Through(block) => (Some(block.as_str()), None),
                ForkPoint::Before(turn) => (None, Some(turn.as_str())),
            };
            transaction.execute(
                "INSERT INTO conversation_fork_operations (id, source_id, block_id, before_turn, metadata)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    operation.id.as_str(),
                    operation.source.as_str(),
                    block,
                    turn,
                    to_json(&operation.metadata)
                ],
            )?;
            transaction.commit()?;
            Ok(Some(operation))
        })
        .await
    }

    /// The attempts whose destination is not published.
    pub async fn pending_forks(&self) -> Result<Vec<ForkOperation>, StorageError> {
        self.call(|connection, _| {
            let mut statement = connection.prepare(
                "SELECT f.id, f.source_id, f.block_id, f.before_turn, f.metadata
                 FROM conversation_fork_operations f LEFT JOIN conversations c ON c.id = f.id
                 WHERE c.id IS NULL ORDER BY f.rowid",
            )?;
            let mut rows = statement.query([])?;
            let mut operations = Vec::new();
            while let Some(row) = rows.next()? {
                operations.push(operation_row(row)?);
            }
            Ok(operations)
        })
        .await
    }

    /// Publishes the destination `id` reserved: its conversation, with the
    /// target and model of the attempt.
    ///
    /// - A destination published already is answered as it is.
    /// - Its directory is selected as a move's is
    ///   (`crates/core-store/src/selection.rs`).
    /// - One whose device was removed since the Fork began keeps its directory
    ///   there, as its source does, and no longer runs.
    pub async fn publish_fork(&self, id: ConversationId) -> Result<ConversationRecord, StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            let operation =
                operation_by_id(&transaction, &id)?.ok_or_else(|| StorageError::Corrupt {
                    table: "conversation_fork_operations",
                    column: "id",
                    reason: format!("no Fork reserved {id}"),
                })?;
            let metadata = &operation.metadata;
            let target = select(&transaction, &metadata.target)?.unwrap_or_else(|_| metadata.target.clone());
            let inserted = insert_conversation(
                &transaction,
                &NewConversation {
                    id: &operation.id,
                    target: &target,
                    model: metadata.model.as_ref(),
                    browser_profile: metadata.browser_profile.as_ref(),
                    system_prompt: metadata.system_prompt.as_deref(),
                    commands: metadata.commands.as_deref(),
                    plugin_versions: &metadata.plugin_versions,
                    context_limit: metadata.context_limit,
                    context_version: metadata.context_version,
                    at: metadata.created_at,
                },
            )?;
            if inserted == 1
                && let Some(from) = &metadata.switched_from
            {
                let switch = TargetSwitch {
                    from: from.clone(),
                    to: execution_target(&transaction, &target)?,
                };
                transaction.execute(
                    "UPDATE conversations SET last_switch = ?2, last_switch_revision = context_version + 1,
                       context_version = context_version + 1
                     WHERE id = ?1",
                    params![operation.id.as_str(), to_json(&switch)],
                )?;
            }
            let record = conversation_by_id(&transaction, &operation.id)?
                .ok_or_else(|| StorageError::Corrupt {
                    table: "conversations",
                    column: "id",
                    reason: format!("the Fork destination {id} was not published"),
                })?;
            transaction.commit()?;
            Ok(record)
        })
        .await
    }
}

fn operation_by_id(
    connection: &Connection,
    id: &ConversationId,
) -> Result<Option<ForkOperation>, StorageError> {
    connection
        .query_row(
            &format!("SELECT {OPERATION_COLUMNS} FROM conversation_fork_operations WHERE id = ?1"),
            [id.as_str()],
            |row| Ok(operation_row(row)),
        )
        .optional()?
        .transpose()
}

/// A `conversation_fork_operations` row, read from its columns in
/// `OPERATION_COLUMNS`.
fn operation_row(row: &Row<'_>) -> Result<ForkOperation, StorageError> {
    const TABLE: &str = "conversation_fork_operations";
    let metadata: String = row.get("metadata")?;
    Ok(ForkOperation {
        id: decode(
            TABLE,
            "id",
            ConversationId::try_from(row.get::<_, String>("id")?),
        )?,
        source: decode(
            TABLE,
            "source_id",
            ConversationId::try_from(row.get::<_, String>("source_id")?),
        )?,
        end: match (row.get::<_, Option<String>>("block_id")?, row.get::<_, Option<String>>("before_turn")?) {
            (Some(block), None) => ForkPoint::Through(decode(TABLE, "block_id", BlockId::try_from(block))?),
            (None, Some(turn)) => ForkPoint::Before(decode(TABLE, "before_turn", TurnId::try_from(turn))?),
            _ => {
                return Err(StorageError::Corrupt {
                    table: TABLE,
                    column: "block_id",
                    reason: "the row names both ends or neither".to_owned(),
                });
            }
        },
        metadata: json(TABLE, "metadata", &metadata)?,
    })
}
