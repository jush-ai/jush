//! A member's home, settings and current status. Its private parent and
//! branch never change on a loan. The current assignment is a projection of
//! the round that `delegation` admitted, not a second copy of its address.

use std::collections::{BTreeSet, HashMap, HashSet};

use jush_shared_types::{BlockId, ModelSelection, Timestamp, WorkflowChoice};
use jush_web_api_protocol::ids::{ConversationId, ProjectId, UserId, WorkspaceId};
use jush_web_api_protocol::projects::PoolOutcome;
use rusqlite::{Connection, OptionalExtension, Params, Row, Transaction, params};

use super::StorageError;
use super::columns::{decode, instant, json, to_json, workflow_columns};
use super::control::ControlService;
use super::delegation::{self, Caller, Dispatch, Opening, RoundId};
use super::conversation_index::{ConversationRecord, TargetColumns, inherit_devices, target_row, title_row};
use super::schedules::count_from_now_in;
use super::selection::Selection;

const TABLE: &str = "subagent_conversations";

pub(crate) const MEMBERS: &str = "(SELECT sc.*, r.caller_id, r.caller_round, r.origin, r.source, r.first_input
    FROM subagent_conversations sc JOIN subagent_rounds r USING (conversation_id, round))";

/// The ids of the subagents archived, restored and deleted with the
/// conversation `?1`: all that came from it but the workers of their project's
/// active worker pool, which belong to the project.
pub(crate) const OWN_SUBAGENTS: &str = "SELECT sc.conversation_id FROM subagent_conversations sc
     WHERE sc.root_conversation_id = ?1
       AND NOT EXISTS (
         SELECT 1 FROM projects p
         WHERE p.id = sc.project_id
           AND p.deleted_at IS NULL
           AND p.pool_workflow_id = sc.workflow_id
       )";

/// Terminal outcome of a subagent conversation round.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubagentOutcome {
    Completed,
    Aborted,
    Error,
}

impl SubagentOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Aborted => "aborted",
            Self::Error => "error",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "completed" => Some(Self::Completed),
            "aborted" => Some(Self::Aborted),
            "error" => Some(Self::Error),
            _ => None,
        }
    }

    pub fn to_pool_outcome(self) -> PoolOutcome {
        match self {
            Self::Completed => PoolOutcome::Completed,
            Self::Aborted => PoolOutcome::Aborted,
            Self::Error => PoolOutcome::Error,
        }
    }
}

/// A member and the assignment it is on or last finished.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentConversationRecord {
    pub conversation_id: ConversationId,
    pub root_conversation_id: Option<ConversationId>,
    pub private_parent_id: Option<ConversationId>,
    pub private_origin: Option<BlockId>,
    pub caller: Option<Caller>,
    pub first_input: Option<jush_shared_types::TurnId>,
    pub unproven: bool,
    pub project_id: Option<ProjectId>,
    pub workflow_id: Option<String>,
    pub number: u64,
    pub forked_from_number: Option<u64>,
    pub profile: Option<String>,
    pub can_spawn: bool,
    pub web_search: bool,
    pub context_limit: Option<u64>,
    pub instructions: Option<String>,
    pub round: u64,
    pub started_at: Timestamp,
    pub ended_at: Option<Timestamp>,
    pub outcome: Option<SubagentOutcome>,
    pub error: Option<String>,
}

impl SubagentConversationRecord {
    pub fn id(&self) -> RoundId {
        RoundId { conversation: self.conversation_id.clone(), round: self.round }
    }

    pub fn caller_id(&self) -> Option<&ConversationId> {
        self.caller.as_ref().map(|caller| &caller.conversation)
    }

    pub fn is_running(&self) -> bool {
        self.ended_at.is_none()
    }
}

/// A subagent in a list, with what a list shows of its conversation.
///
/// A conversation may have thousands of subagents, so a list reads them all
/// in one query, without the counts a whole [`ConversationRecord`] carries.
#[derive(Debug, Clone)]
pub struct ListedSubagent {
    pub subagent: SubagentConversationRecord,
    /// The conversation's title; none while it is the placeholder.
    pub title: Option<String>,
    pub model: Option<ModelSelection>,
    pub target: Selection,
}

/// The subagents that `filter` keeps, in the order it gives, where `sc` is the
/// subagent's row.
fn listed_in(
    connection: &Connection,
    filter: &str,
    params: impl Params,
) -> Result<Vec<ListedSubagent>, StorageError> {
    let mut statement = connection.prepare_cached(&format!(
        "SELECT sc.*,
                c.title, c.title_origin, c.model, c.target_kind, c.target_device_id,
                c.target_path, c.target_project_id, c.target_worktree_name, c.target_worktree_path
         FROM {MEMBERS} sc JOIN conversations c ON c.id = sc.conversation_id
         WHERE {filter}"
    ))?;
    let mut rows = statement.query(params)?;
    let mut listed = Vec::new();
    while let Some(row) = rows.next()? {
        let model: Option<String> = row.get("model")?;
        listed.push(ListedSubagent {
            subagent: subagent_row(row)?,
            title: title_row(row)?,
            model: model.map(|text| json("conversations", "model", &text)).transpose()?,
            target: target_row(row)?,
        });
    }
    Ok(listed)
}

/// Outcome of [`ControlService::create_subagent_conversation`].
#[derive(Debug, Clone)]
pub enum SubagentCreation {
    /// Both the conversation row and `subagent_conversations` row were created.
    Created(ConversationRecord, SubagentConversationRecord),
    /// The spawning subagent had already ended before this spawn committed.
    SpawnerEnded,
    /// The root conversation no longer exists or is archived.
    RootUnavailable,
    /// The project left pool mode or switched pool workflows before commit.
    PoolChanged,
    /// Global `max_live` subagent limit was reached before commit.
    LimitReached { live: usize, limit: usize },
}

