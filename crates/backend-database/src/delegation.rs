//! The durable half of delegation. Only an admission writes an edge. A
//! sender's job owns its replay key until that job ends. A saved session
//! input takes over from the initial prompt; a receipt takes over from an
//! addressed report. Neither transfer needs a transaction across two files.
//!
//!     member -> current round -> caller's original round -> ...
//!                 |                       ^
//!                 +-- close --> report ---+ (address fixed at close)

use std::collections::HashSet;

use jush_agent_store::CommandScope;

use jush_shared_types::{
    AgentMessage, AgentMessageEvent, BlockId, CommandId, CompletionId, CompletionOutcome, DeviceId, NodeId,
    QueuedMessage, Sender, Timestamp, TurnId,
};
use jush_web_api_protocol::ids::{ConversationId, ProjectId, UserId};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};

use super::StorageError;
use super::columns::{decode, integer, json, to_json};
use super::control::ControlService;
use super::wakes::Handoff;
use super::subagent_conversations::{
    MEMBERS, ReopenSubagent, SubagentConversationRecord as Member, SubagentOutcome, subagent_by_id_in,
    subagent_row,
};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RoundId {
    pub conversation: ConversationId,
    pub round: u64,
}

/// A job in this assignment that might have lost its command record.
pub struct IndexedJob {
    pub job: String,
    pub device: DeviceId,
    pub command: Option<CommandId>,
    pub sent: bool,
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
    if row.get::<_, String>("source")? == "unproven" {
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

#[derive(Debug, Clone)]
pub struct Invocation {
    pub job: String,
    pub id: String,
}

#[derive(Debug, Clone)]
pub struct Dispatch {
    pub caller: Caller,
    pub invocation: Option<Invocation>,
    pub prompt: QueuedMessage,
}

/// A session asks to start only after accepting the action. Unlike an
/// explicit dispatch it does not refresh the member's profile or model.
#[derive(Debug, Clone)]
pub enum Opening {
    Dispatch { request: Dispatch, max_live: Option<usize> },
    Direct(TurnId),
    Wake(TurnId),
}

/// What a repeated call must return, even after the member has moved on.
#[derive(Debug, Clone)]
pub struct Receipt {
    pub target: ConversationId,
    pub number: u64,
    pub operation: String,
    pub target_round: Option<u64>,
}

fn current_job(db: &Connection, caller: &Caller, invocation: &Invocation) -> Result<bool, StorageError> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM running_jobs j
           JOIN conversations c ON c.id = j.conversation_id
           LEFT JOIN subagent_conversations sc ON sc.conversation_id = c.id
           WHERE j.job_id = ?1 AND j.conversation_id = ?2 AND j.delegation = 'current'
             AND c.archived_at IS NULL AND j.round IS ?3 AND sc.round IS j.round AND sc.ended_at IS NULL)",
        params![invocation.job, caller.conversation.as_str(), caller.round.map(integer)],
        |row| row.get(0),
    )?)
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
                    SELECT conversation_id FROM subagent_conversations WHERE ended_at IS NULL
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

    /// Only read a saved answer when it could end a round. A restart
    /// first consumes its mark, and the final close checks waits again.
    pub async fn ready_to_finish(&self, id: ConversationId) -> Result<Option<Member>, StorageError> {
        self.call(move |db, _| {
            let Some(member) = subagent_by_id_in(db, &id)?.filter(Member::is_running) else { return Ok(None) };
            let marked = db.query_row("SELECT EXISTS(SELECT 1 FROM interrupted_turns WHERE conversation_id = ?1)",
                [id.as_str()], |row| row.get::<_, bool>(0))?;
            Ok((!marked && !waiting(db, &member.id())?).then_some(member))
        }).await
    }

    /// Read the index before the commands. A keeper writes in that order
    /// on start, and removes the command before the index entry on exit.
    pub async fn round_jobs(
        &self, id: RoundId, since: Timestamp,
    ) -> Result<(CommandScope, Vec<IndexedJob>), StorageError> {
        self.call(move |db, _| {
            let mut query = db.prepare_cached(
                "SELECT job_id, device_id, command_id, sent, round IS ?2 FROM running_jobs WHERE conversation_id = ?1")?;
            let mut rows = query.query(params![id.conversation.as_str(), integer(id.round)])?;
            let mut scope = CommandScope { since, jobs: Default::default() };
            let mut current = Vec::new();
            while let Some(row) = rows.next()? {
                let job = row.get::<_, String>(0)?;
                let belongs = row.get(4)?;
                scope.jobs.insert(job.clone(), belongs);
                if belongs {
                    current.push(IndexedJob {
                        job,
                        device: decode("running_jobs", "device_id", DeviceId::try_from(row.get::<_, String>(1)?))?,
                        command: row.get::<_, Option<String>>(2)?
                            .map(|id| decode("running_jobs", "command_id", CommandId::try_from(id))).transpose()?,
                        sent: row.get(3)?,
                    });
                }
            }
            Ok((scope, current))
        }).await
    }

    pub async fn dispatch_receipt(&self, invocation: Invocation) -> Result<Option<Receipt>, StorageError> {
        self.call(move |db, _| {
            db.query_row(
                "SELECT target_id, number, operation, target_round FROM delegation_receipts WHERE job_id = ?1 AND invocation_id = ?2",
                params![invocation.job, invocation.id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get(2)?, row.get::<_, Option<i64>>(3)?)),
            ).optional()?.map(|(target, number, operation, round)| Ok(Receipt {
                target: decode("delegation_receipts", "target_id", ConversationId::try_from(target))?,
                number: decode("delegation_receipts", "number", u64::try_from(number))?,
                operation,
                target_round: round.map(|n| decode("delegation_receipts", "target_round", u64::try_from(n))).transpose()?,
            })).transpose()
        }).await
    }

    /// Pin the destination before crossing into its database. A retry of an
    /// append cannot be interpreted as a request to start another round.
    pub async fn begin_append(
        &self, caller: Caller, invocation: Invocation, target: ConversationId, round: Option<u64>, number: u64,
    ) -> Result<bool, StorageError> {
        self.call(move |db, _| {
            let tx = db.transaction()?;
            if !current_job(&tx, &caller, &invocation)? || !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM conversations c
                   LEFT JOIN subagent_conversations sc ON sc.conversation_id = c.id
                  WHERE c.id = ?1 AND c.archived_at IS NULL AND sc.round IS ?2 AND sc.ended_at IS NULL)",
                params![target.as_str(), round.map(integer)], |row| row.get::<_, bool>(0),
            )? {
                return Ok(false);
            }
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
        self.call(move |db, _| {
            db.execute("UPDATE delegation_receipts SET operation = 'append'
                         WHERE job_id = ?1 AND invocation_id = ?2 AND operation = 'appending'",
                params![invocation.job, invocation.id])?;
            Ok(())
        }).await
    }

    pub async fn pending_prompt(&self, id: RoundId) -> Result<Option<QueuedMessage>, StorageError> {
        self.call(move |db, _| {
            let prompt: Option<String> = db.query_row(
                "SELECT prompt FROM subagent_rounds WHERE conversation_id = ?1 AND round = ?2",
                params![id.conversation.as_str(), integer(id.round)], |row| row.get(0),
            ).optional()?.flatten();
            prompt.map(|text| json("subagent_rounds", "prompt", &text)).transpose()
        }).await
    }
}

