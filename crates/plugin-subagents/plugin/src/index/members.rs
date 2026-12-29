//! A private origin never follows a loan. Only the current round names
//! the caller and the first input for the work a member is doing now.

use std::collections::HashSet;

use jush_agent_store::ExecutionInput;
use jush_core_store::StorageError;
use jush_core_store::columns::{decode, instant, integer, to_json};
use jush_core_store::conversation_index::{ConversationRecord, ConversationStart, Creation, create_in};
use jush_shared_types::{BlockId, ModelSelection, Timestamp};
use jush_web_api_protocol::ids::ConversationId;
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};

use super::{Access, Caller, Dispatch, Index, Membership, Opening, ReplyAddress, ReplyScope, RoundId, Sharing, delegation, preferences};

const TABLE: &str = "subagent_conversations";

pub(super) const MEMBERS: &str = "(SELECT sc.*, r.caller_id, r.caller_round, r.origin, r.source, r.first_input
    FROM subagent_conversations sc LEFT JOIN subagent_rounds r USING (conversation_id, round))";

/// Terminal outcome of a subagent conversation round.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Completed,
    Aborted,
    Error,
}

impl Outcome {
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
}

/// A member and the assignment it is on or last finished.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub conversation_id: ConversationId,
    pub root_conversation_id: Option<ConversationId>,
    pub private_parent_id: Option<ConversationId>,
    pub private_origin: Option<BlockId>,
    pub caller: Option<Caller>,
    pub first_input: Option<ExecutionInput>,
    pub unproven: bool,
    pub reply_generation: u64,
    pub description: String,
    pub number: u64,
    pub forked_from_number: Option<u64>,
    pub profile: Option<String>,
    pub can_spawn: bool,
    pub web_search: bool,
    pub context_limit: Option<u32>,
    pub instructions: Option<String>,
    pub round: u64,
    pub started_at: Timestamp,
    pub ended_at: Option<Timestamp>,
    pub outcome: Option<Outcome>,
    pub error: Option<String>,
}

impl Member {
    pub fn apply_titles(members: &mut [Self], sharing: &dyn Sharing) -> Result<(), StorageError> {
        if members.is_empty() { return Ok(()) }
        let ids: Vec<_> = members.iter().map(|m| &m.conversation_id).collect();
        let mut titles = sharing.titles(&ids)?;
        for member in members {
            if let Some(title) = titles.remove(&member.conversation_id) { member.description = title; }
        }
        Ok(())
    }

    pub fn id(&self) -> RoundId {
        RoundId { conversation: self.conversation_id.clone(), round: self.round }
    }

    pub fn reply_address(&self) -> ReplyAddress {
        ReplyAddress { round: self.round, generation: self.reply_generation }
    }

    pub fn replies(&self) -> ReplyScope {
        if self.unproven || self.outcome == Some(Outcome::Aborted) { return ReplyScope::Closed }
        ReplyScope::Assignment(self.reply_address())
    }

    pub fn caller_id(&self) -> Option<&ConversationId> {
        self.caller.as_ref().map(|caller| &caller.conversation)
    }

    pub fn is_running(&self) -> bool {
        self.ended_at.is_none()
    }
}

#[derive(Debug, Clone)]
pub enum Spawn {
    Created(ConversationRecord, Member),
    SpawnerEnded,
    Unavailable,
    AccessChanged,
    Disabled,
    DepthReached,
    LimitReached { live: usize, limit: usize },
}

#[derive(Debug, Clone)]
pub struct NewMember {
    pub id: ConversationId,
    pub description: String,
    pub start: ConversationStart,
    pub dispatch: Dispatch,
    /// A profile offered by another installed plugin, not a user profile.
    pub offered: bool,
    pub forked_from_number: Option<u64>,
    pub profile: Option<String>,
    pub can_spawn: bool,
    pub web_search: bool,
    pub instructions: Option<String>,
}

