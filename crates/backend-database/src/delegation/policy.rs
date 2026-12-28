//! Decisions about one assignment. The command can check permission before
//! doing expensive setup. The transaction supplies fresh facts and has the
//! last word. No rule opens a database or reaches a running session.

use std::collections::HashSet;

use jush_web_api_protocol::ids::{ConversationId, ProjectId};

use super::{Caller, End, Invocation, Member, RoundId, SubagentOutcome};

/// The member's home is permanent. A loan changes who can direct it only
/// as long as the pool is active.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Membership {
    Private,
    Pool(ProjectId, String),
}

impl Membership {
    pub fn of_pool(pool: &Option<(ProjectId, String)>) -> Self {
        match pool {
            Some((project, workflow)) => Self::Pool(project.clone(), workflow.clone()),
            None => Self::Private,
        }
    }

    pub(super) fn includes(&self, project: Option<&ProjectId>, workflow: Option<&str>) -> bool {
        match self {
            Self::Private => true,
            Self::Pool(id, active) => project == Some(id) && workflow == Some(active.as_str()),
        }
    }

    pub(super) fn active_for(&self, member: &Member, active: Option<&str>) -> bool {
        match self {
            Self::Private => active.is_none(),
            Self::Pool(..) => !displaced(active, member.workflow_id.as_deref())
                && self.includes(member.project_id.as_ref(), active),
        }
    }

    pub fn may_direct(&self, member: &Member, caller: &ConversationId) -> bool {
        member.conversation_id != *caller && match self {
            Self::Private => member.private_parent_id.as_ref() == Some(caller),
            Self::Pool(..) => self.includes(member.project_id.as_ref(), member.workflow_id.as_deref()),
        }
    }

    /// Waking a former loan can recover the root's address but not a
    /// nested parent's round. Never turn a direct chat into a dispatch.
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

/// An explicit reply uses the original edge, even when its caller is a
/// top-level conversation. Addressing a member by number needs visibility
/// in the caller's current private tree or pool, not a dispatch edge.
#[derive(Debug, Clone)]
pub enum AppendTo {
    Caller,
    Member(Membership),
}

pub(super) fn displaced(active: Option<&str>, workflow: Option<&str>) -> bool {
    active.is_some() && active != workflow
}

pub(super) struct Authority {
    pub project: Option<ProjectId>,
    pub root: Option<ConversationId>,
    pub pool: Option<String>,
    pub reply_generation: Option<u64>,
}

impl Authority {
    pub fn matches(&self, scope: &Membership) -> bool {
        match scope {
            Membership::Private => self.pool.is_none(),
            Membership::Pool(..) => scope.includes(self.project.as_ref(), self.pool.as_deref()),
        }
    }

    pub fn may_spawn(&self, scope: &Membership, project: Option<&ProjectId>, workflow: Option<&str>) -> bool {
        self.matches(scope) && self.project.as_ref() == project && scope.includes(project, workflow)
    }

    pub fn sees(&self, scope: &Membership, target: &Member) -> bool {
        self.matches(scope) && match scope {
            Membership::Private => self.root.is_some() && self.root == target.root_conversation_id,
            Membership::Pool(..) => scope.includes(target.project_id.as_ref(), target.workflow_id.as_deref()),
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

impl Stop {
    pub(super) fn scope(&self) -> &Membership {
        match self {
            Self::User { scope, .. } | Self::Command { scope, .. } => scope,
        }
    }

    pub(super) fn conclude(&self, member: &Member, active: Option<&str>, job: Option<&Authority>) -> Option<Conclusion> {
        if !self.scope().active_for(member, active) { return None }
        let report = match self {
            Self::User { .. } => Report::Caller,
            Self::Command { scope, caller, .. } => {
                if !job?.can_direct(scope, caller, member) { return None }
                Report::Silent
            }
        };
        Some(Conclusion::abort(member.id(), report))
    }
}

/// Only a normal finish must still prove that no child or report is due.
/// Recovery has classified the whole batch; a stop has its own admission.
pub(super) struct Conclusion {
    pub id: RoundId,
    pub check_waits: bool,
    pub outcome: SubagentOutcome,
    pub error: Option<String>,
    pub written: Option<String>,
}

impl Conclusion {
    pub fn finish(id: RoundId, end: End) -> Self {
        match end {
            End::Interrupted => Self::abort(id, Report::Caller),
            End::Turn { outcome, error, written } => Self {
                id, check_waits: true, outcome, written: Some(written),
                error: (outcome == SubagentOutcome::Error)
                    .then(|| error.unwrap_or_else(|| "the subagent failed".to_owned())),
            },
        }
    }

    pub fn abort(id: RoundId, report: Report) -> Self {
        Self {
            id, check_waits: false, outcome: SubagentOutcome::Aborted, error: None,
            written: match report { Report::Caller => Some(String::new()), Report::Silent => None },
        }
    }
}