pub(crate) fn admits(db: &Connection, dispatch: &Dispatch, owner: &UserId) -> Result<bool, StorageError> {
    let caller = &dispatch.caller;
    if let Some(invocation) = &dispatch.invocation
        && !current_job(db, caller, invocation)?
    {
        return Ok(false);
    }
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversations c
           LEFT JOIN subagent_conversations sc ON sc.conversation_id = c.id
           WHERE c.id = ?1 AND c.user_id = ?2 AND c.archived_at IS NULL
             AND sc.round IS ?3 AND sc.ended_at IS NULL)",
        params![caller.conversation.as_str(), owner.as_str(), caller.round.map(integer)], |row| row.get(0),
    )?)
}

pub(crate) fn at_limit(
    db: &Connection, owner: &UserId, limit: Option<usize>,
) -> Result<Option<(usize, usize)>, StorageError> {
    let Some(limit) = limit else { return Ok(None) };
    let live: i64 = db.query_row(
        "SELECT COUNT(*) FROM subagent_conversations sc JOIN conversations c ON c.id = sc.conversation_id
         WHERE c.user_id = ?1 AND sc.ended_at IS NULL", [owner.as_str()], |row| row.get(0),
    )?;
    let live = decode("subagent_conversations", "count", usize::try_from(live))?;
    Ok((live >= limit).then_some((live, limit)))
}

