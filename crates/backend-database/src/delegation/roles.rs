//! Changing a binding is not an assignment. A plan describes exactly the
//! branch the shard must reserve. Rebuild it under the write transaction:
//! neither profile resolution nor opening a saved session holds a DB lock.
//!
//!     independent <---- home ----> private parent
//!           |                           |
//!           +----- pool enrollment -----+
//!
//! The pool switch and deletion use the same return and reparent operations
//! as an explicit transfer. They never recover ownership from a borrower.

use std::collections::{HashSet, VecDeque};

use jush_shared_types::{BlockId, Timestamp, TurnId, WorkflowChoice};
use jush_web_api_protocol::ids::{ConversationId, ProjectId, UserId};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use jush_shared_types::{AgentMoved as Moved, AgentRoleKind as Kind, MoveRef as Reference, MoveTo as Destination};

use super::{Assignments, Invocation, Member, release_chain};
use crate::StorageError;
use crate::columns::{decode, integer, json, to_json};
use crate::conversation_index::{ConversationRecord, conversation_by_id};
use crate::projects::{ProjectRecord, project_by_id};
use crate::selection::Selection;
use crate::subagent_conversations::{
    HomeKind, SubagentSetupUpdate, allocate_agent_number, subagent_by_id_in, update_setup_in,
};

