//! The durable half of delegation. `Assignments` is the part of the
//! control service that can change assignments, not projects, schedules
//! or accounts. Only an admission writes an edge. A sender's job owns
//! its replay key until that job ends. A saved session
//! input takes over from the initial prompt; a receipt takes over from an
//! addressed report. Neither transfer needs a transaction across two files.
//! A stop keeps the invocation with the job that authorized it. Only the
//! named target earns a receipt, never a descendant stopped along with it.
//!
//!     member -> current round -> caller's original round -> ...
//!                 |                       ^
//!                 +-- close --> report ---+ (address fixed at close)

mod legacy;
mod policy;
pub mod roles;

pub use policy::{AppendTo, Membership, Stop};
use policy::{Authority, Conclusion, Current, Report};

use std::collections::{HashMap, HashSet};

use jush_agent_store::{ReplyAddress, ReplyScope};
use jush_shared_types::{
    AgentMessage, AgentMessageEvent, BlockId, CompletionId, CompletionOutcome, NodeId,
    QueuedMessage, Sender, Timestamp, TurnId,
};
use jush_web_api_protocol::ids::{ConversationId, ProjectId, UserId};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};

use super::StorageError;
use super::columns::{decode, integer, json, to_json};
use super::control::ControlService;
use super::conversation_index::RoleStamp;
use super::wakes::Handoff;
use super::subagent_conversations::{
    MEMBERS, ReopenSubagent, SubagentConversationRecord as Member, SubagentOutcome, SubagentSetupUpdate,
    live_in, subagent_by_id_in, subagent_row,
};

/// A view of the existing control database, not another connection.
#[derive(Clone, Copy)]
pub struct Assignments<'a>(pub(crate) &'a ControlService);

impl ControlService {
    pub fn assignments(&self) -> Assignments<'_> { Assignments(self) }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RoundId {
    pub conversation: ConversationId,
    pub round: u64,
}

/// A top-level conversation has no round. A direct round has no caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    pub conversation: ConversationId,
    pub round: Option<u64>,
    pub origin: Option<BlockId>,
}

impl Caller {
    pub fn id(&self) -> Option<RoundId> {
        Some(RoundId { conversation: self.conversation.clone(), round: self.round? })
    }
}

pub(crate) fn caller(row: &Row<'_>) -> Result<Option<Caller>, StorageError> {
    if row.get::<_, Option<String>>("source")?.as_deref() == Some("unproven") {
        return Ok(None);
    }
    let Some(id) = row.get::<_, Option<String>>("caller_id")? else {
        return Ok(None);
    };
    Ok(Some(Caller {
        conversation: decode("subagent_rounds", "caller_id", ConversationId::try_from(id))?,
        round: row.get::<_, Option<i64>>("caller_round")?
            .map(|r| decode("subagent_rounds", "caller_round", u64::try_from(r))).transpose()?,
        origin: row.get::<_, Option<String>>("origin")?
            .map(|id| decode("subagent_rounds", "origin", BlockId::try_from(id)))
            .transpose()?,
    }))
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Invocation {
    pub job: String,
    pub id: String,
}

#[derive(Debug, Clone)]
pub struct Dispatch {
    pub scope: Membership,
    pub caller: Caller,
    pub invocation: Invocation,
    pub prompt: QueuedMessage,
}

/// A new assignment resolves its setup against the observed role. Only
/// continuations inherit the effective settings of the previous round.
#[derive(Debug, Clone)]
pub enum Opening {
    Dispatch { request: Dispatch, role: RoleStamp, max_live: Option<usize>, update: SubagentSetupUpdate },
    Direct { input: TurnId, role: RoleStamp, update: SubagentSetupUpdate },
    Wake { input: TurnId, role: RoleStamp, update: SubagentSetupUpdate },
    Reply { input: TurnId, asked: ReplyAddress },
    AfterFailure { input: TurnId, failed: ReplyAddress },
}

/// The only unfinished command is an append whose input might already
/// be in the recipient's database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Spawn,
    Reopen,
    Appending,
    Append,
    Abort,
}

impl Operation {
    fn parse(value: &str) -> Result<Self, StorageError> {
        match value {
            "spawn" => Ok(Self::Spawn),
            "reopen" => Ok(Self::Reopen),
            "appending" => Ok(Self::Appending),
            "append" => Ok(Self::Append),
            "abort" => Ok(Self::Abort),
            _ => Err(StorageError::Corrupt {
                table: "delegation_receipts", column: "operation", reason: value.to_owned(),
            }),
        }
    }
}

pub enum Recorded {
    Dispatch(Receipt),
    Move,
}

/// What a repeated call must return, even after the member has moved on.
#[derive(Debug, Clone)]
pub struct Receipt {
    pub target: ConversationId,
    pub number: u64,
    pub operation: Operation,
    pub target_round: Option<u64>,
}

/// A worker can change directories without leaving its home project.
/// Only a top-level conversation takes its project from its directory.
const HOME_PROJECT: &str = "CASE WHEN sc.conversation_id IS NULL THEN c.target_project_id ELSE sc.project_id END";

enum AuthorityFor<'a> {
    Command(&'a str),
    SavedCaller,
}