pub(crate) fn record_dispatch(
    db: &Connection, id: &ConversationId, round: u64, number: u64, dispatch: &Dispatch,
) -> Result<(), StorageError> {
    let caller = &dispatch.caller;
    db.execute(
        "INSERT INTO subagent_rounds (conversation_id, round, caller_id, caller_round, origin, source, first_input, prompt)
         VALUES (?1, ?2, ?3, ?4, ?5, 'dispatch', ?6, ?7)",
        params![id.as_str(), integer(round), caller.conversation.as_str(), caller.round.map(integer),
                caller.origin.as_ref().map(BlockId::as_str), dispatch.prompt.id.as_str(), to_json(&dispatch.prompt)],
    )?;
    if let Some(invocation) = &dispatch.invocation {
        remember(db, invocation, id, number, if round == 1 { "spawn" } else { "reopen" })?;
    }
    Ok(())
}

pub(crate) fn open_in(
    db: &Connection, previous: &Member, opening: &Opening,
) -> Result<Option<ReopenSubagent>, StorageError> {
    let id = &previous.conversation_id;
    let round = previous.round + 1;
    let (owner, pool, archived): (String, Option<String>, bool) = db.query_row(
        "SELECT c.user_id, p.pool_workflow_id,
                c.archived_at IS NOT NULL OR p.deleted_at IS NOT NULL OR
                (p.pool_workflow_id IS NULL AND (root.id IS NULL OR root.archived_at IS NOT NULL))
           FROM subagent_conversations sc JOIN conversations c ON c.id = sc.conversation_id
           LEFT JOIN projects p ON p.id = sc.project_id LEFT JOIN conversations root ON root.id = sc.root_conversation_id
          WHERE sc.conversation_id = ?1", [id.as_str()], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    if archived || (pool.is_some() && pool != previous.workflow_id) {
        return Ok(Some(ReopenSubagent::PoolChanged));
    }
    match opening {
        Opening::Dispatch { request, max_live } => {
            let owner = decode("conversations", "user_id", UserId::try_from(owner))?;
            if !admits(db, request, &owner)? || (pool.is_none()
                && previous.private_parent_id.as_ref() != Some(&request.caller.conversation))
            {
                return Ok(Some(ReopenSubagent::CallerUnavailable));
            }
            if let Some((_, limit)) = at_limit(db, &owner, *max_live)? {
                return Ok(Some(ReopenSubagent::LimitReached { limit }));
            }
            record_dispatch(db, id, round, previous.number, request)?;
        }
        Opening::Direct(input) | Opening::Wake(input) => {
            let direct = matches!(opening, Opening::Direct(_));
            // Leaving a pool restores the private parent. Never turn a loan
            // into a subscription, or a direct conversation into a dispatch.
            let home;
            let caller = match previous.caller.as_ref() {
                _ if direct => None,
                Some(caller) if pool.is_some() || previous.private_parent_id.as_ref() == Some(&caller.conversation) => Some(caller),
                Some(_) if previous.private_parent_id == previous.root_conversation_id => {
                    home = previous.root_conversation_id.clone().map(|conversation| Caller {
                        conversation, round: None, origin: previous.private_origin.clone(),
                    });
                    home.as_ref()
                }
                // A former loan doesn't identify a nested parent's round.
                _ => None,
            };
            db.execute(
                "INSERT INTO subagent_rounds (conversation_id, round, source, first_input, caller_id, caller_round, origin)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![id.as_str(), integer(round), if direct { "direct" } else { "wake" }, input.as_str(),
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
           AND NOT EXISTS (SELECT 1 FROM subagent_conversations WHERE conversation_id = ?1 AND round = ?2)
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
         UNION ALL SELECT sc.root_conversation_id FROM subagent_conversations sc
           WHERE sc.conversation_id = ?1 AND sc.ended_at IS NULL AND sc.root_conversation_id IS NOT NULL
         UNION ALL SELECT r.caller_id FROM subagent_rounds r JOIN subagent_conversations sc USING (conversation_id, round)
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

/// The reason for a stop determines the report policy, not the caller of
/// the closing function. Private descendants stop without a second report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    Private,
    Pool,
    Command { pool: bool },
    Cascade,
    Scope,
}

#[derive(Debug, Clone)]
pub enum End {
    /// A saved end on the session's current path, after all input settled.
    Turn { outcome: SubagentOutcome, error: Option<String>, written: String },
    Stopped(Stop),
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
            JOIN subagent_conversations sc USING (conversation_id, round)
            WHERE r.caller_id = ?1 AND r.caller_round = ?2 AND r.source != 'unproven' AND sc.ended_at IS NULL)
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
                   JOIN subagent_conversations sc ON sc.conversation_id = w.recipient_id
                   LEFT JOIN projects p ON p.id = sc.project_id AND p.deleted_at IS NULL
                  WHERE w.sender_id = ?1 AND w.sender_round IS NULL AND w.report IN ('prepare', 'ready')
                    AND (p.pool_workflow_id IS NULL OR p.pool_workflow_id IS NOT sc.workflow_id))",
                [root.as_str()], |row| row.get(0),
            )?)
        }).await
    }

    pub async fn waits_for_report(&self, id: RoundId) -> Result<bool, StorageError> {
        self.call(move |db, _| waiting(db, &id)).await
    }

    pub async fn finish_rounds(&self, ends: Vec<Closing>) -> Result<Vec<Closed>, StorageError> {
        self.call(move |db, now| {
            let tx = db.transaction()?;
            let ended = close_in(&tx, ends, now)?;
            tx.commit()?;
            Ok(ended)
        }).await
    }

    /// Stop the named assignments. Resolve private descendants inside the
    /// same transaction: a spawn committed just ahead of the stop belongs
    /// to the batch too. No new dispatch from a stopped caller can follow.
    pub async fn stop_rounds(
        &self, targets: Vec<RoundId>, reason: Stop, command: Option<(Caller, Invocation)>,
    ) -> Result<Vec<Closed>, StorageError> {
        self.call(move |db, now| {
            let tx = db.transaction()?;
            if let Some((caller, invocation)) = &command
                && !current_job(&tx, caller, invocation)?
            {
                return Ok(Vec::new());
            }
            let mut work = Vec::new();
            for id in targets {
                // Enabling a pool can keep an assignment live. An old private
                // Stop must not follow it into that pool (or vice versa).
                let pool = match reason {
                    Stop::Private => Some(false),
                    Stop::Pool => Some(true),
                    Stop::Command { pool } => Some(pool),
                    Stop::Scope | Stop::Cascade => None,
                };
                if let Some(expected) = pool {
                    let active = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM subagent_conversations sc
                          JOIN projects p ON p.id = sc.project_id AND p.deleted_at IS NULL
                          WHERE sc.conversation_id = ?1 AND p.pool_workflow_id = sc.workflow_id)",
                        [id.conversation.as_str()], |row| row.get::<_, bool>(0),
                    )?;
                    if active != expected { continue }
                }
                work.push(Closing { id, end: End::Stopped(reason) });
            }
            let mut seen: HashSet<_> = work.iter().map(|close| close.id.clone()).collect();
            let mut index = 0;
            while let Some(close) = work.get(index).cloned() {
                let mut children = tx.prepare_cached(
                    "SELECT child.conversation_id, child.round FROM subagent_conversations parent
                       JOIN subagent_conversations child ON child.private_parent_id = parent.conversation_id
                       LEFT JOIN projects p ON p.id = parent.project_id AND p.deleted_at IS NULL
                      WHERE parent.conversation_id = ?1 AND parent.round = ?2 AND parent.ended_at IS NULL
                        AND child.ended_at IS NULL AND (p.pool_workflow_id IS NULL OR p.pool_workflow_id IS NOT parent.workflow_id)")?;
                let mut rows = children.query(params![close.id.conversation.as_str(), integer(close.id.round)])?;
                while let Some(row) = rows.next()? {
                    let id = RoundId {
                        conversation: decode("subagent_conversations", "conversation_id", ConversationId::try_from(row.get::<_, String>(0)?))?,
                        round: decode("subagent_conversations", "round", u64::try_from(row.get::<_, i64>(1)?))?,
                    };
                    if seen.insert(id.clone()) {
                        work.push(Closing { id, end: End::Stopped(Stop::Cascade) });
                    }
                }
                index += 1;
            }
            if reason == Stop::Scope {
                for target in &work {
                    tx.execute("DELETE FROM pending_wakes WHERE recipient_id = ?1 AND EXISTS (
                        SELECT 1 FROM subagent_conversations WHERE conversation_id = ?1 AND round = ?2 AND ended_at IS NULL)",
                        params![target.id.conversation.as_str(), integer(target.id.round)])?;
                }
            }
            let ended = close_in(&tx, work, now)?;
            if let Some((_, invocation)) = command && let Some(first) = ended.first() {
                remember(&tx, &invocation, &first.member.conversation_id, first.member.number, "abort")?;
            }
            tx.commit()?;
            Ok(ended)
        }).await
    }
}

