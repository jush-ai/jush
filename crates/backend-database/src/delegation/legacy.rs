//! One startup check for the format that overwrote the caller on a loan.
//! A receipt is evidence of a relationship, never work to deliver. The old
//! root and caller tell us where to look, not who can direct the member.

use std::collections::{HashMap, HashSet};

use jush_shared_types::{AgentMessageEvent, Block, BlockId, CompletionId, NodeId};
use jush_web_api_protocol::ids::ConversationId;
use rusqlite::{Connection, Transaction, params};

use super::{Address, Assignments, AuthorityFor, Caller, address_in, authority, subagent_by_id_in};
use crate::StorageError;
use crate::columns::{decode, integer};
use crate::conversations::ConversationStores;
use crate::records::{Codec, Stored};

struct Check {
    child: ConversationId,
    number: u64,
    round: u64,
    home: bool,
    site: Option<BlockId>,
    wake: bool,
}

struct Parent {
    id: ConversationId,
    site: Option<BlockId>,
}

#[derive(Default)]
struct Links {
    parents: Vec<Parent>,
    caller: Option<Caller>,
}

impl Assignments<'_> {
    /// Run before any shard can admit work. A crash before the control
    /// commit leaves the check due. An unreadable history grants nothing,
    /// but need not hold up unrelated members or prevent the server starting.
    pub async fn restore_legacy_links(&self, stores: &ConversationStores) -> Result<(), StorageError> {
        let Some(groups) = self.0.read(|db, _| candidates(db)).await? else { return Ok(()) };
        let mut links = HashMap::<ConversationId, Links>::new();
        let mut unreadable = HashSet::new();
        for (recipient, checks) in groups {
            let affected: Vec<_> = checks.iter().map(|check| check.child.clone()).collect();
            let id = recipient.clone();
            let read = stores.read(&recipient, move |db| {
                let codec = Codec::new(db);
                Ok(checks.into_iter().map(|check| {
                    let evidence = inspect(db, &codec, &id, &check);
                    (check.child, evidence)
                }).collect::<Vec<_>>())
            }).await;
            let results = match read {
                Ok(Some(results)) => results,
                Ok(None) => {
                    tracing::warn!(event = "delegation.history_missing", %recipient,
                        "legacy assignments will be checked again at the next start");
                    unreadable.extend(affected);
                    continue;
                }
                Err(error) => {
                    tracing::warn!(event = "delegation.history_unreadable", %recipient, %error,
                        "legacy assignments will be checked again at the next start");
                    unreadable.extend(affected);
                    continue;
                }
            };
            for (child, result) in results {
                let (parent, caller) = match result {
                    Ok(sites) => sites,
                    Err(error) => {
                        tracing::warn!(event = "delegation.receipt_unreadable", %recipient, %child, %error,
                            "legacy assignment will be checked again at the next start");
                        unreadable.insert(child);
                        continue;
                    }
                };
                let entry = links.entry(child).or_default();
                if let Some(parent) = parent { entry.parents.push(parent); }
                if let Some(site) = caller {
                    entry.caller = Some(Caller { conversation: recipient.clone(), round: None, origin: Some(site) });
                }
            }
        }
        self.0.call(move |db, _| {
            let tx = db.transaction()?;
            let mut parents = 0;
            let mut addresses = 0;
            for (child, proof) in links {
                if unreadable.contains(&child) || proof.parents.len() > 1 { continue }
                if let Some(parent) = proof.parents.first() {
                    parents += tx.execute(
                        "UPDATE subagent_conversations SET private_parent_id = ?2, private_origin = ?3, home_kind = 'native'
                          WHERE conversation_id = ?1 AND private_origin IS NULL
                            AND (private_parent_id IS NULL OR (private_parent_id = ?2 AND ?3 IS NOT NULL))",
                        params![child.as_str(), parent.id.as_str(), parent.site.as_ref().map(BlockId::as_str)],
                    )?;
                }
                if let Some(caller) = proof.caller {
                    addresses += restore_caller(&tx, &child, &caller)?;
                }
            }
            if unreadable.is_empty() {
                tx.execute("UPDATE server_settings SET legacy_delegations_checked = 1 WHERE id = 1", [])?;
            }
            tx.commit()?;
            tracing::info!(event = "delegation.links_restored", parents, addresses, skipped = unreadable.len());
            Ok(())
        }).await
    }
}