/// A command needs a live job. A saved caller needs no job,
/// but a move can change that caller's scope without changing its round.
fn authority(
    db: &Connection, caller: &Caller, check: AuthorityFor<'_>, owner: Option<&UserId>,
) -> Result<Option<Authority>, StorageError> {
    let job = match check {
        AuthorityFor::Command(job) => Some(job),
        AuthorityFor::SavedCaller => None,
    };
    let row = db.query_row(
        &format!("SELECT {HOME_PROJECT},
                CASE WHEN sc.conversation_id IS NULL THEN c.id ELSE sc.private_root END,
                p.pool_workflow_id, sc.effective_workflow_id, j.reply_generation
           FROM conversations c
           LEFT JOIN running_jobs j ON j.job_id = ?1 AND j.conversation_id = c.id
           LEFT JOIN members sc ON sc.conversation_id = ?2
           LEFT JOIN projects p ON p.id = {HOME_PROJECT} AND p.deleted_at IS NULL
          WHERE c.id = ?2 AND c.archived_at IS NULL AND sc.round IS ?3
            AND (?1 IS NULL OR (j.delegation = 'current' AND j.round IS ?3 AND sc.ended_at IS NULL
                 AND (sc.conversation_id IS NULL OR sc.started_at IS NOT NULL)))
            AND (?4 IS NULL OR c.user_id = ?4)"),
        params![job, caller.conversation.as_str(), caller.round.map(integer), owner.map(UserId::as_str)],
        |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<String>>(1)?,
                  row.get::<_, Option<String>>(2)?, row.get::<_, Option<String>>(3)?, row.get::<_, Option<i64>>(4)?)),
    ).optional()?;
    let Some((project, root, pool, workflow, generation)) = row else { return Ok(None) };
    if caller.round.is_some() && policy::displaced(pool.as_deref(), workflow.as_deref()) { return Ok(None) }
    Ok(Some(Authority {
        project: project.map(|id| decode("projects", "id", ProjectId::try_from(id))).transpose()?,
        root: root.map(|id| decode("conversations", "id", ConversationId::try_from(id))).transpose()?,
        pool,
        reply_generation: generation.map(|n| decode("running_jobs", "reply_generation", u64::try_from(n))).transpose()?,
    }))
}

struct Address {
    owner: UserId,
    membership: Option<Membership>,
    generation: u64,
}

/// A requested reply can open a round only where the same member could
/// start work. A private member needs its home conversation. An active pool
/// owns its members even if that conversation has gone away.
fn address_in(db: &Connection, id: &ConversationId) -> Result<Option<Address>, StorageError> {
    let mut stmt = db.prepare_cached(
        "SELECT c.user_id, sc.conversation_id IS NOT NULL, sc.project_id, p.pool_workflow_id, sc.effective_workflow_id,
                sc.enrolled, cr.reply_generation
           FROM conversations c JOIN conversation_roles cr ON cr.conversation_id = c.id
           LEFT JOIN members sc ON sc.conversation_id = ?1
           LEFT JOIN projects p ON p.id = sc.project_id LEFT JOIN conversations root ON root.id = sc.private_root
          WHERE c.id = ?1 AND c.archived_at IS NULL AND p.deleted_at IS NULL
            AND (sc.conversation_id IS NULL OR sc.enrolled
                 OR (root.id IS NOT NULL AND root.archived_at IS NULL))")?;
    let mut rows = stmt.query([id.as_str()])?;
    let Some(row) = rows.next()? else { return Ok(None) };
    let owner = decode("conversations", "user_id", UserId::try_from(row.get::<_, String>(0)?))?;
    let membership = if row.get::<_, bool>(1)? {
        let pool = row.get::<_, Option<String>>(3)?;
        let workflow = row.get::<_, Option<String>>(4)?;
        if policy::displaced(pool.as_deref(), workflow.as_deref()) { return Ok(None) }
        let project = row.get::<_, Option<String>>(2)?
            .map(|id| decode("projects", "id", ProjectId::try_from(id))).transpose()?;
        Some(if row.get("enrolled")? { Membership::of_pool(&project.zip(pool)) } else { Membership::Private })
    } else { None };
    let generation = decode("conversation_roles", "reply_generation", u64::try_from(row.get::<_, i64>(6)?))?;
    Ok(Some(Address { owner, membership, generation }))
}

/// A queued answer can outlive the source and its request. A member that
/// lacks a provable current assignment is never a top-level conversation.
fn reply_scope_in(db: &Connection, sender: &ConversationId, user: Option<&UserId>) -> Result<ReplyScope, StorageError> {
    let Some(address) = address_in(db, sender)? else { return Ok(ReplyScope::Closed) };
    if user.is_some_and(|user| *user != address.owner) { return Ok(ReplyScope::Closed) }
    if address.membership.is_none() { return Ok(ReplyScope::Conversation(address.generation)) }
    Ok(subagent_by_id_in(db, sender)?.map_or(ReplyScope::Closed, |member| member.replies()))
}

impl Assignments<'_> {
    pub async fn reply_scope(&self, user: UserId, sender: ConversationId) -> Result<ReplyScope, StorageError> {
        self.0.read(move |db, _| reply_scope_in(db, &sender, Some(&user))).await
    }
}

pub(crate) fn can_request_reply(
    db: &Connection, conversation: &ConversationId, asked: ReplyAddress, job: &str,
) -> Result<bool, StorageError> {
    let Some(address) = address_in(db, conversation)? else { return Ok(false) };
    let caller = Caller { conversation: conversation.clone(), round: address.membership.map(|_| asked.round), origin: None };
    let Some(job) = authority(db, &caller, AuthorityFor::Command(job), None)? else { return Ok(false) };
    Ok(job.reply_generation == Some(asked.generation)
        && reply_scope_in(db, conversation, None)?.accepts(Some(asked)))
}

