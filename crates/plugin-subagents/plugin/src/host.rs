//! The work a native owner can ask of its host. A target holds a session's
//! input permit; checking the dispatch site also holds its path until
//! admission. Neither lock can be held while waiting for consumption.

use std::rc::Rc;

use jush_agent_server::Tree;
use jush_agent_session::{AgentMessageDelivery, AgentSession, InputPolicy, Notice};
use jush_core::{Core, DeliveryReceipt};
use jush_core::conversation::CoreDevices;
use jush_core_store::StorageError;
use jush_core_store::tree::{self, Delivery};
use jush_core_device_access::{attachments, root_of};
use jush_core_device_access::job_evidence::Evidence;
use jush_core_sync::Part;
use crate::index::{Handoff, Index, Member, Membership, PendingReport, ReplyAddress, ReplyScope, ReportAction, ReportInbox, ReportInput};
use crate::Runtime;
use crate::activity::Activity;
use jush_shared_gates::GateLease;
use jush_shared_types::{AgentMessage, BlockId, QueuedMessage};
use jush_web_api_protocol::ids::{ConversationId, UserId};
use tokio::task::JoinHandle;

use super::delegation::{Delegation, State, Target, text};

#[derive(Clone)]
pub(super) struct Host(Rc<Core>);

impl Runtime {
    pub(crate) fn delegation(&self) -> Result<Delegation, String> {
        if !self.enabled() { return Err("the subagents plugin is disabled".to_owned()) }
        Ok(Delegation::new(Host(self.core()?)))
    }
}

impl Host {
    fn runtime(&self) -> &Runtime {
        Runtime::installed(&self.0).expect("only an installed owner creates a host")
    }
    pub(super) fn state(&self) -> &State { &self.runtime().state }
    pub(super) fn activity(&self) -> &Activity { &self.runtime().activity }
    pub(super) fn control(&self) -> &Index { &self.runtime().index }
    pub(super) fn user(&self) -> &UserId { self.0.user() }
    pub(super) fn stopping(&self) -> bool { self.0.is_closing() }
    pub(super) async fn goes_on(&self, id: &ConversationId) -> bool {
        self.0.look_at_failure(id).await == jush_core::conversation::FailureLook::GoesOn
    }
    pub(super) async fn shutdown(&self) { self.0.closed().await }

    pub(super) fn submit<T: 'static>(&self, work: impl Future<Output = T> + 'static) -> JoinHandle<T> {
        self.0.tasks().spawn_local(work)
    }

    pub(super) async fn marks(&self) -> Result<Vec<ConversationId>, StorageError> {
        Ok(self.0.store().interrupted_turns().await?.into_iter().map(|mark| mark.conversation).collect())
    }

    pub(super) async fn evidence(&self, member: &Member) -> Result<Evidence, StorageError> {
        let round = member.round;
        self.0.device_core().execution_evidence(
            &member.conversation_id, member.started_at, member.first_input.clone(),
            move |guard| ReplyAddress::read(guard).map(|address| address.round == round)
                .map_err(|reason| StorageError::Corrupt { table: "nodes", column: "state", reason }),
            async || self.control().round_jobs(member.id(), member.started_at).await,
        ).await
    }

    pub(super) async fn origin(&self, id: &ConversationId, job: String) -> Result<BlockId, String> {
        let root = root_of(id);
        let origin = self.0.store().databases().read(id, move |db| tree::job_call(db, &root, &job))
            .await.map_err(text)?.flatten().ok_or_else(|| "the original call cannot be identified".to_owned())?;
        let tree = self.0.agent().tree(&root_of(id)).ok_or_else(|| "the calling session closed".to_owned())?;
        if tree.root().session().position(&origin).await.map_err(text)?.is_none() {
            return Err("the original call is no longer on this branch".to_owned());
        }
        Ok(origin)
    }

    pub(super) async fn delivery(
        &self, id: &ConversationId, message: BlockId, report: Option<AgentMessage>,
    ) -> Result<Delivery, String> {
        let root = root_of(id);
        Ok(self.0.store().databases().read(id, move |db| tree::delivery(db, &root, &message, report.as_ref()))
            .await.map_err(text)?.unwrap_or(Delivery::Absent))
    }

    pub(super) async fn confirm_report(&self, input: ReportInput) -> Result<&'static str, String> {
        self.control().confirm_report(input, self.0.store().databases()).await
    }

    pub(super) fn assigned(&self, id: &ConversationId) -> bool { self.activity().assigned(id) }

    pub(super) fn await_report(&self, report: &Handoff) -> bool { self.activity().await_report(report) }

    pub(super) fn release_report(&self, to: &ConversationId, message: &BlockId) -> bool {
        self.activity().release_report(to, message)
    }

    pub(super) fn superseded(&self, member: &Member) { self.activity().ended(member); }

    pub(super) async fn ended(&self, member: &Member) {
        if !self.activity().ended(member) { return }
        self.profile_available(&member.conversation_id, true);
        if let Some(tree) = self.0.agent().tree(&root_of(&member.conversation_id)).filter(|tree| !tree.is_running()) {
            tree.end_commands_with_work();
        }
    }

    pub(super) fn profile_available(&self, id: &ConversationId, available: bool) -> bool {
        let mut missing = self.runtime().unavailable.borrow_mut();
        if available { missing.remove(id) } else { missing.insert(id.clone()) }
    }

    pub(super) fn changed(&self, member: &Member) {
        if let Some(changed) = self.runtime().changed { changed(&self.0, member) }
        for id in [Some(&member.conversation_id), member.root_conversation_id.as_ref(), member.caller_id()].into_iter().flatten() {
            self.0.mark(Part::Conversation(id.clone()));
            self.0.mark(Part::Metadata(id.clone()));
        }
    }

    pub(super) fn waiting(&self, parent: &ConversationId) -> bool { self.activity().waiting(parent) }

    pub(super) fn rested(&self, id: &ConversationId) { self.0.follow_turn_end(id) }
}

