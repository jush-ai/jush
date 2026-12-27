//! Workflow-defined task boards: the product's `jush board` command group and
//! the non-blocking metadata read that feeds `ConversationMetadata.board`.
//!
//! Both the lead agent and every subagent can create, patch, list, remove, and
//! clear rows while the conversation's active workflow enables a board. Every
//! `set` applies column-level patches inside a single SQLite transaction so
//! parallel subagents never overwrite one another, then marks
//! `Part::Metadata` of every open conversation that shows the board, so their
//! pages update live. How the user sorts the board on a page is stored with it,
//! and no command reads or writes it.

use std::collections::HashSet;
use std::rc::{Rc, Weak};

use jush_backend_database::board::{
    BoardCellPatch, BoardClearOutcome, BoardRemoveOutcome, BoardSetOutcome, StoredBoard,
};
use jush_backend_database::StorageError;
use jush_backend_database::conversation_index::ConversationRecord;
use jush_backend_device_access::device_commands::conversation_of;
use jush_backend_page_sync::Part;
use jush_device_interface::{Call, GroupBuilder, LeafBuilder, RpcError, RpcPort, TypedRpc};
use jush_shared_types::output::{Cell, Table};
use jush_shared_types::{
    BoardCellValue, BoardColumn, BoardColumnType, BoardRow, BoardSchema, BoardSort,
    ConversationBoard, MAX_SAFE_INTEGER, Timestamp, WorkflowChoice,
};
use jush_web_api_protocol::ids::{ConversationId, ProjectId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::agents::EffectiveWorkflow;
use super::organize::{failed, refused, verb};
use super::project_files::WorkflowBoardLookup;
use crate::shard::Shard;

/// Where a `jush board` command reads and writes rows.
enum BoardTarget {
    ProjectPool {
        project_id: ProjectId,
        workflow_id: String,
    },
    Conversation {
        owner: ConversationId,
        choice: WorkflowChoice,
        workflow_id: String,
    },
}

const SUMMARY: &str = "Read and update this conversation's workflow-defined task board. Available to both the main agent and every subagent while the active workflow enables a board. Row updates are atomic per column so parallel agents do not overwrite each other. Place `<board />` on its own line in a reply to embed the live board directly in chat.";

const SET_SUMMARY: &str = "Create a row or patch specific columns on an existing row; unspecified columns stay unchanged. Pass `col=value` pairs (`col=` clears a cell). `self` in `<row>` or a `subagent` column resolves to your agent number; `now` stamps UTC time for `datetime` and `elapsed`; `stop` freezes an `elapsed` timer.";

const REMOVE_SUMMARY: &str = "Remove one or more rows from this conversation's task board by key (`self` names your agent number). --json takes one row.";

const CLEAR_SUMMARY: &str = "Remove all rows from this conversation's task board.";

const LIST_SUMMARY: &str = "List the task board's columns and rows as a table, or with --json as its full schema and rows.";

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetArgs {
    /// Row key (1 to 64 printable non-whitespace characters), or `self` for your agent number
    #[schemars(length(min = 1, max = 64))]
    row: String,
    /// One or more `col=value` assignments (`col=` clears that cell)
    #[schemars(length(min = 1))]
    fields: Vec<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RemoveArgs {
    /// Row keys to remove (`self` names your agent number)
    #[schemars(length(min = 1))]
    row: Vec<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct SetAnswer {
    created: bool,
    row: BoardRow,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct RemovedAnswer {
    row: String,
    removed: bool,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ClearedAnswer {
    removed: u64,
}

/// The board a page shows: the active workflow's schema over the stored rows,
/// or, while none enables it, the rows that remain, paused.
fn shown_board(
    active: WorkflowBoardLookup,
    stored: Option<StoredBoard>,
) -> Option<ConversationBoard> {
    let (enabled, schema, rows, sort) = match (active, stored) {
        (WorkflowBoardLookup::Enabled(schema), Some(saved)) => (true, schema, saved.rows, saved.sort),
        (WorkflowBoardLookup::Enabled(schema), None) => (true, schema, Vec::new(), None),
        (_, Some(saved)) if !saved.rows.is_empty() => (false, saved.schema, saved.rows, saved.sort),
        _ => return None,
    };
    Some(ConversationBoard {
        enabled,
        built_in: schema.built_in,
        title: schema.title,
        columns: schema.columns,
        rows,
        sort,
    })
}

/// The `board` group, whose handlers act in `shard`.
pub(crate) fn board_group(shard: Weak<Shard>) -> GroupBuilder {
    GroupBuilder::new("board", SUMMARY)
        .omitted_from_index()
        .leaf(
            LeafBuilder::rpc("set", SET_SUMMARY)
                .input::<SetArgs>()
                .positionals(["row", "fields"])
                .json_output::<SetAnswer>()
                .bind(TypedRpc::new(verb(shard.clone(), set))),
        )
        .leaf(
            LeafBuilder::rpc("remove", REMOVE_SUMMARY)
                .input::<RemoveArgs>()
                .positionals(["row"])
                .json_output::<RemovedAnswer>()
                .bind(TypedRpc::new(verb(shard.clone(), remove))),
        )
        .leaf(
            LeafBuilder::rpc("clear", CLEAR_SUMMARY)
                .input::<NoArgs>()
                .json_output::<ClearedAnswer>()
                .bind(TypedRpc::new(verb(shard.clone(), clear))),
        )
        .leaf(
            LeafBuilder::rpc("list", LIST_SUMMARY)
                .input::<NoArgs>()
                .json_output::<ConversationBoard>()
                .bind(TypedRpc::new(verb(shard, list))),
        )
}

impl Shard {
    /// Cached/stored lookup of `workflow_id`'s board schema in `project_id`,
    /// never waiting on or waking a device.
    async fn cached_project_workflow_board(
        &self,
        project_id: &ProjectId,
        workflow_id: &str,
    ) -> WorkflowBoardLookup {
        let Ok(Some(project)) = self.services().control.project(project_id.clone()).await else {
            return WorkflowBoardLookup::Disabled;
        };
        if let Some(found) = self
            .project_files()
            .workflows
            .held(&project.device, project.path.clone())
        {
            return match found.board_schema(workflow_id) {
                Ok(Some(schema)) => WorkflowBoardLookup::Enabled(schema),
                Ok(None) => WorkflowBoardLookup::Disabled,
                Err(reason) => WorkflowBoardLookup::Unavailable(reason),
            };
        }
        let Ok(Some(stored)) = self
            .services()
            .control
            .device_workflows(project.device, project.path)
            .await
        else {
            return WorkflowBoardLookup::Unavailable(
                "the project's workflows have not been read yet".to_owned(),
            );
        };
        if let Some(reason) = stored.list.unavailable {
            return WorkflowBoardLookup::Unavailable(reason);
        }
        let Some(workflow) = stored
            .list
            .workflows
            .into_iter()
            .find(|wf| wf.id == workflow_id)
        else {
            return WorkflowBoardLookup::Unavailable(
                "it is no longer in the project's .jush/workflows/".to_owned(),
            );
        };
        if let Some(reason) = workflow.unavailable {
            return WorkflowBoardLookup::Unavailable(reason);
        }
        match workflow.board {
            Some(schema) => WorkflowBoardLookup::Enabled(schema),
            None => WorkflowBoardLookup::Disabled,
        }
    }

    /// The task board state as `ConversationMetadata` carries it: never waits
    /// on or wakes a device. Boards are strictly isolated per `workflow_id`;
    /// if the active workflow's own board already holds rows while its YAML is
    /// temporarily unreadable or has `board: false`, those rows stay readable
    /// with `enabled: false` (paused).
    pub(crate) async fn conversation_board(
        &self,
        id: &ConversationId,
        effective: &EffectiveWorkflow,
    ) -> Result<Option<ConversationBoard>, StorageError> {
        let control = &self.services().control;
        match effective {
            EffectiveWorkflow::ProjectPool {
                project_id,
                workflow_id,
                ..
            } => {
                let active = self
                    .cached_project_workflow_board(project_id, workflow_id)
                    .await;
                let stored = control
                    .project_board(project_id.clone(), workflow_id.clone())
                    .await?;
                Ok(shown_board(active, stored))
            }
            EffectiveWorkflow::Conversation(choice) => {
                let WorkflowChoice::Workflow { id: wf_id, .. } = choice else {
                    return Ok(None);
                };
                let active = self.cached_workflow_board(id, choice).await;
                if matches!(active, WorkflowBoardLookup::Enabled(_)) {
                    let _ = control
                        .adopt_legacy_conversation_board(id.clone(), wf_id.clone())
                        .await;
                }
                let stored = control.board(id.clone(), wf_id.clone()).await?;
                Ok(shown_board(active, stored))
            }
        }
    }

    /// Whose board the page of `record` shows, with the workflow it is of: a
    /// subagent's conversation shows that of the conversation it came from,
    /// unless both are in the project's pool. `effective` is the workflow
    /// `record` itself runs.
    pub(crate) async fn board_source(
        &self,
        record: &ConversationRecord,
        effective: &EffectiveWorkflow,
    ) -> Result<(ConversationId, EffectiveWorkflow), StorageError> {
        if !matches!(effective, EffectiveWorkflow::ProjectPool { .. })
            && let Some(root) = record
                .subagent
                .as_ref()
                .and_then(|subagent| subagent.root_conversation_id.clone())
            && let Some(root) = self.services().control.conversation(root).await?
        {
            let effective = self.effective_workflow_of(&root).await?;
            return Ok((root.id, effective));
        }
        Ok((record.id.clone(), effective.clone()))
    }

    /// Stores how the user sorted the board the page of `record` shows, and
    /// tells the pages that show it.
    pub async fn sort_board(
        &self,
        record: &ConversationRecord,
        sort: Option<BoardSort>,
    ) -> Result<(), StorageError> {
        let control = &self.services().control;
        let effective = self.effective_workflow_of(record).await?;
        let (owner, effective) = self.board_source(record, &effective).await?;
        match effective {
            EffectiveWorkflow::ProjectPool {
                project_id,
                workflow_id,
                ..
            } => {
                control
                    .sort_project_board(project_id.clone(), workflow_id, sort)
                    .await?;
                self.mark_project_pool_metadata(&project_id).await;
            }
            EffectiveWorkflow::Conversation(choice) => {
                if let WorkflowChoice::Workflow { id: workflow_id, .. } = choice {
                    control.sort_board(owner.clone(), workflow_id, sort).await?;
                }
                self.mark_conversation_board(&owner).await;
            }
        }
        Ok(())
    }

    /// Marks the metadata of the open conversations that show `target`'s board.
    async fn mark_board(&self, target: &BoardTarget) {
        match target {
            BoardTarget::ProjectPool { project_id, .. } => {
                self.mark_project_pool_metadata(project_id).await;
            }
            BoardTarget::Conversation { owner, .. } => self.mark_conversation_board(owner).await,
        }
    }

    /// Marks the metadata of `owner` and of its subagents that a page has open,
    /// which all show `owner`'s board.
    async fn mark_conversation_board(&self, owner: &ConversationId) {
        self.mark(Part::Metadata(owner.clone()));
        let open = self.services().sync.followed_conversations(self.user());
        match self.services().control.subagents_among(owner.clone(), open).await {
            Ok(subagents) => {
                for id in subagents {
                    self.mark(Part::Metadata(id));
                }
            }
            Err(error) => tracing::warn!(
                event = "board.open_subagents_unread",
                conversation = %owner,
                %error,
                "the open subagents of a conversation were not told of a change of its board"
            ),
        }
    }

    /// Resolves `(context_conversation, effective_workflow)` for a board command
    /// invoked from `caller_conversation`.
    async fn board_context(
        &self,
        caller_conversation: &ConversationId,
    ) -> Result<(ConversationId, EffectiveWorkflow), RpcError> {
        let record = self
            .services()
            .control
            .conversation(caller_conversation.clone())
            .await
            .map_err(failed)?
            .ok_or_else(|| failed("the conversation is gone"))?;
        let effective = self.effective_workflow_of(&record).await.map_err(failed)?;
        self.board_source(&record, &effective).await.map_err(failed)
    }

    /// Reads the active board target and schema for a mutating command call
    /// (`set`, `remove`, `clear`), refusing disabled or unavailable workflows.
    async fn active_board(
        &self,
        caller_conversation: &ConversationId,
    ) -> Result<(BoardTarget, BoardSchema), RpcError> {
        let (owner, effective) = self.board_context(caller_conversation).await?;
        match effective {
            EffectiveWorkflow::ProjectPool {
                project_id,
                workflow_id,
                ..
            } => {
                let found = self.project_workflows(&owner, false).await.map_err(failed)?;
                match found.board_schema(&workflow_id) {
                    Ok(Some(schema)) => Ok((
                        BoardTarget::ProjectPool {
                            project_id,
                            workflow_id,
                        },
                        schema,
                    )),
                    Ok(None) => Err(failed(format!(
                        "workflow \"{workflow_id}\" does not enable a task board"
                    ))),
                    Err(reason) => Err(failed(format!(
                        "this project's workflow \"{workflow_id}\" is unavailable: {reason}"
                    ))),
                }
            }
            EffectiveWorkflow::Conversation(choice) => {
                let WorkflowChoice::Workflow { id: wf_id, worktree } = &choice else {
                    return Err(failed(
                        "this conversation's workflow does not enable a task board; pick a project workflow with `board` configured",
                    ));
                };
                let wf_id_owned = wf_id.clone();
                let found = self.project_workflows(&owner, *worktree).await.map_err(failed)?;
                match found.board_schema(&wf_id_owned) {
                    Ok(Some(schema)) => {
                        let _ = self
                            .services()
                            .control
                            .adopt_legacy_conversation_board(owner.clone(), wf_id_owned.clone())
                            .await;
                        Ok((
                            BoardTarget::Conversation {
                                owner,
                                choice,
                                workflow_id: wf_id_owned,
                            },
                            schema,
                        ))
                    }
                    Ok(None) => Err(failed(format!(
                        "workflow \"{wf_id_owned}\" does not enable a task board"
                    ))),
                    Err(reason) => Err(failed(format!(
                        "this conversation's workflow \"{wf_id_owned}\" is unavailable: {reason}"
                    ))),
                }
            }
        }
    }

    /// Resolves the workflow board for a read (`list`), preferring a live
    /// workflow read and falling back to the cached/stored workflow metadata
    /// when the device is unreachable.
    async fn lookup_board_for_list(
        &self,
        id: &ConversationId,
        effective: &EffectiveWorkflow,
    ) -> WorkflowBoardLookup {
        match effective {
            EffectiveWorkflow::ProjectPool {
                project_id,
                workflow_id,
                ..
            } => match self.project_workflows(id, false).await {
                Ok(found) => match found.board_schema(workflow_id) {
                    Ok(Some(schema)) => WorkflowBoardLookup::Enabled(schema),
                    Ok(None) => WorkflowBoardLookup::Disabled,
                    Err(reason) => WorkflowBoardLookup::Unavailable(reason),
                },
                Err(live_error) => {
                    match self
                        .cached_project_workflow_board(project_id, workflow_id)
                        .await
                    {
                        WorkflowBoardLookup::Enabled(schema) => WorkflowBoardLookup::Enabled(schema),
                        WorkflowBoardLookup::Disabled => WorkflowBoardLookup::Disabled,
                        WorkflowBoardLookup::Unavailable(_) => {
                            WorkflowBoardLookup::Unavailable(live_error)
                        }
                    }
                }
            },
            EffectiveWorkflow::Conversation(choice) => {
                let WorkflowChoice::Workflow { id: wf_id, worktree } = choice else {
                    return WorkflowBoardLookup::Disabled;
                };
                match self.project_workflows(id, *worktree).await {
                    Ok(found) => match found.board_schema(wf_id) {
                        Ok(Some(schema)) => WorkflowBoardLookup::Enabled(schema),
                        Ok(None) => WorkflowBoardLookup::Disabled,
                        Err(reason) => WorkflowBoardLookup::Unavailable(reason),
                    },
                    Err(live_error) => match self.cached_workflow_board(id, choice).await {
                        WorkflowBoardLookup::Enabled(schema) => WorkflowBoardLookup::Enabled(schema),
                        WorkflowBoardLookup::Disabled => WorkflowBoardLookup::Disabled,
                        WorkflowBoardLookup::Unavailable(_) => {
                            WorkflowBoardLookup::Unavailable(live_error)
                        }
                    },
                }
            }
        }
    }

    /// Resolves the calling node's decimal agent number (`0` for root on a
    /// per-conversation board, `N` for subagent/pool worker `#N`).
    ///
    /// On a shared `ProjectPool` board, top-level conversations share the
    /// project board without a unique agent number, so `self` is refused for
    /// them to prevent two lead conversations from overwriting each other's
    /// row `0`.
    async fn caller_agent_number<A>(
        &self,
        target: &BoardTarget,
        caller_conversation: &ConversationId,
        call: &Call<A>,
    ) -> Result<u64, RpcError> {
        let _caller = call
            .invocation
            .caller
            .as_ref()
            .ok_or_else(|| failed("`self` requires an agent caller"))?;
        match self
            .services()
            .control
            .subagent_conversation(caller_conversation.clone())
            .await
            .map_err(failed)?
        {
            Some(sub) => Ok(sub.number),
            None if matches!(target, BoardTarget::ProjectPool { .. }) => Err(refused(
                "in project worker pool mode, top-level conversations share the board and have no unique agent number; pass an explicit row key or pool worker number instead of `self`",
            )),
            None => Ok(0),
        }
    }

    /// Verifies that agent `number` exists in `target` (`0` is always the main
    /// agent).
    async fn check_agent_exists(
        &self,
        target: &BoardTarget,
        number: u64,
    ) -> Result<(), RpcError> {
        if number == 0 {
            return Ok(());
        }
        match target {
            BoardTarget::ProjectPool {
                project_id,
                workflow_id,
            } => {
                let exists = self
                    .services()
                    .control
                    .subagent_by_project_workflow_number(project_id.clone(), workflow_id.clone(), number)
                    .await
                    .map_err(failed)?
                    .is_some();
                if !exists {
                    return Err(failed(format!("no pool worker {number} in this project")));
                }
                Ok(())
            }
            BoardTarget::Conversation { owner, .. } => {
                let exists = self
                    .services()
                    .control
                    .subagent_by_root_number(owner.clone(), number)
                    .await
                    .map_err(failed)?
                    .is_some();
                if !exists {
                    return Err(failed(format!("no subagent {number} in this conversation")));
                }
                Ok(())
            }
        }
    }
}

async fn resolve_row_key<A>(
    shard: &Shard,
    target: &BoardTarget,
    conversation: &ConversationId,
    call: &Call<A>,
    raw: &str,
) -> Result<String, RpcError> {
    if raw == "self" {
        let number = shard.caller_agent_number(target, conversation, call).await?;
        return Ok(number.to_string());
    }
    if raw.is_empty()
        || raw.chars().count() > 64
        || raw.chars().any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(refused(
            "row key must be 1 to 64 printable non-whitespace characters (or `self`)",
        ));
    }
    Ok(raw.to_owned())
}

async fn set(shard: Rc<Shard>, call: Call<SetArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let caller_conversation = conversation_of(&call.invocation)?;
    let (target, schema) = shard.active_board(&caller_conversation).await?;
    let row_key = resolve_row_key(&shard, &target, &caller_conversation, &call, &call.args.row).await?;
    let now = shard.services().clock.now();

    let mut seen_columns = HashSet::with_capacity(call.args.fields.len());
    let mut patches = Vec::with_capacity(call.args.fields.len());

    for raw in &call.args.fields {
        let Some((col_id, raw_value)) = raw.split_once('=') else {
            return Err(refused(format!(
                "expected `col=value` assignment, got {raw:?}"
            )));
        };
        if !seen_columns.insert(col_id) {
            return Err(refused(format!("column \"{col_id}\" given twice")));
        }
        let Some(column) = schema.column(col_id) else {
            let valid: Vec<&str> = schema.columns.iter().map(|c| c.id.as_str()).collect();
            return Err(refused(format!(
                "unknown column \"{col_id}\"; valid columns: {}",
                valid.join(", ")
            )));
        };
        if raw_value.is_empty() {
            patches.push((col_id.to_owned(), BoardCellPatch::Clear));
            continue;
        }
        let patch = parse_cell_patch(&shard, &target, &caller_conversation, &call, column, raw_value, now).await?;
        patches.push((col_id.to_owned(), patch));
    }

    let updated_by = call.invocation.caller.as_ref().map(|caller| caller.node.clone());
    let outcome = match &target {
        BoardTarget::ProjectPool {
            project_id,
            workflow_id,
        } => shard
            .services()
            .control
            .project_board_set_row(
                project_id.clone(),
                workflow_id.clone(),
                row_key.clone(),
                patches,
                schema,
                updated_by,
            )
            .await
            .map_err(failed)?,
        BoardTarget::Conversation {
            owner,
            choice,
            workflow_id,
        } => shard
            .services()
            .control
            .board_set_row(
                owner.clone(),
                choice.clone(),
                workflow_id.clone(),
                row_key.clone(),
                patches,
                schema,
                updated_by,
            )
            .await
            .map_err(failed)?,
    };

    let (created, row) = match outcome {
        BoardSetOutcome::Created(row) => (true, row),
        BoardSetOutcome::Updated(row) => (false, row),
        BoardSetOutcome::NoTimer { column } => {
            return Err(failed(format!(
                "column \"{column}\" on row \"{row_key}\" has no started timer to stop"
            )));
        }
        BoardSetOutcome::WorkflowChanged => {
            return Err(failed(
                "this workflow changed while updating the task board",
            ));
        }
        BoardSetOutcome::Gone => return Err(failed("the conversation or project is gone")),
    };

    shard.mark_board(&target).await;
    if call.invocation.json {
        let answer = serde_json::to_string(&SetAnswer { created, row })
            .expect("board set answer serializes");
        port.stdout(format!("{answer}\n").into_bytes()).await?;
        return Ok(0);
    }
    let verb_word = if created { "Created" } else { "Updated" };
    port.stdout(format!("{verb_word} row \"{row_key}\".\n").into_bytes())
        .await?;
    Ok(0)
}

async fn remove(shard: Rc<Shard>, call: Call<RemoveArgs>, port: RpcPort) -> Result<u8, RpcError> {
    if call.invocation.json && call.args.row.len() > 1 {
        return Err(refused("--json takes one row; remove the others in separate calls"));
    }
    let caller_conversation = conversation_of(&call.invocation)?;
    let (target, _) = shard.active_board(&caller_conversation).await?;

    // Resolve and validate every row key before committing any deletion.
    let mut keys = Vec::with_capacity(call.args.row.len());
    for raw in &call.args.row {
        keys.push(resolve_row_key(&shard, &target, &caller_conversation, &call, raw).await?);
    }

    let outcome = match &target {
        BoardTarget::ProjectPool {
            project_id,
            workflow_id,
        } => shard
            .services()
            .control
            .project_board_remove_rows(project_id.clone(), workflow_id.clone(), keys)
            .await
            .map_err(failed)?,
        BoardTarget::Conversation {
            owner,
            choice,
            workflow_id,
        } => shard
            .services()
            .control
            .board_remove_rows(owner.clone(), choice.clone(), workflow_id.clone(), keys)
            .await
            .map_err(failed)?,
    };

    let results = match outcome {
        BoardRemoveOutcome::Applied(results) => results,
        BoardRemoveOutcome::WorkflowChanged => {
            return Err(failed(
                "this workflow changed while updating the task board",
            ));
        }
        BoardRemoveOutcome::Gone => return Err(failed("the conversation or project is gone")),
    };

    if results.iter().any(|(_, removed)| *removed) {
        shard.mark_board(&target).await;
    }

    let mut any_failed = false;
    for (key, removed) in results {
        if removed {
            if call.invocation.json {
                let answer = serde_json::to_string(&RemovedAnswer { row: key, removed: true })
                    .expect("board remove answer serializes");
                port.stdout(format!("{answer}\n").into_bytes()).await?;
                return Ok(0);
            }
            port.stdout(format!("Removed row \"{key}\".\n").into_bytes())
                .await?;
        } else {
            any_failed = true;
            port.stderr(format!("jush board remove: {key}: no such row\n").into_bytes())
                .await?;
        }
    }

    Ok(u8::from(any_failed))
}

async fn clear(shard: Rc<Shard>, call: Call<NoArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let caller_conversation = conversation_of(&call.invocation)?;
    let (target, _) = shard.active_board(&caller_conversation).await?;
    let outcome = match &target {
        BoardTarget::ProjectPool {
            project_id,
            workflow_id,
        } => shard
            .services()
            .control
            .project_board_clear(project_id.clone(), workflow_id.clone())
            .await
            .map_err(failed)?,
        BoardTarget::Conversation {
            owner,
            choice,
            workflow_id,
        } => shard
            .services()
            .control
            .board_clear(owner.clone(), choice.clone(), workflow_id.clone())
            .await
            .map_err(failed)?,
    };
    let removed = match outcome {
        BoardClearOutcome::Cleared(removed) => removed,
        BoardClearOutcome::WorkflowChanged => {
            return Err(failed(
                "this workflow changed while updating the task board",
            ));
        }
        BoardClearOutcome::Gone => return Err(failed("the conversation or project is gone")),
    };
    if removed > 0 {
        shard.mark_board(&target).await;
    }
    if call.invocation.json {
        let answer = serde_json::to_string(&ClearedAnswer { removed })
            .expect("board clear answer serializes");
        port.stdout(format!("{answer}\n").into_bytes()).await?;
        return Ok(0);
    }
    if removed == 0 {
        port.stdout(b"Board is already empty.\n".to_vec()).await?;
    } else if removed == 1 {
        port.stdout(b"Cleared 1 row.\n".to_vec()).await?;
    } else {
        port.stdout(format!("Cleared {removed} rows.\n").into_bytes())
            .await?;
    }
    Ok(0)
}

async fn list(shard: Rc<Shard>, call: Call<NoArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let caller_conversation = conversation_of(&call.invocation)?;
    let (owner, effective) = shard.board_context(&caller_conversation).await?;
    let lookup = shard.lookup_board_for_list(&owner, &effective).await;
    let schema = match lookup {
        WorkflowBoardLookup::Enabled(schema) => schema,
        WorkflowBoardLookup::Unavailable(reason) => {
            return Err(failed(format!(
                "this workflow is unavailable: {reason}"
            )));
        }
        WorkflowBoardLookup::Disabled => {
            return Err(failed(
                "this workflow does not enable a task board",
            ));
        }
    };
    let stored = match &effective {
        EffectiveWorkflow::ProjectPool {
            project_id,
            workflow_id,
            ..
        } => shard
            .services()
            .control
            .project_board(project_id.clone(), workflow_id.clone())
            .await
            .map_err(failed)?,
        EffectiveWorkflow::Conversation(WorkflowChoice::Workflow { id: wf_id, .. }) => {
            let _ = shard
                .services()
                .control
                .adopt_legacy_conversation_board(owner.clone(), wf_id.clone())
                .await;
            shard
                .services()
                .control
                .board(owner, wf_id.clone())
                .await
                .map_err(failed)?
        }
        EffectiveWorkflow::Conversation(_) => None,
    };
    // The sort is the user's view of the board; the rows are listed in the
    // order they were added.
    let board = ConversationBoard {
        enabled: true,
        built_in: schema.built_in,
        title: schema.title,
        columns: schema.columns,
        rows: stored.map(|saved| saved.rows).unwrap_or_default(),
        sort: None,
    };

    if call.invocation.json {
        let answer = serde_json::to_string(&board).expect("board list serializes");
        port.stdout(format!("{answer}\n").into_bytes()).await?;
        return Ok(0);
    }

    let now = shard.services().clock.now();
    let mut headers: Vec<&str> = Vec::with_capacity(board.columns.len() + 1);
    headers.push("row");
    for column in &board.columns {
        headers.push(column.id.as_str());
    }
    let mut table = Table::new(headers);
    for row in &board.rows {
        let mut cells: Vec<Cell> = Vec::with_capacity(board.columns.len() + 1);
        cells.push(row.key.as_str().into());
        for column in &board.columns {
            let formatted = match row.cells.get(&column.id) {
                None => "-".to_owned(),
                Some(value) => format_cell_for_cli(value, column, now),
            };
            cells.push(formatted.into());
        }
        table.row(cells);
    }
    let mut rendered = table.render();
    if board.rows.is_empty() {
        rendered.push_str("(no rows)\n");
    }
    port.stdout(rendered.into_bytes()).await?;
    Ok(0)
}

async fn parse_cell_patch<A>(
    shard: &Shard,
    target: &BoardTarget,
    caller_conversation: &ConversationId,
    call: &Call<A>,
    column: &BoardColumn,
    raw: &str,
    now: Timestamp,
) -> Result<BoardCellPatch, RpcError> {
    let col = &column.id;
    match column.kind {
        BoardColumnType::Subagent => {
            let number = if raw == "self" {
                shard.caller_agent_number(target, caller_conversation, call).await?
            } else {
                let parsed: u64 = raw.parse().map_err(|_| {
                    refused(format!(
                        "invalid value {raw:?} for subagent column \"{col}\"; expected a non-negative agent number or `self`"
                    ))
                })?;
                if parsed > MAX_SAFE_INTEGER {
                    return Err(refused(format!("agent number {parsed} is out of range")));
                }
                shard.check_agent_exists(target, parsed).await?;
                parsed
            };
            Ok(BoardCellPatch::Set(BoardCellValue::Subagent { number }))
        }
        BoardColumnType::String => {
            if raw.contains(['\n', '\r']) {
                return Err(refused(format!(
                    "column \"{col}\" must be single-line text"
                )));
            }
            Ok(BoardCellPatch::Set(BoardCellValue::String {
                value: raw.to_owned(),
            }))
        }
        BoardColumnType::Number => {
            let value = parse_json_number(raw).ok_or_else(|| {
                refused(format!(
                    "invalid value {raw:?} for number column \"{col}\"; expected a finite JSON number"
                ))
            })?;
            Ok(BoardCellPatch::Set(BoardCellValue::Number { value }))
        }
        BoardColumnType::Boolean => match raw {
            "true" => Ok(BoardCellPatch::Set(BoardCellValue::Boolean { value: true })),
            "false" => Ok(BoardCellPatch::Set(BoardCellValue::Boolean { value: false })),
            _ => Err(refused(format!(
                "invalid value {raw:?} for boolean column \"{col}\"; expected `true` or `false`"
            ))),
        },
        BoardColumnType::Enum => {
            let options = column.options.as_deref().unwrap_or(&[]);
            if options.iter().any(|opt| opt.value == raw) {
                Ok(BoardCellPatch::Set(BoardCellValue::Enum {
                    value: raw.to_owned(),
                }))
            } else {
                let valid: Vec<&str> = options.iter().map(|opt| opt.value.as_str()).collect();
                Err(refused(format!(
                    "invalid value {raw:?} for enum column \"{col}\"; expected one of: {}",
                    valid.join(", ")
                )))
            }
        }
        BoardColumnType::Datetime => {
            let at = parse_timestamp(raw, now).map_err(|reason| {
                refused(format!(
                    "invalid value {raw:?} for datetime column \"{col}\": {reason}"
                ))
            })?;
            Ok(BoardCellPatch::Set(BoardCellValue::Datetime { at }))
        }
        BoardColumnType::Duration => {
            let ms = parse_duration_ms(raw).map_err(|reason| {
                refused(format!(
                    "invalid value {raw:?} for duration column \"{col}\": {reason}"
                ))
            })?;
            Ok(BoardCellPatch::Set(BoardCellValue::Duration { ms }))
        }
        BoardColumnType::Elapsed => {
            if raw == "now" {
                return Ok(BoardCellPatch::Set(BoardCellValue::Elapsed {
                    since: now,
                    until: None,
                }));
            }
            if raw == "stop" {
                return Ok(BoardCellPatch::StopElapsed);
            }
            if let Some((start_raw, end_raw)) = raw.split_once("..") {
                let since = parse_timestamp(start_raw, now).map_err(|reason| {
                    refused(format!(
                        "invalid start time {start_raw:?} for elapsed column \"{col}\": {reason}"
                    ))
                })?;
                let until = parse_timestamp(end_raw, now).map_err(|reason| {
                    refused(format!(
                        "invalid end time {end_raw:?} for elapsed column \"{col}\": {reason}"
                    ))
                })?;
                if until < since {
                    return Err(refused(format!(
                        "end time cannot be earlier than start time for elapsed column \"{col}\""
                    )));
                }
                return Ok(BoardCellPatch::Set(BoardCellValue::Elapsed {
                    since,
                    until: Some(until),
                }));
            }
            let since = parse_timestamp(raw, now).map_err(|reason| {
                refused(format!(
                    "invalid value {raw:?} for elapsed column \"{col}\": {reason} (use `now`, `stop`, an RFC 3339 timestamp, or `<start>..<end>`)"
                ))
            })?;
            Ok(BoardCellPatch::Set(BoardCellValue::Elapsed {
                since,
                until: None,
            }))
        }
    }
}

/// Parses a strict finite JSON number (rejecting Rust-only forms like `+1` or `.5`).
fn parse_json_number(raw: &str) -> Option<f64> {
    if raw.is_empty() || raw.trim() != raw {
        return None;
    }
    serde_json::from_str::<serde_json::Number>(raw)
        .ok()
        .and_then(|number| number.as_f64())
        .filter(|value| value.is_finite())
}

/// Parses `now` or an RFC 3339 timestamp whose UTC year fits the 4-digit wire
/// contract (`0000`–`9999`), truncating sub-millisecond digits.
fn parse_timestamp(raw: &str, now: Timestamp) -> Result<Timestamp, String> {
    if raw == "now" {
        return Ok(now);
    }
    let parsed: jiff::Timestamp = raw
        .parse()
        .map_err(|_| "expected `now` or an RFC 3339 timestamp such as 2026-10-18T08:00:00Z".to_owned())?;
    let truncated = Timestamp::truncate(parsed);
    let wire = truncated.to_string();
    if wire.len() != 24 || !wire.as_bytes()[..4].iter().all(u8::is_ascii_digit) {
        return Err("timestamp year must be between 0000 and 9999".to_owned());
    }
    Ok(truncated)
}

/// Parses a non-negative duration such as `500ms`, `45s`, `2m14s`, `1h 5m`, or
/// plain seconds (`134`) into whole milliseconds.
fn parse_duration_ms(raw: &str) -> Result<u64, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("expected a duration such as 45s, 2m14s, 1h5m, or seconds".to_owned());
    }
    if trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
        let secs: u64 = trimmed.parse().map_err(|_| "duration is too large".to_owned())?;
        let ms = secs
            .checked_mul(1000)
            .filter(|&ms| ms <= MAX_SAFE_INTEGER)
            .ok_or_else(|| "duration is too large".to_owned())?;
        return Ok(ms);
    }
    let bytes = trimmed.as_bytes();
    let mut index = 0;
    let mut total_ms: u64 = 0;
    let mut parts = 0;
    while index < bytes.len() {
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index >= bytes.len() {
            break;
        }
        let num_start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        if num_start == index {
            return Err("expected a duration such as 500ms, 45s, 2m14s, 1h5m".to_owned());
        }
        let amount: u64 = trimmed[num_start..index]
            .parse()
            .map_err(|_| "duration is too large".to_owned())?;
        let unit_start = index;
        while index < bytes.len() && bytes[index].is_ascii_alphabetic() {
            index += 1;
        }
        let unit = &trimmed[unit_start..index];
        let factor: u64 = match unit.to_ascii_lowercase().as_str() {
            "ms" => 1,
            "s" => 1_000,
            "m" => 60_000,
            "h" => 3_600_000,
            "d" => 86_400_000,
            _ => {
                return Err(format!(
                    "unknown unit {unit:?}; use ms, s, m, h, or d"
                ));
            }
        };
        let add = amount
            .checked_mul(factor)
            .ok_or_else(|| "duration is too large".to_owned())?;
        total_ms = total_ms
            .checked_add(add)
            .filter(|&ms| ms <= MAX_SAFE_INTEGER)
            .ok_or_else(|| "duration is too large".to_owned())?;
        parts += 1;
    }
    if parts == 0 {
        return Err("expected a duration such as 45s, 2m14s, 1h5m".to_owned());
    }
    Ok(total_ms)
}

fn format_span_cli(ms: u64) -> String {
    let secs = ms / 1000;
    if secs < 60 {
        return format!("{secs}s");
    }
    let mins = secs / 60;
    if mins < 60 {
        let rem = secs % 60;
        return if rem == 0 {
            format!("{mins}m")
        } else {
            format!("{mins}m {rem}s")
        };
    }
    let hours = mins / 60;
    let rem = mins % 60;
    if rem == 0 {
        format!("{hours}h")
    } else {
        format!("{hours}h {rem}m")
    }
}

/// Lossless CLI formatting for a fixed `duration` value, preserving
/// sub-second precision and seconds within hours.
fn format_duration_cli(ms: u64) -> String {
    if ms == 0 {
        return "0s".to_owned();
    }
    if ms < 1000 {
        return format!("{ms}ms");
    }
    let rem_ms = ms % 1000;
    let total_secs = ms / 1000;
    if total_secs < 60 {
        if rem_ms == 0 {
            return format!("{total_secs}s");
        }
        let frac = format!("{rem_ms:03}");
        return format!("{total_secs}.{}s", frac.trim_end_matches('0'));
    }
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    let mut parts = Vec::new();
    if hours > 0 {
        parts.push(format!("{hours}h"));
    }
    if mins > 0 {
        parts.push(format!("{mins}m"));
    }
    if secs > 0 {
        parts.push(format!("{secs}s"));
    }
    if rem_ms > 0 {
        parts.push(format!("{rem_ms}ms"));
    }
    parts.join(" ")
}

fn format_cell_for_cli(value: &BoardCellValue, column: &BoardColumn, now: Timestamp) -> String {
    match value {
        BoardCellValue::Subagent { number } => format!("#{number}"),
        BoardCellValue::String { value } => value.clone(),
        BoardCellValue::Number { value } => match &column.unit {
            Some(unit) if unit == "%" => format!("{value}%"),
            Some(unit) => format!("{value} {unit}"),
            None => value.to_string(),
        },
        BoardCellValue::Boolean { value } => if *value { "true" } else { "false" }.to_owned(),
        BoardCellValue::Enum { value } => value.clone(),
        BoardCellValue::Datetime { at } => at.to_string(),
        BoardCellValue::Duration { ms } => format_duration_cli(*ms),
        BoardCellValue::Elapsed { since, until } => {
            let end = until.unwrap_or(now);
            let ms = (end.as_millisecond() - since.as_millisecond()).max(0) as u64;
            let span = format_span_cli(ms);
            if until.is_some() {
                format!("{span} (stopped)")
            } else {
                format!("{span} (running)")
            }
        }
    }
}