fn candidates(db: &Connection) -> Result<Option<HashMap<ConversationId, Vec<Check>>>, StorageError> {
    let due: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM server_settings WHERE legacy_delegations_checked = 0)", [], |row| row.get(0),
    )?;
    if !due { return Ok(None) }
    // Only the old assignment or its *immediate* wake can inherit this
    // address. An intervening direct round may have been garbage-collected.
    let mut query = db.prepare(
        "SELECT s.conversation_id, s.number, old.round, candidate.id,
                s.private_origin IS NULL AND (s.private_parent_id IS NULL OR s.private_parent_id = candidate.id)
                  AND s.root_conversation_id IS NOT NULL AND
                  (candidate.id = s.root_conversation_id OR parent.root_conversation_id IS s.root_conversation_id) AS home,
                CASE WHEN candidate.id = old.caller_id THEN old.origin END AS site,
                parent.conversation_id IS NULL AND old.caller_round IS NULL AND s.ended_at IS NOT NULL
                  AND (current.round = old.round OR (current.round = old.round + 1 AND current.source = 'wake'
                       AND current.caller_id IS NULL AND current.caller_round IS NULL AND current.origin IS NULL)) AS wake
           FROM subagent_rounds old JOIN members s USING (conversation_id)
           JOIN subagent_rounds current ON current.conversation_id = s.conversation_id AND current.round = s.round
           JOIN conversations child ON child.id = s.conversation_id
           JOIN conversations candidate ON candidate.id IN (s.root_conversation_id, old.caller_id)
                AND candidate.user_id = child.user_id AND candidate.id != child.id
           LEFT JOIN subagent_conversations parent ON parent.conversation_id = candidate.id
          WHERE old.source = 'unproven' AND old.round > 1 AND (home OR (wake AND site IS NOT NULL))")?;
    let mut rows = query.query([])?;
    let mut groups = HashMap::<_, Vec<_>>::new();
    while let Some(row) = rows.next()? {
        let id = decode("conversations", "id", ConversationId::try_from(row.get::<_, String>(3)?))?;
        groups.entry(id).or_default().push(Check {
            child: decode("subagent_rounds", "conversation_id", ConversationId::try_from(row.get::<_, String>(0)?))?,
            number: decode("subagent_conversations", "number", u64::try_from(row.get::<_, i64>(1)?))?,
            round: decode("subagent_rounds", "round", u64::try_from(row.get::<_, i64>(2)?))?,
            home: row.get(4)?,
            site: row.get::<_, Option<String>>(5)?
                .map(|s| decode("subagent_rounds", "origin", BlockId::try_from(s))).transpose()?,
            wake: row.get(6)?,
        });
    }
    Ok(Some(groups))
}

struct Receipt {
    idx: i64,
    tree: bool,
    call: Option<(BlockId, i64)>,
}

fn inspect(
    db: &Connection, codec: &Codec<'_>, recipient: &ConversationId, check: &Check,
) -> Result<(Option<Parent>, Option<BlockId>), StorageError> {
    let read = |round| receipt(db, codec, recipient, check, round);
    let first = if check.home || (check.wake && check.round == 2) { read(1)? } else { None };
    let last = if check.site.is_some() { read(check.round)? } else { None };
    // A tree's receipt went only to the parent, even when its original
    // call was later overwritten by a loan. Never copy the borrower's site.
    let parent = last.as_ref().filter(|r| r.tree).or(first.as_ref())
        .filter(|r| check.home && (r.tree || r.call.is_some()))
        .map(|r| Parent { id: recipient.clone(), site: r.call.as_ref().map(|(id, _)| id.clone()) });
    let Some(last) = last.filter(|_| check.wake) else { return Ok((parent, None)) };
    let Some((site, idx)) = last.call.filter(|(id, _)| Some(id) == check.site.as_ref()) else {
        return Ok((parent, None));
    };
    if !last.tree {
        // Even a direct question could produce a completion naming an
        // old loan. Only a call *after* the preceding round's receipt
        // proves a new dispatch. A tree could not be opened directly.
        let previous = if check.round == 2 { first } else { read(check.round - 1)? };
        if !previous.is_some_and(|r| r.idx < idx) { return Ok((parent, None)) }
    }
    Ok((parent, Some(site)))
}