fn close_in(tx: &Transaction<'_>, ends: Vec<Closing>, now: Timestamp) -> Result<Vec<Closed>, StorageError> {
    let mut ended = Vec::new();
    let mut reports = Vec::new();
    for Closing { id, end } in ends {
        let (outcome, error, written) = match end {
            End::Turn { outcome, error, written } => {
                if waiting(tx, &id)? {
                    continue;
                }
                (outcome, error, Some(written))
            }
            End::Stopped(Stop::Private | Stop::Pool) | End::Interrupted => (SubagentOutcome::Aborted, None, Some(String::new())),
            End::Stopped(_) => (SubagentOutcome::Aborted, None, None),
        };
        let error = (outcome == SubagentOutcome::Error)
            .then(|| error.unwrap_or_else(|| "the subagent failed".to_owned()));
        let changed = tx.execute(
            "UPDATE subagent_conversations SET ended_at = ?3, outcome = ?4, error = ?5
               WHERE conversation_id = ?1 AND round = ?2 AND ended_at IS NULL",
            params![id.conversation.as_str(), integer(id.round), now.as_millisecond(), outcome.as_str(), error],
        )?;
        if changed == 0 {
            continue;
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

/// Follow only original edges. A missing caller or an archived conversation
/// ends the chain. A stopped or reused member is not the original caller.
fn address(db: &Connection, child: &Member) -> Result<Option<Caller>, StorageError> {
    let mut next = child.caller.clone();
    let mut seen = HashSet::new();
    while let Some(candidate) = next {
        let id = candidate.conversation.as_str();
        let active: Option<(Option<i64>, bool)> = db.query_row(
            "SELECT sc.round, sc.ended_at IS NULL FROM conversations c
               LEFT JOIN subagent_conversations sc ON sc.conversation_id = c.id
              WHERE c.id = ?1 AND c.archived_at IS NULL", [id], |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?;
        let Some((round, running)) = active else { break };
        if round == candidate.round.map(integer) && running {
            return Ok(Some(candidate));
        }
        let Some(old) = candidate.round else { break };
        if !seen.insert((candidate.conversation.clone(), old)) {
            break;
        }
        next = db.query_row(
            "SELECT source, caller_id, caller_round, origin FROM subagent_rounds WHERE conversation_id = ?1 AND round = ?2",
            params![id, integer(old)], |row| Ok(caller(row)),
        ).optional()?.transpose()?.flatten();
    }
    Ok(None)
}

pub(crate) fn report_in(
    tx: &Transaction<'_>, ended: &Member, content: String, now: Timestamp,
) -> Result<Option<Handoff>, StorageError> {
    let Some(to) = address(tx, ended)? else { return Ok(None) };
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
        id: CompletionId { child: child.clone(), round: ended.round }.block_id(),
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
        pool: ended.project_id.clone().zip(ended.workflow_id.clone()),
    }))
}

/// What the shard must retire when the project transaction commits.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ScopeChange {
    pub stopped: Vec<Closed>,
    pub withdrawn: Vec<(ConversationId, BlockId)>,
}