/// Input to atomically create a new subagent conversation and its metadata row.
#[derive(Debug, Clone)]
pub struct NewSubagentConversation {
    pub id: ConversationId,
    pub owner: UserId,
    pub workspace: WorkspaceId,
    pub title: String,
    pub target: Selection,
    pub model: Option<ModelSelection>,
    pub workflow: WorkflowChoice,
    /// Originating top-level conversation (`None` only when a pool worker
    /// spawns another pool worker after its original root conversation was
    /// deleted).
    pub root_conversation_id: Option<ConversationId>,
    pub dispatch: Dispatch,
    pub project_id: Option<ProjectId>,
    pub workflow_id: Option<String>,
    /// When `Some((project_id, workflow_id))`, atomically verifies that the
    /// project still runs that pool workflow before committing the spawn.
    pub expected_pool_workflow: Option<(ProjectId, String)>,
    /// Optional global `max_live` cap checked atomically in the transaction.
    pub max_live: Option<usize>,
    pub forked_from_number: Option<u64>,
    pub profile: Option<String>,
    pub can_spawn: bool,
    pub web_search: bool,
    pub context_limit: Option<u64>,
    pub instructions: Option<String>,
}

/// Setup fields refreshed when a subagent is reopened or starts a turn.
#[derive(Debug, Clone)]
pub struct SubagentSetupUpdate {
    pub profile: Option<String>,
    pub can_spawn: bool,
    pub web_search: bool,
    pub context_limit: Option<u64>,
    pub instructions: Option<String>,
    pub model: Option<ModelSelection>,
    /// When `Some((project_id, expected_pool_workflow))`, reopening fails with
    /// `ReopenSubagent::PoolChanged` unless `project_id`'s active
    /// `pool_workflow_id` matches `expected_pool_workflow` (and is not deleted
    /// when `expected_pool_workflow` is `Some`).
    pub expected_pool: Option<(ProjectId, Option<String>)>,
}

/// Outcome of `ControlService::reopen_subagent_conversation`.
#[derive(Debug, Clone)]
pub enum ReopenSubagent {
    Reopened(SubagentConversationRecord),
    NotEnded,
    PoolChanged,
    CallerUnavailable,
    LimitReached { limit: usize },
}

pub(crate) fn subagent_row(row: &Row<'_>) -> Result<SubagentConversationRecord, StorageError> {
    let outcome = row
        .get::<_, Option<String>>("outcome")?
        .map(|text| {
            SubagentOutcome::parse(&text).ok_or_else(|| StorageError::Corrupt {
                table: TABLE,
                column: "outcome",
                reason: format!("unknown outcome '{text}'"),
            })
        })
        .transpose()?;
    Ok(SubagentConversationRecord {
        conversation_id: decode(
            TABLE,
            "conversation_id",
            ConversationId::try_from(row.get::<_, String>("conversation_id")?),
        )?,
        root_conversation_id: row
            .get::<_, Option<String>>("root_conversation_id")?
            .map(|id| decode(TABLE, "root_conversation_id", ConversationId::try_from(id)))
            .transpose()?,
        private_parent_id: row
            .get::<_, Option<String>>("private_parent_id")?
            .map(|id| decode(TABLE, "private_parent_id", ConversationId::try_from(id)))
            .transpose()?,
        private_origin: row
            .get::<_, Option<String>>("private_origin")?
            .map(|id| decode(TABLE, "private_origin", BlockId::try_from(id)))
            .transpose()?,
        caller: delegation::caller(row)?,
        unproven: row.get::<_, String>("source")? == "unproven",
        first_input: row
            .get::<_, Option<String>>("first_input")?
            .map(|id| decode("subagent_rounds", "first_input", jush_shared_types::TurnId::try_from(id)))
            .transpose()?,
        project_id: row
            .get::<_, Option<String>>("project_id")?
            .map(|id| decode(TABLE, "project_id", ProjectId::try_from(id)))
            .transpose()?,
        workflow_id: row.get("workflow_id")?,
        number: decode(TABLE, "number", u64::try_from(row.get::<_, i64>("number")?))?,
        forked_from_number: row
            .get::<_, Option<i64>>("forked_from_number")?
            .map(|n| decode(TABLE, "forked_from_number", u64::try_from(n)))
            .transpose()?,
        profile: row.get("profile")?,
        can_spawn: row.get::<_, i64>("can_spawn")? != 0,
        web_search: row.get::<_, i64>("web_search")? != 0,
        context_limit: row
            .get::<_, Option<i64>>("context_limit")?
            .map(|n| decode(TABLE, "context_limit", u64::try_from(n)))
            .transpose()?,
        instructions: row.get("instructions")?,
        round: decode(TABLE, "round", u64::try_from(row.get::<_, i64>("round")?))?,
        started_at: instant(row, TABLE, "started_at")?,
        ended_at: row
            .get::<_, Option<i64>>("ended_at")?
            .map(|ms| decode(TABLE, "ended_at", Timestamp::from_millisecond(ms)))
            .transpose()?,
        outcome,
        error: row.get("error")?,
    })
}

pub(crate) fn subagent_by_id_in(
    connection: &Connection,
    id: &ConversationId,
) -> Result<Option<SubagentConversationRecord>, StorageError> {
    connection
        .prepare_cached(&format!(
            "SELECT * FROM {MEMBERS} WHERE conversation_id = ?1"
        ))?
        .query_row([id.as_str()], |row| Ok(subagent_row(row)))
        .optional()?
        .transpose()
}