fn active_pool(db: &Connection, member: &Member) -> Result<Option<String>, StorageError> {
    let Some(project) = &member.project_id else { return Ok(None) };
    Ok(db.query_row("SELECT pool_workflow_id FROM projects WHERE id = ?1 AND deleted_at IS NULL",
        [project.as_str()], |row| row.get(0)).optional()?.flatten())
}

/// The target turn excludes a normal close. A stop, move or switch can
/// still commit while the session opens or an attachment is carried.
fn append_permitted(
    db: &Connection, caller: &Caller, invocation: &Invocation, target: &ConversationId,
    round: Option<u64>, route: &AppendTo,
) -> Result<Option<u64>, StorageError> {
    let Some(job) = authority(db, caller, AuthorityFor::Command(&invocation.job), None)? else { return Ok(None) };
    let Some(now) = current(db, target)? else { return Ok(None) };
    if now.round != round || !now.running || target == &caller.conversation { return Ok(None) }
    let member = subagent_by_id_in(db, target)?;
    let allowed = match route {
        AppendTo::Caller => {
            let Some(id) = caller.id() else { return Ok(None) };
            original(db, &id)?.is_some_and(|to| &to.conversation == target && to.round == round)
        }
        AppendTo::Member(scope) => {
            let Some(target) = &member else { return Ok(None) };
            scope.active_for(target, active_pool(db, target)?.as_deref()) && job.sees(scope, target)
        }
    };
    Ok(allowed.then(|| member.map_or(0, |m| m.number)))
}

fn remember(
    db: &Connection, invocation: &Invocation, target: &ConversationId, number: u64, operation: &str,
) -> Result<(), StorageError> {
    if !invocation.id.is_empty() {
        db.execute(
            "INSERT INTO delegation_receipts (job_id, invocation_id, target_id, number, operation)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![invocation.job, invocation.id, target.as_str(), integer(number), operation],
        )?;
    }
    Ok(())
}

impl ControlService {
    /// A report can be the only work left after a crash. Its owner still
    /// needs a shard even without an interrupted turn or an open page.
    pub async fn delegation_owners(&self) -> Result<Vec<UserId>, StorageError> {
        self.call(|db, _| {
            let mut query = db.prepare(
                "SELECT DISTINCT user_id FROM conversations WHERE id IN (
                    SELECT conversation_id FROM subagent_conversations WHERE started_at IS NOT NULL AND ended_at IS NULL
                    UNION SELECT sender_id FROM pending_wakes WHERE notice IS NOT NULL)"
            )?;
            let mut rows = query.query([])?;
            let mut owners = Vec::new();
            while let Some(row) = rows.next()? {
                owners.push(decode("conversations", "user_id", UserId::try_from(row.get::<_, String>(0)?))?);
            }
            Ok(owners)
        }).await
    }
}

impl Assignments<'_> {
    pub fn now(&self) -> Timestamp { self.0.now() }

    pub async fn member(&self, id: ConversationId) -> Result<Option<Member>, StorageError> {
        self.0.subagent_conversation(id).await
    }

    /// The failed turn can belong to a still-open round. A closed one
    /// needs the same check again in the transaction that reopens it.
    pub async fn failed_member(&self, id: ConversationId, failed: ReplyAddress) -> Result<Option<Member>, StorageError> {
        self.0.read(move |db, _| {
            let Some(member) = subagent_by_id_in(db, &id)? else { return Ok(None) };
            let Some(Address { owner, membership: Some(scope), .. }) = address_in(db, &id)? else { return Ok(None) };
            Ok(may_resume(db, &member, failed, &scope, &owner)?.then_some(member))
        }).await
    }

    /// Only read a saved answer when it could end a round. A restart
    /// first consumes its mark, and the final close checks waits again.
    pub async fn ready_to_finish(&self, id: ConversationId) -> Result<Option<Member>, StorageError> {
        self.0.call(move |db, _| {
            let Some(member) = subagent_by_id_in(db, &id)?.filter(Member::is_running) else { return Ok(None) };
            let marked = db.query_row("SELECT EXISTS(SELECT 1 FROM interrupted_turns WHERE conversation_id = ?1)",
                [id.as_str()], |row| row.get::<_, bool>(0))?;
            Ok((!marked && !waiting(db, &member.id())?).then_some(member))
        }).await
    }

    pub async fn dispatch_receipt(&self, invocation: Invocation) -> Result<Option<Recorded>, StorageError> {
        self.0.call(move |db, _| {
            db.query_row(
                "SELECT target_id, number, operation, target_round FROM delegation_receipts WHERE job_id = ?1 AND invocation_id = ?2",
                params![invocation.job, invocation.id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?, row.get::<_, String>(2)?, row.get::<_, Option<i64>>(3)?)),
            ).optional()?.map(|(target, number, operation, round)| {
                let Some(number) = number else { return Ok(Recorded::Move) };
                Ok(Recorded::Dispatch(Receipt {
                    target: decode("delegation_receipts", "target_id", ConversationId::try_from(target))?,
                    number: decode("delegation_receipts", "number", u64::try_from(number))?,
                    operation: Operation::parse(&operation)?,
                    target_round: round.map(|n| decode("delegation_receipts", "target_round", u64::try_from(n))).transpose()?,
                }))
            }).transpose()
        }).await
    }

    /// Don't copy files or open the recipient for an already stale command.
    /// This read is only a preflight. `begin_append` repeats it before writing.
    pub async fn may_append(
        &self, caller: Caller, invocation: Invocation, target: ConversationId, round: Option<u64>, route: AppendTo,
    ) -> Result<bool, StorageError> {
        self.0.read(move |db, _| Ok(append_permitted(db, &caller, &invocation, &target, round, &route)?.is_some())).await
    }

    /// Pin the destination before crossing into its database. A retry of an
    /// append cannot be interpreted as a request to start another round.
    pub async fn begin_append(
        &self, caller: Caller, invocation: Invocation, target: ConversationId, round: Option<u64>, route: AppendTo,
    ) -> Result<bool, StorageError> {
        self.0.call(move |db, _| {
            let tx = db.transaction()?;
            let Some(number) = append_permitted(&tx, &caller, &invocation, &target, round, &route)? else {
                return Ok(false);
            };
            if !invocation.id.is_empty() {
                let recorded = tx.execute(
                    "INSERT INTO delegation_receipts (job_id, invocation_id, target_id, number, operation, target_round)
                     VALUES (?1, ?2, ?3, ?4, 'appending', ?5)
                     ON CONFLICT (job_id, invocation_id) DO UPDATE SET operation = 'appending'
                     WHERE operation = 'appending' AND target_id = ?3 AND target_round IS ?5",
                    params![invocation.job, invocation.id, target.as_str(), integer(number), round.map(integer)],
                )?;
                if recorded == 0 { return Ok(false) }
            }
            tx.commit()?;
            Ok(true)
        }).await
    }

    pub async fn finish_append(&self, invocation: Invocation) -> Result<(), StorageError> {
        self.0.call(move |db, _| {
            db.execute("UPDATE delegation_receipts SET operation = 'append'
                         WHERE job_id = ?1 AND invocation_id = ?2 AND operation = 'appending'",
                params![invocation.job, invocation.id])?;
            Ok(())
        }).await
    }

    pub async fn pending_prompt(&self, id: RoundId) -> Result<Option<QueuedMessage>, StorageError> {
        self.0.call(move |db, _| {
            let prompt: Option<String> = db.query_row(
                "SELECT prompt FROM subagent_rounds WHERE conversation_id = ?1 AND round = ?2",
                params![id.conversation.as_str(), integer(id.round)], |row| row.get(0),
            ).optional()?.flatten();
            prompt.map(|text| json("subagent_rounds", "prompt", &text)).transpose()
        }).await
    }
}