/// Called in the project transaction, before changing the workflow. A job
/// of an old scope cannot delegate after a switch away and back. Work already
/// on the destination workflow survives enabling its pool.
pub(crate) fn change_scope(
    tx: &Transaction<'_>, project: &ProjectId, destination: Option<&str>, now: Timestamp,
) -> Result<ScopeChange, StorageError> {
    tx.execute(
        "UPDATE running_jobs SET delegation = 'expired' WHERE conversation_id IN (
          SELECT c.id FROM conversations c LEFT JOIN subagent_conversations sc ON sc.conversation_id = c.id
           WHERE (sc.project_id = ?1 OR c.target_project_id = ?1)
             AND (?2 IS NULL OR CASE WHEN sc.conversation_id IS NOT NULL THEN sc.workflow_id
                    ELSE COALESCE((SELECT pool_workflow_id FROM projects WHERE id = ?1), c.workflow_id) END IS NOT ?2))",
        params![project.as_str(), destination],
    )?;
    let mut withdrawal = tx.prepare_cached(
        "DELETE FROM pending_wakes WHERE recipient_id IN (
           SELECT conversation_id FROM subagent_conversations WHERE project_id = ?1 AND ended_at IS NULL
             AND (?2 IS NULL OR workflow_id IS NOT ?2))
           OR (wake_kind = 'subagent' AND recipient_id IN (
           SELECT conversation_id FROM subagent_conversations WHERE project_id = ?1
             AND (?2 IS NULL OR workflow_id IS NOT ?2)))
         RETURNING sender_id, message_id, report")?;
    let mut rows = withdrawal.query(params![project.as_str(), destination])?;
    let mut withdrawn = Vec::new();
    while let Some(row) = rows.next()? {
        if matches!(row.get::<_, Option<String>>(2)?.as_deref(), Some("prepare" | "ready")) {
            withdrawn.push((
                decode("pending_wakes", "sender_id", ConversationId::try_from(row.get::<_, String>(0)?))?,
                decode("pending_wakes", "message_id", BlockId::try_from(row.get::<_, String>(1)?))?,
            ));
        }
    }
    let mut stmt = tx.prepare_cached(&format!(
        "SELECT * FROM {MEMBERS} WHERE project_id = ?1 AND ended_at IS NULL AND (?2 IS NULL OR workflow_id IS NOT ?2)"))?;
    let mut rows = stmt.query(params![project.as_str(), destination])?;
    let mut ends = Vec::new();
    while let Some(row) = rows.next()? {
        ends.push(Closing { id: subagent_row(row)?.id(), end: End::Stopped(Stop::Scope) });
    }
    Ok(ScopeChange { stopped: close_in(tx, ends, now)?, withdrawn })
}