/// Allocates the next 1-based agent number, advancing both the root
/// conversation's counter and (when inside a project) the project's counter so
/// numbers stay unique within the root across project moves and distinct across
/// conversations spawned inside the same project.
pub(crate) fn allocate_agent_number(
    tx: &Transaction<'_>,
    project_id: Option<&ProjectId>,
    root_conversation_id: Option<&ConversationId>,
) -> Result<u64, StorageError> {
    let mut allocated: i64 = 1;
    if let Some(root_id) = root_conversation_id {
        if let Some(root_next) = tx
            .query_row(
                "SELECT next_agent_number FROM conversations WHERE id = ?1",
                [root_id.as_str()],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
        {
            let root_max: i64 = tx.query_row(
                "SELECT COALESCE(MAX(number), 0) FROM subagent_conversations WHERE root_conversation_id = ?1",
                [root_id.as_str()],
                |row| row.get(0),
            )?;
            allocated = allocated.max(root_next).max(root_max + 1);
        }
    }
    if let Some(pid) = project_id {
        let proj_next: i64 = tx.query_row(
            "SELECT next_agent_number FROM projects WHERE id = ?1",
            [pid.as_str()],
            |row| row.get(0),
        )?;
        let proj_max: i64 = tx.query_row(
            "SELECT COALESCE(MAX(number), 0) FROM subagent_conversations WHERE project_id = ?1",
            [pid.as_str()],
            |row| row.get(0),
        )?;
        allocated = allocated.max(proj_next).max(proj_max + 1);
        tx.execute(
            "UPDATE projects SET next_agent_number = MAX(next_agent_number, ?2) WHERE id = ?1",
            params![pid.as_str(), allocated + 1],
        )?;
    }
    if let Some(root_id) = root_conversation_id {
        tx.execute(
            "UPDATE conversations SET next_agent_number = MAX(next_agent_number, ?2) WHERE id = ?1",
            params![root_id.as_str(), allocated + 1],
        )?;
    }
    decode("conversations", "next_agent_number", u64::try_from(allocated))
}

/// Reassigns `subagent_conversations` belonging to `source_project` onto
/// `dest_project` inside an existing project-merge transaction without
/// renumbering any existing subagent, advancing `dest_project.next_agent_number`
/// past all merged numbers.
pub(crate) fn merge_project_in(
    tx: &Connection,
    source_project: &ProjectId,
    dest_project: &ProjectId,
) -> Result<(), StorageError> {
    if source_project == dest_project {
        return Ok(());
    }
    let source_next: i64 = tx
        .query_row(
            "SELECT next_agent_number FROM projects WHERE id = ?1",
            [source_project.as_str()],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(1);
    let source_max: i64 = tx.query_row(
        "SELECT COALESCE(MAX(number), 0) FROM subagent_conversations WHERE project_id = ?1",
        [source_project.as_str()],
        |row| row.get(0),
    )?;
    tx.execute(
        "UPDATE subagent_conversations SET project_id = ?2 WHERE project_id = ?1",
        params![source_project.as_str(), dest_project.as_str()],
    )?;
    let source_pool_wf: Option<String> = tx
        .query_row(
            "SELECT pool_workflow_id FROM projects WHERE id = ?1",
            [source_project.as_str()],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    tx.execute(
        "UPDATE projects
         SET next_agent_number = MAX(next_agent_number, ?2),
             pool_workflow_id = COALESCE(pool_workflow_id, ?3)
         WHERE id = ?1",
        params![
            dest_project.as_str(),
            source_next.max(source_max + 1),
            source_pool_wf.as_deref(),
        ],
    )?;
    super::board::merge_project_boards_in(tx, source_project, dest_project)?;
    Ok(())
}

/// Detaches subagents from a project row that is about to be deleted (e.g.
/// device home resolution or device revocation), advancing each affected root
/// conversation's `next_agent_number` so subsequent non-project spawns never
/// collide with detached rows.
pub(crate) fn detach_project_in(
    tx: &Connection,
    project_id: &ProjectId,
) -> Result<(), StorageError> {
    let rows: Vec<(String, Option<String>, i64)> = {
        let mut stmt = tx.prepare(
            "SELECT conversation_id, root_conversation_id, number
             FROM subagent_conversations
             WHERE project_id = ?1
             ORDER BY number ASC",
        )?;
        let mut cursor = stmt.query([project_id.as_str()])?;
        let mut list = Vec::new();
        while let Some(row) = cursor.next()? {
            list.push((row.get(0)?, row.get(1)?, row.get(2)?));
        }
        list
    };
    if rows.is_empty() {
        return Ok(());
    }

    let mut per_root_max: HashMap<String, i64> = HashMap::new();
    for (conv_id, root_opt, num) in rows {
        if let Some(root) = root_opt {
            // Check whether `root` already holds `num` outside any project.
            let collision: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM subagent_conversations
                 WHERE project_id IS NULL AND root_conversation_id = ?1 AND number = ?2)",
                params![root.as_str(), num],
                |row| row.get(0),
            )?;
            let assigned = if collision {
                let current_max: i64 = tx.query_row(
                    "SELECT COALESCE(MAX(number), 0) FROM subagent_conversations
                     WHERE project_id IS NULL AND root_conversation_id = ?1",
                    [root.as_str()],
                    |row| row.get(0),
                )?;
                let next = per_root_max.get(&root).copied().unwrap_or(0).max(current_max) + 1;
                next
            } else {
                num
            };
            tx.execute(
                "UPDATE subagent_conversations SET project_id = NULL, number = ?2 WHERE conversation_id = ?1",
                params![conv_id.as_str(), assigned],
            )?;
            let entry = per_root_max.entry(root).or_insert(0);
            *entry = (*entry).max(assigned);
        } else {
            tx.execute(
                "UPDATE subagent_conversations SET project_id = NULL WHERE conversation_id = ?1",
                [conv_id.as_str()],
            )?;
        }
    }
    for (root, max_num) in per_root_max {
        tx.execute(
            "UPDATE conversations
             SET next_agent_number = MAX(next_agent_number, ?2)
             WHERE id = ?1",
            params![root.as_str(), max_num + 1],
        )?;
    }
    Ok(())
}

impl ControlService {
    /// Atomically creates a subagent conversation and its `subagent_conversations`
    /// metadata row in one transaction, verifying that the root conversation is
    /// active (present and unarchived) and that a subagent spawner has not ended.
    pub async fn create_subagent_conversation(
        &self,
        mut new: NewSubagentConversation,
    ) -> Result<SubagentCreation, StorageError> {
        self.call(move |connection, now| {
            let tx = connection.transaction()?;
            let in_pool = if let Some((ref pid, ref wf_id)) = new.expected_pool_workflow {
                let row: Option<(Option<String>, Option<i64>)> = tx
                    .query_row(
                        "SELECT pool_workflow_id, deleted_at FROM projects WHERE id = ?1",
                        [pid.as_str()],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                match row {
                    Some((Some(ref active_wf), None)) if active_wf == wf_id => true,
                    _ => return Ok(SubagentCreation::PoolChanged),
                }
            } else {
                // Guard conversation-mode spawns against racing with an Enable
                // Pool transition on the same project.
                if let Some(ref pid) = new.project_id {
                    let active_pool: Option<String> = tx
                        .query_row(
                            "SELECT pool_workflow_id FROM projects WHERE id = ?1 AND deleted_at IS NULL",
                            [pid.as_str()],
                            |row| row.get(0),
                        )
                        .optional()?
                        .flatten();
                    if active_pool.is_some() {
                        return Ok(SubagentCreation::PoolChanged);
                    }
                }
                false
            };

            if !delegation::admits(&tx, &new.dispatch, &new.owner)? {
                return Ok(SubagentCreation::SpawnerEnded);
            }
            if let Some((live, limit)) = delegation::at_limit(&tx, &new.owner, new.max_live)? {
                return Ok(SubagentCreation::LimitReached { live, limit });
            }

            // Check root availability: outside pool mode, root must exist and be
            // unarchived; inside pool mode, if the inherited root was deleted,
            // leave root_conversation_id as NULL so shared pool workers can
            // still spawn.
            if let Some(ref root_id) = new.root_conversation_id {
                let root_archived: Option<Option<i64>> = tx
                    .query_row(
                        "SELECT archived_at FROM conversations WHERE id = ?1",
                        [root_id.as_str()],
                        |row| row.get(0),
                    )
                    .optional()?;
                if in_pool {
                    if root_archived.is_none() {
                        new.root_conversation_id = None;
                    }
                } else if !matches!(root_archived, Some(None)) {
                    return Ok(SubagentCreation::RootUnavailable);
                }
            } else if !in_pool {
                return Ok(SubagentCreation::RootUnavailable);
            }

            let number = allocate_agent_number(
                &tx,
                new.project_id.as_ref(),
                new.root_conversation_id.as_ref(),
            )?;
            let target = TargetColumns::of(&new.target);
            let (workflow_kind, workflow_id, workflow_worktree) = workflow_columns(&new.workflow);
            let title_origin = if new.title.is_empty() { "placeholder" } else { "message" };
            let now_ms = now.as_millisecond();
            let model_json = new.model.as_ref().map(to_json);

            tx.execute(
                "INSERT INTO conversations (
                    id, user_id, workspace_id, title, title_origin, archived_at, pinned, sort_order,
                    read_revision, unread_revision, unread_failed,
                    target_kind, target_device_id, target_path, target_project_id,
                    target_worktree_name, target_worktree_path,
                    context_version, model, workflow_kind, workflow_id, workflow_worktree,
                    created_at, updated_at, devices_revision
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, NULL, 0, 0,
                    0, 0, 0,
                    ?6, ?7, ?8, ?9,
                    ?10, ?11,
                    0, ?12, ?13, ?14, ?15,
                    ?16, ?16, 0
                 )",
                params![
                    new.id.as_str(),
                    new.owner.as_str(),
                    new.workspace.as_str(),
                    new.title,
                    title_origin,
                    target.kind,
                    target.device,
                    target.path,
                    target.project,
                    target.worktree_name,
                    target.worktree_path,
                    model_json,
                    workflow_kind,
                    workflow_id,
                    workflow_worktree,
                    now_ms,
                ],
            )?;

            tx.execute(
                "INSERT INTO subagent_conversations (
                    conversation_id, root_conversation_id, private_parent_id,
                    project_id, workflow_id, number, private_origin, forked_from_number,
                    profile, can_spawn, web_search, context_limit, instructions,
                    round, started_at, ended_at, outcome, error
                 ) VALUES (
                    ?1, ?2, ?3,
                    ?4, ?5, ?6, ?7, ?8,
                    ?9, ?10, ?11, ?12, ?13,
                    1, ?14, NULL, NULL, NULL
                 )",
                params![
                    new.id.as_str(),
                    new.root_conversation_id.as_ref().map(ConversationId::as_str),
                    new.dispatch.caller.conversation.as_str(),
                    new.project_id.as_ref().map(ProjectId::as_str),
                    new.workflow_id.as_deref(),
                    i64::try_from(number).unwrap_or(i64::MAX),
                    new.dispatch.caller.origin.as_ref().map(BlockId::as_str),
                    new.forked_from_number.and_then(|n| i64::try_from(n).ok()),
                    new.profile.as_deref(),
                    i64::from(new.can_spawn),
                    i64::from(new.web_search),
                    new.context_limit.and_then(|n| i64::try_from(n).ok()),
                    new.instructions.as_deref(),
                    now_ms,
                ],
            )?;

            delegation::record_dispatch(&tx, &new.id, 1, number, &new.dispatch)?;
            inherit_devices(&tx, &new.dispatch.caller.conversation, &new.id, now)?;

            let subagent = subagent_by_id_in(&tx, &new.id)?.ok_or_else(|| StorageError::Corrupt {
                table: TABLE,
                column: "conversation_id",
                reason: "subagent row missing after insert".into(),
            })?;
            let record = super::conversation_index::conversation_by_id(&tx, &new.id)?.ok_or_else(|| {
                StorageError::Corrupt {
                    table: "conversations",
                    column: "id",
                    reason: "conversation row missing after subagent insert".into(),
                }
            })?;
            tx.commit()?;
            Ok(SubagentCreation::Created(record, subagent))
        })
        .await
    }

    /// Reads the `subagent_conversations` record for `id`, if `id` is a subagent.
    pub async fn subagent_conversation(
        &self,
        id: ConversationId,
    ) -> Result<Option<SubagentConversationRecord>, StorageError> {
        self.call(move |connection, _| subagent_by_id_in(connection, &id))
            .await
    }

    /// Updates a subagent conversation's target selection (used by `jush agent cwd`).
    pub async fn set_subagent_target(
        &self,
        id: ConversationId,
        target: Selection,
    ) -> Result<(), StorageError> {
        self.call(move |connection, now| {
            let cols = TargetColumns::of(&target);
            connection.execute(
                "UPDATE conversations
                 SET target_kind = ?2,
                     target_device_id = ?3,
                     target_path = ?4,
                     target_project_id = ?5,
                     target_worktree_name = ?6,
                     target_worktree_path = ?7,
                     updated_at = ?8
                 WHERE id = ?1",
                params![
                    id.as_str(),
                    cols.kind,
                    cols.device,
                    cols.path,
                    cols.project,
                    cols.worktree_name,
                    cols.worktree_path,
                    now.as_millisecond(),
                ],
            )?;
            Ok(())
        })
        .await
    }

    /// Lists all subagent conversations originating from `root_id`, ordered by `number`.
    pub async fn subagents_of_root(
        &self,
        root_id: ConversationId,
    ) -> Result<Vec<ListedSubagent>, StorageError> {
        self.call(move |connection, _| {
            listed_in(connection, "sc.root_conversation_id = ?1 ORDER BY sc.number", [root_id.as_str()])
        })
        .await
    }

    /// Whether any subagent, running or ended, originates from `root_id`.
    pub async fn root_has_subagents(&self, root_id: ConversationId) -> Result<bool, StorageError> {
        self.call(move |connection, _| {
            Ok(connection
                .prepare_cached("SELECT EXISTS (SELECT 1 FROM subagent_conversations WHERE root_conversation_id = ?1)")?
                .query_row([root_id.as_str()], |row| row.get(0))?)
        })
        .await
    }

    /// Those of `among` that belong to `project_id`: its own conversations and
    /// its subagents, running or ended.
    pub async fn project_members_among(
        &self,
        project_id: ProjectId,
        among: BTreeSet<ConversationId>,
    ) -> Result<Vec<ConversationId>, StorageError> {
        self.read(move |connection, _| {
            let mut statement = connection.prepare_cached(
                "SELECT COALESCE(
                    (SELECT project_id FROM subagent_conversations WHERE conversation_id = ?1),
                    (SELECT target_project_id FROM conversations WHERE id = ?1)
                 ) IS ?2",
            )?;
            let mut members = Vec::new();
            for id in among {
                if statement.query_row(params![id.as_str(), project_id.as_str()], |row| row.get(0))? {
                    members.push(id);
                }
            }
            Ok(members)
        })
        .await
    }

    /// Whether `project_id` has any worker, running or ended, of `workflow_id`.
    pub async fn pool_has_workers(
        &self,
        project_id: ProjectId,
        workflow_id: String,
    ) -> Result<bool, StorageError> {
        self.call(move |connection, _| {
            Ok(connection
                .prepare_cached(
                    "SELECT EXISTS (SELECT 1 FROM subagent_conversations WHERE project_id = ?1 AND workflow_id = ?2)",
                )?
                .query_row(params![project_id.as_str(), workflow_id], |row| row.get(0))?)
        })
        .await
    }

    /// The subagents archived with the conversation `root`, the last first.
    pub async fn subagents_archived_with(&self, root: ConversationId) -> Result<Vec<ConversationId>, StorageError> {
        self.call(move |connection, _| {
            connection
                .prepare_cached(&format!("{OWN_SUBAGENTS} ORDER BY sc.number DESC"))?
                .query_map([root.as_str()], |row| row.get::<_, String>(0))?
                .map(|id| decode(TABLE, "conversation_id", ConversationId::try_from(id?)))
                .collect()
        })
        .await
    }

    /// Looks up a subagent conversation under `root_id` by its 1-based `number`.
    pub async fn subagent_by_root_number(
        &self,
        root_id: ConversationId,
        number: u64,
    ) -> Result<Option<(SubagentConversationRecord, ConversationRecord)>, StorageError> {
        self.call(move |connection, _| {
            let Some(sub) = connection
                .prepare_cached(&format!(
                    "SELECT * FROM {MEMBERS}
                     WHERE root_conversation_id = ?1 AND number = ?2"
                ))?
                .query_row(
                    params![root_id.as_str(), i64::try_from(number).unwrap_or(i64::MAX)],
                    |row| Ok(subagent_row(row)),
                )
                .optional()?
                .transpose()?
            else {
                return Ok(None);
            };
            let Some(conv) = super::conversation_index::conversation_by_id(connection, &sub.conversation_id)? else {
                return Ok(None);
            };
            Ok(Some((sub, conv)))
        })
        .await
    }

    /// Lists all subagent conversations directly spawned by `spawner_id`,
    /// ordered by `number` (used when viewing a middle subagent's own page).
    pub async fn subagents_of_spawner(
        &self,
        spawner_id: ConversationId,
    ) -> Result<Vec<ListedSubagent>, StorageError> {
        self.call(move |connection, _| {
            listed_in(connection, "sc.private_parent_id = ?1 ORDER BY sc.number", [spawner_id.as_str()])
        })
        .await
    }

    /// Lists all currently running (`ended_at IS NULL`) subagents owned by `user_id`.
    pub async fn live_subagents_for_user(
        &self,
        user_id: UserId,
    ) -> Result<Vec<SubagentConversationRecord>, StorageError> {
        self.call(move |connection, _| {
            let mut stmt = connection.prepare(&format!(
                "SELECT sc.* FROM {MEMBERS} sc
                 JOIN conversations c ON c.id = sc.conversation_id
                 WHERE c.user_id = ?1 AND sc.ended_at IS NULL"
            ))?;
            let mut rows = stmt.query([user_id.as_str()])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                out.push(subagent_row(row)?);
            }
            Ok(out)
        })
        .await
    }

    /// Counts currently running subagent conversations owned by `user_id`.
    pub async fn running_subagent_count_for_user(&self, user_id: UserId) -> Result<usize, StorageError> {
        self.call(move |connection, _| {
            let count: i64 = connection.query_row(
                "SELECT COUNT(*) FROM subagent_conversations sc
                 JOIN conversations c ON c.id = sc.conversation_id
                 WHERE c.user_id = ?1 AND sc.ended_at IS NULL",
                [user_id.as_str()],
                |row| row.get(0),
            )?;
            Ok(usize::try_from(count).unwrap_or(0))
        })
        .await
    }

    /// Lists currently running subagents directly spawned by `spawner_id`.
    pub async fn live_children_of_spawner(
        &self,
        spawner_id: ConversationId,
    ) -> Result<Vec<SubagentConversationRecord>, StorageError> {
        self.call(move |connection, _| {
            let mut stmt = connection.prepare_cached(&format!(
                "SELECT * FROM {MEMBERS}
                 WHERE caller_id = ?1 AND source != 'unproven' AND ended_at IS NULL
                   AND caller_round IS (SELECT round FROM subagent_conversations WHERE conversation_id = ?1 AND ended_at IS NULL)
                 ORDER BY number ASC"
            ))?;
            let mut rows = stmt.query([spawner_id.as_str()])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                out.push(subagent_row(row)?);
            }
            Ok(out)
        })
        .await
    }

    /// Lists currently running subagents whose `root_conversation_id = root_id`.
    pub async fn live_children_of_root(
        &self,
        root_id: ConversationId,
    ) -> Result<Vec<SubagentConversationRecord>, StorageError> {
        self.call(move |connection, _| {
            let mut stmt = connection.prepare_cached(&format!(
                "SELECT * FROM {MEMBERS}
                 WHERE root_conversation_id = ?1 AND ended_at IS NULL
                 ORDER BY number ASC"
            ))?;
            let mut rows = stmt.query([root_id.as_str()])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                out.push(subagent_row(row)?);
            }
            Ok(out)
        })
        .await
    }

    /// Lists all subagent conversations matching `(project_id, workflow_id)`,
    /// ordered by 1-based `number` ascending. Used for project worker pool
    /// listings and metadata (`poolAgents`).
    pub async fn subagents_for_project_workflow(
        &self,
        project_id: ProjectId,
        workflow_id: String,
    ) -> Result<Vec<ListedSubagent>, StorageError> {
        self.call(move |connection, _| {
            listed_in(
                connection,
                "sc.project_id = ?1 AND sc.workflow_id = ?2 ORDER BY sc.number, sc.started_at",
                params![project_id.as_str(), workflow_id],
            )
        })
        .await
    }

    /// The workers of `project_id`'s pool `workflow_id` that run, and those
    /// numbered in `named`, by number.
    pub async fn pool_workers_shown(
        &self,
        project_id: ProjectId,
        workflow_id: String,
        named: BTreeSet<u64>,
    ) -> Result<Vec<ListedSubagent>, StorageError> {
        self.read(move |connection, _| {
            let mut shown = listed_in(
                connection,
                "sc.project_id = ?1 AND sc.workflow_id = ?2 AND sc.ended_at IS NULL",
                params![project_id.as_str(), workflow_id],
            )?;
            for number in named {
                // A number past SQLite's integers is no worker's.
                let Ok(number) = i64::try_from(number) else { continue };
                // The `+` keeps the workflow's index out, by which SQLite
                // would walk every ended worker for one number.
                shown.extend(listed_in(
                    connection,
                    "sc.project_id = ?1 AND sc.number = ?3 AND +sc.workflow_id = ?2 AND sc.ended_at IS NOT NULL",
                    params![project_id.as_str(), workflow_id, number],
                )?);
            }
            shown.sort_by_key(|row| (row.subagent.number, row.subagent.started_at));
            Ok(shown)
        })
        .await
    }

    /// Running subagent counts grouped by `(project_id, workflow_id)` across
    /// every non-deleted project of `owner`, in one SQL query.
    pub async fn running_subagents_by_project_workflow(
        &self,
        owner: UserId,
    ) -> Result<HashMap<ProjectId, Vec<(Option<String>, u32)>>, StorageError> {
        self.call(move |connection, _| {
            let mut out: HashMap<ProjectId, Vec<(Option<String>, u32)>> = HashMap::new();
            let mut stmt = connection.prepare_cached(
                "SELECT sc.project_id, sc.workflow_id, COUNT(*)
                 FROM subagent_conversations sc
                 JOIN projects p ON p.id = sc.project_id
                 WHERE p.user_id = ?1
                   AND p.deleted_at IS NULL
                   AND sc.ended_at IS NULL
                 GROUP BY sc.project_id, sc.workflow_id",
            )?;
            let mut rows = stmt.query([owner.as_str()])?;
            while let Some(row) = rows.next()? {
                let pid = decode(
                    TABLE,
                    "project_id",
                    ProjectId::try_from(row.get::<_, String>(0)?),
                )?;
                let wf_id: Option<String> = row.get(1)?;
                let count = u32::try_from(row.get::<_, i64>(2)?).unwrap_or(u32::MAX);
                out.entry(pid).or_default().push((wf_id, count));
            }
            Ok(out)
        })
        .await
    }

    /// Looks up a pool worker in `(project_id, workflow_id)` by its 1-based
    /// `number`. Prefers a running row, then most recently started, so even
    /// after merging two projects with overlapping historical numbers lookup is
    /// deterministic.
    pub async fn subagent_by_project_workflow_number(
        &self,
        project_id: ProjectId,
        workflow_id: String,
        number: u64,
    ) -> Result<Option<(SubagentConversationRecord, ConversationRecord)>, StorageError> {
        self.call(move |connection, _| {
            let sub = connection
                .prepare_cached(&format!(
                    "SELECT * FROM {MEMBERS}
                     WHERE project_id = ?1 AND workflow_id = ?2 AND number = ?3
                     ORDER BY (ended_at IS NULL) DESC, started_at DESC, conversation_id ASC
                     LIMIT 1"
                ))?
                .query_row(
                    params![
                        project_id.as_str(),
                        workflow_id,
                        i64::try_from(number).unwrap_or(i64::MAX),
                    ],
                    |row| Ok(subagent_row(row)),
                )
                .optional()?
                .transpose()?;
            let Some(sub) = sub else {
                return Ok(None);
            };
            let Some(conv) =
                super::conversation_index::conversation_by_id(connection, &sub.conversation_id)?
            else {
                return Ok(None);
            };
            Ok(Some((sub, conv)))
        })
        .await
    }

    /// Looks up a pool worker in `(project_id, workflow_id)` by conversation id.
    pub async fn subagent_by_project_workflow_id(
        &self,
        project_id: ProjectId,
        workflow_id: String,
        conversation_id: ConversationId,
    ) -> Result<Option<(SubagentConversationRecord, ConversationRecord)>, StorageError> {
        self.call(move |connection, _| {
            let sub = connection
                .prepare_cached(&format!(
                    "SELECT * FROM {MEMBERS}
                     WHERE project_id = ?1 AND workflow_id = ?2 AND conversation_id = ?3"
                ))?
                .query_row(
                    params![project_id.as_str(), workflow_id, conversation_id.as_str()],
                    |row| Ok(subagent_row(row)),
                )
                .optional()?
                .transpose()?;
            let Some(sub) = sub else {
                return Ok(None);
            };
            let Some(conv) =
                super::conversation_index::conversation_by_id(connection, &sub.conversation_id)?
            else {
                return Ok(None);
            };
            Ok(Some((sub, conv)))
        })
        .await
    }

    /// Lists all currently running subagent conversations owned by `project_id`,
    /// ordered by `number DESC` (for orderly shutdown on pool switch/leave or
    /// project deletion).
    pub async fn running_subagents_for_project(
        &self,
        project_id: ProjectId,
    ) -> Result<Vec<ListedSubagent>, StorageError> {
        self.call(move |connection, _| {
            listed_in(
                connection,
                "sc.project_id = ?1 AND sc.ended_at IS NULL ORDER BY sc.number DESC, sc.started_at DESC",
                [project_id.as_str()],
            )
        })
        .await
    }

    /// Returns `(running_ids, history_count)` for every non-deleted project of
    /// `owner` that currently has an active `pool_workflow_id`.
    pub async fn pool_overview_for_user(
        &self,
        owner: UserId,
    ) -> Result<HashMap<ProjectId, (Vec<ConversationId>, u32)>, StorageError> {
        self.call(move |connection, _| {
            let mut out: HashMap<ProjectId, (Vec<ConversationId>, u32)> = HashMap::new();
            let project = |id: String| decode(TABLE, "project_id", ProjectId::try_from(id));
            // The ended ones are counted in the index alone: a pool keeps
            // every worker it ever had.
            let mut statement = connection.prepare_cached(
                "SELECT p.id, (SELECT count(*) FROM subagent_conversations sc
                               WHERE sc.project_id = p.id AND sc.workflow_id = p.pool_workflow_id
                                 AND sc.ended_at IS NOT NULL)
                 FROM projects p
                 WHERE p.user_id = ?1 AND p.deleted_at IS NULL AND p.pool_workflow_id IS NOT NULL",
            )?;
            let mut rows = statement.query([owner.as_str()])?;
            while let Some(row) = rows.next()? {
                let ended = u32::try_from(row.get::<_, i64>(1)?).unwrap_or(u32::MAX);
                out.insert(project(row.get(0)?)?, (Vec::new(), ended));
            }
            let mut statement = connection.prepare_cached(
                "SELECT sc.project_id, sc.conversation_id
                 FROM projects p
                 JOIN subagent_conversations sc
                   ON sc.project_id = p.id AND sc.workflow_id = p.pool_workflow_id AND sc.ended_at IS NULL
                 WHERE p.user_id = ?1 AND p.deleted_at IS NULL",
            )?;
            let mut rows = statement.query([owner.as_str()])?;
            while let Some(row) = rows.next()? {
                let id = ConversationId::try_from(row.get::<_, String>(1)?);
                out.entry(project(row.get(0)?)?)
                    .or_default()
                    .0
                    .push(decode(TABLE, "conversation_id", id)?);
            }
            Ok(out)
        })
        .await
    }

    /// Computes nesting depth of `id` by walking `private_parent_id` up
    /// to a top-level conversation (depth 0 for top-level, 1 for direct child, etc.).
    pub async fn subagent_depth(&self, id: ConversationId) -> Result<usize, StorageError> {
        self.call(move |connection, _| {
            let mut depth = 0usize;
            let mut current = id;
            let mut visited = HashSet::new();
            while visited.insert(current.clone()) {
                let Some(sub) = subagent_by_id_in(connection, &current)? else {
                    break;
                };
                depth += 1;
                let Some(spawner) = sub.private_parent_id else {
                    break;
                };
                current = spawner;
            }
            Ok(depth)
        })
        .await
    }

    /// Reopens a finished subagent conversation for a new round (bumping `round`,
    /// clearing `ended_at/outcome/error`, updating setup and model), checking
    /// `update.expected_pool` inside the same transaction when supplied. The
    /// schedules of one that was stopped count from now.
    pub async fn reopen_subagent_conversation(
        &self,
        observed: RoundId,
        opening: Opening,
        update: SubagentSetupUpdate,
    ) -> Result<ReopenSubagent, StorageError> {
        self.call(move |connection, now| {
            let tx = connection.transaction()?;
            let id = observed.conversation;
            let Some(previous) = subagent_by_id_in(&tx, &id)? else {
                return Ok(ReopenSubagent::NotEnded);
            };
            if previous.is_running() || previous.round != observed.round {
                return Ok(ReopenSubagent::NotEnded);
            }
            if let Some((ref pid, ref expected_wf)) = update.expected_pool {
                let row: Option<(Option<String>, Option<i64>)> = tx
                    .query_row(
                        "SELECT pool_workflow_id, deleted_at FROM projects WHERE id = ?1",
                        [pid.as_str()],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                let matches = match (expected_wf, row) {
                    (Some(wf), Some((Some(ref active_wf), None))) => active_wf == wf,
                    (None, Some((None, _))) | (None, Some((_, Some(_)))) | (None, None) => true,
                    _ => false,
                };
                if !matches {
                    return Ok(ReopenSubagent::PoolChanged);
                }
            }
            let now_ms = now.as_millisecond();
            if let Some(refusal) = delegation::open_in(&tx, &previous, &opening)? {
                return Ok(refusal);
            }
            if previous.outcome == Some(SubagentOutcome::Aborted) {
                count_from_now_in(&tx, &id, now)?;
            }
            let changed = tx.execute(
                "UPDATE subagent_conversations
                 SET ended_at = NULL,
                     outcome = NULL,
                     error = NULL,
                     round = round + 1,
                     started_at = ?2,
                     profile = ?3,
                     can_spawn = ?4,
                     web_search = ?5,
                     context_limit = ?6,
                     instructions = ?7
                 WHERE conversation_id = ?1 AND ended_at IS NOT NULL",
                params![
                    id.as_str(),
                    now_ms,
                    update.profile.as_deref(),
                    i64::from(update.can_spawn),
                    i64::from(update.web_search),
                    update.context_limit.and_then(|n| i64::try_from(n).ok()),
                    update.instructions.as_deref(),
                ],
            )?;
            if changed == 0 {
                return Ok(ReopenSubagent::NotEnded);
            }
            delegation::release_chain(&tx, previous.id())?;
            if let Some(model) = &update.model {
                tx.execute(
                    "UPDATE conversations SET model = ?2, updated_at = ?3 WHERE id = ?1",
                    params![id.as_str(), to_json(model), now_ms],
                )?;
            }
            let Some(updated) = subagent_by_id_in(&tx, &id)? else {
                return Ok(ReopenSubagent::NotEnded);
            };
            tx.commit()?;
            Ok(ReopenSubagent::Reopened(updated))
        })
        .await
    }

    /// Updates a subagent's live profile setup and model selection without
    /// changing its running/ended state.
    pub async fn update_subagent_setup(
        &self,
        id: ConversationId,
        update: SubagentSetupUpdate,
    ) -> Result<(), StorageError> {
        self.call(move |connection, now| {
            let tx = connection.transaction()?;
            tx.execute(
                "UPDATE subagent_conversations
                 SET profile = ?2,
                     can_spawn = ?3,
                     web_search = ?4,
                     context_limit = ?5,
                     instructions = ?6
                 WHERE conversation_id = ?1",
                params![
                    id.as_str(),
                    update.profile.as_deref(),
                    i64::from(update.can_spawn),
                    i64::from(update.web_search),
                    update.context_limit.and_then(|n| i64::try_from(n).ok()),
                    update.instructions.as_deref(),
                ],
            )?;
            if let Some(model) = &update.model {
                tx.execute(
                    "UPDATE conversations SET model = ?2, updated_at = ?3 WHERE id = ?1",
                    params![id.as_str(), to_json(model), now.as_millisecond()],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Lists all subagent conversation IDs directly or indirectly owned by
    /// `root_id` (used when deleting a non-pool conversation).
    pub async fn root_subagent_ids(&self, root_id: ConversationId) -> Result<Vec<ConversationId>, StorageError> {
        self.call(move |connection, _| {
            let mut stmt = connection.prepare_cached(
                "SELECT conversation_id FROM subagent_conversations WHERE root_conversation_id = ?1 ORDER BY number DESC",
            )?;
            let mut rows = stmt.query([root_id.as_str()])?;
            let mut ids = Vec::new();
            while let Some(row) = rows.next()? {
                ids.push(decode(
                    TABLE,
                    "conversation_id",
                    ConversationId::try_from(row.get::<_, String>(0)?),
                )?);
            }
            Ok(ids)
        })
        .await
    }

}