pub(crate) fn admit_spawn(
    db: &Connection, new: &super::subagent_conversations::NewSubagentConversation,
) -> Result<Option<super::subagent_conversations::SubagentCreation>, StorageError> {
    use super::subagent_conversations::SubagentCreation;
    let dispatch = &new.dispatch;
    let Some(job) = authority(db, &dispatch.caller, AuthorityFor::Command(&dispatch.invocation.job), Some(&new.owner))? else {
        return Ok(Some(SubagentCreation::SpawnerEnded));
    };
    if !job.may_spawn(&dispatch.scope, new.project_id.as_ref(), new.workflow_id.as_deref()) {
        return Ok(Some(SubagentCreation::PoolChanged));
    }
    Ok(None)
}

pub(crate) fn at_limit(
    db: &Connection, owner: &UserId, limit: Option<usize>,
) -> Result<Option<(usize, usize)>, StorageError> {
    let Some(limit) = limit else { return Ok(None) };
    let live: i64 = db.query_row(
        "SELECT COUNT(*) FROM members sc JOIN conversations c ON c.id = sc.conversation_id
         WHERE c.user_id = ?1 AND sc.started_at IS NOT NULL AND sc.ended_at IS NULL", [owner.as_str()], |row| row.get(0),
    )?;
    let live = decode("subagent_conversations", "count", usize::try_from(live))?;
    Ok((live >= limit).then_some((live, limit)))
}

pub(crate) fn record_dispatch(
    db: &Connection, id: &ConversationId, round: u64, number: u64, dispatch: &Dispatch, operation: &str,
) -> Result<(), StorageError> {
    let caller = &dispatch.caller;
    db.execute(
        "INSERT INTO subagent_rounds (conversation_id, round, caller_id, caller_round, origin, source, first_input, prompt)
         VALUES (?1, ?2, ?3, ?4, ?5, 'dispatch', ?6, ?7)",
        params![id.as_str(), integer(round), caller.conversation.as_str(), caller.round.map(integer),
                caller.origin.as_ref().map(BlockId::as_str), dispatch.prompt.id.as_str(), to_json(&dispatch.prompt)],
    )?;
    remember(db, &dispatch.invocation, id, number, operation)
}

/// A reply can cross rounds of an assignment. A timer belongs to one
/// failure, and cannot borrow a later round or a substitute caller.
fn may_resume(
    db: &Connection, member: &Member, failed: ReplyAddress, scope: &Membership, owner: &UserId,
) -> Result<bool, StorageError> {
    if member.started_at.is_none() || member.unproven || member.reply_address() != failed
        || !matches!(member.outcome, None | Some(SubagentOutcome::Error))
    {
        return Ok(false);
    }
    if let Some(caller) = &member.caller {
        return Ok(authority(db, caller, AuthorityFor::SavedCaller, Some(owner))?
            .is_some_and(|now| now.can_direct(scope, caller, member)));
    }
    // Deleting a caller clears its ID but keeps the call site. A genuinely
    // direct round (including a wake without a caller) needs neither.
    Ok(db.query_row(
        "SELECT source != 'dispatch' AND origin IS NULL AND caller_round IS NULL
           FROM subagent_rounds WHERE conversation_id = ?1 AND round = ?2",
        params![member.conversation_id.as_str(), integer(member.round)], |row| row.get(0),
    )?)
}