impl Target {
    fn tree(&self) -> Option<Rc<Tree<CoreDevices>>> {
        self.host().0.agent().tree(self.turn().key())
    }

    pub(super) fn resuming(&self) -> bool { self.host().0.resuming(&self.id()) }
    pub(super) fn running(&self) -> bool { self.tree().is_some_and(|tree| tree.is_running()) }
    pub(super) fn turn_goes_on(&self) -> bool {
        self.tree().is_some_and(|tree| tree.root().session().status().turn_goes_on)
    }

    pub(super) async fn flush(&self) -> Result<(), String> {
        if let Some(tree) = self.tree() {
            tree.root().session().flush().await.map_err(text)?;
        }
        Ok(())
    }

    pub(super) async fn abort_turn(&self, turn: jush_agent_session::ActiveTurn) -> Result<jush_agent_session::Stopped, String> {
        let tree = self.tree().ok_or("the member closed")?;
        let session = tree.root().session();
        if session.active_turn().as_ref() == Some(&turn) {
            self.host().control().stop_replies(self.id()).await.map_err(text)?;
            session.retain_replies(&InputPolicy::Revoked)?;
            if session.active_turn().as_ref() == Some(&turn) {
                return Ok(session.abort_with_save().await);
            }
        }
        Ok(jush_agent_session::Stopped::nothing(session.status().turn_goes_on))
    }

    pub(super) async fn abort(&self) {
        self.host().0.agent().abort_root_completely(self.turn().key()).await;
    }

    pub(super) async fn finish_stop(&self) -> Result<(), String> {
        self.host().0.agent().finish_stop(self.turn().key()).await.map_err(text)
    }

    pub(super) async fn adopt_commands(&self) -> Result<(), String> {
        self.host().0.agent().adopt_tree_commands(self.turn().key()).await
    }

    pub(super) fn retain_replies(&self, member: &Member) {
        if let Some(tree) = self.tree() && let Err(error) = tree.root().session().retain_replies(&policy(member.replies())) {
            tracing::warn!(event = "subagents.replies_held", id = %self.id(), %error);
        }
    }

    pub(super) fn started(&self, member: &Member, scope: &Membership) {
        self.retain_replies(member);
        self.host().profile_available(&member.conversation_id, true);
        self.host().activity().started(member, scope);
    }

    pub(super) async fn carry(&self, from: &ConversationId, text: &str) -> Result<String, String> {
        attachments::carry(self.host().0.device_core(), from, &self.id(), text).await
    }

    pub(super) async fn open(&self) -> Result<(), String> {
        self.host().0.open_for_plugin(&self.id()).await.map(drop).map_err(text)
    }

    pub(super) async fn append(&self, notice: AgentMessage) -> Result<DeliveryReceipt, String> {
        let core = &self.host().0;
        core.deliver_notice(&self.id(), Notice::Append(self.turn()), notice).await.map_err(text)
    }