#[derive(Debug, thiserror::Error)]
pub enum Refusal {
    #[error("role_unavailable: this job cannot change that binding")]
    Unavailable,
    #[error("role_changed: read the conversation and destination references again")]
    Changed,
    #[error("role_busy: the conversation or its private branch still has work")]
    Busy,
    #[error("role_invalid: {0}")]
    Invalid(&'static str),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

impl From<rusqlite::Error> for Refusal {
    fn from(error: rusqlite::Error) -> Self { Self::Storage(error.into()) }
}

#[derive(Debug, Clone)]
pub struct Request {
    pub owner: UserId,
    pub actor: ConversationId,
    pub invocation: Invocation,
    pub turn: TurnId,
    pub subject: Reference,
    pub destination: Destination,
    pub resumed: bool,
}

impl Request {
    fn arguments(&self) -> String { to_json(&(&self.subject, &self.destination)) }
}

pub enum Prepared {
    Replay(Moved),
    Apply(Plan),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Edge {
    id: ConversationId,
    parent: ConversationId,
    depth: usize,
    shared: bool,
    adopted: bool,
    revision: i64,
    round: i64,
}

pub struct Plan {
    request: Request,
    pub actor: ConversationRecord,
    pub subject: ConversationRecord,
    pub parent: Option<ConversationRecord>,
    pub changed: bool,
    pool: Option<String>,
    settings: jush_web_api_protocol::subagents::SubagentSettings,
    branch: Vec<Edge>,
    prior: Vec<ConversationId>,
    destination_path: Vec<ConversationId>,
}

impl Plan {
    pub fn destination(&self) -> &Destination { &self.request.destination }

    /// Shared descendants keep their jobs, including jobs for other trees.
    pub fn affected(&self) -> impl Iterator<Item = &ConversationId> {
        std::iter::once(&self.subject.id).chain(self.branch.iter().filter(|edge| !edge.shared).map(|edge| &edge.id))
    }

    pub fn refresh(&self) -> impl Iterator<Item = &ConversationId> {
        std::iter::once(&self.subject.id).chain(self.branch.iter().map(|edge| &edge.id))
            .chain(&self.prior).chain(&self.destination_path)
    }

    fn depth(&self) -> usize {
        self.destination_path.len() + self.branch.iter().map(|edge| edge.depth).max().unwrap_or(0)
    }

    fn matches(&self, other: &Self) -> bool {
        // New output, a draft or a read acknowledgment isn't a new binding.
        fn same(a: &ConversationRecord, b: &ConversationRecord) -> bool {
            a.id == b.id && a.role == b.role && a.workspace == b.workspace && a.target == b.target
                && a.workflow == b.workflow && a.model == b.model && a.subagent == b.subagent
        }
        same(&self.actor, &other.actor) && same(&self.subject, &other.subject)
            && match (&self.parent, &other.parent) {
                (None, None) => true,
                (Some(a), Some(b)) => same(a, b),
                _ => false,
            } && self.branch == other.branch && self.prior == other.prior
            && self.destination_path == other.destination_path
            && self.pool == other.pool && self.changed == other.changed && self.settings == other.settings
    }
}

pub fn home_project(record: &ConversationRecord) -> Option<&ProjectId> {
    if let Some(member) = &record.subagent { return member.project_id.as_ref() }
    match &record.target {
        Selection::Project { project_id, .. } => Some(project_id),
        _ => None,
    }
}

pub fn eligible(actor: &ConversationRecord, other: &ConversationRecord) -> bool {
    actor.subagent.is_none() && actor.pool.is_none() && !actor.archived() && !other.archived()
        && actor.owner == other.owner && actor.workspace == other.workspace
        && home_project(actor) == home_project(other)
}

pub fn controls(actor: &ConversationId, member: &Member) -> bool {
    match member.home {
        HomeKind::Independent => member.enrolled,
        HomeKind::Native | HomeKind::Adopted => member.private_parent_id.is_some()
            && member.root_conversation_id.as_ref() == Some(actor),
        HomeKind::Unproven => false,
    }
}

fn available(db: &Connection, owner: &UserId, id: &ConversationId) -> Result<ConversationRecord, Refusal> {
    conversation_by_id(db, id)?.filter(|r| &r.owner == owner && !r.archived()).ok_or(Refusal::Unavailable)
}

fn referenced(db: &Connection, actor: &ConversationRecord, reference: &Reference) -> Result<ConversationRecord, Refusal> {
    let record = available(db, &actor.owner, &reference.id)?;
    if !eligible(actor, &record) { return Err(Refusal::Unavailable) }
    if record.role.lifetime != reference.lifetime || record.role.revision != reference.revision { return Err(Refusal::Changed) }
    if record.subagent.as_ref().is_some_and(|m| !controls(&actor.id, m)) { return Err(Refusal::Unavailable) }
    Ok(record)
}

// The shard resolves the private default as well. An old assignment's
// can_spawn is not authority for a new binding.
fn may_delegate(record: &ConversationRecord, active: Option<&str>) -> bool {
    match &record.subagent {
        Some(m) => !m.enrolled && (!m.is_running() || m.can_spawn)
            && !super::policy::displaced(active, m.workflow_id.as_deref()),
        None => active.is_some() || !matches!(record.workflow, WorkflowChoice::None),
    }
}

fn project(db: &Connection, actor: &ConversationRecord) -> Result<Option<ProjectRecord>, Refusal> {
    let Some(id) = home_project(actor) else { return Ok(None) };
    let project = project_by_id(db, id)?.filter(|p| !p.deleted && p.workspace == actor.workspace)
        .ok_or(Refusal::Unavailable)?;
    Ok(Some(project))
}

fn workflow<'a>(parent: &'a ConversationRecord, pool: Option<&'a str>) -> Option<&'a str> {
    if let Some(member) = &parent.subagent { return member.workflow_id.as_deref() }
    pool.or_else(|| match &parent.workflow {
        WorkflowChoice::Workflow { id, .. } => Some(id.as_str()),
        _ => None,
    })
}

fn branch(db: &Connection, root: &ConversationId) -> Result<Vec<Edge>, StorageError> {
    let mut queue = VecDeque::from([(root.clone(), 0, false)]);
    let mut seen = HashSet::from([root.clone()]);
    let mut edges = Vec::new();
    let mut stmt = db.prepare_cached("SELECT conversation_id, enrolled, revision, round, home_kind = 'adopted' FROM members
        WHERE private_parent_id = ?1 ORDER BY conversation_id")?;
    while let Some((parent, depth, shared)) = queue.pop_front() {
        let mut rows = stmt.query([parent.as_str()])?;
        while let Some(row) = rows.next()? {
            let id = decode("members", "conversation_id", ConversationId::try_from(row.get::<_, String>(0)?))?;
            if !seen.insert(id.clone()) {
                return Err(StorageError::Corrupt { table: "subagent_conversations", column: "private_parent_id",
                    reason: "the home has a cycle".into() });
            }
            let shared = shared || row.get::<_, bool>(1)?;
            queue.push_back((id.clone(), depth + 1, shared));
            edges.push(Edge { id, parent: parent.clone(), depth: depth + 1, shared,
                revision: row.get(2)?, round: row.get(3)?, adopted: row.get(4)? });
        }
    }
    Ok(edges)
}

// A middle member can have its own open roster. It sees the change even
// when neither the immediate parent nor the top-level conversation is open.
fn ancestors(
    db: &Connection, subject: &ConversationId, parent: Option<&ConversationId>, destination: bool,
) -> Result<Vec<ConversationId>, Refusal> {
    let mut path = Vec::new();
    let mut seen = HashSet::from([subject.clone()]);
    let mut next = parent.cloned();
    while let Some(id) = next {
        if !seen.insert(id.clone()) { return Err(Refusal::Invalid("a parent cannot be inside the branch")) }
        let member = subagent_by_id_in(db, &id)?;
        path.push(id);
        let Some(member) = member else { break };
        if member.enrolled || member.private_parent_id.is_none() {
            if destination { return Err(Refusal::Unavailable) }
            break;
        }
        next = member.private_parent_id;
    }
    Ok(path)
}

fn prepare(db: &Connection, request: Request) -> Result<Prepared, Refusal> {
    let actor = available(db, &request.owner, &request.actor)?;
    let job = &request.invocation;
    if job.id.is_empty() || actor.subagent.is_some() { return Err(Refusal::Unavailable) }
    let current = db.query_row(
        "SELECT delegation = 'current' FROM running_jobs WHERE job_id = ?1 AND conversation_id = ?2
             AND round IS NULL AND shell_turn = ?3 AND json_extract(dispatch, '$.kind') = 'sent'",
        params![job.job, actor.id.as_str(), request.turn.as_str()], |row| row.get::<_, bool>(0),
    ).optional()?.ok_or(Refusal::Unavailable)?;
    let replay = db.query_row(
        "SELECT arguments, result FROM delegation_receipts WHERE job_id = ?1 AND invocation_id = ?2",
        params![job.job, job.id], |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<String>>(1)?)),
    ).optional()?;
    if let Some(saved) = replay {
        if let (Some(arguments), Some(result)) = saved && arguments == request.arguments() {
            return Ok(Prepared::Replay(json("delegation_receipts", "result", &result)?));
        }
        return Err(Refusal::Invalid("this invocation already named another operation"));
    }
    if !current || request.resumed { return Err(Refusal::Unavailable) }
    let project = project(db, &actor)?;
    let pool = project.as_ref().and_then(|p| p.pool_workflow_id.clone());
    if !may_delegate(&actor, pool.as_deref()) { return Err(Refusal::Unavailable) }
    let subject = referenced(db, &actor, &request.subject)?;
    if subject.id == actor.id { return Err(Refusal::Invalid("the caller cannot move itself")) }
    let member = subject.subagent.as_ref();
    let (parent, changed) = match &request.destination {
        Destination::Independent => (None, member.is_some()),
        Destination::Parent { parent, profile } => {
            let parent = match parent {
                Some(reference) => referenced(db, &actor, reference)?,
                None => actor.clone(),
            };
            if !may_delegate(&parent, pool.as_deref()) { return Err(Refusal::Unavailable) }
            let wf = workflow(&parent, pool.as_deref());
            if wf.is_some() && profile.is_none() { return Err(Refusal::Invalid("a workflow requires --profile")) }
            let same = member.is_some_and(|m| !m.enrolled && m.private_parent_id.as_ref() == Some(&parent.id)
                && &m.private_profile == profile && m.private_workflow.as_deref() == wf);
            (Some(parent), !same)
        }
        Destination::Pool { pool: target, profile } => {
            let p = project.as_ref().filter(|p| p.id.as_str().eq_ignore_ascii_case(target.project.as_str()))
                .ok_or(Refusal::Unavailable)?;
            if pool.is_none() || p.pool_activation.as_ref() != Some(&target.activation) { return Err(Refusal::Changed) }
            (None, !member.is_some_and(|m| m.enrolled && m.default_profile.as_ref() == Some(profile)))
        }
    };
    let (branch, prior, destination_path) = if changed {
        let old = member.filter(|m| !m.enrolled).and_then(|m| m.private_parent_id.as_ref());
        (branch(db, &subject.id)?, ancestors(db, &subject.id, old, false)?,
            ancestors(db, &subject.id, parent.as_ref().map(|p| &p.id), true)?)
    } else { (Vec::new(), Vec::new(), Vec::new()) };
    let settings = crate::subagents::settings_in(db, &actor.owner)?;
    if !settings.enabled && workflow(&actor, pool.as_deref()).is_none() { return Err(Refusal::Unavailable) }
    let plan = Plan { request, actor, subject, parent, changed, pool, branch, prior, destination_path, settings };
    if changed {
        for id in plan.affected() { if busy(db, id)? { return Err(Refusal::Busy) } }
    }
    Ok(Prepared::Apply(plan))
}

/// A request for a future reply is revocable. An assignment's report is
/// owed work in both directions, even after the child itself has ended.
pub(crate) fn busy(db: &Connection, id: &ConversationId) -> Result<bool, StorageError> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM subagent_conversations WHERE conversation_id = ?1
                            AND started_at IS NOT NULL AND ended_at IS NULL)
             OR EXISTS(SELECT 1 FROM running_jobs WHERE conversation_id = ?1)
             OR EXISTS(SELECT 1 FROM interrupted_turns WHERE conversation_id = ?1)
             OR EXISTS(SELECT 1 FROM subagent_rounds r JOIN members m USING (conversation_id, round)
                        WHERE r.caller_id = ?1 AND m.started_at IS NOT NULL AND m.ended_at IS NULL)
             OR EXISTS(SELECT 1 FROM pending_wakes WHERE wake_kind = 'subagent'
                          AND (sender_id = ?1 OR recipient_id = ?1))
             OR EXISTS(SELECT 1 FROM delegation_receipts WHERE target_id = ?1 AND operation = 'appending')",
        [id.as_str()], |row| row.get(0),
    )?)
}