fn receipt(
    db: &Connection, codec: &Codec<'_>, recipient: &ConversationId, check: &Check, round: u64,
) -> Result<Option<Receipt>, StorageError> {
    let key = |id: &str| CompletionId {
        lifetime: None,
        child: NodeId::try_from(id).expect("a conversation or node ID"), round,
    }.block_id();
    let assignment = key(check.child.as_str());
    let tree = key(&check.child.as_str().replace('-', ""));
    // The node and type indexes can scan a large transcript once per
    // member. Both the receipt and its call have an exact block ID.
    let mut query = db.prepare_cached(
        "SELECT idx, id, format, dictionary, body FROM blocks INDEXED BY blocks_by_id
          WHERE node_id = ?1 AND id IN (?2, ?3)")?;
    let mut rows = query.query(params![recipient.as_str(), assignment.as_str(), tree.as_str()])?;
    let Some(row) = rows.next()? else { return Ok(None) };
    let mut idx: i64 = row.get(0)?;
    let id: String = row.get(1)?;
    let Block::AgentMessage(block) = codec.block("blocks", &Stored::of(row, 2)?)? else { return Ok(None) };
    let message = block.message;
    // A rewrite can record the same message in more than one block.
    // Different messages for the same round are conflicting evidence.
    while let Some(row) = rows.next()? {
        let Block::AgentMessage(other) = codec.block("blocks", &Stored::of(row, 2)?)? else { return Ok(None) };
        if row.get::<_, String>(1)? != id || other.message != message { return Ok(None) }
        idx = idx.min(row.get(0)?);
    }
    // The block decoder checks the completion ID against the sender and round.
    let in_tree = id == tree.as_str();
    if id != message.id.as_str()
        || !matches!(message.event, AgentMessageEvent::Completion { .. })
        || !message.sender.is_some_and(|sender| sender.number == check.number && sender.conversation.is_none())
        || !(message.recipient_id.as_str() == recipient.as_str()
            || in_tree && message.recipient_id.as_str() == recipient.as_str().replace('-', ""))
    { return Ok(None) }
    // In a tree, origin referred to the child's output, not the parent's
    // call. The earliest version of a call matters: a later rewrite of an
    // old loan is not a new dispatch.
    let site = if in_tree { check.site.as_ref() } else { message.origin.as_ref() };
    let call = if let Some(site) = site {
        let at: Option<i64> = db.prepare_cached(
            "SELECT min(idx) FROM blocks INDEXED BY blocks_by_id
              WHERE node_id = ?1 AND id = ?2 AND type = 'tool_call'")?
            .query_row(params![recipient.as_str(), site.as_str()], |row| row.get(0))?;
        at.filter(|at| *at < idx).map(|at| (site.clone(), at))
    } else { None };
    Ok(Some(Receipt { idx, tree: in_tree, call }))
}

fn restore_caller(tx: &Transaction<'_>, child: &ConversationId, caller: &Caller) -> Result<usize, StorageError> {
    let Some(member) = subagent_by_id_in(tx, child)? else { return Ok(0) };
    let Some(Address { owner, membership: Some(scope), .. }) = address_in(tx, child)? else { return Ok(0) };
    if !authority(tx, caller, AuthorityFor::SavedCaller, Some(&owner))?
        .is_some_and(|now| now.can_direct(&scope, caller, &member))
    { return Ok(0) }
    // Only the next wake may use this address. Don't let a pending retry,
    // outstanding reply or retained descendant start following a new edge.
    Ok(tx.execute(
        "UPDATE subagent_rounds SET caller_id = ?3, origin = ?4,
                source = CASE source WHEN 'unproven' THEN 'dispatch' ELSE source END
          WHERE conversation_id = ?1 AND round = ?2 AND source IN ('unproven', 'wake')
            AND NOT EXISTS (SELECT 1 FROM failure_waits WHERE conversation_id = ?1)
            AND NOT EXISTS (SELECT 1 FROM pending_wakes WHERE sender_id = ?1)
            AND NOT EXISTS (SELECT 1 FROM subagent_rounds WHERE caller_id = ?1 AND caller_round = ?2
                             AND source != 'unproven')",
        params![child.as_str(), integer(member.round), caller.conversation.as_str(), caller.origin.as_ref().map(BlockId::as_str)],
    )?)
}