pub(crate) fn open_in(
    db: &Connection, previous: &Member, opening: &Opening,
) -> Result<Option<ReopenSubagent>, StorageError> {
    let id = &previous.conversation_id;
    let round = previous.round + 1;
    let Some(Address { owner, membership: Some(membership), .. }) = address_in(db, id)? else {
        return Ok(Some(ReopenSubagent::PoolChanged));
    };
    match opening {
        Opening::Dispatch { request, role, max_live, .. } => {
            if *role != previous.role || request.scope != membership { return Ok(Some(ReopenSubagent::PoolChanged)) }
            let job = authority(db, &request.caller, AuthorityFor::Command(&request.invocation.job), Some(&owner))?;
            if !job.is_some_and(|job| job.can_direct(&membership, &request.caller, previous)) {
                return Ok(Some(ReopenSubagent::CallerUnavailable));
            }
            if let Some((_, limit)) = at_limit(db, &owner, *max_live)? {
                return Ok(Some(ReopenSubagent::LimitReached { limit }));
            }
            record_dispatch(db, id, round, previous.number, request, "reopen")?;
        }
        Opening::Direct { input, .. } | Opening::Wake { input, .. } | Opening::Reply { input, .. }
        | Opening::AfterFailure { input, .. } => {
            let (source, caller) = match opening {
                Opening::AfterFailure { failed, .. } => {
                    if !may_resume(db, previous, *failed, &membership, &owner)? {
                        return Ok(Some(ReopenSubagent::NotEnded));
                    }
                    ("wake", previous.caller.clone())
                }
                Opening::Reply { asked, .. } if !previous.replies().accepts(Some(*asked)) => {
                    return Ok(Some(ReopenSubagent::NotEnded));
                }
                Opening::Direct { role, .. } | Opening::Wake { role, .. } if *role != previous.role => {
                    return Ok(Some(ReopenSubagent::PoolChanged));
                }
                Opening::Direct { .. } => ("direct", None),
                _ => ("wake", membership.wake_caller(previous)),
            };
            let caller = caller.as_ref();
            db.execute(
                "INSERT INTO subagent_rounds (conversation_id, round, source, first_input, caller_id, caller_round, origin)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![id.as_str(), integer(round), source, input.as_str(),
                        caller.map(|c| c.conversation.as_str()), caller.and_then(|c| c.round).map(integer),
                        caller.and_then(|c| c.origin.as_ref()).map(BlockId::as_str)],
            )?;
        }
    }
    Ok(None)
}

