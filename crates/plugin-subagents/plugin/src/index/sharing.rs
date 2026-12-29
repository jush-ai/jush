//! The optional sharing rules of a program that runs the plugin. The
//! plugin checks the caller's and the target's access in the transaction
//! that changes the assignment. A standalone program has only private trees.

use std::collections::HashMap;

use jush_agent_session::{InputDecision, InputOwner};
use jush_core_store::StorageError;
use jush_shared_types::{InputGuard, Timestamp};
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use rusqlite::{Connection, Transaction};
use serde::{Deserialize, Serialize};

use super::{Caller, Member};
use crate::PLUGIN;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Membership {
    #[default]
    Private,
    /// The program gives the same key to peers that may direct one another.
    Shared(String),
}

impl Membership {
    pub fn may_direct(&self, member: &Member, caller: &ConversationId) -> bool {
        member.conversation_id != *caller &&
            (*self != Self::Private || member.private_parent_id.as_ref() == Some(caller))
    }

    /// A loan that ended can't recover a nested parent's old round.
    pub(super) fn wake_caller(&self, member: &Member) -> Option<Caller> {
        let caller = member.caller.as_ref()?;
        if self.may_direct(member, &caller.conversation) {
            return Some(caller.clone());
        }
        if member.private_parent_id != member.root_conversation_id {
            return None;
        }
        Some(Caller {
            conversation: member.root_conversation_id.clone()?,
            round: None,
            origin: member.private_origin.clone(),
        })
    }
}

/// The identity of the offer a command read before it carried files or
/// selected a profile. The program can invalidate it even within a single
/// private tree. The snapshot itself never authorizes a command.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Access {
    pub membership: Membership,
    pub offer: Option<String>,
}

pub trait Sharing: Send + Sync {
    fn ready(&self, _db: &Connection) -> Result<(), StorageError> { Ok(()) }

    /// Titles for display, never a way to find or authorize a sender.
    /// A standalone host keeps the member's original description.
    fn titles(&self, _ids: &[&ConversationId]) -> Result<HashMap<ConversationId, String>, StorageError> {
        Ok(HashMap::new())
    }

    /// None for an archived or displaced conversation. An unreadable
    /// address is an error: it can't authorize dropping a queued reply.
    fn access(&self, _db: &Connection, _id: &ConversationId) -> Result<Option<Access>, StorageError> {
        Ok(Some(Access::default()))
    }

    /// Records a new member's home and advances any wider number sequence.
    /// The caller and its offer were checked in this same transaction.
    fn inherit(
        &self, _tx: &Transaction<'_>, _caller: &ConversationId, _member: &ConversationId, first: i64,
    ) -> Result<i64, StorageError> {
        Ok(first)
    }

    /// Old files could name a directory on a device the host had yet to
    /// create. A standalone program has no such device.
    fn legacy_device(&self, _db: &Connection) -> Result<Option<DeviceId>, StorageError> { Ok(None) }

    /// Import keeps the original number even when another tree in the
    /// same scope had used it. Only new numbers use the wider sequence.
    fn imported(
        &self, _tx: &Transaction<'_>, _root: &ConversationId, _id: &ConversationId, _number: i64,
    ) -> Result<(), StorageError> { Ok(()) }

    fn peers(&self, _db: &Connection, _id: &ConversationId) -> Result<Vec<ConversationId>, StorageError> {
        Ok(Vec::new())
    }

    /// Ownership still matters while a root is archived or absent.
    fn shared(&self, db: &Connection, id: &ConversationId) -> Result<bool, StorageError> {
        Ok(self.access(db, id)?.is_some_and(|access| matches!(access.membership, Membership::Shared(_))))
    }

    fn revoke(&self, _db: &Connection, _id: &ConversationId) -> Result<(), StorageError> { Ok(()) }

    /// Give the host the same transaction to hold or release work that
    /// follows a member's availability. The new state is already visible.
    fn availability_changed(
        &self, _tx: &Transaction<'_>, _id: &ConversationId, _at: Timestamp,
    ) -> Result<(), StorageError> { Ok(()) }
}

impl Sharing for () {}

/// The job's address at registration. A stop may retire an address in
/// the same round. Continuing a request can advance the round alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplyAddress {
    pub round: u64,
    pub generation: u64,
}

impl ReplyAddress {
    pub fn guard(self) -> InputGuard {
        let address = serde_json::json!(self).as_object().expect("an address is an object").clone();
        InputGuard { owner: PLUGIN.to_owned(), address }
    }

    pub fn read(guard: &InputGuard) -> Result<Self, String> {
        if guard.owner != PLUGIN {
            return Err("the input belongs to a different owner".to_owned());
        }
        let address: Self = serde_json::from_value(serde_json::Value::Object(guard.address.clone()))
            .map_err(|error| error.to_string())?;
        if address.round == 0 || address.generation == 0 {
            return Err("a reply needs a round and a generation".to_owned());
        }
        Ok(address)
    }
}

impl InputOwner for ReplyAddress {
    fn guard(&self) -> InputGuard { (*self).guard() }

    fn decide(&self, guard: Option<&InputGuard>) -> InputDecision {
        let Some(guard) = guard else { return InputDecision::Discard };
        let Ok(asked) = Self::read(guard) else { return InputDecision::Defer };
        if ReplyScope::Assignment(*self).accepts(Some(asked)) { InputDecision::Write } else { InputDecision::Discard }
    }

    // A committed retry may already have advanced one round when the
    // session restores its queue. It can't have skipped a round.
    fn resumes(&self, failed: &InputGuard) -> bool {
        Self::read(failed).is_ok_and(|old| self.generation == old.generation
            && matches!(self.round.checked_sub(old.round), Some(0 | 1)))
    }

    fn same_work(&self, previous: &InputGuard) -> bool {
        Self::read(previous).is_ok_and(|old| self.round == old.round)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyScope {
    Conversation,
    Assignment(ReplyAddress),
    Closed,
}

impl ReplyScope {
    pub fn accepts(&self, asked: Option<ReplyAddress>) -> bool {
        match self {
            Self::Conversation => asked.is_none(),
            Self::Assignment(now) => asked.is_some_and(|then| then.generation == now.generation && then.round <= now.round),
            Self::Closed => false,
        }
    }
}
