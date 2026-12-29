//! The durable half of delegation. A live device job, not the caller's
//! labels or current conversation, authorizes each invocation. Only an admission writes an edge. A sender's job owns
//! its replay key until that job ends. A saved session
//! input takes over from the initial prompt; a receipt takes over from an
//! addressed report. Neither transfer needs a transaction across two files.
//! A stop keeps the invocation with the job that authorized it. Only the
//! named target earns a receipt, never a descendant stopped along with it.
//!
//!     member -> current round -> caller's original round -> ...
//!                 |                       ^
//!                 +-- close --> report ---+ (address fixed at close)

mod policy;

pub use policy::{AppendTo, Stop};
use policy::{Authority, Conclusion, Current, Report};

use std::collections::HashSet;
use std::num::NonZeroU32;

use jush_agent_store::CommandScope;
use jush_core_store::StorageError;
use jush_core_store::columns::{decode, integer, json, to_json};
use jush_core_store::running_jobs::{RecordedJob, recorded};
use jush_shared_types::{
    AgentMessage, AgentMessageEvent, Attribution, BlockId, CompletionId, CompletionOutcome, NodeId,
    QueuedMessage, Sender, Timestamp, TurnId,
};
use jush_web_api_protocol::ids::ConversationId;
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};

use super::{Access, Handoff, Index, Member, Membership, Outcome, Reopen, ReplyAddress, ReplyScope, SetupUpdate, Sharing};
use super::members::subagent_by_id_in;
use super::preferences;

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

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Invocation {
    pub job: String,
    pub id: String,
}

#[derive(Debug, Clone)]
pub struct Dispatch {
    pub access: Access,
    pub caller: Caller,
    pub invocation: Invocation,
    pub prompt: QueuedMessage,
}

/// A session asks to start only after accepting the action. Unlike an
/// explicit dispatch it does not refresh the member's profile or model.
#[derive(Debug, Clone)]
pub enum Opening {
    Dispatch { request: Dispatch, update: SetupUpdate },
    Direct(TurnId),
    Wake(TurnId),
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

/// What a repeated call must return, even after the member has moved on.
#[derive(Debug, Clone)]
pub struct Receipt {
    pub target: ConversationId,
    pub number: u64,
    pub operation: Operation,
    pub target_round: Option<u64>,
}

/// Access to private work ends with the root. An independent loan need
/// not end when the conversation that originally created the member does.
pub fn access(
    db: &Connection, sharing: &dyn Sharing, id: &ConversationId,
) -> Result<Option<Access>, StorageError> {
    let root = db.query_row(
        "SELECT sc.conversation_id IS NOT NULL, root.id FROM conversations c
           LEFT JOIN subagent_conversations sc ON sc.conversation_id = c.id
           LEFT JOIN conversations root ON root.id = sc.root_conversation_id WHERE c.id = ?1",
        [id.as_str()], |row| Ok((row.get::<_, bool>(0)?, row.get::<_, Option<String>>(1)?)),
    ).optional()?;
    let Some((member, root)) = root else { return Ok(None) };
    let Some(access) = sharing.access(db, id)? else { return Ok(None) };
    if member && access.membership == Membership::Private {
        let Some(root) = root else { return Ok(None) };
        let root = decode("conversations", "id", ConversationId::try_from(root))?;
        if sharing.access(db, &root)?.is_none() { return Ok(None) }
    }
    Ok(Some(access))
}

enum AuthorityFor<'a> {
    Command(&'a str),
    TimedResume,
}

pub(super) fn current_job(
    db: &Connection, sharing: &dyn Sharing, caller: &Caller, job: &str,
) -> Result<Option<Authority>, StorageError> {
    authority(db, sharing, caller, AuthorityFor::Command(job))
}

fn authority(
    db: &Connection, sharing: &dyn Sharing, caller: &Caller, check: AuthorityFor<'_>,
) -> Result<Option<Authority>, StorageError> {
    let job = match check {
        AuthorityFor::Command(job) => Some(job),
        AuthorityFor::TimedResume => None,
    };
    let row = db.query_row(
        "SELECT CASE WHEN sc.conversation_id IS NULL THEN c.id ELSE sc.root_conversation_id END,
                coalesce(sc.can_spawn, 1), j.reply_generation
           FROM conversations c
           LEFT JOIN subagent_conversations sc ON sc.conversation_id = c.id
           LEFT JOIN running_jobs r ON r.job_id = ?1 AND r.conversation_id = c.id
           LEFT JOIN subagent_jobs j ON j.job_id = r.job_id
          WHERE c.id = ?2 AND sc.round IS ?3
            AND (?1 IS NULL OR (j.delegation = 'current' AND j.round IS ?3 AND sc.ended_at IS NULL))",
        params![job, caller.conversation.as_str(), caller.round.map(integer)],
        |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, bool>(1)?, row.get::<_, Option<i64>>(2)?)),
    ).optional()?;
    let Some((root, can_spawn, generation)) = row else { return Ok(None) };
    let Some(access) = access(db, sharing, &caller.conversation)? else { return Ok(None) };
    Ok(Some(Authority {
        access, can_spawn,
        root: root.map(|id| decode("conversations", "id", ConversationId::try_from(id))).transpose()?,
        reply_generation: generation.map(|n| decode("subagent_jobs", "reply_generation", u64::try_from(n))).transpose()?,
    }))
}

