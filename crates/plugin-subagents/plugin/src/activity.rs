//! A live projection for status changes, rebuilt from assignments and
//! pending reports before any session opens. A parent waits for a round,
//! never for whatever a member happens to be doing when it looks.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use jush_shared_types::BlockId;
use jush_web_api_protocol::ids::ConversationId;

use crate::index::{Caller, Handoff, Member, Membership, RoundId};

#[derive(Default)]
pub(crate) struct Activity {
    parents: RefCell<HashMap<ConversationId, (Option<ConversationId>, Option<ConversationId>)>>,
    current: RefCell<HashMap<ConversationId, u64>>,
    private: RefCell<HashMap<ConversationId, HashSet<RoundId>>>,
    waiting: RefCell<HashMap<RoundId, HashSet<RoundId>>>,
    reports: RefCell<HashMap<ConversationId, HashMap<BlockId, Handoff>>>,
    shared: RefCell<HashSet<ConversationId>>,
}

fn release<K: Eq + std::hash::Hash>(map: &RefCell<HashMap<K, HashSet<RoundId>>>, key: &K, child: &RoundId) {
    let mut map = map.borrow_mut();
    if let Some(set) = map.get_mut(key) {
        set.remove(child);
        if set.is_empty() { map.remove(key); }
    }
}

impl Activity {
    pub fn remember(&self, member: &Member) {
        self.parents.borrow_mut().insert(member.conversation_id.clone(), (
            member.root_conversation_id.clone(), member.caller_id().or(member.private_parent_id.as_ref()).cloned(),
        ));
    }

    pub fn root(&self, id: &ConversationId) -> Option<ConversationId> {
        self.parents.borrow().get(id)?.0.clone()
    }

    pub fn below(&self, parent: &ConversationId, child: &ConversationId) -> bool {
        let ancestors = self.parents.borrow();
        let mut seen = HashSet::new();
        let mut here = child;
        while let Some((_, Some(next))) = ancestors.get(here) {
            if !seen.insert(here) { break }
            if next == parent { return child != parent }
            here = next;
        }
        false
    }

    pub fn forget(&self, removed: &HashSet<&ConversationId>) {
        self.parents.borrow_mut().retain(|id, (root, caller)| {
            if root.as_ref().is_some_and(|id| removed.contains(id)) { *root = None; }
            if caller.as_ref().is_some_and(|id| removed.contains(id)) { *caller = None; }
            !removed.contains(id)
        });
        self.current.borrow_mut().retain(|id, _| !removed.contains(id));
        self.shared.borrow_mut().retain(|id| !removed.contains(id));
        self.private.borrow_mut().retain(|id, members| {
            members.retain(|member| !removed.contains(&member.conversation));
            !removed.contains(id) && !members.is_empty()
        });
        self.waiting.borrow_mut().retain(|id, members| {
            members.retain(|member| !removed.contains(&member.conversation));
            !removed.contains(&id.conversation) && !members.is_empty()
        });
        self.reports.borrow_mut().retain(|id, reports| {
            reports.retain(|_, report| !removed.contains(&report.child));
            !removed.contains(id) && !reports.is_empty()
        });
    }

    pub fn assigned(&self, id: &ConversationId) -> bool { self.current.borrow().contains_key(id) }

    pub fn sharing(&self, id: &ConversationId, scope: &Membership) {
        match scope {
            Membership::Private => { self.shared.borrow_mut().remove(id); }
            Membership::Shared(_) => { self.shared.borrow_mut().insert(id.clone()); }
        }
    }

    pub fn rescope(&self, member: &Member, scope: &Membership) -> bool {
        let id = &member.conversation_id;
        if self.current.borrow().get(id) != Some(&member.round) { return false }
        let was_shared = self.shared.borrow().contains(id);
        if was_shared == matches!(scope, Membership::Shared(_)) { return false }
        self.sharing(id, scope);
        if let Some(root) = &member.root_conversation_id {
            if was_shared { self.private.borrow_mut().entry(root.clone()).or_default().insert(member.id()); }
            else { release(&self.private, root, &member.id()); }
        }
        true
    }

    pub fn started(&self, member: &Member, scope: &Membership) {
        self.remember(member);
        let id = &member.conversation_id;
        self.sharing(id, scope);
        if let Some(previous) = self.current.borrow_mut().insert(id.clone(), member.round)
            && previous != member.round
        {
            self.waiting.borrow_mut().remove(&RoundId { conversation: id.clone(), round: previous });
        }
        if let Some(caller) = member.caller.as_ref().and_then(Caller::id) {
            self.waiting.borrow_mut().entry(caller).or_default().insert(member.id());
        }
        if let Some(root) = &member.root_conversation_id && *scope == Membership::Private {
            self.private.borrow_mut().entry(root.clone()).or_default().insert(member.id());
        }
    }

    pub fn ended(&self, member: &Member) -> bool {
        if let Some(caller) = member.caller.as_ref().and_then(Caller::id) {
            release(&self.waiting, &caller, &member.id());
        }
        self.waiting.borrow_mut().remove(&member.id());
        if let Some(root) = &member.root_conversation_id {
            release(&self.private, root, &member.id());
        }
        let mut current = self.current.borrow_mut();
        if current.get(&member.conversation_id) != Some(&member.round) { return false }
        current.remove(&member.conversation_id);
        true
    }

    pub fn await_report(&self, report: &Handoff) -> bool {
        self.reports.borrow_mut().entry(report.to.clone()).or_default()
            .insert(report.message.clone(), report.clone()).is_none()
    }

    pub fn release_report(&self, to: &ConversationId, message: &BlockId) -> bool {
        let mut reports = self.reports.borrow_mut();
        let Some(pending) = reports.get_mut(to) else { return false };
        let removed = pending.remove(message).is_some();
        if pending.is_empty() { reports.remove(to); }
        removed
    }

    pub fn waiting(&self, id: &ConversationId) -> bool {
        let current = self.current.borrow().get(id).copied();
        if self.reports.borrow().get(id).is_some_and(|pending| pending.values().any(|report| {
            report.round == current && (current.is_some() || !self.shared.borrow().contains(&report.child))
        })) { return true }
        match current {
            Some(round) => self.waiting.borrow().contains_key(&RoundId { conversation: id.clone(), round }),
            None => self.private.borrow().contains_key(id),
        }
    }
}
