//! The shard lends delegation the facts and effects it can request.
//! Only a `Target` can change its session. The session, the server and the
//! conversation stores stay on this side of the boundary.

use std::rc::Rc;

use jush_agent_server::Tree;
use jush_agent_session::{AgentMessageDelivery, AgentSession, Notice};
use jush_backend_database::StorageError;
use jush_backend_database::delegation::{Assignments, Roster};
use jush_backend_database::subagent_conversations::{SubagentConversationRecord as Member, SubagentOutcome};
use jush_backend_database::tree::{self, Delivery};
use jush_backend_database::wakes::{Handoff, PendingReport, ReportAction, ReportInbox, ReportInput};
use jush_backend_device_access::root_of;
use jush_backend_device_access::job_evidence::Evidence;
use jush_shared_gates::{GateLease, KeyedPermit, Reservation, SerialPermit};
use jush_backend_database::delegation::roles::{Plan, Refusal};
use jush_backend_database::subagent_conversations::SubagentSetupUpdate;
use jush_backend_device_access::transfer::TransfersClosed;
use jush_backend_page_sync::Part;
use jush_shared_types::{AgentMessage, BlockId, QueuedMessage};
use jush_web_api_protocol::ids::{ConversationId, UserId};
use tokio::task::JoinHandle;

use super::ShardDevices;
use super::delegation::{Delegation, State, Target, text};
use super::organize::Delivery as WakeDelivery;
use crate::shard::Shard;

#[derive(Clone)]
pub(super) struct Host(Rc<Shard>);

impl Shard {
    pub(crate) fn delegation(&self) -> Delegation {
        Delegation::new(Host(self.this()))
    }
}

impl Host {
    pub(super) async fn goes_on(&self, id: &ConversationId) -> bool {
        self.0.look_at_failure(id).await == super::failure_waits::FailureLook::GoesOn
    }

    pub(super) fn state(&self) -> &State { &self.0.delegation }
    pub(super) fn control(&self) -> Assignments<'_> { self.0.services().control.assignments() }
    pub(super) fn user(&self) -> &UserId { self.0.user() }
    pub(super) fn stopping(&self) -> bool { self.0.is_closing() }
    pub(super) async fn shutdown(&self) { self.0.closed().await }

    pub(super) fn submit<T: 'static>(&self, work: impl Future<Output = T> + 'static) -> JoinHandle<T> {
        self.0.tasks().spawn_local(work)
    }

    pub(super) async fn hydrate(&self) -> Result<Vec<Member>, StorageError> {
        self.0.hydrate_subagent_runtime().await
    }

    pub(super) fn active_rounds(&self) -> Vec<(jush_backend_database::delegation::RoundId, String)> {
        self.0.subagents().active_rounds()
    }

    pub(super) fn reconciled(&self, roster: Roster) {
        self.0.subagents().replace_roster(roster);
    }

    pub(super) async fn evidence(&self, member: &Member) -> Result<Evidence, StorageError> {
        self.0.device_shard().round_evidence(member.id(), member.started_at.expect("a running assignment has started"), member.first_input.clone()).await
    }

    pub(super) async fn origin(&self, id: &ConversationId, job: String) -> Result<BlockId, String> {
        let root = root_of(id);
        let origin = self.0.services().conversations.read(id, move |db| tree::job_call(db, &root, &job))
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
        Ok(self.0.services().conversations.read(id, move |db| tree::delivery(db, &root, &message, report.as_ref()))
            .await.map_err(text)?.unwrap_or(Delivery::Absent))
    }

    pub(super) async fn confirm_report(&self, input: ReportInput) -> Result<&'static str, String> {
        self.control().confirm_report(input, &self.0.services().conversations).await
    }

    pub(super) fn pooled(&self, member: &Member) -> bool {
        self.0.subagents().is_active_pool_subagent(member)
    }

    pub(super) fn assigned(&self, id: &ConversationId) -> bool {
        self.0.subagents().has_assignment(id)
    }

    pub(super) fn await_report(&self, report: &Handoff) -> bool {
        self.0.subagents().await_report(report)
    }

    pub(super) fn release_report(&self, to: &ConversationId, message: &BlockId) -> bool {
        self.0.subagents().release_report(to, message)
    }

    pub(super) fn superseded(&self, member: &Member) { self.0.subagents().remove_waits(member) }

    pub(super) async fn ended(&self, member: &Member) {
        if !self.0.subagents().mark_ended(member) { return }
        let id = &member.conversation_id;
        if let Some(tree) = self.0.agent().tree(&root_of(id)).filter(|tree| !tree.is_running()) {
            tree.end_commands_with_work();
        }
        if member.outcome == Some(SubagentOutcome::Aborted) {
            self.0.schedules_held(id).await;
        }
    }

    pub(super) fn changed(&self, member: &Member) { self.0.notify_subagent_parents(member) }

    pub(super) fn waiting(&self, parent: &ConversationId) -> bool {
        self.0.subagents().has_live_children_sync(parent)
    }

    pub(super) fn rested(&self, id: &ConversationId) { self.0.follow_turn_end(id) }
}