fn reply_scope_in(db: &Connection, sharing: &dyn Sharing, id: &ConversationId) -> Result<ReplyScope, StorageError> {
    if access(db, sharing, id)?.is_none() { return Ok(ReplyScope::Closed) }
    Ok(match subagent_by_id_in(db, id)? {
        Some(member) => member.replies(),
        None => ReplyScope::Conversation,
    })
}

impl Index {
    /// Even an open member can have lost its caller or moved since the
    /// failure. A closed one needs this check again at commit.
    pub async fn failed_member(&self, id: ConversationId, failed: ReplyAddress) -> Result<Option<Member>, StorageError> {
        self.call(move |db, _, sharing| {
            let Some(member) = subagent_by_id_in(db, &id)? else { return Ok(None) };
            let Some(access) = access(db, sharing, &id)? else { return Ok(None) };
            Ok(may_resume(db, sharing, &member, failed, &access.membership)?.then_some(member))
        }).await
    }

    pub async fn reply_scope(&self, sender: ConversationId) -> Result<ReplyScope, StorageError> {
        self.call(move |db, _, sharing| reply_scope_in(db, sharing, &sender)).await
    }

    /// A command may outlive the generation it started in. In particular
    /// don't synthesize an address for an older job with no generation.
    pub async fn request_address<T: Send + 'static>(
        &self, sender: ConversationId, job: String,
        register: impl FnOnce(&Transaction<'_>, Option<jush_shared_types::InputGuard>) -> Result<T, StorageError> + Send + 'static,
    ) -> Result<Option<T>, StorageError> {
        self.call(move |db, _, sharing| {
            let tx = db.transaction()?;
            let guard = match reply_scope_in(&tx, sharing, &sender)? {
                ReplyScope::Closed => return Ok(None),
                ReplyScope::Conversation => None,
                ReplyScope::Assignment(now) => {
                    let caller = Caller { conversation: sender, round: Some(now.round), origin: None };
                    let Some(job) = current_job(&tx, sharing, &caller, &job)? else { return Ok(None) };
                    if job.reply_generation != Some(now.generation) { return Ok(None) }
                    Some(now.guard())
                }
            };
            let registered = register(&tx, guard)?;
            tx.commit()?;
            Ok(Some(registered))
        }).await
    }

    pub async fn stop_replies(&self, sender: ConversationId) -> Result<(), StorageError> {
        self.call(move |db, _, sharing| {
            let tx = db.transaction()?;
            if tx.execute("UPDATE subagent_conversations SET reply_generation = reply_generation + 1 WHERE conversation_id = ?1",
                    [sender.as_str()])? != 0 {
                sharing.revoke(&tx, &sender)?;
            }
            Ok(tx.commit()?)
        }).await
    }