/// Once no current or retained round points here, the return edge has
/// served its purpose. Follow just the released chain, not every member.
pub(crate) fn release_chain(db: &Connection, previous: RoundId) -> Result<(), StorageError> {
    let mut next = Some(previous);
    let mut remove = db.prepare_cached(
        "DELETE FROM subagent_rounds WHERE conversation_id = ?1 AND round = ?2 AND source != 'unproven'
           AND NOT EXISTS (SELECT 1 FROM members WHERE conversation_id = ?1 AND round = ?2 AND started_at IS NOT NULL)
           AND NOT EXISTS (SELECT 1 FROM subagent_rounds WHERE caller_id = ?1 AND caller_round = ?2)
         RETURNING source, caller_id, caller_round, origin")?;
    while let Some(id) = next {
        next = remove.query_row(params![id.conversation.as_str(), integer(id.round)], |row| Ok(caller(row)))
            .optional()?.transpose()?.flatten().and_then(|caller| caller.id());
    }
    Ok(())
}

/// Deletion removes both kinds of wait: a caller may still be waiting
/// for the work, or already be waiting for its addressed report. Neither
/// will signal the shard after the foreign keys take effect.
pub(crate) fn deleting(
    tx: &Transaction<'_>, id: &ConversationId, released: &mut HashSet<ConversationId>,
) -> Result<(), StorageError> {
    let mut query = tx.prepare_cached(
        "SELECT sender_id FROM pending_wakes WHERE recipient_id = ?1 AND report IN ('prepare', 'ready')
         UNION ALL SELECT sc.root_conversation_id FROM members sc
           WHERE sc.conversation_id = ?1 AND sc.started_at IS NOT NULL AND sc.ended_at IS NULL AND sc.root_conversation_id IS NOT NULL
         UNION ALL SELECT r.caller_id FROM subagent_rounds r JOIN members sc USING (conversation_id, round)
           WHERE r.conversation_id = ?1 AND r.caller_id IS NOT NULL AND r.source != 'unproven' AND sc.ended_at IS NULL")?;
    for row in query.query_map([id.as_str()], |row| row.get::<_, String>(0))? {
        released.insert(decode("conversations", "id", ConversationId::try_from(row?))?);
    }
    let mut edges = tx.prepare_cached(
        "DELETE FROM subagent_rounds WHERE conversation_id = ?1 RETURNING source, caller_id, caller_round, origin")?;
    let mut rows = edges.query([id.as_str()])?;
    while let Some(row) = rows.next()? {
        if let Some(parent) = caller(row)?.and_then(|c| c.id()) {
            release_chain(tx, parent)?;
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub enum End {
    /// A saved end on the session's current path, after all input settled.
    Turn { outcome: SubagentOutcome, error: Option<String>, written: String },
    /// No shutdown mark, saved end, outstanding input or surviving job.
    Interrupted,
}

#[derive(Debug, Clone)]
pub struct Closing {
    pub id: RoundId,
    pub end: End,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Closed {
    pub member: Member,
    pub report: Option<Handoff>,
}

fn waiting(db: &Connection, id: &RoundId) -> Result<bool, StorageError> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM subagent_rounds r
            JOIN members sc USING (conversation_id, round)
            WHERE r.caller_id = ?1 AND r.caller_round = ?2 AND r.source != 'unproven' AND sc.started_at IS NOT NULL AND sc.ended_at IS NULL)
         OR EXISTS(SELECT 1 FROM pending_wakes WHERE sender_id = ?1 AND sender_round = ?2
                     AND report IN ('prepare', 'ready'))",
        params![id.conversation.as_str(), integer(id.round)], |row| row.get(0),
    )?)
}

impl ControlService {
    pub async fn root_awaits_report(&self, root: ConversationId) -> Result<bool, StorageError> {
        self.call(move |db, _| {
            Ok(db.query_row(
                "SELECT EXISTS(SELECT 1 FROM pending_wakes w
                   JOIN members sc ON sc.conversation_id = w.recipient_id
                  WHERE w.sender_id = ?1 AND w.sender_round IS NULL AND w.report IN ('prepare', 'ready')
                    AND NOT sc.enrolled)",
                [root.as_str()], |row| row.get(0),
            )?)
        }).await
    }

    pub async fn waits_for_report(&self, id: RoundId) -> Result<bool, StorageError> {
        self.call(move |db, _| waiting(db, &id)).await
    }
}

/// The active pools and live members at one instant, including workers
/// whose directory is in a different project.
pub struct Roster {
    pub pools: HashMap<ProjectId, String>,
    pub live: Vec<Member>,
}

impl Roster {
    fn read(db: &Connection, user: &UserId) -> Result<Self, StorageError> {
        let mut pools = HashMap::new();
        let mut stmt = db.prepare_cached(
            "SELECT id, pool_workflow_id FROM projects
              WHERE user_id = ?1 AND deleted_at IS NULL AND pool_workflow_id IS NOT NULL")?;
        let mut rows = stmt.query([user.as_str()])?;
        while let Some(row) = rows.next()? {
            let project = decode("projects", "id", ProjectId::try_from(row.get::<_, String>(0)?))?;
            pools.insert(project, row.get(1)?);
        }
        Ok(Self { pools, live: live_in(db, user)? })
    }
}

impl Assignments<'_> {
    pub async fn roster(&self, user: UserId) -> Result<Roster, StorageError> {
        self.0.read(move |db, _| Roster::read(db, &user)).await
    }

    /// A project merge may have brought workers of a different workflow.
    /// Never hand the shard a list to stop later. A pool switch between
    /// those two operations could have made those workers peers again.
    pub async fn reconcile(&self, user: UserId) -> Result<(Roster, Vec<Closed>), StorageError> {
        self.0.call(move |db, now| {
            let tx = db.transaction()?;
            let mut roster = Roster::read(&tx, &user)?;
            let mut work = roster.live.iter().filter_map(|member| {
                let active = member.project_id.as_ref().and_then(|id| roster.pools.get(id));
                policy::displaced(active.map(String::as_str), member.workflow_id.as_deref())
                    .then(|| Conclusion::abort(member.id(), Report::Silent))
            }).collect();
            include_descendants(&tx, &mut work)?;
            for target in &work {
                tx.execute("DELETE FROM pending_wakes WHERE recipient_id = ?1", [target.id.conversation.as_str()])?;
            }
            let ended = close_in(&tx, work, now)?;
            tx.commit()?;
            let stopped: HashSet<_> = ended.iter().map(|closed| &closed.member.conversation_id).collect();
            roster.live.retain(|member| !stopped.contains(&member.conversation_id));
            Ok((roster, ended))
        }).await
    }

    pub async fn finish_rounds(&self, ends: Vec<Closing>) -> Result<Vec<Closed>, StorageError> {
        self.0.call(move |db, now| {
            let tx = db.transaction()?;
            let work = ends.into_iter().map(|Closing { id, end }| Conclusion::finish(id, end));
            let ended = close_in(&tx, work, now)?;
            tx.commit()?;
            Ok(ended)
        }).await
    }

    /// Stop the named assignments. Resolve private descendants inside the
    /// same transaction: a spawn committed just ahead of the stop belongs
    /// to the batch too. A command's named target precedes its descendants
    /// both in the result and when recording its receipt.
    pub async fn stop_rounds(&self, stop: Stop) -> Result<Vec<Closed>, StorageError> {
        self.0.call(move |db, now| {
            let tx = db.transaction()?;
            let (scope, targets, command) = match &stop {
                Stop::User { scope, targets } => (scope, targets.as_slice(), None),
                Stop::Command { scope, target, caller, invocation } => {
                    // A move can change the caller's scope without ending its job.
                    let Some(job) = authority(&tx, caller, AuthorityFor::Command(&invocation.job), None)? else { return Ok(Vec::new()) };
                    (scope, std::slice::from_ref(target), Some((invocation, caller, job)))
                }
            };
            let mut work = Vec::new();
            for id in targets {
                let Some(member) = subagent_by_id_in(&tx, &id.conversation)? else { continue };
                if member.round != id.round || !member.is_running() { continue }
                let active = active_pool(&tx, &member)?;
                if !scope.active_for(&member, active.as_deref()) { continue }
                let report = match &command {
                    None => Report::Caller,
                    Some((_, caller, job)) if job.can_direct(scope, caller, &member) => Report::Silent,
                    Some(_) => continue,
                };
                work.push(Conclusion::abort(member.id(), report));
            }
            if matches!(scope, Membership::Private) {
                include_descendants(&tx, &mut work)?;
            }
            let ended = close_in(&tx, work, now)?;
            if let Some((invocation, ..)) = command && let Some(named) = ended.first() {
                remember(&tx, invocation, &named.member.conversation_id, named.member.number, "abort")?;
            }
            tx.commit()?;
            Ok(ended)
        }).await
    }
}

fn include_descendants(tx: &Transaction<'_>, work: &mut Vec<Conclusion>) -> Result<(), StorageError> {
    let mut seen: HashSet<_> = work.iter().map(|close| close.id.clone()).collect();
    let mut index = 0;
    while let Some(close) = work.get(index) {
        let mut children = tx.prepare_cached(
            "SELECT child.conversation_id, child.round FROM members parent
               JOIN members child ON child.private_parent_id = parent.conversation_id
              WHERE parent.conversation_id = ?1 AND parent.round = ?2 AND parent.ended_at IS NULL
                AND child.started_at IS NOT NULL AND child.ended_at IS NULL AND NOT child.enrolled")?;
        let mut rows = children.query(params![close.id.conversation.as_str(), integer(close.id.round)])?;
        while let Some(row) = rows.next()? {
            let id = RoundId {
                conversation: decode("subagent_conversations", "conversation_id", ConversationId::try_from(row.get::<_, String>(0)?))?,
                round: decode("subagent_conversations", "round", u64::try_from(row.get::<_, i64>(1)?))?,
            };
            if seen.insert(id.clone()) {
                work.push(Conclusion::abort(id, Report::Silent));
            }
        }
        index += 1;
    }
    Ok(())
}

fn close_in(
    tx: &Transaction<'_>, ends: impl IntoIterator<Item = Conclusion>, now: Timestamp,
) -> Result<Vec<Closed>, StorageError> {
    let mut ended = Vec::new();
    let mut reports = Vec::new();
    for Conclusion { id, check_waits, outcome, error, written } in ends {
        if check_waits && waiting(tx, &id)? { continue }
        let changed = tx.execute(
            "UPDATE subagent_conversations SET ended_at = ?3, outcome = ?4, error = ?5
               WHERE conversation_id = ?1 AND started_at IS NOT NULL AND ended_at IS NULL
                 AND EXISTS (SELECT 1 FROM conversation_roles WHERE conversation_id = ?1 AND round = ?2)",
            params![id.conversation.as_str(), integer(id.round), now.as_millisecond(), outcome.as_str(), error],
        )?;
        if changed == 0 {
            continue;
        }
        if outcome == SubagentOutcome::Aborted {
            tx.execute("UPDATE conversation_roles SET stopped = 1 WHERE conversation_id = ?1", [id.conversation.as_str()])?;
            super::wakes::revoke_replies(tx, &id.conversation, "stopped")?;
            super::schedules::hold_calls_in(tx, &id.conversation)?;
        }
        tx.execute("DELETE FROM interrupted_turns WHERE conversation_id = ?1", [id.conversation.as_str()])?;
        tx.execute("UPDATE subagent_rounds SET prompt = NULL WHERE conversation_id = ?1 AND round = ?2",
            params![id.conversation.as_str(), integer(id.round)])?;
        // A report addressed before the stop cannot later escalate or
        // reactivate the stopped recipient, even if its receipt was lost.
        tx.execute("DELETE FROM pending_wakes WHERE sender_id = ?1 AND sender_round = ?2 AND report IN ('prepare', 'ready')",
            params![id.conversation.as_str(), integer(id.round)])?;
        let member = subagent_by_id_in(tx, &id.conversation)?.ok_or_else(|| StorageError::Corrupt {
            table: "subagent_rounds", column: "round", reason: "missing current assignment".to_owned(),
        })?;
        if let Some(written) = written {
            let content = std::iter::once(written.as_str()).chain(error.as_deref())
                .filter(|part| !part.is_empty()).collect::<Vec<_>>().join("\n\n");
            reports.push((ended.len(), content));
        }
        ended.push(Closed { member, report: None });
    }
    // Resolve only against the final set of live rounds. No report can land
    // in the middle of a batch, regardless of insertion order.
    for (index, content) in reports {
        let closed = &mut ended[index];
        closed.report = report_in(tx, &closed.member, content, now)?;
    }
    Ok(ended)
}

fn current(db: &Connection, id: &ConversationId) -> Result<Option<Current>, StorageError> {
    let row: Option<(Option<i64>, bool)> = db.query_row(
        "SELECT sc.round, sc.conversation_id IS NULL OR (sc.started_at IS NOT NULL AND sc.ended_at IS NULL) FROM conversations c
           LEFT JOIN members sc ON sc.conversation_id = ?1
          WHERE c.id = ?1 AND c.archived_at IS NULL", [id.as_str()], |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?;
    row.map(|(round, running)| Ok(Current {
        round: round.map(|n| decode("subagent_conversations", "round", u64::try_from(n))).transpose()?,
        running,
    })).transpose()
}

fn original(db: &Connection, id: &RoundId) -> Result<Option<Caller>, StorageError> {
    Ok(db.query_row(
        "SELECT source, caller_id, caller_round, origin FROM subagent_rounds WHERE conversation_id = ?1 AND round = ?2",
        params![id.conversation.as_str(), integer(id.round)], |row| Ok(caller(row)),
    ).optional()?.transpose()?.flatten())
}

pub(crate) fn report_in(
    tx: &Transaction<'_>, ended: &Member, content: String, now: Timestamp,
) -> Result<Option<Handoff>, StorageError> {
    let Some(to) = policy::address(ended.caller.clone(), |id| current(tx, id), |id| original(tx, id))?
        else { return Ok(None) };
    let title: String = tx.query_row("SELECT coalesce(title, '') FROM conversations WHERE id = ?1",
        [ended.conversation_id.as_str()], |row| row.get(0))?;
    let node = |id: &ConversationId| NodeId::try_from(id.as_str()).expect("a conversation ID is a node ID");
    let child = node(&ended.conversation_id);
    let outcome = match ended.outcome {
        Some(SubagentOutcome::Aborted) => CompletionOutcome::Aborted,
        Some(SubagentOutcome::Error) => CompletionOutcome::Failed,
        Some(SubagentOutcome::Completed) => CompletionOutcome::Completed,
        None => return Ok(None),
    };
    let notice = AgentMessage {
        id: CompletionId { lifetime: Some(ended.role.lifetime.clone()), child: child.clone(), round: ended.round }.block_id(),
        sender: Some(Sender {
            id: child, number: ended.number, description: title, round: ended.round, conversation: None,
        }),
        recipient_id: node(&to.conversation),
        timestamp: ended.ended_at.unwrap_or(now),
        content,
        event: AgentMessageEvent::Completion { outcome },
        origin: None,
    };
    tx.execute(
        "INSERT INTO pending_wakes
           (recipient_id, message_id, sender_id, sender_node, notice, wake_kind, sender_round, report, dispatch_site)
         VALUES (?1, ?2, ?3, ?3, ?4, 'subagent', ?5, 'prepare', ?6)",
        params![ended.conversation_id.as_str(), notice.id.as_str(), to.conversation.as_str(), to_json(&notice), to.round.map(integer),
            to.origin.as_ref().map(BlockId::as_str)],
    )?;
    Ok(Some(Handoff {
        child: ended.conversation_id.clone(), message: notice.id, to: to.conversation, round: to.round,
        enrolled: ended.enrolled,
    }))
}

/// What the shard must retire when the project transaction commits.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ScopeChange {
    pub stopped: Vec<Closed>,
    pub withdrawn: Vec<(ConversationId, BlockId)>,
    pub returned: Vec<ConversationId>,
}

/// Called in the project transaction, before changing the workflow. A job
/// of an old scope cannot delegate after a switch away and back. Work already
/// on the destination workflow survives enabling its pool.
pub(crate) fn change_scope(
    tx: &Transaction<'_>, project: &ProjectId, destination: Option<&str>, deleting: bool, now: Timestamp,
) -> Result<ScopeChange, StorageError> {
    // A close affects enrolled workers only. A different workflow also
    // displaces incompatible private work. Project deletion retires both.
    const LEAVING: &str = "sc.project_id = ?1 AND (?3 OR CASE WHEN ?2 IS NULL THEN sc.enrolled
        ELSE sc.effective_workflow_id IS NOT ?2 END)";
    let args = params![project.as_str(), destination, deleting];
    tx.execute(&format!("UPDATE running_jobs SET delegation = 'expired' WHERE delegation = 'current' AND EXISTS (
          SELECT 1 FROM members sc WHERE sc.conversation_id = running_jobs.conversation_id AND {LEAVING}
          UNION ALL
          SELECT 1 FROM conversations c WHERE c.id = running_jobs.conversation_id AND c.target_project_id = ?1
            AND NOT EXISTS (SELECT 1 FROM subagent_conversations WHERE conversation_id = c.id)
            AND (?3 OR ?2 IS NULL OR COALESCE((SELECT pool_workflow_id FROM projects WHERE id = ?1), c.workflow_id) IS NOT ?2)
        )"), args)?;
    let mut withdrawal = tx.prepare_cached(&format!(
        "DELETE FROM pending_wakes WHERE recipient_id IN (
           SELECT sc.conversation_id FROM members sc WHERE {LEAVING}
             AND (pending_wakes.wake_kind = 'subagent' OR (sc.started_at IS NOT NULL AND sc.ended_at IS NULL)))
         RETURNING sender_id, message_id, report"))?;
    let mut rows = withdrawal.query(args)?;
    let mut withdrawn = Vec::new();
    while let Some(row) = rows.next()? {
        if matches!(row.get::<_, Option<String>>(2)?.as_deref(), Some("prepare" | "ready")) {
            withdrawn.push((
                decode("pending_wakes", "sender_id", ConversationId::try_from(row.get::<_, String>(0)?))?,
                decode("pending_wakes", "message_id", BlockId::try_from(row.get::<_, String>(1)?))?,
            ));
        }
    }
    let mut stmt = tx.prepare_cached(&format!("SELECT * FROM {MEMBERS} sc WHERE {LEAVING}
        AND sc.started_at IS NOT NULL AND sc.ended_at IS NULL"))?;
    let mut rows = stmt.query(args)?;
    let mut ends = Vec::new();
    while let Some(row) = rows.next()? {
        ends.push(Conclusion::abort(subagent_row(row)?.id(), Report::Silent));
    }
    let stopped = close_in(tx, ends, now)?;
    let returned = roles::switch_pool(tx, project, destination, now)?;
    Ok(ScopeChange { stopped, withdrawn, returned })
}
