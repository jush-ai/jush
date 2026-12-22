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

use jush_shared_types::{BlockId, ModelSelection, Timestamp, TurnId, WorkflowChoice};
use jush_web_api_protocol::conversations::ConversationTarget;
use jush_web_api_protocol::ids::{BrowserProfileName, ConversationId};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use super::StorageError;
use super::columns::{decode, json, to_json};
use super::store::CoreStore;
use super::selection::{Selected, Selection, select};
use super::pins::{PinCopy, copy_pins};
use super::projects::ProjectRecord;
use super::conversation_index::{
    AttachedDeviceRecord, ConversationRecord, NewConversation, conversation_by_id,
    insert_attached_device, insert_conversation,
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
    /// The source's title with " (Fork)"; null when the source's is the
    /// placeholder, which holds no words, so the destination's is too.
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(length(min = 1))]
    pub title: Option<String>,
    #[garde(dive)]
    pub target: ConversationTarget,
    /// The model selection the source's record held, which the destination
    /// inherits; none when the source had none.
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub model: Option<ModelSelection>,
    /// The source's Workflow menu choice, which the destination keeps as it
    /// keeps the model (`crates/core/src/conversation/workflows.rs`).
    #[garde(dive)]
    pub workflow: WorkflowChoice,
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
    /// Whether the source's agents read their instruction files, which the
    /// destination keeps as it keeps the commands; absent for reading them,
    /// as a Fork recorded before the setting does.
    #[serde(default = "reads", skip_serializing_if = "is_read")]
    #[garde(skip)]
    pub project_instructions: bool,
    /// The source's context limit, which the destination keeps as it keeps
    /// the model; absent for none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub context_limit: Option<u32>,
    #[garde(skip)]
    pub created_at: Timestamp,
    #[garde(dive)]
    pub attached_devices: Vec<AttachedDeviceRecord>,
    /// The source's execution-context revision at the Fork, which the
    /// destination starts at, so the context blocks it copies are older
    /// than any it is announced.
    #[garde(skip)]
    pub context_version: u64,
    /// The source's pinned documents, unpinned ones included, whose ids its
    /// copied transcript names.
    #[serde(default)]
    #[garde(skip)]
    pub pins: Vec<PinCopy>,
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

/// A Fork's `project_instructions` when its metadata names none.
fn reads() -> bool {
    true
}

/// Whether a Fork's `project_instructions` is the value its metadata leaves
/// out.
fn is_read(read: &bool) -> bool {
    *read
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

    /// Publishes the destination `id` reserved: its conversation first in the
    /// sidebar, with the title, target, model, workflow and attached devices
    /// of the attempt, the title the user's.
    ///
    /// - A destination published already is answered as it is.
    /// - An attached device whose device is gone since is left out, as its
    ///   revocation left the source.
    /// - Its directory is selected as a move's is
    ///   (`crates/core-store/src/selection.rs`), and the project that
    ///   makes, if any, is answered with it.
    /// - A directory that selects nothing any more, its device revoked or its
    ///   project deleted since the Fork began, starts it on the Cloud in its own
    ///   directory.
    pub async fn publish_fork(
        &self,
        id: ConversationId,
    ) -> Result<(ConversationRecord, Option<ProjectRecord>), StorageError> {
        self.call(move |connection, now| {
            let transaction = connection.transaction()?;
            let operation =
                operation_by_id(&transaction, &id)?.ok_or_else(|| StorageError::Corrupt {
                    table: "conversation_fork_operations",
                    column: "id",
                    reason: format!("no Fork reserved {id}"),
                })?;
            let metadata = &operation.metadata;
            let published = conversation_by_id(&transaction, &operation.id)?.is_some();
            // The destination is in the workspace of the project it starts in,
            // or else its source's, or the owner's first when the source is gone.
            let project = match &metadata.target {
                ConversationTarget::Project { project_id } => super::projects::project_in(&transaction, project_id)?,
                _ => None,
            };
            let workspace = match (project, super::conversation_index::conversation_workspace(&transaction, &operation.source)?) {
                (Some(project), _) => project.workspace,
                (None, Some(workspace)) => workspace,
                (None, None) => super::workspaces::first(&transaction)?,
            };
            let Selected { selection, made } = if published {
                Selected { selection: Selection::Cloud { path: None }, made: None }
            } else {
                select(&transaction, &workspace, &operation.id, &metadata.target, now)?
                    .unwrap_or(Selected { selection: Selection::Cloud { path: None }, made: None })
            };
            let inserted = insert_conversation(
                &transaction,
                &NewConversation {
                    id: &operation.id,
                    workspace: &workspace,
                    title: metadata.title.as_deref(),
                    pinned: false,
                    target: &selection,
                    model: metadata.model.as_ref(),
                    workflow: &metadata.workflow,
                    browser_profile: metadata.browser_profile.as_ref(),
                    system_prompt: metadata.system_prompt.as_deref(),
                    commands: metadata.commands.as_deref(),
                    plugin_versions: &metadata.plugin_versions,
                    project_instructions: metadata.project_instructions,
                    context_limit: metadata.context_limit,
                    context_version: metadata.context_version,
                    at: metadata.created_at,
                },
            )?;
            if inserted == 1 {
                for attached in &metadata.attached_devices {
                    insert_attached_device(&transaction, &operation.id, attached, metadata.created_at)?;
                }
                copy_pins(&transaction, &operation.id, &metadata.pins)?;
            }
            let record = conversation_by_id(&transaction, &operation.id)?
                .ok_or_else(|| StorageError::Corrupt {
                    table: "conversations",
                    column: "id",
                    reason: format!("the Fork destination {id} was not published"),
                })?;
            transaction.commit()?;
            Ok((record, made))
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
