//! A member's home, settings and current status. Its private parent and
//! branch never change on a loan. The current assignment is a projection of
//! the round that `delegation` admitted, not a second copy of its address.

use std::collections::{BTreeSet, HashMap, HashSet};

use jush_shared_types::{BlockId, ModelSelection, Timestamp, WorkflowChoice};
use jush_web_api_protocol::ids::{ConversationId, ProjectId, UserId, WorkspaceId};
use jush_web_api_protocol::projects::PoolOutcome;
use rusqlite::{Connection, OptionalExtension, Params, Row, Transaction, params};

use super::StorageError;
use super::columns::{decode, json, to_json, workflow_columns};
use super::control::ControlService;
use super::delegation::{self, Assignments, Caller, Dispatch, Opening, RoundId};
use super::conversation_index::{ConversationRecord, RoleStamp, TargetColumns, inherit_devices, target_row, title_row};
use super::schedules::count_from_now_in;
use super::selection::Selection;

const TABLE: &str = "subagent_conversations";

pub(crate) const MEMBERS: &str = "(SELECT sc.*, r.caller_id, r.caller_round, r.origin, r.source, r.first_input
    FROM members sc LEFT JOIN subagent_rounds r ON r.conversation_id = sc.conversation_id
      AND sc.started_at IS NOT NULL AND r.round = sc.round)";

// Device access and the pages told when that access changes stop at the
// same private root. The two expressions are column names or parameters.
fn private_parents(parent: &str, root: &str) -> String {
    format!("WITH RECURSIVE parents(id) AS (
        SELECT {parent} UNION
        SELECT s.private_parent_id FROM subagent_conversations s JOIN parents p ON s.conversation_id = p.id
        WHERE p.id != {root}
      ) SELECT id FROM parents WHERE id IS NOT NULL")
}

/// An enrollment cuts off the worker and its private team. The starting
/// point can be a middle member, so queries that require an actual root
/// also check `private_root` on the matching rows. Both cross joins keep
/// the branch first: a large family elsewhere can otherwise make SQLite
/// scan all members at each step instead of using the parent index.
pub(crate) const OWN_SUBAGENTS: &str = "WITH RECURSIVE branch(id) AS (
    SELECT ?1 UNION SELECT m.conversation_id FROM branch b CROSS JOIN members m
      WHERE m.private_parent_id = b.id AND NOT m.enrolled
  ) SELECT sc.conversation_id FROM branch b CROSS JOIN subagent_conversations sc
    WHERE sc.conversation_id = b.id AND sc.conversation_id != ?1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeKind {
    Native,
    Adopted,
    Independent,
    Unproven,
}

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
    pub role: RoleStamp,
    pub home: HomeKind,
    /// The nearest enrolled ancestor or the top-level conversation.
    pub private_root: Option<ConversationId>,
    pub own_model: Option<ModelSelection>,
    pub private_profile: Option<String>,
    pub private_workflow: Option<String>,
    pub default_profile: Option<String>,
    pub enrolled: bool,
    pub stopped: bool,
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
    pub started_at: Option<Timestamp>,
    pub ended_at: Option<Timestamp>,
    pub outcome: Option<SubagentOutcome>,
    pub error: Option<String>,
}

impl SubagentConversationRecord {
    pub fn kind(&self) -> jush_shared_types::AgentRoleKind {
        use jush_shared_types::AgentRoleKind;
        if self.enrolled { AgentRoleKind::PoolWorker } else { AgentRoleKind::Subagent }
    }

    pub fn membership(&self) -> delegation::Membership {
        if self.enrolled && let (Some(project), Some(workflow)) = (&self.project_id, &self.workflow_id) {
            return delegation::Membership::Pool(project.clone(), workflow.clone());
        }
        delegation::Membership::Private
    }

    pub fn id(&self) -> RoundId {
        RoundId { conversation: self.conversation_id.clone(), round: self.round }
    }

    pub fn reply_address(&self) -> jush_agent_store::ReplyAddress {
        jush_agent_store::ReplyAddress { round: self.round, generation: self.role.reply_generation }
    }

    pub fn replies(&self) -> jush_agent_store::ReplyScope {
        use jush_agent_store::ReplyScope;
        if self.started_at.is_none() || self.unproven || self.stopped { return ReplyScope::Closed }
        ReplyScope::Assignment(self.reply_address())
    }