/// Settings selected by a new dispatch or a live profile refresh.
#[derive(Debug, Clone)]
pub struct SetupUpdate {
    pub profile: Option<String>,
    pub can_spawn: bool,
    pub web_search: bool,
    pub context_limit: Option<u32>,
    pub instructions: Option<String>,
    pub model: Option<ModelSelection>,
}

/// Outcome of a request to reopen a round.
#[derive(Debug, Clone)]
pub enum Reopen {
    Reopened(Member),
    NotEnded,
    AccessChanged,
    CallerUnavailable,
    LimitReached { limit: usize },
}

pub(super) fn subagent_row(row: &Row<'_>) -> Result<Member, StorageError> {
    let outcome = row
        .get::<_, Option<String>>("outcome")?
        .map(|text| {
            Outcome::parse(&text).ok_or_else(|| StorageError::Corrupt {
                table: TABLE,
                column: "outcome",
                reason: format!("unknown outcome '{text}'"),
            })
        })
        .transpose()?;
    let source: String = row.get("source")?;
    Ok(Member {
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
        unproven: source == "unproven",
        reply_generation: decode(TABLE, "reply_generation", u64::try_from(row.get::<_, i64>("reply_generation")?))?,
        first_input: row
            .get::<_, Option<String>>("first_input")?
            .map(|id| decode("subagent_rounds", "first_input", jush_shared_types::TurnId::try_from(id)))
            .transpose()?.map(|id| match source.as_str() {
                "dispatch" => ExecutionInput::Required(id),
                _ => ExecutionInput::Planned(id),
            }),
        description: row.get("description")?,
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
            .map(|n| decode(TABLE, "context_limit", u32::try_from(n)))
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

pub fn subagent_by_id_in(
    connection: &Connection,
    id: &ConversationId,
) -> Result<Option<Member>, StorageError> {
    connection
        .prepare_cached(&format!(
            "SELECT * FROM {MEMBERS} WHERE conversation_id = ?1"
        ))?
        .query_row([id.as_str()], |row| Ok(subagent_row(row)))
        .optional()?
        .transpose()
}

pub(super) fn live_in(db: &Connection) -> Result<Vec<Member>, StorageError> {
    let mut query = db.prepare_cached(&format!("SELECT * FROM {MEMBERS} WHERE ended_at IS NULL"))?;
    let mut rows = query.query([])?;
    let mut live = Vec::new();
    while let Some(row) = rows.next()? {
        live.push(subagent_row(row)?);
    }
    Ok(live)
}

/// Initialize both sequences above surviving numbers. An import may have
/// brought members from a different sequence, or a deleted root may leave
/// a member whose new children have only the program's sequence.
fn allocate(
    tx: &Transaction<'_>, sharing: &dyn Sharing, root: Option<&ConversationId>, caller: &ConversationId,
    child: &ConversationId,
) -> Result<u64, StorageError> {
    let first: i64 = tx.query_row(
        "SELECT max(coalesce((SELECT next FROM subagent_counters WHERE root_id = ?1), 1),
                    coalesce((SELECT max(number) + 1 FROM subagent_conversations WHERE root_conversation_id = ?1), 1))",
        [root.map(ConversationId::as_str)], |row| row.get(0),
    )?;
    let number = sharing.inherit(tx, caller, child, first)?;
    if number < first || number > jush_shared_types::MAX_SAFE_INTEGER as i64 {
        return Err(StorageError::Corrupt { table: "subagent_counters", column: "next", reason: number.to_string() });
    }
    if let Some(root) = root {
        tx.execute(
            "INSERT INTO subagent_counters (root_id, next) VALUES (?1, ?2)
             ON CONFLICT (root_id) DO UPDATE SET next = excluded.next",
            params![root.as_str(), number + 1],
        )?;
    }
    Ok(number as u64)
}

fn depth(db: &Connection, caller: &ConversationId) -> Result<usize, StorageError> {
    let mut ancestors = HashSet::new();
    let mut next = Some(caller.clone());
    while let Some(id) = next {
        let Some(member) = subagent_by_id_in(db, &id)? else { break };
        if !ancestors.insert(id) {
            return Err(StorageError::Corrupt {
                table: TABLE, column: "private_parent_id", reason: "a member is its own ancestor".to_owned(),
            });
        }
        next = member.private_parent_id;
    }
    Ok(ancestors.len())
}

impl Index {
    /// An explicit address on another conversation uses that root's own
    /// numbers. A pool peer with the same number is not that address.
    pub async fn numbered(&self, root: ConversationId, number: u64) -> Result<Option<ConversationId>, StorageError> {
        self.0.call(move |db, _| {
            db.prepare_cached("SELECT conversation_id FROM subagent_conversations WHERE root_conversation_id = ?1 AND number = ?2")?
                .query_row(params![root.as_str(), integer(number)], |row| row.get::<_, String>(0)).optional()?
                .map(|id| decode(TABLE, "conversation_id", ConversationId::try_from(id))).transpose()
        }).await
    }

    pub async fn member(&self, id: ConversationId) -> Result<Option<Member>, StorageError> {
        let sharing = self.1.clone();
        self.0.call(move |db, _| {
            let mut member = subagent_by_id_in(db, &id)?;
            Member::apply_titles(member.as_mut_slice(), &*sharing)?;
            Ok(member)
        }).await
    }

    /// Read membership together with each active round. Recovery separates
    /// independent scopes so a broken store need not delay the others.
    pub(crate) async fn active(&self) -> Result<Vec<(Member, Membership)>, StorageError> {
        self.call(move |db, _, sharing| {
            live_in(db)?.into_iter().map(|member| {
                let scope = sharing.access(db, &member.conversation_id)?.unwrap_or_default().membership;
                Ok((member, scope))
            }).collect()
        }).await
    }

    pub async fn live(&self) -> Result<Vec<Member>, StorageError> {
        self.0.call(move |db, _| live_in(db)).await
    }

    pub(crate) async fn title(&self, id: ConversationId) -> Result<Option<String>, StorageError> {
        self.call(move |_, _, sharing| Ok(sharing.titles(&[&id])?.remove(&id))).await
    }

    pub async fn access(&self, id: ConversationId) -> Result<Option<Access>, StorageError> {
        self.call(move |db, _, sharing| delegation::access(db, sharing, &id)).await
    }

    /// Read visibility afresh. A peer can be in another private tree, but
    /// a private member doesn't become visible just because it shares a number.
    pub async fn visible(&self, caller: ConversationId) -> Result<Vec<Member>, StorageError> {
        self.call(move |db, _, sharing| {
            let Some(access) = delegation::access(db, sharing, &caller)? else { return Ok(Vec::new()) };
            if matches!(access.membership, Membership::Shared(_)) {
                let mut members = Vec::new();
                for id in sharing.peers(db, &caller)? {
                    if let Some(member) = subagent_by_id_in(db, &id)? {
                        members.push(member);
                    }
                }
                Member::apply_titles(&mut members, sharing)?;
                return Ok(members);
            }
            let root = match subagent_by_id_in(db, &caller)? {
                Some(member) => member.root_conversation_id,
                None => Some(caller),
            };
            let Some(root) = root else { return Ok(Vec::new()) };
            named_private(db, sharing, &root)
        }).await
    }

    pub async fn private_members(&self, root: ConversationId) -> Result<Vec<Member>, StorageError> {
        self.call(move |db, _, sharing| named_private(db, sharing, &root)).await
    }

    /// Accounting follows the original root, including work now shared
    /// with peers. It grants no visibility or authority over that work.
    pub async fn rooted(&self, root: ConversationId) -> Result<Vec<Member>, StorageError> {
        self.call(move |db, _, _| private_in(db, &(), &root)).await
    }

    /// Read ownership before any foreign key is cleared. A borrowed worker
    /// is independent of the root; a private member is not. The release
    /// set includes a caller waiting for a report already addressed to it.
    pub async fn remove(
        &self, id: ConversationId,
    ) -> Result<(Vec<jush_core_store::deletions::Removed>, HashSet<ConversationId>), StorageError> {
        self.call(move |db, now, sharing| {
            let tx = db.transaction()?;
            let mut removed = Vec::new();
            let mut released = HashSet::new();
            let Some(root) = jush_core_store::conversation_index::conversation_by_id(&tx, &id)? else {
                return Ok((removed, released));
            };
            let mut ids: Vec<_> = private_in(&tx, sharing, &root.id)?.into_iter().map(|m| m.conversation_id).collect();
            ids.reverse();
            ids.push(root.id);
            for id in ids {
                delegation::deleting(&tx, &id, &mut released)?;
                if let Some(record) = jush_core_store::deletions::remove_in(&tx, &id, now)? { removed.push(record); }
            }
            tx.commit()?;
            removed.reverse();
            for record in &removed { released.remove(&record.id); }
            Ok((removed, released))
        }).await
    }

    /// The root comes from the job, never from a command argument.
    pub async fn spawn(&self, new: NewMember) -> Result<Spawn, StorageError> {
        self.call(move |db, now, sharing| {
            let tx = db.transaction()?;
            let caller = &new.dispatch.caller;
            let Some(job) = delegation::current_job(&tx, sharing, caller, &new.dispatch.invocation.job)? else {
                return Ok(Spawn::SpawnerEnded);
            };
            if job.access != new.dispatch.access { return Ok(Spawn::AccessChanged) }
            let (enabled, limits) = preferences::limits(&tx)?;
            if (!enabled && !new.offered) || !job.can_spawn { return Ok(Spawn::Disabled) }
            if job.access.membership == Membership::Private && let Some(limit) = limits.max_depth
                && depth(&tx, &caller.conversation)? >= limit.get() as usize {
                return Ok(Spawn::DepthReached);
            }
            if let Some((live, limit)) = delegation::at_limit(&tx, limits.max_live)? {
                return Ok(Spawn::LimitReached { live, limit });
            }
            let Creation::Created(record) = create_in(&tx, &new.id, &new.start, now)? else {
                return Ok(Spawn::Unavailable);
            };
            let Some(parent) = jush_core_store::conversation_index::conversation_by_id(&tx, &caller.conversation)? else {
                return Ok(Spawn::SpawnerEnded);
            };
            super::legacy::inherit_devices(&tx, &parent, &new.id, &record.target.device)?;
            let number = allocate(&tx, sharing, job.root.as_ref(), &caller.conversation, &new.id)?;
            tx.execute(
                "INSERT INTO subagent_conversations (
                   conversation_id, root_conversation_id, private_parent_id, description, number, private_origin,
                   forked_from_number, profile, can_spawn, web_search, context_limit, instructions, started_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![new.id.as_str(), job.root.as_ref().map(ConversationId::as_str), caller.conversation.as_str(),
                    new.description, integer(number), caller.origin.as_ref().map(BlockId::as_str),
                    new.forked_from_number.map(integer), new.profile, new.can_spawn, new.web_search,
                    new.start.context_limit, new.instructions, now.as_millisecond()],
            )?;
            delegation::record_dispatch(&tx, &new.id, 1, number, &new.dispatch)?;
            let member = subagent_by_id_in(&tx, &new.id)?.ok_or_else(|| StorageError::Corrupt {
                table: TABLE, column: "conversation_id", reason: "a new member has no assignment".to_owned(),
            })?;
            tx.commit()?;
            Ok(Spawn::Created(record, member))
        }).await
    }
}

fn named_private(db: &Connection, sharing: &dyn Sharing, root: &ConversationId) -> Result<Vec<Member>, StorageError> {
    let mut members = private_in(db, sharing, root)?;
    Member::apply_titles(&mut members, sharing)?;
    Ok(members)
}

pub fn private_in(db: &Connection, sharing: &dyn Sharing, root: &ConversationId) -> Result<Vec<Member>, StorageError> {
    let mut query = db.prepare_cached(&format!(
        "SELECT * FROM {MEMBERS} WHERE root_conversation_id = ?1 ORDER BY number"))?;
    let mut rows = query.query([root.as_str()])?;
    let mut result = Vec::new();
    while let Some(row) = rows.next()? {
        let member = subagent_row(row)?;
        if !sharing.shared(db, &member.conversation_id)? {
            result.push(member);
        }
    }
    Ok(result)
}

impl Index {
    /// Checks the observed round and the dispatch scope in the transaction
    /// that starts the next round. Only a dispatch can replace settings:
    /// a direct question or wake must not write back an earlier snapshot.
    pub async fn reopen(
        &self,
        observed: RoundId,
        opening: Opening,
    ) -> Result<Reopen, StorageError> {
        self.call(move |connection, now, sharing| {
            let tx = connection.transaction()?;
            let id = observed.conversation;
            let Some(previous) = subagent_by_id_in(&tx, &id)? else {
                return Ok(Reopen::NotEnded);
            };
            if previous.is_running() || previous.round != observed.round {
                return Ok(Reopen::NotEnded);
            }
            if let Some(refusal) = delegation::open_in(&tx, sharing, &previous, &opening)? {
                return Ok(refusal);
            }
            let new_work = match opening {
                Opening::Dispatch { .. } | Opening::Direct(_) | Opening::Wake(_) => true,
                Opening::Reply { .. } | Opening::AfterFailure { .. } => false,
            };
            let changed = tx.execute(
                "UPDATE subagent_conversations
                    SET ended_at = NULL, outcome = NULL, error = NULL, round = round + 1, started_at = ?2,
                        reply_generation = reply_generation + ?3
                  WHERE conversation_id = ?1 AND ended_at IS NOT NULL",
                params![id.as_str(), now.as_millisecond(), new_work],
            )?;
            if changed == 0 {
                return Ok(Reopen::NotEnded);
            }
            if previous.outcome == Some(Outcome::Aborted) {
                sharing.availability_changed(&tx, &id, now)?;
            }
            if new_work { sharing.revoke(&tx, &id)?; }
            delegation::release_chain(&tx, previous.id())?;
            if let Opening::Dispatch { update, .. } = opening {
                update_setup_in(&tx, &id, update, now)?;
            }
            let Some(updated) = subagent_by_id_in(&tx, &id)? else {
                return Ok(Reopen::NotEnded);
            };
            tx.commit()?;
            Ok(Reopen::Reopened(updated))
        })
        .await
    }

    /// Profile resolution can outlast the assignment that requested it.
    pub(crate) async fn refresh_setup(
        &self, observed: RoundId, access: Access, update: Option<SetupUpdate>,
    ) -> Result<bool, StorageError> {
        self.call(move |connection, now, sharing| {
            let tx = connection.transaction()?;
            let id = &observed.conversation;
            if !subagent_by_id_in(&tx, id)?.is_some_and(|m| m.round == observed.round && m.is_running())
                || delegation::access(&tx, sharing, id)?.as_ref() != Some(&access)
            {
                return Ok(false);
            }
            if let Some(update) = update { update_setup_in(&tx, id, update, now)?; }
            tx.commit()?;
            Ok(true)
        }).await
    }
}

fn update_setup_in(
    tx: &Transaction<'_>, id: &ConversationId, update: SetupUpdate, now: Timestamp,
) -> Result<(), StorageError> {
    tx.execute(
        "UPDATE subagent_conversations
            SET profile = ?2, can_spawn = ?3, web_search = ?4, context_limit = ?5, instructions = ?6
          WHERE conversation_id = ?1",
        params![
            id.as_str(), update.profile, update.can_spawn, update.web_search,
            update.context_limit, update.instructions,
        ],
    )?;
    if let Some(model) = &update.model {
        tx.execute(
            "UPDATE conversations SET model = ?2, updated_at = ?3, context_limit = ?4 WHERE id = ?1",
            params![id.as_str(), to_json(model), now.as_millisecond(), update.context_limit],
        )?;
    }
    Ok(())
}
