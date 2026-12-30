//! One member can work on many assignments, one at a time. The member gate
//! orders input, checking for rest and applying a stop. A control transaction
//! names the exact round it changes. No caller holds its gate to wait on
//! another member, including when a child reports to its caller.
//!
//! Status changes ask for another look. Coalesce only those requests, never
//! the input or the results: the session and the control database keep those.

mod admission;
mod handoff;
mod movement;
mod recovery;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use jush_agent_session::AssignmentPermit;
use jush_backend_database::StorageError;
use jush_backend_database::delegation::{Closed, Closing, End, Invocation, Membership, RoundId, ScopeChange, Stop};
use jush_backend_database::subagent_conversations::{SubagentConversationRecord as Member, SubagentOutcome};
use jush_backend_database::tree::{RoundState, Terminal};
use jush_backend_device_access::{conversation_of, root_of};
use jush_backend_device_access::job_evidence::Evidence;
use jush_shared_gates::KeyedSerialGate;
use jush_shared_types::NodeId;
use jush_web_api_protocol::ids::ConversationId;
use tokio::sync::Notify;
use tracing::Instrument as _;

use super::delegation_host::Host;
pub(super) use admission::Destination;

#[derive(Default)]
pub(crate) struct State {
    members: KeyedSerialGate<NodeId>,
    invocations: KeyedSerialGate<Invocation>,
    checks: RefCell<HashMap<ConversationId, bool>>,
    ready: Cell<bool>,
    hydrated: Notify,
    recovering: RefCell<HashMap<ConversationId, Rc<Notify>>>,
}

impl State {
    pub(super) fn issued(&self, turn: &AssignmentPermit) -> bool { self.members.issued(turn) }
}

#[derive(Clone)]
pub(crate) struct Delegation {
    host: Host,
}

/// Never supplied by a caller. The operation gets its address from the
/// permit, including when it moves to a task after admission.
pub(super) struct Target {
    owner: Delegation,
    permit: AssignmentPermit,
}

impl Target {
    pub(super) fn host(&self) -> &Host { &self.owner.host }
    pub(super) fn id(&self) -> ConversationId { conversation_of(self.permit.key()) }
    pub(super) fn turn(&self) -> &AssignmentPermit { &self.permit }
}

/// Errors can persist (a disk may be full). Back off to a minute between
/// attempts rather than tying up the shard; a restart checks at once.
async fn retry(host: &Host, delay: &mut Duration) -> bool {
    tokio::select! {
        _ = host.shutdown() => false,
        _ = tokio::time::sleep(*delay) => {
            *delay = (*delay * 2).min(Duration::from_secs(60));
            true
        }
    }
}

pub(super) fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

impl Delegation {
    pub(super) fn new(host: Host) -> Self { Self { host } }

    async fn target(&self, id: &ConversationId) -> Target {
        let permit = self.host.state().members.acquire(root_of(id)).await;
        Target { owner: self.clone(), permit }
    }

