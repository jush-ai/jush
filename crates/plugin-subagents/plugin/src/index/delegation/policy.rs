//! Decisions about one assignment. The command can check permission before
//! doing expensive setup. The transaction supplies fresh facts and has the
//! last word. No rule opens a database or reaches a running session.

use std::collections::HashSet;

use jush_web_api_protocol::ids::ConversationId;

use super::{Access, Caller, End, Invocation, Member, Membership, Outcome, RoundId};

/// An explicit reply uses the original edge, even when its caller is a
/// top-level conversation. Addressing a member by number needs visibility
/// in the caller's current private tree or pool, not a dispatch edge.
#[derive(Debug, Clone)]
pub enum AppendTo {
    Caller,
    Member(Membership),
}

pub(in crate::index) struct Authority {
    pub access: Access,
    pub root: Option<ConversationId>,
    pub can_spawn: bool,
    pub reply_generation: Option<u64>,
}

impl Authority {
    pub fn sees(&self, scope: &Membership, target: &Member) -> bool {
        &self.access.membership == scope && match scope {
            Membership::Private => self.root.is_some() && self.root == target.root_conversation_id,
            Membership::Shared(_) => true,
        }
    }

    pub fn can_direct(&self, scope: &Membership, caller: &Caller, target: &Member) -> bool {
        self.sees(scope, target) && scope.may_direct(target, &caller.conversation)
    }
}

pub(super) struct Current {
    pub round: Option<u64>,
    pub running: bool,
}

/// Resolve only at close. An archived or missing conversation breaks the
/// chain. A stopped or reused member can only lead to its original caller.
pub(super) fn address<E>(
    mut next: Option<Caller>,
    mut current: impl FnMut(&ConversationId) -> Result<Option<Current>, E>,
    mut original: impl FnMut(&RoundId) -> Result<Option<Caller>, E>,
) -> Result<Option<Caller>, E> {
    let mut seen = HashSet::new();
    while let Some(candidate) = next {
        let Some(now) = current(&candidate.conversation)? else { break };
        if now.running && now.round == candidate.round {
            return Ok(Some(candidate));
        }
        let Some(old) = candidate.id() else { break };
        if !seen.insert(old.clone()) { break }
        next = original(&old)?;
    }
    Ok(None)
}

/// A command has one receipt per named target. A user can stop a batch.
#[derive(Debug)]
pub enum Stop {
    User { scope: Membership, targets: Vec<RoundId> },
    Command { scope: Membership, target: RoundId, caller: Caller, invocation: Invocation },
}

#[derive(Clone, Copy)]
pub(super) enum Report {
    Caller,
    Silent,
}

/// Only a normal finish must still prove that no child or report is due.
/// Recovery has classified the whole batch; a stop has its own admission.
pub(super) struct Conclusion {
    pub id: RoundId,
    pub check_waits: bool,
    pub outcome: Outcome,
    pub error: Option<String>,
    pub written: Option<String>,
}

impl Conclusion {
    pub fn finish(id: RoundId, end: End) -> Self {
        match end {
            End::Interrupted => Self::abort(id, Report::Caller),
            End::Turn { outcome, error, written } => Self {
                id, check_waits: true, outcome, written: Some(written),
                error: (outcome == Outcome::Error)
                    .then(|| error.unwrap_or_else(|| "the subagent failed".to_owned())),
            },
        }
    }

    pub fn abort(id: RoundId, report: Report) -> Self {
        Self {
            id, check_waits: false, outcome: Outcome::Aborted, error: None,
            written: match report { Report::Caller => Some(String::new()), Report::Silent => None },
        }
    }
}