    pub(super) async fn submit_prompt(&self, round: u64, message: QueuedMessage) -> Result<(), String> {
        let _sending = self.host().0.use_trees().ok_or("the backend is shutting down")?;
        self.open().await?;
        let tree = self.tree().ok_or_else(|| "the agent closed".to_owned())?;
        let _held = self.host().0.hold_for_delivery(&self.id()).await.map_err(text)?;
        let session = tree.root().session();
        if !self.host().control().member(self.id()).await.map_err(text)?
            .is_some_and(|now| now.is_running() && now.round == round)
        {
            return Err("the assignment ended before it started".to_owned());
        }
        if !session.knows_turn(&message.id) {
            drop(session.send_opening(message).map_err(text)?);
        }
        Ok(())
    }

    pub(super) async fn receive(self, report: PendingReport) -> Result<Option<ReportAction<Pending>>, String> {
        let host = self.host();
        host.control().receive_report(report, host.0.store().databases(), self.recipient()).await
    }

    pub(super) async fn for_reply(&self) -> Result<ReplyRecipient<'_>, String> {
        let recipient = self.recipient().await?;
        recipient.release_failure().await;
        Ok(ReplyRecipient(recipient))
    }

    async fn recipient(&self) -> Result<Recipient<'_>, String> {
        self.open().await?;
        let tree = self.tree().ok_or_else(|| "the recipient closed".to_owned())?;
        let path = tree.root().hold_path().ok_or_else(|| "the recipient is changing versions".to_owned())?;
        Ok(Recipient { target: self, tree, path })
    }
}

/// The selected path cannot change between checking the call and
/// accepting the report. Only the saved-input wait can leave this scope.
struct Recipient<'a> {
    target: &'a Target,
    tree: Rc<Tree<CoreDevices>>,
    path: GateLease,
}

impl ReportInbox for Recipient<'_> {
    type Pending = Pending;

    fn recipient(&self) -> &jush_shared_types::NodeId { self.target.turn().key() }

    fn pending(&self) -> Pending {
        Pending { session: self.tree.root().session().clone(), held_by: None }
    }

    async fn contains(&self, site: &BlockId) -> Result<bool, String> {
        Ok(self.tree.root().session().position(site).await.map_err(text)?.is_some())
    }

    async fn carry(&self, from: &ConversationId, content: &str) -> Result<String, String> {
        self.target.carry(from, content).await
    }

    async fn before_admission(&self) { self.release_failure().await }

    async fn admit(self, notice: AgentMessage) -> Result<Pending, String> {
        self.accept(Notice::Report(self.target.turn(), &self.path), notice).await
    }
}

impl Recipient<'_> {
    async fn release_failure(&self) {
        self.target.host().0.settle_failure_hold(&self.target.id()).await;
    }

    async fn accept(&self, kind: Notice<'_>, notice: AgentMessage) -> Result<Pending, String> {
        let _sending = self.target.host().0.use_trees().ok_or("the backend is shutting down")?;
        let _held = self.target.host().0.hold_for_delivery(&self.target.id()).await.map_err(text)?;
        let mut pending = self.pending();
        let receipt = pending.session.accept_agent_message(kind, notice).await.map_err(text)?;
        if receipt == AgentMessageDelivery::HeldByFailure {
            pending.held_by = Some(self.target.id());
        }
        Ok(pending)
    }
}

// A caller rechecking a requested reply must not get the report inbox.
pub(super) struct ReplyRecipient<'a>(Recipient<'a>);

impl ReplyRecipient<'_> {
    pub(super) async fn accept(self, notice: AgentMessage, asked: Option<jush_shared_types::InputGuard>) -> Result<Pending, String> {
        self.0.accept(Notice::Requested(self.0.target.turn(), asked), notice).await
    }
}

pub(super) struct Pending {
    session: AgentSession,
    held_by: Option<ConversationId>,
}

impl Pending {
    pub(super) async fn saved(self, host: &Host) -> Result<bool, String> {
        tokio::select! {
            _ = host.shutdown() => return Ok(false),
            _ = self.session.inputs_taken() => {}
        }
        self.session.flush().await.map_err(text)?;
        // Taking the reply can turn an in-memory wait into a durable one
        // without changing the session's phase. Check after releasing the
        // recipient's turn, which taking the reply can itself require.
        if let Some(id) = self.held_by {
            host.0.look_at_failure(&id).await;
        }
        Ok(true)
    }
}

pub(crate) fn policy(scope: ReplyScope) -> InputPolicy {
    match scope {
        ReplyScope::Conversation => InputPolicy::Local,
        ReplyScope::Assignment(address) => InputPolicy::Check(Box::new(address)),
        ReplyScope::Closed => InputPolicy::Revoked,
    }
}