    /// Once a writer may have submitted a transaction it must also install
    /// its effects, even if a session is stopped or an RPC loses its pipe.
    pub(super) async fn run<T: 'static>(
        &self, work: impl Future<Output = Result<T, String>> + 'static,
    ) -> Result<T, String> {
        if self.host.stopping() { return Err("the backend is shutting down".to_owned()) }
        self.host.submit(work.in_current_span()).await.map_err(text)?
    }

    pub(super) async fn abort_turn(
        &self, id: ConversationId, turn: jush_agent_session::ActiveTurn,
    ) -> Result<jush_agent_session::Stopped, String> {
        let target = self.target(&id).await;
        self.run(async move { target.abort_turn(turn).await }).await
    }

    pub(super) async fn stop(&self, targets: Vec<RoundId>, scope: Membership) -> Result<usize, StorageError> {
        let ended = self.host.control().stop_rounds(Stop::User { scope, targets }).await?;
        let stopped = ended.len();
        self.apply_stops(ended).await;
        Ok(stopped)
    }

    pub(super) async fn reconcile(&self) -> Result<(), StorageError> {
        let before = self.host.active_rounds();
        let (roster, ended) = self.host.control().reconcile(self.host.user().clone()).await?;
        let handled: HashSet<_> = roster.live.iter().map(Member::id).chain(ended.iter().map(|c| c.member.id())).collect();
        self.host.reconciled(roster);
        // A device or project transaction may already have closed a round,
        // even removing the membership. Never stop its successor.
        for (round, lifetime) in before {
            if handled.contains(&round) { continue }
            let target = self.target(&round.conversation).await;
            if self.host.control().still_stopped(round, lifetime).await? {
                target.abort().await;
            }
        }
        self.apply_stops(ended).await;
        Ok(())
    }

    /// Drop exactly the waits the transaction withdrew. A failed delivery
    /// could otherwise keep a private root waiting until the next retry.
    pub(super) async fn apply_scope_change(&self, change: ScopeChange) -> HashSet<ConversationId> {
        let mut released = HashSet::new();
        for (to, message) in change.withdrawn {
            if self.host.release_report(&to, &message) {
                released.insert(to);
            }
        }
        for id in &change.returned { self.host.invalidate_return(id); }
        self.apply_stops(change.stopped).await;
        if !change.returned.is_empty() {
            for id in &change.returned { self.host.returned(id); }
            self.refresh_roles(change.returned, None).await;
        }
        released
    }

    /// The stop committed before touching any session. Each member can
    /// acknowledge independently, even if a different session is blocked.
    async fn apply_stops(&self, ended: Vec<Closed>) {
        let pending: Vec<_> = ended.into_iter().map(|closed| {
            let work = self.clone();
            self.host.submit(async move {
                let mut delay = Duration::from_secs(1);
                let member = &closed.member;
                let id = &member.conversation_id;
                loop {
                    let target = work.target(id).await;
                    match work.host.control().member(target.id()).await {
                        Ok(Some(now)) if now.id() == member.id() && now.role.lifetime == member.role.lifetime && !now.is_running() => {
                            target.abort().await;
                            work.closed_assignments(vec![closed]).await;
                            return;
                        }
                        Ok(None) if member.enrolled => {
                            match work.host.control().still_stopped(member.id(), member.role.lifetime.clone()).await {
                                Ok(true) => {
                                    target.abort().await;
                                    work.closed_assignments(vec![closed]).await;
                                    return;
                                }
                                Ok(false) => { work.host.superseded(member); return; }
                                Err(error) => tracing::warn!(event = "delegation.stop_check_failed", %id, %error),
                            }
                        }
                        Ok(_) => {
                            // A successor owns the session and its services.
                            work.host.superseded(member);
                            if let Some(report) = closed.report { work.queue_report(report) }
                            return;
                        }
                        Err(error) => tracing::warn!(event = "delegation.stop_check_failed", %id, %error),
                    }
                    drop(target);
                    if !retry(&work.host, &mut delay).await { return }
                }
            })
        }).collect();
        for stopped in pending {
            if let Err(error) = stopped.await {
                tracing::error!(event = "delegation.stop_failed", %error);
            }
        }
    }

    async fn closed_assignments(&self, ended: Vec<Closed>) {
        for Closed { member, report } in ended {
            if let Some(report) = report { self.queue_report(report) }
            self.host.ended(&member).await;
            self.host.changed(&member);
            if let Some(parent) = member.caller_id() {
                self.settle_parent_if_waiting(parent);
            }
            if let Some(root) = &member.root_conversation_id && Some(root) != member.caller_id() {
                self.settle_parent_if_waiting(root);
            }
        }
    }

    pub(super) fn settle_parent_if_waiting(&self, parent: &ConversationId) {
        if !self.host.waiting(parent) {
            self.host.rested(parent);
            self.recheck(parent.clone());
        }
    }

    pub(crate) fn recheck(&self, id: ConversationId) {
        let state = self.host.state();
        if self.host.stopping() || !state.ready.get() || state.recovering.borrow().contains_key(&id) { return }
        if !self.host.assigned(&id) { return }
        if state.checks.borrow_mut().insert(id.clone(), true).is_some() { return }
        let work = self.clone();
        self.host.submit(async move {
            let checks = &work.host.state().checks;
            let mut delay = Duration::from_secs(1);
            while !work.host.stopping() {
                checks.borrow_mut().insert(id.clone(), false);
                match work.check_round(&id).await {
                    Ok(()) if !checks.borrow()[&id] => break,
                    Ok(()) => delay = Duration::from_secs(1),
                    Err(error) => {
                        tracing::warn!(event = "delegation.check_failed", %id, %error);
                        if !retry(&work.host, &mut delay).await { break }
                    }
                }
            }
            checks.borrow_mut().remove(&id);
        });
    }

    async fn check_round(&self, id: &ConversationId) -> Result<(), String> {
        let target = self.target(id).await;
        let control = self.host.control();
        if target.resuming() || target.running() { return Ok(()) }
        let Some(member) = control.ready_to_finish(id.clone()).await.map_err(text)? else { return Ok(()) };
        target.flush().await?;
        let Evidence { saved: state, jobs_settled } = self.host.evidence(&member).await.map_err(text)?;
        if self.host.stopping() || target.running() { return Ok(()) }
        if state.as_ref().is_some_and(|state| state.facts.has_pending_work) {
            target.open().await?;
            return Ok(());
        }
        if !jobs_settled { return Ok(()) }
        if !state.as_ref().is_some_and(|state| state.started)
            && target.offer_prompt(member.round, member.caller_id()).await?
        {
            return Ok(());
        }
        if self.host.stopping() || target.running() { return Ok(()) }
        let end = saved_end(state);
        if matches!(end, End::Turn { outcome: SubagentOutcome::Error, .. })
            && (self.host.goes_on(id).await || self.host.stopping() || target.running())
        {
            return Ok(());
        }
        let ended = control.finish_rounds(vec![Closing { id: member.id(), end }]).await.map_err(text)?;
        self.closed_assignments(ended).await;
        Ok(())
    }
}

fn saved_end(state: Option<RoundState>) -> End {
    // Unlike a batch abandoned on restart, even a turn without a saved
    // answer must recheck outstanding work in the closing transaction.
    let stopped = End::Turn { outcome: SubagentOutcome::Aborted, error: None, written: String::new() };
    let Some(state) = state else { return stopped };
    let Some(last) = state.facts.saved_end() else { return stopped };
    let outcome = match last.outcome {
        Terminal::Response => SubagentOutcome::Completed,
        Terminal::Abort => SubagentOutcome::Aborted,
        Terminal::Error => SubagentOutcome::Error,
    };
    End::Turn { outcome, error: last.error_message.clone(), written: state.written }
}