    /// Read the index before the commands. A keeper writes in that order
    /// on start, and removes the command before the index entry on exit.
    pub async fn round_jobs(
        &self, id: RoundId, since: Timestamp,
    ) -> Result<(CommandScope, Vec<RecordedJob>), StorageError> {
        self.0.call(move |db, _| {
            let mut query = db.prepare_cached(
                "SELECT r.*, j.round IS ?2 AS belongs FROM running_jobs r
                   LEFT JOIN subagent_jobs j USING (job_id) WHERE r.conversation_id = ?1")?;
            let mut rows = query.query(params![id.conversation.as_str(), integer(id.round)])?;
            let mut scope = CommandScope { since, jobs: Default::default() };
            let mut current = Vec::new();
            while let Some(row) = rows.next()? {
                let belongs = row.get("belongs")?;
                let job = recorded(row)?;
                scope.jobs.insert(job.job.clone(), (belongs, job.command.clone()));
                if belongs { current.push(job); }
            }
            Ok((scope, current))
        }).await
    }

}

/// The target turn excludes a normal close. A stop, move or switch can
/// still commit while the session opens or an attachment is carried.
fn append_permitted(
    db: &Connection, sharing: &dyn Sharing, caller: &Caller, invocation: &Invocation, target: &ConversationId,
    round: Option<u64>, route: &AppendTo,
) -> Result<Option<u64>, StorageError> {
    let Some(job) = current_job(db, sharing, caller, &invocation.job)? else { return Ok(None) };
    let Some(now) = current(db, sharing, target)? else { return Ok(None) };
    if now.round != round || !now.running || target == &caller.conversation { return Ok(None) }
    let member = subagent_by_id_in(db, target)?;
    let allowed = match route {
        AppendTo::Caller => {
            let Some(id) = caller.id() else { return Ok(None) };
            original(db, &id)?.is_some_and(|to| &to.conversation == target && to.round == round)
        }
        AppendTo::Member(scope) => {
            let Some(target) = &member else { return Ok(None) };
            access(db, sharing, &target.conversation_id)?.is_some_and(|now| &now.membership == scope)
                && job.sees(scope, target)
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

impl Index {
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

    pub async fn dispatch_receipt(&self, invocation: Invocation) -> Result<Option<Receipt>, StorageError> {
        self.0.call(move |db, _| {
            db.query_row(
                "SELECT target_id, number, operation, target_round FROM delegation_receipts WHERE job_id = ?1 AND invocation_id = ?2",
                params![invocation.job, invocation.id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, String>(2)?, row.get::<_, Option<i64>>(3)?)),
            ).optional()?.map(|(target, number, operation, round)| Ok(Receipt {
                target: decode("delegation_receipts", "target_id", ConversationId::try_from(target))?,
                number: decode("delegation_receipts", "number", u64::try_from(number))?,
                operation: Operation::parse(&operation)?,
                target_round: round.map(|n| decode("delegation_receipts", "target_round", u64::try_from(n))).transpose()?,
            })).transpose()
        }).await
    }

    /// Don't copy files or open the recipient for an already stale command.
    /// This read is only a preflight. `begin_append` repeats it before writing.
    pub async fn may_append(
        &self, caller: Caller, invocation: Invocation, target: ConversationId, round: Option<u64>, route: AppendTo,
    ) -> Result<bool, StorageError> {
        self.call(move |db, _, sharing| Ok(append_permitted(db, sharing, &caller, &invocation, &target, round, &route)?.is_some())).await
    }

    /// Pin the destination before crossing into its database. A retry of an
    /// append cannot be interpreted as a request to start another round.
    pub async fn begin_append(
        &self, caller: Caller, invocation: Invocation, target: ConversationId, round: Option<u64>, route: AppendTo,
    ) -> Result<bool, StorageError> {
        self.call(move |db, _, sharing| {
            let tx = db.transaction()?;
            let Some(number) = append_permitted(&tx, sharing, &caller, &invocation, &target, round, &route)? else {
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

pub(super) fn at_limit(
    db: &Connection, limit: Option<NonZeroU32>,
) -> Result<Option<(usize, usize)>, StorageError> {
    let Some(limit) = limit.map(|n| n.get() as usize) else { return Ok(None) };
    let live: i64 = db.query_row(
        "SELECT count(*) FROM subagent_conversations WHERE ended_at IS NULL", [], |row| row.get(0),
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
    remember(db, &dispatch.invocation, id, number, if round == 1 { "spawn" } else { "reopen" })
}

/// A timer belongs to one failure. Unlike a reply it can't borrow a
/// later round, or fall back to a different caller.
fn may_resume(
    db: &Connection, sharing: &dyn Sharing, member: &Member, failed: ReplyAddress, scope: &Membership,
) -> Result<bool, StorageError> {
    if member.unproven || member.reply_address() != failed || !matches!(member.outcome, None | Some(Outcome::Error)) {
        return Ok(false);
    }
    if let Some(caller) = &member.caller {
        return Ok(authority(db, sharing, caller, AuthorityFor::TimedResume)?
            .is_some_and(|now| now.can_direct(scope, caller, member)));
    }
    // Deleting a caller clears its ID but doesn't turn its assignment
    // into direct work.
    Ok(db.query_row(
        "SELECT source != 'dispatch' AND origin IS NULL AND caller_round IS NULL
           FROM subagent_rounds WHERE conversation_id = ?1 AND round = ?2",
        params![member.conversation_id.as_str(), integer(member.round)], |row| row.get(0),
    )?)
}

pub(crate) fn open_in(
    db: &Connection, sharing: &dyn Sharing, previous: &Member, opening: &Opening,
) -> Result<Option<Reopen>, StorageError> {
    let id = &previous.conversation_id;
    let round = previous.round + 1;
    let Some(Access { membership, .. }) = access(db, sharing, id)? else {
        return Ok(Some(Reopen::AccessChanged));
    };
    match opening {
        Opening::Dispatch { request, .. } => {
            if request.access.membership != membership { return Ok(Some(Reopen::AccessChanged)) }
            let job = current_job(db, sharing, &request.caller, &request.invocation.job)?;
            if !job.is_some_and(|job| job.access == request.access && job.can_direct(&membership, &request.caller, previous)) {
                return Ok(Some(Reopen::CallerUnavailable));
            }
            if let Some((_, limit)) = at_limit(db, preferences::limits(db)?.1.max_live)? {
                return Ok(Some(Reopen::LimitReached { limit }));
            }
            record_dispatch(db, id, round, previous.number, request)?;
        }
        Opening::Direct(input) | Opening::Wake(input) | Opening::Reply { input, .. }
        | Opening::AfterFailure { input, .. } => {
            let (source, caller) = match opening {
                Opening::AfterFailure { failed, .. } => {
                    if !may_resume(db, sharing, previous, *failed, &membership)? { return Ok(Some(Reopen::NotEnded)) }
                    ("wake", previous.caller.clone())
                }
                Opening::Reply { asked, .. } if !previous.replies().accepts(Some(*asked)) => {
                    return Ok(Some(Reopen::NotEnded));
                }
                Opening::Direct(_) => ("direct", None),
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
pub fn deleting(
    tx: &Transaction<'_>, id: &ConversationId, released: &mut HashSet<ConversationId>,
) -> Result<(), StorageError> {
    let mut query = tx.prepare_cached(
        "SELECT caller_id FROM subagent_reports WHERE child_id = ?1 AND report IN ('prepare', 'ready')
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

#[derive(Debug, Clone)]
pub enum End {
    /// A saved end on the session's current path, after all input settled.
    Turn { outcome: Outcome, error: Option<String>, written: String },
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
         OR EXISTS(SELECT 1 FROM subagent_reports WHERE caller_id = ?1 AND caller_round = ?2
                     AND report IN ('prepare', 'ready'))",
        params![id.conversation.as_str(), integer(id.round)], |row| row.get(0),
    )?)
}

impl Index {
    /// A member waits for its own current round. A root waits only for
    /// private members and reports, including a report already in its inbox.
    pub async fn waiting(&self, id: ConversationId) -> Result<bool, StorageError> {
        self.call(move |db, _, sharing| {
            if let Some(member) = subagent_by_id_in(db, &id)? {
                return Ok(member.is_running() && waiting(db, &member.id())?);
            }
            let mut owned = db.prepare_cached(
                "SELECT conversation_id FROM subagent_conversations WHERE root_conversation_id = ?1 AND ended_at IS NULL
                 UNION ALL SELECT child_id FROM subagent_reports WHERE caller_id = ?1 AND caller_round IS NULL
                   AND report IN ('prepare', 'ready')")?;
            let mut rows = owned.query([id.as_str()])?;
            while let Some(row) = rows.next()? {
                let child = decode("subagent_conversations", "conversation_id", ConversationId::try_from(row.get::<_, String>(0)?))?;
                if !sharing.shared(db, &child)? { return Ok(true) }
            }
            Ok(false)
        }).await
    }

    /// Even if the program doesn't load the commands, owned conversations
    /// and their waiters are not free to resume on their own.
    pub async fn owns(&self, id: ConversationId) -> Result<bool, StorageError> {
        self.0.call(move |db, _| Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM subagent_conversations WHERE conversation_id = ?1
                             OR (root_conversation_id = ?1 AND ended_at IS NULL))
                 OR EXISTS(SELECT 1 FROM subagent_imports WHERE conversation_id = ?1)
                 OR EXISTS(SELECT 1 FROM subagent_reports WHERE caller_id = ?1 AND report IN ('prepare','ready'))
                 OR EXISTS(SELECT 1 FROM subagent_rounds r JOIN subagent_conversations sc USING (conversation_id, round)
                            WHERE r.caller_id = ?1 AND sc.ended_at IS NULL)",
            [id.as_str()], |row| row.get(0),
        )?)).await
    }

    pub async fn finish_rounds(&self, ends: Vec<Closing>) -> Result<Vec<Closed>, StorageError> {
        self.call(move |db, now, sharing| {
            let tx = db.transaction()?;
            let work = ends.into_iter().map(|Closing { id, end }| Conclusion::finish(id, end));
            let ended = close_in(&tx, sharing, work, now)?;
            tx.commit()?;
            Ok(ended)
        }).await
    }

    /// Stop the named assignments. Resolve private descendants inside the
    /// same transaction: a spawn committed just ahead of the stop belongs
    /// to the batch too. A command's named target precedes its descendants
    /// both in the result and when recording its receipt.
    pub async fn stop_rounds(&self, stop: Stop) -> Result<Vec<Closed>, StorageError> {
        self.call(move |db, now, sharing| {
            let tx = db.transaction()?;
            let (scope, targets, command) = match &stop {
                Stop::User { scope, targets } => (scope, targets.as_slice(), None),
                Stop::Command { scope, target, caller, invocation } => {
                    // A move can change the caller's scope without ending its job.
                    let Some(job) = current_job(&tx, sharing, caller, &invocation.job)? else { return Ok(Vec::new()) };
                    (scope, std::slice::from_ref(target), Some((invocation, caller, job)))
                }
            };
            let mut work = Vec::new();
            for id in targets {
                let Some(member) = subagent_by_id_in(&tx, &id.conversation)? else { continue };
                if member.round != id.round || !member.is_running() { continue }
                if !access(&tx, sharing, &member.conversation_id)?.is_some_and(|active| active.membership == *scope) {
                    continue;
                }
                let report = match &command {
                    None => Report::Caller,
                    Some((_, caller, job)) if job.can_direct(scope, caller, &member) => Report::Silent,
                    Some(_) => continue,
                };
                work.push(Conclusion::abort(member.id(), report));
            }
            if matches!(scope, Membership::Private) {
                include_descendants(&tx, sharing, &mut work)?;
            }
            let ended = close_in(&tx, sharing, work, now)?;
            if let Some((invocation, ..)) = command && let Some(named) = ended.first() {
                remember(&tx, invocation, &named.member.conversation_id, named.member.number, "abort")?;
            }
            tx.commit()?;
            Ok(ended)
        }).await
    }
}

fn include_descendants(tx: &Transaction<'_>, sharing: &dyn Sharing, work: &mut Vec<Conclusion>) -> Result<(), StorageError> {
    let mut seen: HashSet<_> = work.iter().map(|close| close.id.clone()).collect();
    let mut index = 0;
    while let Some(close) = work.get(index) {
        let mut children = tx.prepare_cached(
            "SELECT child.conversation_id, child.round FROM subagent_conversations parent
               JOIN subagent_conversations child ON child.private_parent_id = parent.conversation_id
              WHERE parent.conversation_id = ?1 AND parent.round = ?2 AND parent.ended_at IS NULL
                AND child.ended_at IS NULL")?;
        let mut rows = children.query(params![close.id.conversation.as_str(), integer(close.id.round)])?;
        while let Some(row) = rows.next()? {
            let id = RoundId {
                conversation: decode("subagent_conversations", "conversation_id", ConversationId::try_from(row.get::<_, String>(0)?))?,
                round: decode("subagent_conversations", "round", u64::try_from(row.get::<_, i64>(1)?))?,
            };
            if !sharing.shared(tx, &id.conversation)? && seen.insert(id.clone()) {
                work.push(Conclusion::abort(id, Report::Silent));
            }
        }
        index += 1;
    }
    Ok(())
}

fn close_in(
    tx: &Transaction<'_>, sharing: &dyn Sharing, ends: impl IntoIterator<Item = Conclusion>, now: Timestamp,
) -> Result<Vec<Closed>, StorageError> {
    let mut ended = Vec::new();
    let mut reports = Vec::new();
    for Conclusion { id, check_waits, outcome, error, written } in ends {
        if check_waits && waiting(tx, &id)? { continue }
        let changed = tx.execute(
            "UPDATE subagent_conversations SET ended_at = ?3, outcome = ?4, error = ?5
               WHERE conversation_id = ?1 AND round = ?2 AND ended_at IS NULL",
            params![id.conversation.as_str(), integer(id.round), now.as_millisecond(), outcome.as_str(), error],
        )?;
        if changed == 0 {
            continue;
        }
        if outcome == Outcome::Aborted {
            sharing.revoke(tx, &id.conversation)?;
            sharing.availability_changed(tx, &id.conversation, now)?;
        }
        tx.execute("DELETE FROM interrupted_turns WHERE conversation_id = ?1", [id.conversation.as_str()])?;
        let attribution = if written.is_some() {
            tx.query_row("SELECT prompt FROM subagent_rounds WHERE conversation_id = ?1 AND round = ?2",
                params![id.conversation.as_str(), integer(id.round)], |row| row.get::<_, Option<String>>(0))?
                .map(|text| json::<QueuedMessage>("subagent_rounds", "prompt", &text)).transpose()?
                .map(|prompt| Attribution { labels: prompt.labels, assignment_id: prompt.assignment_id }).unwrap_or_default()
        } else { Attribution::default() };
        tx.execute("UPDATE subagent_rounds SET prompt = NULL WHERE conversation_id = ?1 AND round = ?2",
            params![id.conversation.as_str(), integer(id.round)])?;
        // A report addressed before the stop cannot later escalate or
        // reactivate the stopped recipient, even if its receipt was lost.
        tx.execute("DELETE FROM subagent_reports WHERE caller_id = ?1 AND caller_round = ?2 AND report IN ('prepare', 'ready')",
            params![id.conversation.as_str(), integer(id.round)])?;
        let member = subagent_by_id_in(tx, &id.conversation)?.ok_or_else(|| StorageError::Corrupt {
            table: "subagent_rounds", column: "round", reason: "missing current assignment".to_owned(),
        })?;
        if let Some(written) = written {
            let content = std::iter::once(written.as_str()).chain(error.as_deref())
                .filter(|part| !part.is_empty()).collect::<Vec<_>>().join("\n\n");
            reports.push((ended.len(), content, attribution));
        }
        ended.push(Closed { member, report: None });
    }
    // Resolve only against the final set of live rounds. No report can land
    // in the middle of a batch, regardless of insertion order.
    for (index, content, attribution) in reports {
        let closed = &mut ended[index];
        Member::apply_titles(std::slice::from_mut(&mut closed.member), sharing)?;
        closed.report = report_in(tx, sharing, &closed.member, content, attribution, now)?;
    }
    Ok(ended)
}

fn current(db: &Connection, sharing: &dyn Sharing, id: &ConversationId) -> Result<Option<Current>, StorageError> {
    if access(db, sharing, id)?.is_none() { return Ok(None) }
    let row: Option<(Option<i64>, bool)> = db.query_row(
        "SELECT sc.round, sc.ended_at IS NULL FROM conversations c
           LEFT JOIN subagent_conversations sc ON sc.conversation_id = c.id
          WHERE c.id = ?1", [id.as_str()], |row| Ok((row.get(0)?, row.get(1)?)),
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
    tx: &Transaction<'_>, sharing: &dyn Sharing, ended: &Member, content: String, attribution: Attribution, now: Timestamp,
) -> Result<Option<Handoff>, StorageError> {
    let Some(to) = policy::address(ended.caller.clone(), |id| current(tx, sharing, id), |id| original(tx, id))?
        else { return Ok(None) };
    let node = |id: &ConversationId| NodeId::try_from(id.as_str()).expect("a conversation ID is a node ID");
    let child = node(&ended.conversation_id);
    let outcome = match ended.outcome {
        Some(Outcome::Aborted) => CompletionOutcome::Aborted,
        Some(Outcome::Error) => CompletionOutcome::Failed,
        Some(Outcome::Completed) => CompletionOutcome::Completed,
        None => return Ok(None),
    };
    let notice = AgentMessage {
        id: CompletionId { child: child.clone(), round: ended.round }.block_id(),
        sender: Some(Sender {
            id: child, number: ended.number, description: ended.description.clone(), round: ended.round,
        }),
        recipient_id: node(&to.conversation),
        timestamp: ended.ended_at.unwrap_or(now),
        content,
        event: AgentMessageEvent::Completion { outcome },
        origin: None,
        labels: attribution.labels,
        assignment_id: attribution.assignment_id,
    };
    tx.execute(
        "INSERT INTO subagent_reports
           (child_id, message_id, caller_id, notice, caller_round, report, dispatch_site)
         VALUES (?1, ?2, ?3, ?4, ?5, 'prepare', ?6)",
        params![ended.conversation_id.as_str(), notice.id.as_str(), to.conversation.as_str(), to_json(&notice), to.round.map(integer),
            to.origin.as_ref().map(BlockId::as_str)],
    )?;
    Ok(Some(Handoff {
        child: ended.conversation_id.clone(), message: notice.id, to: to.conversation, round: to.round,
    }))
}

/// What to publish after a change of sharing rules commits.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ScopeChange {
    pub stopped: Vec<Closed>,
    pub withdrawn: Vec<(ConversationId, BlockId)>,
}

/// The program chooses the displaced members and jobs in its transaction.
/// A switch back must not restore an earlier job's authority. Don't expand
/// this batch to descendants that the program decided could stay.
pub fn displace_in(
    tx: &Transaction<'_>, sharing: &dyn Sharing, jobs: &[String], displaced: &[ConversationId], now: Timestamp,
) -> Result<ScopeChange, StorageError> {
    for job in jobs {
        tx.execute("UPDATE subagent_jobs SET delegation = 'expired' WHERE job_id = ?1 AND delegation = 'current'", [job])?;
    }
    let mut withdrawal = tx.prepare_cached(
        "DELETE FROM subagent_reports WHERE child_id = ?1 RETURNING caller_id, message_id, report")?;
    let mut withdrawn = Vec::new();
    let mut ends = Vec::new();
    for id in displaced {
        let mut rows = withdrawal.query([id.as_str()])?;
        while let Some(row) = rows.next()? {
            if matches!(row.get::<_, String>(2)?.as_str(), "prepare" | "ready") {
                withdrawn.push((
                    decode("subagent_reports", "caller_id", ConversationId::try_from(row.get::<_, String>(0)?))?,
                    decode("subagent_reports", "message_id", BlockId::try_from(row.get::<_, String>(1)?))?,
                ));
            }
        }
        if let Some(member) = subagent_by_id_in(tx, id)?.filter(Member::is_running) {
            ends.push(Conclusion::abort(member.id(), Report::Silent));
        }
    }
    Ok(ScopeChange { stopped: close_in(tx, sharing, ends, now)?, withdrawn })
}