    pub fn caller_id(&self) -> Option<&ConversationId> {
        self.caller.as_ref().map(|caller| &caller.conversation)
    }

    pub fn is_running(&self) -> bool {
        self.started_at.is_some() && self.ended_at.is_none()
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

/// Outcome of [`Assignments::create_subagent_conversation`].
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
    /// Optional global `max_live` cap checked atomically in the transaction.
    pub max_live: Option<usize>,
    pub forked_from_number: Option<u64>,
    pub profile: Option<String>,
    pub can_spawn: bool,
    pub web_search: bool,
    pub context_limit: Option<u64>,
    pub instructions: Option<String>,
}

/// Settings selected by a new dispatch or a live profile refresh.
#[derive(Debug, Clone)]
pub struct SubagentSetupUpdate {
    pub profile: Option<String>,
    pub can_spawn: bool,
    pub web_search: bool,
    pub context_limit: Option<u64>,
    pub instructions: Option<String>,
    pub model: Option<ModelSelection>,
}

/// Outcome of `Assignments::reopen_subagent_conversation`.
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
        unproven: row.get::<_, Option<String>>("source")?.as_deref() == Some("unproven"),
        role: RoleStamp::read(row)?,
        home: match row.get::<_, String>("home_kind")?.as_str() {
            "native" => HomeKind::Native,
            "adopted" => HomeKind::Adopted,
            "independent" => HomeKind::Independent,
            "unproven" => HomeKind::Unproven,
            _ => return Err(StorageError::Corrupt { table: TABLE, column: "home_kind", reason: "unknown home".into() }),
        },
        own_model: row.get::<_, Option<String>>("own_model")?.map(|m| json(TABLE, "own_model", &m)).transpose()?,
        private_profile: row.get("private_profile")?,
        private_workflow: row.get("workflow_id")?,
        default_profile: row.get("default_profile")?,
        enrolled: row.get("enrolled")?,
        private_root: row.get::<_, Option<String>>("private_root")?
            .map(|id| decode(TABLE, "private_root", ConversationId::try_from(id))).transpose()?,
        stopped: row.get("stopped")?,
        first_input: row
            .get::<_, Option<String>>("first_input")?
            .map(|id| decode("subagent_rounds", "first_input", jush_shared_types::TurnId::try_from(id)))
            .transpose()?,
        project_id: row
            .get::<_, Option<String>>("project_id")?
            .map(|id| decode(TABLE, "project_id", ProjectId::try_from(id)))
            .transpose()?,
        workflow_id: row.get("effective_workflow_id")?,
        number: decode(TABLE, "number", u64::try_from(row.get::<_, i64>("number")?))?,
        forked_from_number: row
            .get::<_, Option<i64>>("forked_from_number")?
            .map(|n| decode(TABLE, "forked_from_number", u64::try_from(n)))
            .transpose()?,
        profile: row.get("effective_profile")?,
        can_spawn: row.get::<_, i64>("can_spawn")? != 0,
        web_search: row.get::<_, i64>("web_search")? != 0,
        context_limit: row
            .get::<_, Option<i64>>("context_limit")?
            .map(|n| decode(TABLE, "context_limit", u64::try_from(n)))
            .transpose()?,
        instructions: row.get("instructions")?,
        round: decode(TABLE, "round", u64::try_from(row.get::<_, i64>("round")?))?,
        started_at: row.get::<_, Option<i64>>("started_at")?
            .map(|ms| decode(TABLE, "started_at", Timestamp::from_millisecond(ms))).transpose()?,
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

pub(crate) fn live_in(connection: &Connection, user_id: &UserId) -> Result<Vec<SubagentConversationRecord>, StorageError> {
    live_members(connection, "JOIN conversations c ON c.id = sc.conversation_id WHERE c.user_id = ?1", user_id.as_str())
}

pub(crate) fn live_in_project(connection: &Connection, project: &ProjectId) -> Result<Vec<SubagentConversationRecord>, StorageError> {
    let mut live = live_members(connection, "WHERE sc.project_id = ?1", project.as_str())?;
    live.sort_by_key(|member| std::cmp::Reverse((member.number, member.started_at)));
    Ok(live)
}

fn live_members(connection: &Connection, scope: &str, id: &str) -> Result<Vec<SubagentConversationRecord>, StorageError> {
    let mut stmt = connection.prepare_cached(&format!(
        "SELECT sc.* FROM {MEMBERS} sc {scope} AND sc.started_at IS NOT NULL AND sc.ended_at IS NULL"
    ))?;
    let mut rows = stmt.query([id])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(subagent_row(row)?);
    }
    Ok(out)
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
    tx: &Transaction<'_>,
    source_project: &ProjectId,
    dest_project: &ProjectId,
    now: Timestamp,
) -> Result<(), StorageError> {
    if source_project == dest_project {
        return Ok(());
    }
    // Both sides keep explicit exceptions in the same workflow. Otherwise
    // only the side entering a different workflow needs a scope change.
    let pool = |id: &ProjectId| tx.query_row("SELECT pool_workflow_id FROM projects WHERE id = ?1",
        [id.as_str()], |row| row.get::<_, Option<String>>(0));
    let source = pool(source_project)?;
    let destination = pool(dest_project)?;
    if source != destination {
        match destination.as_deref() {
            Some(workflow) => { delegation::change_scope(tx, source_project, Some(workflow), false, now)?; }
            None => { delegation::change_scope(tx, dest_project, source.as_deref(), false, now)?; }
        }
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
    tx.execute("UPDATE projects SET next_agent_number = MAX(next_agent_number, ?2) WHERE id = ?1",
        params![dest_project.as_str(), source_next.max(source_max + 1)])?;
    super::board::merge_project_boards_in(tx, source_project, dest_project)?;
    Ok(())
}

/// Detaches subagents from a project row that is about to be deleted (e.g.
/// device home resolution or device revocation), advancing each affected root
/// conversation's `next_agent_number` so subsequent non-project spawns never
/// collide with detached rows.
pub(crate) fn detach_project_in(
    tx: &Transaction<'_>,
    project_id: &ProjectId,
    now: Timestamp,
) -> Result<(), StorageError> {
    delegation::change_scope(tx, project_id, None, true, now)?;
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

impl Assignments<'_> {
    /// Atomically creates a subagent conversation and its `subagent_conversations`
    /// metadata row in one transaction, verifying that the root conversation is
    /// active (present and unarchived) and that a subagent spawner has not ended.
    pub async fn create_subagent_conversation(
        &self,
        mut new: NewSubagentConversation,
    ) -> Result<SubagentCreation, StorageError> {
        self.0.call(move |connection, now| {
            let tx = connection.transaction()?;
            if let Some(refusal) = delegation::admit_spawn(&tx, &new)? {
                return Ok(refusal);
            }
            let in_pool = matches!(new.dispatch.scope, delegation::Membership::Pool(..));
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
                    home_kind, private_profile, own_model, started_at
                 ) VALUES (
                    ?1, ?2, ?3,
                    ?4, ?5, ?6, ?7, ?8,
                    ?9, ?10, ?11, ?12, ?13,
                    'native', ?9, ?15, ?14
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
                    now_ms, model_json,
                ],
            )?;
            tx.execute("UPDATE conversation_roles SET round = 1 WHERE conversation_id = ?1", [new.id.as_str()])?;
            if matches!(new.dispatch.scope, delegation::Membership::Pool(..)) {
                tx.execute("INSERT INTO pool_enrollments (conversation_id, profile) VALUES (?1, ?2)",
                    params![new.id.as_str(), new.profile])?;
            }

            delegation::record_dispatch(&tx, &new.id, 1, number, &new.dispatch, "spawn")?;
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
}

impl ControlService {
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

    /// A private assignment changes the roster of each ancestor, even when
    /// the intervening conversations have no live session on this shard.
    pub async fn private_ancestors(
        &self, parent: ConversationId, root: ConversationId,
    ) -> Result<Vec<ConversationId>, StorageError> {
        self.read(move |db, _| {
            let mut stmt = db.prepare_cached(&private_parents("?1", "?2"))?;
            stmt.query_map(params![parent.as_str(), root.as_str()], |row| row.get::<_, String>(0))?
                .map(|row| decode(TABLE, "private_parent_id", ConversationId::try_from(row?)))
                .collect()
        }).await
    }

    /// Resolves the live placements in one read, in the order the shard
    /// holds them. Walk up only as far as the private root: a shared worker's
    /// former parent cannot borrow the devices of its private children.
    pub async fn live_placements(
        &self,
        owner: UserId,
        ancestor: ConversationId,
        ids: Vec<ConversationId>,
    ) -> Result<Vec<Option<(SubagentConversationRecord, super::conversation_index::ExecutionTarget)>>, StorageError> {
        self.read(move |connection, _| {
            let parents = private_parents("sc.private_parent_id", "sc.private_root");
            let mut statement = connection.prepare_cached(&format!(
                "SELECT sc.*, c.target_kind, c.target_device_id, c.target_path,
                        c.target_project_id, c.target_worktree_name, c.target_worktree_path
                 FROM {MEMBERS} sc JOIN conversations c ON c.id = sc.conversation_id
                 WHERE sc.conversation_id = ?1 AND c.user_id = ?2 AND c.archived_at IS NULL
                   AND sc.started_at IS NOT NULL AND sc.ended_at IS NULL
                   AND NOT sc.enrolled AND sc.source != 'unproven' AND sc.private_root IS NOT NULL
                   AND (sc.private_root = ?3 OR ?3 IN ({parents}))"
            ))?;
            ids.iter().map(|id| {
                let mut rows = statement.query(params![id.as_str(), owner.as_str(), ancestor.as_str()])?;
                let Some(row) = rows.next()? else { return Ok(None) };
                let target = super::selection::execution_target(connection, &owner, id, &target_row(row)?)?;
                Ok(Some((subagent_row(row)?, target)))
            }).collect()
        }).await
    }

    /// One view for list and addressing. Shared workers are visible to
    /// pool peers; their private branches are not. Don't filter finished
    /// work before deciding whether a number is ambiguous.
    pub async fn visible_agents(
        &self, root: ConversationId, pool: Option<(ProjectId, String)>,
        number: Option<u64>, id: Option<ConversationId>,
    ) -> Result<Vec<ListedSubagent>, StorageError> {
        self.read(move |db, _| {
            let (project, workflow) = pool.unzip();
            listed_in(db, &format!("(sc.conversation_id IN ({OWN_SUBAGENTS}) OR
                    (sc.enrolled AND sc.project_id = ?2 AND sc.effective_workflow_id = ?3))
                   AND (?4 IS NULL OR sc.number = ?4) AND (?5 IS NULL OR sc.conversation_id = ?5)
                 ORDER BY sc.number, sc.conversation_id"),
                params![root.as_str(), project.as_ref().map(ProjectId::as_str), workflow,
                    number.map(super::columns::integer), id.as_ref().map(ConversationId::as_str)])
        }).await
    }

    /// Lists all subagent conversations originating from `root_id`, ordered by `number`.
    pub async fn subagents_of_root(
        &self,
        root_id: ConversationId,
    ) -> Result<Vec<ListedSubagent>, StorageError> {
        self.call(move |connection, _| {
            listed_in(connection, &format!(
                "sc.conversation_id IN ({OWN_SUBAGENTS}) AND sc.private_root = ?1 ORDER BY sc.number"
            ), [root_id.as_str()])
        })
        .await
    }

    /// Whether any subagent, running or ended, originates from `root_id`.
    pub async fn root_has_subagents(&self, root_id: ConversationId) -> Result<bool, StorageError> {
        self.call(move |connection, _| {
            // Every nonempty private branch has a direct child.
            Ok(connection
                .prepare_cached("SELECT EXISTS (SELECT 1 FROM members
                    WHERE private_parent_id = ?1 AND NOT enrolled AND private_root = ?1)")?
                .query_row([root_id.as_str()], |row| row.get(0))?)
        })
        .await
    }

    /// Those of `among` that are subagents of `root_id`, running or ended.
    pub async fn subagents_among(
        &self,
        root_id: ConversationId,
        among: BTreeSet<ConversationId>,
    ) -> Result<Vec<ConversationId>, StorageError> {
        self.read(move |connection, _| {
            let mut statement = connection.prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM members
                 WHERE conversation_id = ?1 AND private_root = ?2 AND NOT enrolled)",
            )?;
            let mut subagents = Vec::new();
            for id in among {
                if statement.query_row(params![id.as_str(), root_id.as_str()], |row| row.get(0))? {
                    subagents.push(id);
                }
            }
            Ok(subagents)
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
                    "SELECT EXISTS (SELECT 1 FROM members WHERE enrolled AND project_id = ?1 AND effective_workflow_id = ?2)",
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
            // Enrollment can separate a private root from the root that
            // assigned the number. Check the numbered candidates rather
            // than enumerating the whole branch to look up one member.
            let Some(sub) = connection
                .prepare_cached(&format!(
                    "SELECT * FROM {MEMBERS}
                     WHERE number = ?2 AND NOT enrolled AND private_root = ?1"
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
            listed_in(connection, "sc.private_parent_id = ?1 AND NOT sc.enrolled ORDER BY sc.number", [spawner_id.as_str()])
        })
        .await
    }

    /// Lists all currently running subagents owned by `user_id`.
    pub async fn live_subagents_for_user(
        &self,
        user_id: UserId,
    ) -> Result<Vec<SubagentConversationRecord>, StorageError> {
        self.call(move |connection, _| live_in(connection, &user_id)).await
    }

    /// Counts currently running subagent conversations owned by `user_id`.
    pub async fn running_subagent_count_for_user(&self, user_id: UserId) -> Result<usize, StorageError> {
        self.call(move |connection, _| {
            let count: i64 = connection.query_row(
                "SELECT COUNT(*) FROM subagent_conversations sc
                 JOIN conversations c ON c.id = sc.conversation_id
                 WHERE c.user_id = ?1 AND sc.started_at IS NOT NULL AND sc.ended_at IS NULL",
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
                 WHERE caller_id = ?1 AND source != 'unproven' AND started_at IS NOT NULL AND ended_at IS NULL
                   AND caller_round IS (SELECT round FROM members WHERE conversation_id = ?1 AND started_at IS NOT NULL AND ended_at IS NULL)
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

    /// Running private descendants up to, but not across, a pool enrollment.
    pub async fn live_children_of_root(
        &self,
        root_id: ConversationId,
    ) -> Result<Vec<SubagentConversationRecord>, StorageError> {
        self.call(move |connection, _| {
            let mut stmt = connection.prepare_cached(&format!(
                "SELECT * FROM {MEMBERS}
                 WHERE private_root = ?1 AND NOT enrolled AND started_at IS NOT NULL AND ended_at IS NULL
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
                "sc.enrolled AND sc.project_id = ?1 AND sc.effective_workflow_id = ?2 ORDER BY sc.number, sc.started_at",
                params![project_id.as_str(), workflow_id],
            )
        })
        .await
    }

    /// A bound cell follows its worker's current number, not the one the
    /// board saved. Include every match for each number shown so a numeric
    /// link cannot silently pick one of two workers after a merge.
    pub async fn pool_workers_shown(
        &self,
        project_id: ProjectId,
        workflow_id: String,
        numbers: BTreeSet<u64>,
        bound: BTreeSet<ConversationId>,
    ) -> Result<Vec<ListedSubagent>, StorageError> {
        self.read(move |connection, _| {
            listed_in(connection,
                "sc.enrolled AND sc.project_id = ?1 AND sc.effective_workflow_id = ?2
                   AND (sc.ended_at IS NULL OR sc.number IN (
                     SELECT value FROM json_each(?3)
                     UNION ALL SELECT number FROM members WHERE enrolled AND project_id = ?1
                       AND effective_workflow_id = ?2
                       AND (ended_at IS NULL OR conversation_id IN (SELECT value FROM json_each(?4)))
                   )) ORDER BY sc.number, sc.started_at",
                params![project_id.as_str(), workflow_id, to_json(&numbers), to_json(&bound)],
            )
        }).await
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
                "SELECT sc.project_id, sc.effective_workflow_id, COUNT(*)
                 FROM members sc
                 JOIN projects p ON p.id = sc.project_id
                 WHERE p.user_id = ?1
                   AND p.deleted_at IS NULL
                   AND sc.started_at IS NOT NULL AND sc.ended_at IS NULL
                 GROUP BY sc.project_id, sc.effective_workflow_id",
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
                     WHERE enrolled AND project_id = ?1 AND effective_workflow_id = ?2 AND conversation_id = ?3"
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

    /// Sidebar candidates include members still waiting for a first assignment.
    pub async fn unfinished_project_members(&self, project: ProjectId) -> Result<Vec<ConversationId>, StorageError> {
        self.read(move |db, _| {
            let mut stmt = db.prepare_cached("SELECT conversation_id FROM subagent_conversations
                WHERE project_id = ?1 AND ended_at IS NULL")?;
            stmt.query_map([project.as_str()], |row| row.get::<_, String>(0))?
                .map(|id| decode(TABLE, "conversation_id", ConversationId::try_from(id?)))
                .collect()
        }).await
    }

    /// Live assignments of this project, including its private members.
    pub async fn running_subagents_for_project(
        &self, project: ProjectId,
    ) -> Result<Vec<SubagentConversationRecord>, StorageError> {
        self.call(move |db, _| live_in_project(db, &project)).await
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
                "SELECT p.id, (SELECT count(*) FROM members sc
                               WHERE sc.project_id = p.id AND sc.enrolled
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
                 JOIN members sc
                   ON sc.project_id = p.id AND sc.enrolled AND sc.started_at IS NOT NULL AND sc.ended_at IS NULL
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
}

impl Assignments<'_> {
    /// Checks the observed round and the dispatch scope in the transaction
    /// that starts the next round. A fresh assignment takes new settings;
    /// replies and failure continuations use the assignment's own settings.
    pub async fn reopen_subagent_conversation(
        &self,
        observed: RoundId,
        opening: Opening,
    ) -> Result<ReopenSubagent, StorageError> {
        self.0.call(move |connection, now| {
            let tx = connection.transaction()?;
            let id = observed.conversation;
            let Some(previous) = subagent_by_id_in(&tx, &id)? else {
                return Ok(ReopenSubagent::NotEnded);
            };
            if previous.is_running() || previous.round != observed.round {
                return Ok(ReopenSubagent::NotEnded);
            }
            if let Some(refusal) = delegation::open_in(&tx, &previous, &opening)? {
                return Ok(refusal);
            }
            if previous.stopped {
                count_from_now_in(&tx, &id, now)?;
            }
            let new_work = match opening {
                Opening::Dispatch { .. } | Opening::Direct { .. } | Opening::Wake { .. } => true,
                Opening::Reply { .. } | Opening::AfterFailure { .. } => false,
            };
            tx.execute(
                "UPDATE conversation_roles SET round = round + 1, stopped = 0,
                        reply_generation = reply_generation + ?2 WHERE conversation_id = ?1",
                params![id.as_str(), new_work],
            )?;
            tx.execute(
                "UPDATE subagent_conversations SET ended_at = NULL, outcome = NULL, error = NULL, started_at = ?2
                  WHERE conversation_id = ?1",
                params![id.as_str(), now.as_millisecond()],
            )?;
            if new_work { super::wakes::revoke_replies(&tx, &id, "new_assignment")?; }
            delegation::release_chain(&tx, previous.id())?;
            if let Opening::Dispatch { update, .. } | Opening::Direct { update, .. }
                | Opening::Wake { update, .. } = opening
            {
                update_setup_in(&tx, &id, update, now)?;
            }
            let Some(updated) = subagent_by_id_in(&tx, &id)? else {
                return Ok(ReopenSubagent::NotEnded);
            };
            tx.commit()?;
            Ok(ReopenSubagent::Reopened(updated))
        })
        .await
    }

    /// Profile resolution can outlast the assignment that requested it.
    pub async fn refresh_setup(&self, observed: RoundId, update: SubagentSetupUpdate) -> Result<bool, StorageError> {
        self.0.call(move |connection, now| {
            let tx = connection.transaction()?;
            let id = &observed.conversation;
            if !subagent_by_id_in(&tx, id)?.is_some_and(|m| m.round == observed.round && m.is_running()) {
                return Ok(false);
            }
            update_setup_in(&tx, id, update, now)?;
            tx.commit()?;
            Ok(true)
        }).await
    }
}

pub(crate) fn update_setup_in(
    tx: &Transaction<'_>, id: &ConversationId, update: SubagentSetupUpdate, now: Timestamp,
) -> Result<(), StorageError> {
    tx.execute(
        "UPDATE subagent_conversations
            SET profile = ?2, can_spawn = ?3, web_search = ?4, context_limit = ?5, instructions = ?6
          WHERE conversation_id = ?1",
        params![
            id.as_str(), update.profile, update.can_spawn, update.web_search,
            update.context_limit.and_then(|n| i64::try_from(n).ok()), update.instructions,
        ],
    )?;
    if let Some(model) = &update.model {
        tx.execute(
            "UPDATE conversations SET model = ?2, updated_at = ?3 WHERE id = ?1",
            params![id.as_str(), to_json(model), now.as_millisecond()],
        )?;
    }
    Ok(())
}

impl ControlService {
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
