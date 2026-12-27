//! Restore each private tree or project pool independently. Classify
//! everyone in a batch before closing anyone: a child surviving on disk
//! keeps its original caller alive, regardless of iteration order.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use jush_backend_database::delegation::{Closing, End, RoundId};
use jush_backend_device_access::round_jobs::{Check, Evidence};
use jush_web_api_protocol::ids::{ConversationId, ProjectId};
use tokio::sync::Notify;

use super::{Delegation, Member, retry, saved_terminal, text};

/// Only an active pool can address work across private roots.
#[derive(Hash, PartialEq, Eq)]
enum Scope {
    Project(ProjectId),
    Tree(ConversationId),
}

impl Delegation {
    /// Populate the indexes once. A failed read can hold up only work in
    /// the same pool or private tree, not the rest of the project.
    pub(crate) async fn recover(self) {
        let control = self.host.control();
        let user = self.host.user();
        let state = self.host.state();
        let mut delay = Duration::from_secs(1);
        let (live, marks, wakes) = loop {
            if self.host.stopping() { return }
            let snapshot = async {
                let marks = control.marked(user.clone()).await?;
                let wakes = control.handoffs(user.clone()).await?;
                let live = self.host.hydrate().await?;
                Ok::<_, jush_backend_database::StorageError>((live, marks, wakes))
            }.await;
            match snapshot {
                Ok(snapshot) => break snapshot,
                Err(error) => {
                    tracing::warn!(event = "delegation.recovery_failed", user = %user, %error);
                    if !retry(&self.host, &mut delay).await { return }
                }
            }
        };
        let mut scopes = HashMap::<Scope, Vec<Member>>::new();
        for member in live {
            let scope = match &member.project_id {
                Some(id) if self.host.pooled(&member) => Scope::Project(id.clone()),
                _ => Scope::Tree(member.root_conversation_id.as_ref().unwrap_or(&member.conversation_id).clone()),
            };
            scopes.entry(scope).or_default().push(member);
        }
        let marks: HashSet<_> = marks.into_iter().collect();
        let mut keep = HashSet::new();
        for wake in &wakes {
            if let Some(round) = wake.round {
                keep.insert(RoundId { conversation: wake.to.clone(), round });
            }
        }
        for members in scopes.into_values() {
            let ready = Rc::new(Notify::new());
            let mut retained = HashSet::new();
            for member in &members {
                state.recovering.borrow_mut().insert(member.conversation_id.clone(), ready.clone());
                if marks.contains(&member.conversation_id) || keep.contains(&member.id()) {
                    retained.insert(member.id());
                }
            }
            let batch = self.clone();
            self.host.submit(async move {
                let mut delay = Duration::from_secs(1);
                while !batch.host.stopping() {
                    match batch.recover_batch(&members, retained.clone()).await {
                        Ok(()) => break,
                        Err(error) => {
                            tracing::warn!(event = "delegation.batch_failed", %error);
                            if !retry(&batch.host, &mut delay).await { return }
                        }
                    }
                }
                for member in members {
                    batch.host.state().recovering.borrow_mut().remove(&member.conversation_id);
                    batch.recheck(member.conversation_id);
                }
                ready.notify_waiters();
            });
        }
        state.ready.set(true);
        state.hydrated.notify_waiters();
        for wake in wakes { self.queue_report(wake) }
    }

    pub(in crate::conversation) async fn await_recovery(&self, id: &ConversationId) {
        let state = self.host.state();
        if !state.ready.get() {
            tokio::select! {
                _ = self.host.shutdown() => return,
                _ = state.hydrated.notified() => {},
            }
        }
        let batch = state.recovering.borrow().get(id).cloned();
        if let Some(ready) = batch {
            tokio::select! {
                _ = self.host.shutdown() => {},
                _ = ready.notified() => {},
            }
        }
    }

    /// A mark is evidence of a clean shutdown. Only after classifying the
    /// whole unmarked set may a restart consume marks or address reports.
    async fn recover_batch(&self, live: &[Member], mut keep: HashSet<RoundId>) -> Result<(), String> {
        let control = self.host.control();
        let parents: HashMap<_, _> = live.iter().filter_map(|member| {
            Some((member.id(), member.caller.as_ref()?.id()?))
        }).collect();
        let waiting: HashSet<_> = parents.values().collect();
        for member in live {
            let id = &member.conversation_id;
            if member.unproven {
                tracing::warn!(event = "delegation.unproven", %id, round = member.round,
                    "the previous format cannot prove the caller; no automatic report");
            }
            // Even a retained assignment can have an unsent job with no
            // saved command. Only recovery can rule out a start in flight.
            let Evidence { saved: state, jobs_settled } = match self.host.evidence(member, Check::Recovery).await {
                Ok(state) => state,
                Err(error) => {
                    tracing::warn!(event = "delegation.read_failed", %id, %error);
                    return Err(text(error));
                }
            };
            // A parent's own response before its child reports isn't its
            // final answer. Nor is the dispatch record proof of unsent input.
            if keep.contains(&member.id()) { continue }
            if !jobs_settled || state.as_ref().is_some_and(|state| state.facts.has_pending_work
                    || !waiting.contains(&member.id()) && saved_terminal(state))
                || !state.is_some_and(|state| state.started)
                    && control.pending_prompt(member.id()).await.map_err(text)?.is_some()
            {
                keep.insert(member.id());
            }
        }
        // Waiting for surviving work is evidence too. Waiting only for
        // members abandoned together isn't, in either iteration order.
        let mut work: Vec<_> = keep.iter().cloned().collect();
        while let Some(id) = work.pop() {
            if let Some(parent) = parents.get(&id) && keep.insert(parent.clone()) {
                work.push(parent.clone());
            }
        }
        let ends: Vec<_> = live.iter().filter(|member| !keep.contains(&member.id()))
            .map(|member| Closing { id: member.id(), end: End::Interrupted }).collect();
        if !ends.is_empty() && !self.host.stopping() {
            self.closed_assignments(control.finish_rounds(ends).await.map_err(text)?).await;
        }
        Ok(())
    }
}
