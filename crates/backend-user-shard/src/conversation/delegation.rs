//! One member can work on many assignments, one at a time. The member gate
//! orders input, checking for rest and applying a stop. A control transaction
//! names the exact round it changes. No caller holds its gate to wait on
//! another member, including when a child reports to its caller.
//!
//! Status changes ask for another look. Coalesce only those requests, never
//! the input or the results: the session and the control database keep those.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use jush_agent_server::WakeReceipt;
use jush_agent_session::{Settle, TurnSource};
use jush_agent_tools::AgentCall;
use jush_agent_transcript::INTERRUPTED_CODE;
use jush_backend_database::delegation::{Caller, Closed, Closing, End, Invocation, Opening, Receipt, RoundId, ScopeChange, Stop};
use jush_backend_database::subagent_conversations::{
    ReopenSubagent, SubagentConversationRecord as Member, SubagentOutcome, SubagentSetupUpdate,
};
use jush_backend_database::tree::{self, Delivery, RoundState, Terminal};
use jush_backend_database::wakes::{Handoff, Report};
use jush_backend_device_access::root_of;
use jush_shared_types::{AgentMessage, AgentMessageEvent, BlockId, Sender, SessionPhase, TurnId, UserContentBlock};
use jush_web_api_protocol::ids::{ConversationId, ProjectId};
use tokio::sync::Notify;
use tracing::Instrument as _;

use crate::shard::Shard;

#[derive(Default)]
pub(crate) struct Delegation {
    checks: RefCell<HashMap<ConversationId, bool>>,
    ready: Cell<bool>,
    hydrated: Notify,
    recovering: RefCell<HashMap<ConversationId, Rc<Notify>>>,
}

/// Only an active pool can address work across private roots.
#[derive(Hash, PartialEq, Eq)]
enum Scope {
    Project(ProjectId),
    Tree(ConversationId),
}

/// Errors can persist (a disk may be full). Back off to a minute between
/// attempts rather than tying up the shard; a restart checks at once.
async fn retry(shard: &Shard, delay: &mut Duration) -> bool {
    tokio::select! {
        _ = shard.closed() => false,
        _ = tokio::time::sleep(*delay) => {
            *delay = (*delay * 2).min(Duration::from_secs(60));
            true
        }
    }
}

impl Delegation {
    fn append_id(invocation: &Invocation) -> BlockId {
        let nonce = if invocation.id.is_empty() { uuid::Uuid::new_v4().to_string() } else { invocation.id.clone() };
        AgentMessage::append_id(&invocation.job, &nonce)
    }
}

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