impl Target {
    fn tree(&self) -> Option<Rc<Tree<ShardDevices>>> {
        self.host().0.agent().tree(self.turn().key())
    }

    pub(super) fn resuming(&self) -> bool { self.host().0.restart_resumes().contains(&self.id()) }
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
            session.retain_replies(&jush_agent_store::ReplyScope::Closed);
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
        if let Some(tree) = self.tree() {
            tree.root().session().retain_replies(&member.replies());
        }
    }

    pub(super) fn started(&self, member: &Member) {
        self.retain_replies(member);
        let shard = &self.host().0;
        shard.subagents().remember_subagent(member);
        if member.round > 1 { shard.schedules_changed(&self.id()) }
    }

    pub(super) fn profile_resolved(&self) {
        self.host().0.subagents().set_profile_unavailable(&self.id(), false);
    }

    pub(super) async fn carry(&self, from: &ConversationId, text: &str) -> Result<String, String> {
        self.host().0.carry_attachments(from, &self.id(), text).await
    }

    pub(super) async fn open(&self) -> Result<(), String> {
        self.host().0.open_for_input(&self.id()).await
    }

    pub(super) async fn append(&self, notice: AgentMessage) -> Result<WakeDelivery, String> {
        let shard = &self.host().0;
        shard.wake_agent(&self.id(), Notice::Append(self.turn()), &|_| notice.clone()).await
    }

    pub(super) async fn submit_prompt(&self, round: u64, message: QueuedMessage) -> Result<(), String> {
        let _sending = self.host().0.use_trees().ok_or("the backend is shutting down")?;
        self.open().await?;
        let tree = self.tree().ok_or_else(|| "the agent closed".to_owned())?;
        let session = tree.root().session();
        if !self.host().control().member(self.id()).await.map_err(text)?
            .is_some_and(|now| now.is_running() && now.round == round)
        {
            return Err("the assignment ended before it started".to_owned());
        }
        if !session.knows_turn(&message.id) {
            drop(session.send_message(message).map_err(text)?);
        }
        Ok(())
    }

    pub(super) async fn receive(self, report: PendingReport) -> Result<Option<ReportAction<Pending>>, String> {
        let host = self.host();
        host.control().receive_report(report, &host.0.services().conversations, self.recipient()).await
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
    tree: Rc<Tree<ShardDevices>>,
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
    pub(super) async fn accept(self, notice: AgentMessage, asked: Option<jush_agent_store::ReplyAddress>) -> Result<Pending, String> {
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

/// All reservations are taken synchronously. A failed check simply drops
/// them; unlike archive it must not close streams or cancel transfers.
pub(super) struct RoleHold {
    _idle: Option<Reservation>,
    _look: KeyedPermit<ConversationId>,
    _settings: SerialPermit,
    _transfers: TransfersClosed,
    files: Option<Reservation>,
}

impl Host {
    pub(super) async fn default_setup(&self, member: &Member) -> Result<SubagentSetupUpdate, String> {
        self.0.default_setup(member).await
    }

    pub(super) async fn role_setup(&self, plan: &Plan) -> Result<Option<SubagentSetupUpdate>, String> {
        self.0.role_setup(plan).await
    }

    pub(super) fn lifecycle(&self) -> Result<SerialPermit, Refusal> {
        self.0.lifecycle().try_acquire().ok_or(Refusal::Busy)
    }

    pub(super) fn pool_gate(&self, project: &jush_web_api_protocol::ids::ProjectId)
        -> Result<KeyedPermit<jush_web_api_protocol::ids::ProjectId>, Refusal>
    {
        self.0.subagents().pool_switches.try_acquire(project.clone()).ok_or(Refusal::Busy)
    }

    pub(super) fn invalidate_return(&self, id: &ConversationId) {
        self.0.agent().invalidate_role(&root_of(id));
        self.0.failure_waits().forget(id);
        if let Some(tree) = self.0.agent().tree(&root_of(id)) {
            tree.root().session().retain_replies(&jush_agent_store::ReplyScope::Closed);
        }
    }

    pub(super) fn returned(&self, id: &ConversationId) {
        self.0.subagents().forget_member(id);
        self.0.schedules_changed(id);
    }

    pub(super) async fn refresh_roles(
        &self, affected: Vec<ConversationId>, project: Option<jush_web_api_protocol::ids::ProjectId>,
    ) {
        let shard = &self.0;
        shard.mark(Part::Projects);
        shard.mark(Part::ConversationOrder);
        for id in affected {
            shard.mark(Part::Metadata(id.clone()));
            shard.mark(Part::Conversation(id.clone()));
            if let Err(error) = shard.agent().adopt_tree_commands(&root_of(&id)).await {
                tracing::warn!(event = "role.refresh_failed", %id, %error);
            }
        }
        if let Some(project) = project { shard.mark_project_pool_metadata_async(project); }
    }
}

impl Target {
    pub(super) fn reserve_role(&self) -> Result<RoleHold, Refusal> {
        let shard = &self.host().0;
        let id = self.id();
        if self.resuming() || self.host().assigned(&id) { return Err(Refusal::Busy) }
        let slot = shard.conversations().slot(&id);
        let idle = shard.reserve_idle_tree(&id).map_err(|_| Refusal::Busy)?;
        let hold = RoleHold {
            _idle: idle,
            _look: shard.failure_waits().looks.try_acquire(id).ok_or(Refusal::Busy)?,
            _settings: slot.settings.try_acquire().ok_or(Refusal::Busy)?,
            _transfers: slot.transfers.try_reserve().ok_or(Refusal::Busy)?,
            files: Some(slot.file_gate().try_reserve().ok_or(Refusal::Busy)?),
        };
        Ok(hold)
    }

    pub(super) async fn settled(&self) -> Result<Option<BlockId>, Refusal> {
        self.flush().await.map_err(|_| Refusal::Busy)?;
        if let Some(tree) = self.tree() {
            let status = tree.root().session().status();
            if tree.is_running() || status.commands || status.input { return Err(Refusal::Busy) }
        }
        let saved = self.host().0.services().conversations.read(&self.id(), tree::summary)
            .await.map_err(|_| Refusal::Busy)?.unwrap_or(tree::SummaryFacts::EMPTY);
        if saved.phase != jush_shared_types::SessionPhase::Idle || saved.has_pending_work {
            return Err(Refusal::Busy);
        }
        Ok(saved.last_turn.filter(|turn| turn.outcome == tree::Terminal::Error).map(|turn| turn.id))
    }

    pub(super) fn changed_role(&self, hold: &mut RoleHold) {
        let id = self.id();
        self.host().invalidate_return(&id);
        // Profile reads may themselves need the device. Keep tree and
        // assignment admission reserved while the new role is installed.
        hold.files.take();
        self.host().returned(&id);
    }
}