impl Assignments<'_> {
    /// A confirmed close can have removed the membership before its stop
    /// reaches the session. A successor (even one reusing the ID) wins.
    pub async fn still_stopped(&self, id: super::RoundId, lifetime: String) -> Result<bool, StorageError> {
        self.0.read(move |db, _| Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM conversation_roles WHERE conversation_id = ?1
                AND lifetime = ?2 AND round = ?3 AND stopped)",
            params![id.conversation.as_str(), lifetime, integer(id.round)], |row| row.get(0),
        )?)).await
    }

    /// Promotion does not resume a stopped schedule. Count from the first
    /// real local turn, without changing the user's own pause setting.
    pub async fn resume_local(&self, id: ConversationId) -> Result<bool, StorageError> {
        self.0.call(move |db, now| {
            let tx = db.transaction()?;
            let released = tx.execute("UPDATE conversation_roles SET stopped = 0
                WHERE conversation_id = ?1 AND stopped AND NOT EXISTS (
                    SELECT 1 FROM subagent_conversations WHERE conversation_id = ?1)", [id.as_str()])? != 0;
            if released { crate::schedules::count_from_now_in(&tx, &id, now)?; }
            tx.commit()?;
            Ok(released)
        }).await
    }

    pub async fn may_retry(&self, id: ConversationId, failure: BlockId) -> Result<bool, StorageError> {
        self.0.read(move |db, _| {
            Ok(db.query_row("SELECT retired_failure IS NOT ?2 FROM conversation_roles
                 WHERE conversation_id = ?1", params![id.as_str(), failure.as_str()], |row| row.get(0))?)
        }).await
    }

    pub async fn prospective_parent(
        &self, owner: UserId, actor: ConversationId, parent: Reference,
    ) -> Result<ConversationRecord, Refusal> {
        self.0.read(move |db, _| {
            let resolve = || {
                let actor = available(db, &owner, &actor)?;
                let parent = referenced(db, &actor, &parent)?;
                let project = project(db, &actor)?;
                let active = project.as_ref().and_then(|p| p.pool_workflow_id.as_deref());
                if !may_delegate(&actor, active) || !may_delegate(&parent, active) { return Err(Refusal::Unavailable) }
                Ok(parent)
            };
            Ok(resolve())
        }).await?
    }

    pub async fn plan_role(&self, request: Request) -> Result<Prepared, Refusal> {
        self.0.read(move |db, _| Ok(prepare(db, request))).await?
    }

    pub async fn move_role(
        &self, plan: Plan, setup: Option<SubagentSetupUpdate>, failures: Vec<(ConversationId, BlockId)>,
    ) -> Result<Moved, Refusal> {
        self.0.call(move |db, now| {
            let tx = db.transaction()?;
            let checked = match prepare(&tx, plan.request.clone()) {
                Ok(Prepared::Replay(saved)) => return Ok(Ok(saved)),
                Ok(Prepared::Apply(checked)) => checked,
                Err(error) => return Ok(Err(error)),
            };
            if !plan.matches(&checked) { return Ok(Err(Refusal::Changed)) }
            if checked.changed {
                if checked.parent.is_some() && checked.settings.max_depth.bound().is_some_and(|limit| checked.depth() > limit.get() as usize) {
                    return Ok(Err(Refusal::Invalid("the branch exceeds the destination's depth limit")));
                }
                apply(&tx, &checked, setup, now)?;
                retire_failures(&tx, failures)?;
            }
            let request = checked.request;
            let id = checked.subject.id;
            let role = tx.query_row("SELECT * FROM conversation_roles WHERE conversation_id = ?1",
                [id.as_str()], |row| Ok(crate::conversation_index::RoleStamp::read(row)))??;
            let kind = match request.destination {
                Destination::Independent => Kind::Conversation,
                Destination::Parent { .. } => Kind::Subagent,
                Destination::Pool { .. } => Kind::PoolWorker,
            };
            let result = Moved { move_ref: role.reference(&id), conversation_id: id, kind, changed: checked.changed };
            tx.execute("INSERT INTO delegation_receipts (job_id, invocation_id, target_id, operation, arguments, result)
                VALUES (?1, ?2, ?3, 'move', ?4, ?5)", params![request.invocation.job, request.invocation.id,
                    result.conversation_id.as_str(), request.arguments(), to_json(&result)])?;
            tx.commit()?;
            Ok(Ok(result))
        }).await?
    }
}

fn apply(
    tx: &Transaction<'_>, plan: &Plan, setup: Option<SubagentSetupUpdate>, now: Timestamp,
) -> Result<(), StorageError> {
    let subject = &plan.subject;
    let id = &subject.id;
    let former = subject.subagent.as_ref();
    let project = home_project(subject);
    let root = match &plan.parent {
        Some(parent) => parent.subagent.as_ref().and_then(|m| m.root_conversation_id.as_ref()).or(Some(&parent.id)),
        None => former.and_then(|m| m.root_conversation_id.as_ref()),
    };
    match plan.destination() {
        Destination::Independent => {
            detach(tx, id, now, true)?;
            return Ok(());
        }
        Destination::Parent { .. } | Destination::Pool { .. } => {
            if former.is_none() {
                let number = allocate_agent_number(tx, project, root)?;
                tx.execute("INSERT INTO subagent_conversations
                    (conversation_id, project_id, root_conversation_id, home_kind, number, own_model)
                    SELECT id, ?2, ?3, 'independent', ?4, model FROM conversations WHERE id = ?1",
                    params![id.as_str(), project.map(ProjectId::as_str), root.map(ConversationId::as_str), integer(number)])?;
            }
        }
    }
    let default = match plan.destination() {
        Destination::Parent { profile, .. } => {
            let parent = plan.parent.as_ref().expect("a checked private binding has a parent");
            let wf = workflow(parent, plan.pool.as_deref());
            tx.execute("DELETE FROM pool_enrollments WHERE conversation_id = ?1", [id.as_str()])?;
            // Renaming the default of the same native link isn't adoption.
            tx.execute("UPDATE subagent_conversations SET private_parent_id = ?2, private_profile = ?3,
                        workflow_id = ?4, home_kind = CASE WHEN private_parent_id IS ?2 THEN home_kind ELSE 'adopted' END,
                        private_origin = CASE WHEN private_parent_id IS ?2 THEN private_origin END,
                        forked_from_number = CASE WHEN private_parent_id IS ?2 THEN forked_from_number END
                    WHERE conversation_id = ?1", params![id.as_str(), parent.id.as_str(), profile, wf])?;
            if former.is_some() { rebase(tx, id, root, project)?; }
            profile.as_deref()
        }
        Destination::Pool { profile, .. } => {
            tx.execute("INSERT INTO pool_enrollments (conversation_id, profile) VALUES (?1, ?2)
                ON CONFLICT (conversation_id) DO UPDATE SET profile = excluded.profile", params![id.as_str(), profile])?;
            Some(profile.as_str())
        }
        Destination::Independent => unreachable!(),
    };
    let update = setup.filter(|update| update.profile.as_deref() == default).ok_or_else(|| StorageError::Corrupt {
        table: "subagent_conversations", column: "profile", reason: "missing destination setup".into(),
    })?;
    tx.execute("UPDATE subagent_conversations SET started_at = NULL, ended_at = NULL, outcome = NULL, error = NULL
                WHERE conversation_id = ?1", [id.as_str()])?;
    update_setup_in(tx, id, update, now)?;
    retire(tx, id)?;
    if let Some(old) = former { release_chain(tx, old.id())?; }
    if plan.parent.is_some() {
        rebase_children(tx, &plan.branch, root.unwrap_or(id), project, true)?;
    } else {
        for edge in &plan.branch {
            if !edge.shared { retire(tx, &edge.id)?; }
        }
    }
    Ok(())
}

/// A number belongs to its scope, not to the assignment. Avoid reusing
/// an old number in a different unassigned tree, even if it's vacant now.
fn rebase(
    tx: &Transaction<'_>, id: &ConversationId, root: Option<&ConversationId>, project: Option<&ProjectId>,
) -> Result<bool, StorageError> {
    let root_id = root.map(ConversationId::as_str);
    let project_id = project.map(ProjectId::as_str);
    let (changed, allocate): (bool, bool) = tx.query_row(
        "SELECT root_conversation_id IS NOT ?2 OR project_id IS NOT ?3,
                ?3 IS NULL OR project_id IS NOT ?3 OR EXISTS (
                    SELECT 1 FROM subagent_conversations other WHERE other.root_conversation_id = ?2
                       AND other.number = m.number AND other.conversation_id != ?1)
           FROM subagent_conversations m WHERE m.conversation_id = ?1",
        params![id.as_str(), root_id, project_id], |row| Ok((row.get(0)?, row.get(1)?)))?;
    if !changed { return Ok(false) }
    let number = allocate.then(|| allocate_agent_number(tx, project, root)).transpose()?;
    tx.execute("UPDATE subagent_conversations SET root_conversation_id = ?2, project_id = ?3,
                number = coalesce(?4, number) WHERE conversation_id = ?1",
        params![id.as_str(), root_id, project_id, number.map(integer)])?;
    Ok(true)
}

fn rebase_children(
    tx: &Transaction<'_>, edges: &[Edge], root: &ConversationId, project: Option<&ProjectId>, explicit: bool,
) -> Result<(), StorageError> {
    for edge in edges {
        // Change the dormant root, not the project of a surviving enrollment.
        let own = if edge.shared { subagent_by_id_in(tx, &edge.id)? } else { None };
        let project = own.as_ref().map_or(project, |m| m.project_id.as_ref());
        let changed = rebase(tx, &edge.id, Some(root), project)?;
        if explicit && !edge.shared {
            retire(tx, &edge.id)?;
        } else if changed {
            bump(tx, &edge.id)?;
        }
    }
    Ok(())
}

fn bump(db: &Connection, id: &ConversationId) -> Result<(), StorageError> {
    db.execute("UPDATE conversation_roles SET revision = revision + 1 WHERE conversation_id = ?1", [id.as_str()])?;
    Ok(())
}

fn retire(tx: &Transaction<'_>, id: &ConversationId) -> Result<(), StorageError> {
    tx.execute("UPDATE conversation_roles SET revision = revision + 1, reply_generation = reply_generation + 1
                WHERE conversation_id = ?1", [id.as_str()])?;
    tx.execute("UPDATE running_jobs SET delegation = 'expired' WHERE conversation_id = ?1", [id.as_str()])?;
    tx.execute("DELETE FROM failure_waits WHERE conversation_id = ?1", [id.as_str()])?;
    crate::wakes::revoke_replies(tx, id, "binding_changed")?;
    Ok(())
}

fn detach(tx: &Transaction<'_>, id: &ConversationId, now: Timestamp, explicit: bool) -> Result<(), StorageError> {
    let Some(member) = subagent_by_id_in(tx, id)? else { return Ok(()) };
    let children = branch(tx, id)?;
    tx.execute("UPDATE conversations SET model = (SELECT own_model FROM subagent_conversations WHERE conversation_id = ?1),
                updated_at = ?2 WHERE id = ?1", params![id.as_str(), now.as_millisecond()])?;
    tx.execute("DELETE FROM subagent_conversations WHERE conversation_id = ?1", [id.as_str()])?;
    retire(tx, id)?;
    release_chain(tx, member.id())?;
    let target = tx.query_row("SELECT target_project_id FROM conversations WHERE id = ?1",
        [id.as_str()], |row| row.get::<_, Option<String>>(0))?
        .map(|id| decode("conversations", "target_project_id", ProjectId::try_from(id))).transpose()?;
    rebase_children(tx, &children, id, target.as_ref(), explicit)
}

fn retire_failures(tx: &Transaction<'_>, failures: Vec<(ConversationId, BlockId)>) -> Result<(), StorageError> {
    for (id, error) in failures {
        tx.execute("UPDATE conversation_roles SET retired_failure = ?2 WHERE conversation_id = ?1",
            params![id.as_str(), error.as_str()])?;
    }
    Ok(())
}

/// A native cascade stops at the first adopted or enrolled member. Only
/// private branches that will be detached need an idle reservation.
#[derive(Default)]
pub struct Survivors {
    roots: Vec<ConversationId>,
    reserved: Vec<(ConversationId, i64)>,
    orphaned: Vec<ConversationId>,
    pub refresh: Vec<ConversationId>,
}

impl Survivors {
    pub fn reserve(&self) -> impl Iterator<Item = &ConversationId> { self.reserved.iter().map(|(id, _)| id) }

    pub(crate) fn load(db: &Connection, id: &ConversationId) -> Result<Self, StorageError> {
        let mut plan = Self::default();
        let mut deleting = HashSet::from([id.clone()]);
        for edge in branch(db, id)? {
            if deleting.contains(&edge.parent) {
                if edge.shared {
                    plan.orphaned.push(edge.id.clone());
                } else if edge.adopted {
                    plan.roots.push(edge.id.clone());
                } else {
                    deleting.insert(edge.id);
                    continue;
                }
            }
            if !edge.shared { plan.reserved.push((edge.id.clone(), edge.revision)); }
            plan.refresh.push(edge.id);
        }
        Ok(plan)
    }

    pub(crate) fn settled(&self, db: &Connection) -> Result<bool, StorageError> {
        for id in self.reserve() { if busy(db, id)? { return Ok(false) } }
        Ok(true)
    }

    pub(crate) fn preserve(
        self, tx: &Transaction<'_>, id: &ConversationId, now: Timestamp, failures: Vec<(ConversationId, BlockId)>,
    ) -> Result<Option<Vec<ConversationId>>, StorageError> {
        let fresh = Self::load(tx, id)?;
        if fresh.reserved != self.reserved || !fresh.settled(tx)? { return Ok(None) }
        for root in &fresh.roots { detach(tx, root, now, true)?; }
        retire_failures(tx, failures)?;
        for worker in &fresh.orphaned {
            orphan(tx, worker)?;
        }
        Ok(Some(fresh.refresh))
    }
}

fn orphan(tx: &Transaction<'_>, worker: &ConversationId) -> Result<(), StorageError> {
    tx.execute("UPDATE subagent_conversations SET private_parent_id = NULL, private_origin = NULL,
        private_profile = NULL, workflow_id = NULL, root_conversation_id = NULL, home_kind = 'independent',
        forked_from_number = NULL WHERE conversation_id = ?1", [worker.as_str()])?;
    bump(tx, worker)?;
    let member = subagent_by_id_in(tx, worker)?;
    rebase_children(tx, &branch(tx, worker)?, worker, member.as_ref().and_then(|m| m.project_id.as_ref()), false)?;
    Ok(())
}

/// Moving the parent alone to another workspace cannot take an active
/// pool member out of its project. Keep even a running loan intact.
pub(crate) fn leaving_home(tx: &Transaction<'_>, root: &ConversationId) -> Result<(), StorageError> {
    for edge in branch(tx, root)? {
        if edge.shared && (edge.parent == *root || subagent_by_id_in(tx, &edge.parent)?
            .is_some_and(|parent| !parent.enrolled && parent.private_root.as_ref() == Some(root)))
        {
            orphan(tx, &edge.id)?;
        }
    }
    Ok(())
}

/// A real switch is the only event that re-enrolls deliberately private
/// members. Keep the assignment address of matching work already in flight.
pub(super) fn switch_pool(
    tx: &Transaction<'_>, project: &ProjectId, destination: Option<&str>, now: Timestamp,
) -> Result<Vec<ConversationId>, StorageError> {
    let mut stmt = tx.prepare_cached("SELECT conversation_id FROM members WHERE project_id = ?1
        AND enrolled AND home_kind = 'independent'")?;
    let returned = stmt.query_map([project.as_str()], |row| row.get::<_, String>(0))?
        .map(|row| decode("members", "conversation_id", ConversationId::try_from(row?)))
        .collect::<Result<Vec<_>, StorageError>>()?;
    tx.execute("UPDATE conversation_roles SET revision = revision + 1 WHERE conversation_id IN (
        SELECT c.id FROM conversations c LEFT JOIN subagent_conversations sc ON sc.conversation_id = c.id
         WHERE c.target_project_id = ?1 AND sc.conversation_id IS NULL
        UNION ALL SELECT conversation_id FROM subagent_conversations WHERE project_id = ?1 AND home_kind != 'independent')",
        [project.as_str()])?;
    for id in &returned { detach(tx, id, now, false)?; }
    tx.execute("DELETE FROM pool_enrollments WHERE conversation_id IN (
        SELECT conversation_id FROM subagent_conversations WHERE project_id = ?1)", [project.as_str()])?;
    tx.execute("UPDATE projects SET pool_workflow_id = ?2, pool_activation = CASE WHEN ?2 IS NOT NULL
        THEN lower(hex(randomblob(16))) END WHERE id = ?1", params![project.as_str(), destination])?;
    if let Some(workflow) = destination {
        tx.execute("INSERT INTO pool_enrollments (conversation_id, profile)
            SELECT conversation_id, private_profile FROM subagent_conversations WHERE project_id = ?1 AND workflow_id = ?2",
            params![project.as_str(), workflow])?;
    }
    Ok(returned)
}