impl Shard {
    /// Once a writer may have submitted a transaction it must also install
    /// its effects, even if a session is stopped or an RPC loses its pipe.
    pub(super) async fn run_delegation<T: 'static>(
        &self, work: impl Future<Output = Result<T, String>> + 'static,
    ) -> Result<T, String> {
        if self.is_closing() { return Err("the backend is shutting down".to_owned()) }
        self.tasks().spawn_local(work.in_current_span()).await.map_err(text)?
    }

    pub(super) async fn invocation(&self, call: &AgentCall) -> Result<(Invocation, Option<Receipt>), String> {
        if self.is_closing() {
            return Err("the backend is shutting down".to_owned());
        }
        if call.job.is_empty() || call.resumed && call.invocation.is_empty() {
            return Err("the original delegation command cannot be identified".to_owned());
        }
        let invocation = Invocation { job: call.job.clone(), id: call.invocation.clone() };
        let control = &self.services().control;
        let mut previous = control.dispatch_receipt(invocation.clone()).await.map_err(text)?;
        if let Some(record) = &mut previous && record.operation == "appending" {
            let _gate = self.subagents().serial.acquire(record.target.clone()).await;
            match self.delivery(&record.target, Delegation::append_id(&invocation), None).await? {
                Delivery::Conflict => return Err("the message ID belongs to another input".to_owned()),
                Delivery::Queued | Delivery::Written => {
                    control.finish_append(invocation.clone()).await.map_err(text)?;
                    record.operation = "append".to_owned();
                }
                Delivery::Absent => {}
            }
        }
        Ok((invocation, previous))
    }

    pub(super) async fn dispatching(
        &self, id: &ConversationId, member: Option<&Member>, call: AgentCall,
    ) -> Result<Caller, String> {
        let origin = match call.origin {
            Some(origin) => origin,
            None => {
                let root = root_of(id);
                let origin = self.services().conversations.read(id, move |db| tree::job_call(db, &root, &call.job))
                    .await.map_err(text)?.flatten().ok_or_else(|| "the original call cannot be identified".to_owned())?;
                let tree = self.agent().tree(&root_of(id)).ok_or_else(|| "the calling session closed".to_owned())?;
                if tree.root().session().position(&origin).await.map_err(text)?.is_none() {
                    return Err("the original call is no longer on this branch".to_owned());
                }
                origin
            }
        };
        Ok(Caller { conversation: id.clone(), round: member.map(|m| m.round), origin: Some(origin) })
    }

    /// Called only from the session, for an accepted action. Adding input
    /// to ongoing work never replaces its return address.
    pub(super) async fn admit_turn(&self, id: ConversationId, turn: TurnId, source: TurnSource) -> Result<(), String> {
        self.await_recovery(&id).await;
        if self.is_closing() { return Err("the backend is shutting down".to_owned()) }
        let _gate = self.subagents().serial.acquire(id.clone()).await;
        let control = &self.services().control;
        let member = control.subagent_conversation(id.clone()).await.map_err(text)?
            .ok_or_else(|| "the agent no longer exists".to_owned())?;
        if source == TurnSource::Dispatch && member.first_input.as_ref() != Some(&turn) {
            return Err("the original assignment has ended".to_owned());
        }
        if member.is_running() {
            return Ok(());
        }
        // A stop already committed but hasn't finished cancelling this
        // session. Never turn its last queued action into a new assignment.
        if self.subagents().has_assignment(&id) {
            return Err("the assignment is stopping".to_owned());
        }
        if member.outcome == Some(SubagentOutcome::Aborted) {
            self.agent().finish_stop(&root_of(&id)).await.map_err(text)?;
        }
        let opening = match source {
            TurnSource::User => Opening::Direct(turn),
            TurnSource::Wake => Opening::Wake(turn),
            TurnSource::Dispatch | TurnSource::Continuation => return Err("the assignment has ended".to_owned()),
        };
        let update = SubagentSetupUpdate {
            profile: member.profile.clone(), can_spawn: member.can_spawn, web_search: member.web_search,
            context_limit: member.context_limit, instructions: member.instructions.clone(), model: None,
            expected_pool: None,
        };
        // Queueing for the gate above must remain cancellable: a stop can
        // hold it while waiting for the action to acknowledge cancellation.
        let shard = self.this();
        self.run_delegation(async move {
            let _gate = _gate;
            let outcome = shard.services().control.reopen_subagent_conversation(member.id(), opening, update)
                .await.map_err(text)?;
            let ReopenSubagent::Reopened(opened) = outcome else {
                return Err("the assignment or its workflow has changed".to_owned());
            };
            shard.subagents().remember_subagent(&opened);
            shard.schedules_changed(&id);
            shard.notify_subagent_parents(&opened);
            let root = root_of(&id);
            if !shard.agent().tree(&root).is_some_and(|tree| tree.is_running()) {
                shard.settle_rested_subagent(id);
            }
            shard.agent().adopt_tree_commands(&root).await
        }).await
    }

    /// The caller holds the target gate. The same turn ID names the input
    /// here, in a saved queue, and on the path after the session takes it.
    async fn offer_prompt(&self, member: &Member, mut message: jush_shared_types::QueuedMessage) -> Result<(), String> {
        let control = &self.services().control;
        let id = &member.conversation_id;
        // Deleting a dispatcher's conversation removes the return address,
        // not an assignment the project already accepted.
        for block in &mut message.content {
            if let UserContentBlock::Text { text } = block {
                if let Some(caller) = member.caller_id() {
                    *text = self.carry_attachments(caller, id, text).await?;
                } else if !jush_backend_database::conversation_attachments::tagged(text).is_empty() {
                    return Err("the dispatcher's attachments are no longer available".to_owned());
                }
            }
        }
        self.open_subagent(id).await?;
        let tree = self.agent().tree(&root_of(id)).ok_or_else(|| "the agent closed".to_owned())?;
        let session = tree.root().session();
        if !control.subagent_conversation(id.clone()).await.map_err(text)?
            .is_some_and(|now| now.is_running() && now.round == member.round)
        {
            return Err("the assignment ended before it started".to_owned());
        }
        if !session.knows_turn(&message.id) {
            drop(session.send_message(message).map_err(text)?);
        }
        Ok(())
    }

    /// The caller already has a durable receipt. A failure to read the
    /// prompt, carry its attachments or open the session doesn't revoke it.
    pub(super) async fn start_assignment(&self, member: &Member) {
        let result = match self.services().control.pending_prompt(member.id()).await {
            Ok(Some(message)) => self.offer_prompt(member, message).await,
            Ok(None) => return, // A concurrent stop removed the prompt.
            Err(error) => Err(text(error)),
        };
        if let Err(error) = result {
            tracing::warn!(event = "delegation.prompt_pending", id = %member.conversation_id, %error);
            self.settle_rested_subagent(member.conversation_id.clone());
        }
    }

    async fn delivery(
        &self, id: &ConversationId, message: BlockId, report: Option<AgentMessage>,
    ) -> Result<Delivery, String> {
        let root = root_of(id);
        Ok(self.services().conversations.read(id, move |db| tree::delivery(db, &root, &message, report.as_ref()))
            .await.map_err(text)?.unwrap_or(Delivery::Absent))
    }

    pub(super) async fn send_agent_message(
        &self, to: &ConversationId, round: Option<u64>, number: u64, sender: Sender, content: &str,
        from: Caller, invocation: Invocation,
    ) -> Result<WakeReceipt, String> {
        let control = &self.services().control;
        let content = self.carry_attachments(&from.conversation, to, content).await?;
        self.open_subagent(to).await?;
        if !control.begin_append(from.clone(), invocation.clone(), to.clone(), round, number).await.map_err(text)? {
            return Err("the calling or receiving assignment or workflow has changed".to_owned());
        }
        if number != 0 {
            self.pass_failure(to);
        }
        let root = root_of(to);
        let notice = AgentMessage {
            id: Delegation::append_id(&invocation), sender: Some(sender), recipient_id: root.clone(),
            timestamp: self.services().clock.now(), content, event: AgentMessageEvent::Message {}, origin: from.origin,
        };
        let receipt = self.wake_agent(to, &root, &|_| notice.clone()).await?;
        control.finish_append(invocation).await.map_err(text)?;
        Ok(receipt)
    }

    pub(super) async fn user_stop(&self, targets: Vec<RoundId>) {
        match self.services().control.stop_rounds(targets, Stop::Private, None).await {
            Ok(ended) => self.apply_stops(ended).await,
            Err(error) => tracing::warn!(event = "delegation.stop_failed", %error),
        }
    }

    /// Drop exactly the waits the transaction withdrew. A failed delivery
    /// could otherwise keep a private root waiting until the next retry.
    pub(super) async fn apply_scope_change(&self, change: ScopeChange) -> HashSet<ConversationId> {
        let mut released = HashSet::new();
        for (to, message) in change.withdrawn {
            if self.subagents().release_report(&to, &message) {
                released.insert(to);
            }
        }
        self.apply_stops(change.stopped).await;
        released
    }

    /// The stop committed before touching any session. Each member can
    /// acknowledge independently, even if a different session is blocked.
    pub(super) async fn apply_stops(&self, ended: Vec<Closed>) {
        let pending: Vec<_> = ended.into_iter().map(|closed| {
            let shard = self.this();
            self.tasks().spawn_local(async move {
                let mut delay = Duration::from_secs(1);
                let member = &closed.member;
                let id = &member.conversation_id;
                loop {
                    let gate = shard.subagents().serial.acquire(id.clone()).await;
                    match shard.services().control.subagent_conversation(id.clone()).await {
                        Ok(Some(now)) if now.id() == member.id() && !now.is_running() => {
                            shard.agent().abort_root_completely(&root_of(id)).await;
                            shard.closed_assignments(vec![closed]).await;
                            return;
                        }
                        Ok(_) => {
                            // A successor owns the session and its services.
                            shard.subagents().remove_waits(member);
                            if let Some(report) = closed.report { shard.queue_report(report) }
                            return;
                        }
                        Err(error) => tracing::warn!(event = "delegation.stop_check_failed", %id, %error),
                    }
                    drop(gate);
                    if !retry(&shard, &mut delay).await { return }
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
            if self.subagents().mark_ended(&member) {
                self.end_services_of(&member.conversation_id);
                if member.outcome == Some(SubagentOutcome::Aborted) {
                    self.schedules_held(&member.conversation_id).await;
                }
            }
            self.notify_subagent_parents(&member);
            if let Some(parent) = member.caller_id() {
                self.settle_parent_if_waiting(parent);
            }
            if let Some(root) = &member.root_conversation_id && Some(root) != member.caller_id() {
                self.settle_parent_if_waiting(root);
            }
        }
    }

    pub(super) fn settle_parent_if_waiting(&self, parent: &ConversationId) {
        if !self.subagents().has_live_children_sync(parent) {
            self.follow_turn_end(parent);
            if self.subagents().parents_of(parent).is_some() {
                self.settle_rested_subagent(parent.clone());
            }
        }
    }

    pub(crate) fn settle_rested_subagent(&self, id: ConversationId) {
        if self.is_closing() || !self.delegation.ready.get() || self.delegation.recovering.borrow().contains_key(&id) { return }
        if !self.subagents().has_assignment(&id) { return }
        if self.delegation.checks.borrow_mut().insert(id.clone(), true).is_some() { return }
        let shard = self.this();
        self.tasks().spawn_local(async move {
            let mut delay = Duration::from_secs(1);
            while !shard.is_closing() {
                shard.delegation.checks.borrow_mut().insert(id.clone(), false);
                match shard.check_round(&id).await {
                    Ok(()) if !shard.delegation.checks.borrow()[&id] => break,
                    Ok(()) => delay = Duration::from_secs(1),
                    Err(error) => {
                        tracing::warn!(event = "delegation.check_failed", %id, %error);
                        if !retry(&shard, &mut delay).await { break }
                    }
                }
            }
            shard.delegation.checks.borrow_mut().remove(&id);
        });
    }

    /// The two databases cannot commit together. A saved output proves
    /// the command ended. In the gap at start, wait for the device's own
    /// account unless a restart found a start that was never sent.
    async fn saved_round(&self, member: &Member, recovering: bool) -> Result<(Option<RoundState>, bool), String> {
        let id = &member.conversation_id;
        let root = root_of(id);
        let first = member.first_input.clone();
        let control = &self.services().control;
        let (scope, jobs) = control.round_jobs(member.id(), member.started_at).await.map_err(text)?;
        let commands: Vec<_> = jobs.iter().filter_map(|job| job.command.clone()).collect();
        let state = self.services().conversations.read(id, move |db| {
            tree::round_state(db, &root, first.as_ref(), &scope, &commands)
        }).await.map_err(text)?;
        let mut busy = state.as_ref().is_some_and(|state| state.commands);
        for job in jobs {
            if state.as_ref().is_some_and(|state| state.recorded.contains(&job.job)) { continue }
            let finished = job.command.as_ref().is_some_and(|command| {
                state.as_ref().is_some_and(|state| state.finished.contains(command))
            });
            let device = self.devices().jobs(&job.device);
            if finished || recovering && !job.sent || device.ended_unclaimed(&job.job) {
                control.end_running_job(job.job.clone()).await.map_err(text)?;
                device.forget_unclaimed_end(&job.job);
            } else {
                busy = true;
            }
        }
        Ok((state, busy))
    }

    async fn check_round(&self, id: &ConversationId) -> Result<(), String> {
        let _gate = self.subagents().serial.acquire(id.clone()).await;
        let control = &self.services().control;
        let root = root_of(id);
        if self.restart_resumes().contains(id) || self.agent().tree(&root).is_some_and(|tree| tree.is_running()) {
            return Ok(());
        }
        let Some(member) = control.ready_to_finish(id.clone()).await.map_err(text)? else { return Ok(()) };
        if let Some(tree) = self.agent().tree(&root) {
            tree.root().session().flush().await.map_err(text)?;
        }
        let (state, busy) = self.saved_round(&member, false).await?;
        if self.is_closing() || self.agent().tree(&root).is_some_and(|tree| tree.is_running()) { return Ok(()) }
        if state.as_ref().is_some_and(|state| state.facts.has_pending_work) {
            self.open_subagent(id).await?;
            return Ok(());
        }
        if busy { return Ok(()) }
        if !state.as_ref().is_some_and(|state| state.started)
            && let Some(message) = control.pending_prompt(member.id()).await.map_err(text)?
        {
            return self.offer_prompt(&member, message).await;
        }
        if self.is_closing() || self.agent().tree(&root).is_some_and(|tree| tree.is_running()) { return Ok(()) }
        let end = saved_end(state);
        let ended = control.finish_rounds(vec![Closing { id: member.id(), end }]).await.map_err(text)?;
        self.closed_assignments(ended).await;
        Ok(())
    }
}

/// A device reconnect or an open page can restore the tree before this
/// read. The interruption record a restore writes is not a new answer.
fn saved_terminal(state: &RoundState) -> bool {
    state.facts.phase == SessionPhase::Idle && state.facts.last_turn.as_ref()
        .is_some_and(|last| last.error_code.as_deref() != Some(INTERRUPTED_CODE))
}

fn saved_end(state: Option<RoundState>) -> End {
    // Unlike a batch abandoned on restart, even a turn without a saved
    // answer must recheck outstanding work in the closing transaction.
    let stopped = End::Turn { outcome: SubagentOutcome::Aborted, error: None, written: String::new() };
    let Some(state) = state else { return stopped };
    if !saved_terminal(&state) { return stopped }
    let Some(last) = state.facts.last_turn else { return stopped };
    let outcome = match last.outcome {
        Terminal::Response => SubagentOutcome::Completed,
        Terminal::Abort => SubagentOutcome::Aborted,
        Terminal::Error => SubagentOutcome::Error,
    };
    End::Turn { outcome, error: last.error_message, written: state.written }
}

impl Shard {
    /// Populate the indexes once. A failed read can hold up only work in
    /// the same pool or private tree, not the rest of the project.
    pub(crate) async fn recover_delegations(self: Rc<Self>) {
        let mut delay = Duration::from_secs(1);
        let (live, marks, wakes) = loop {
            if self.is_closing() { return }
            let control = &self.services().control;
            let snapshot = async {
                let marks = control.interrupted_turns(self.user().clone()).await?;
                let wakes = control.handoffs(self.user().clone()).await?;
                let live = self.hydrate_subagent_runtime().await?;
                Ok::<_, jush_backend_database::StorageError>((live, marks, wakes))
            }.await;
            match snapshot {
                Ok(snapshot) => break snapshot,
                Err(error) => {
                    tracing::warn!(event = "delegation.recovery_failed", user = %self.user(), %error);
                    if !retry(&self, &mut delay).await { return }
                }
            }
        };
        let mut scopes = HashMap::<Scope, Vec<Member>>::new();
        for member in live {
            let scope = match &member.project_id {
                Some(id) if self.subagents().is_active_pool_subagent(&member) => Scope::Project(id.clone()),
                _ => Scope::Tree(member.root_conversation_id.as_ref().unwrap_or(&member.conversation_id).clone()),
            };
            scopes.entry(scope).or_default().push(member);
        }
        let marks: HashSet<_> = marks.into_iter().map(|mark| mark.conversation).collect();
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
                self.delegation.recovering.borrow_mut().insert(member.conversation_id.clone(), ready.clone());
                if marks.contains(&member.conversation_id) || keep.contains(&member.id()) {
                    retained.insert(member.id());
                }
            }
            let shard = self.clone();
            self.tasks().spawn_local(async move {
                let mut delay = Duration::from_secs(1);
                while !shard.is_closing() {
                    match shard.recover_batch(&members, retained.clone()).await {
                        Ok(()) => break,
                        Err(error) => {
                            tracing::warn!(event = "delegation.batch_failed", %error);
                            if !retry(&shard, &mut delay).await { return }
                        }
                    }
                }
                for member in members {
                    shard.delegation.recovering.borrow_mut().remove(&member.conversation_id);
                    shard.settle_rested_subagent(member.conversation_id);
                }
                ready.notify_waiters();
            });
        }
        self.delegation.ready.set(true);
        self.delegation.hydrated.notify_waiters();
        for wake in wakes { self.queue_report(wake) }
        self.deliver_undelivered_wakes().await;
    }

    pub(super) async fn await_recovery(&self, id: &ConversationId) {
        if !self.delegation.ready.get() {
            tokio::select! {
                _ = self.closed() => return,
                _ = self.delegation.hydrated.notified() => {},
            }
        }
        let batch = self.delegation.recovering.borrow().get(id).cloned();
        if let Some(ready) = batch {
            tokio::select! {
                _ = self.closed() => {},
                _ = ready.notified() => {},
            }
        }
    }

    /// A mark is evidence of a clean shutdown. Only after classifying the
    /// whole unmarked set may a restart consume marks or address reports.
    async fn recover_batch(&self, live: &[Member], mut keep: HashSet<RoundId>) -> Result<(), String> {
        let control = &self.services().control;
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
            if keep.contains(&member.id()) { continue }
            let (state, busy) = match self.saved_round(member, true).await {
                Ok(state) => state,
                Err(error) => {
                    tracing::warn!(event = "delegation.read_failed", %id, %error);
                    return Err(error);
                }
            };
            // A parent's own response before its child reports isn't its
            // final answer. Nor is the dispatch record proof of unsent input.
            if busy || state.as_ref().is_some_and(|state| state.facts.has_pending_work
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
        if !ends.is_empty() && !self.is_closing() {
            self.closed_assignments(control.finish_rounds(ends).await.map_err(text)?).await;
        }
        Ok(())
    }

    /// Replace the live wait with a handoff before publishing the close.
    /// Read by key, including on retries: a reused member may have many
    /// outstanding reports, each addressed to a different assignment.
    fn queue_report(&self, report: Handoff) {
        if !self.subagents().await_report(&report) { return }
        let shard = self.this();
        self.tasks().spawn_local(async move {
            shard.await_recovery(&report.to).await;
            let mut delay = Duration::from_secs(1);
            while !shard.is_closing() {
                match shard.hand_off(&report).await {
                    Ok(()) => {
                        if shard.subagents().release_report(&report.to, &report.message) {
                            shard.settle_parent_if_waiting(&report.to);
                        }
                        return;
                    }
                    Err(error) => {
                        tracing::warn!(event = "delegation.delivery_failed", child = %report.child, message = %report.message, %error);
                        if !retry(&shard, &mut delay).await { return }
                    }
                }
            }
        });
    }

    async fn hand_off(&self, report: &Handoff) -> Result<(), String> {
        let control = &self.services().control;
        let Some((wake, site)) = control.pending_report(report.child.clone(), report.message.clone())
            .await.map_err(text)? else { return Ok(()) };
        let mut notice = wake.notice.clone().ok_or_else(|| "missing report".to_owned())?;
        let to = &wake.sender;
        let gate = self.subagents().serial.acquire(to.clone()).await;
        let received = self.delivery(to, report.message.clone(), Some(notice.clone())).await?;
        if received == Delivery::Conflict {
            tracing::error!(event = "delegation.receipt_conflict", child = %report.child, message = %report.message, %to,
                "the saved input differs from the report; keeping both for inspection");
            return Err("a conflicting receipt prevents delivery".to_owned());
        }
        let mut pending = None;
        let result = if received == Delivery::Written {
            "already_received"
        } else if !control.report_waiting(wake.clone()).await.map_err(text)? {
            "recipient_changed"
        } else {
            self.open_subagent(to).await?;
            let root = root_of(to);
            let tree = self.agent().tree(&root).ok_or_else(|| "the recipient closed".to_owned())?;
            let session = tree.root().session();
            let _path = tree.root().hold_path().ok_or_else(|| "the recipient is changing versions".to_owned())?;
            if received == Delivery::Queued {
                // Restoring the tree continues its checkpoint. Do not
                // offer the message again or start a second turn.
                pending = Some(session.clone());
                "already_received"
            } else if let Some(origin) = &site && session.position(origin).await.map_err(text)?.is_none() {
                "branch_changed"
            } else {
                if wake.report == Some(Report::Prepare) {
                    notice.content = self.carry_attachments(&wake.recipient, to, &notice.content).await?;
                    if !control.prepare_report(wake.recipient.clone(), notice.clone()).await.map_err(text)? {
                        return Ok(());
                    }
                }
                self.settle_failure_hold(to).await;
                if !control.report_waiting(wake.clone()).await.map_err(text)? {
                    "recipient_changed"
                } else {
                    // A legacy notice still carries the original call site.
                    notice.origin = None;
                    session.accept_agent_message(notice).await.map_err(text)?;
                    pending = Some(session.clone());
                    "received"
                }
            }
        };
        drop(gate);
        // A top-level recipient can have no other reason to be opened at
        // startup. Keep the report discoverable until the session has saved
        // the block. The session itself may need the gate to take the input.
        if let Some(session) = pending {
            let mut status = session.status_watch();
            tokio::select! {
                _ = self.closed() => return Ok(()),
                _ = status.wait_for(|s| !s.input || s.settle == Settle::Closed) => {}
            }
            session.flush().await.map_err(text)?;
            if self.delivery(to, report.message.clone(), None).await? != Delivery::Written {
                return Err("the recipient closed before saving the report".to_owned());
            }
        }
        control.forget_wake(report.child.clone(), report.message.clone()).await.map_err(text)?;
        tracing::info!(event = "delegation.handoff", child = %report.child, message = %report.message, %to, result);
        Ok(())
    }
}
