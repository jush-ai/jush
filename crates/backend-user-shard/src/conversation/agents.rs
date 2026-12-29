//! Unified orchestration of independent subagent conversations.
//!
//! Every subagent is a first-class conversation (`conversations` row + own
//! SQLite database) linked to its origin via `subagent_conversations`. This
//! module implements [`jush_agent_tools::AgentCoordinator`] once on the user's
//! shard, handling:
//!
//! - `jush agent spawn`, `send`, `list`, `show`, `abort`, and `cwd`;
//! - UI stop-one / stop-all actions;
//! - target and profile resolution before `delegation` admits work;
//! - live child tracking so parent conversations remain non-idle and
//!   non-editable while their children work;
//! - `ConversationMetadata.subagents` and `ConversationMetadata.role`
//!   projection.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::{Rc, Weak};

use jush_agent_server::{Setup, SetupFor};
use jush_shared_types::{AgentMoved, MoveRef, MoveTo};
use jush_backend_database::delegation::roles;
use jush_agent_session::{Execution, TurnSource};
use jush_agent_tools::{
    AgentCall, AgentCoordinator, AgentListRow, AgentRootSetup, AgentRound, AgentSent, AgentShown,
    AgentStarted, AgentToolSnapshot,
};
use jush_backend_database::StorageError;
use jush_backend_database::delegation::{Caller, Membership, Operation, Roster, RoundId};
use jush_backend_database::conversation_index::{ConversationRecord, ExecutionTarget};
use jush_backend_database::projects::{ProjectRecord, SetProjectPoolOutcome};
use jush_backend_database::Selection;
use jush_backend_database::subagent_conversations::ListedSubagent;
use jush_backend_database::subagent_conversations::{
    NewSubagentConversation, SubagentConversationRecord,
    SubagentOutcome, SubagentSetupUpdate,
};
use jush_backend_database::tree;
use jush_backend_database::wakes::Handoff;
use jush_backend_device_access::{conversation_of, root_of};
use jush_backend_page_sync::Part;
use jush_conversation_lane_protocol::{JobModel, JobPhase};
use jush_device_interface::{Device as _, FileKind};
use jush_shared_gates::KeyedSerialGate;
use jush_shared_types::{
    Block, BlockId, BoardCellValue, ConversationBoard, ModelSelection, NodeId, Sender,
    SenderConversation, SessionPhase, Timestamp, ToolCallStatus,
    TurnId, WorkflowChoice, session_context_window,
};
use jush_web_api_protocol::conversations::{
    AgentAssignment, AgentHome, ConversationRole, SubagentConversationSummary,
};
use jush_web_api_protocol::ids::{ConversationId, DeviceId, ProjectId};
use jush_web_api_protocol::projects::{
    InitiatingWorkflowChoice, PoolAgentEntry, PoolHistory, PoolHistoryEntry, ProjectDto,
    ProjectPoolSummary, RunningWorkflowCount,
};
use futures_util::future::LocalBoxFuture;
use tokio_util::sync::CancellationToken;

use super::delegation::Destination;
use super::organize::delivered;
use super::runs_on::runs_on;
use crate::shard::Shard;

fn setup_update(profile: Option<&str>, child: &jush_agent_store::NodeSetup) -> SubagentSetupUpdate {
    SubagentSetupUpdate {
        profile: profile.map(str::to_owned),
        can_spawn: child.can_spawn_subagents,
        web_search: child.web_search,
        context_limit: child.context_limit.map(u64::from),
        instructions: child.instructions.clone(),
        model: Some(child.model.clone()),
    }
}

/// Maximum characters taken from the initial prompt when no `--description` is given.
const DESCRIPTION_CHARS: usize = 80;

/// Maximum blocks tailed for `jush agent show`.
const SHOW_TAIL_BLOCKS: usize = 24;

/// Maximum recent tool calls included in `jush agent show`.
const SHOW_RECENT_TOOLS: usize = 8;

/// Error returned when the main agent tries to change cwd with `jush agent cwd`.
const ROOT_CWD_REFUSAL: &str = "The main agent works in the conversation's directory; move the conversation with `jush device move` to work elsewhere.";

/// Resolved effective workflow governing a conversation now: either its
/// project's active worker pool workflow or its own stored workflow choice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EffectiveWorkflow {
    ProjectPool {
        project_id: ProjectId,
        workflow_id: String,
        is_worker: bool,
    },
    Conversation(WorkflowChoice),
}

impl EffectiveWorkflow {
    pub(crate) fn choice(&self) -> WorkflowChoice {
        match self {
            Self::ProjectPool { workflow_id, .. } => WorkflowChoice::Workflow {
                id: workflow_id.clone(),
                worktree: false,
            },
            Self::Conversation(choice) => choice.clone(),
        }
    }
}

/// Errors returned by project worker pool HTTP operations.
#[derive(Debug)]
pub enum PoolSwitchError {
    ProjectNotFound,
    InvalidWorkflow(String),
    DeviceUnavailable(String),
    Storage(StorageError),
}

impl From<StorageError> for PoolSwitchError {
    fn from(error: StorageError) -> Self {
        Self::Storage(error)
    }
}

/// Per-shard runtime state for subagent and project worker pool conversations.
///
/// Durable ownership, status, and numbering live in `subagent_conversations`.
/// This index also orders changes of the project pool. Delegation owns
/// the member and command gates; the database enforces quotas.
#[derive(Default)]
pub(crate) struct SubagentRuntime {
    /// Serializes project worker pool enable/switch/leave transitions per project.
    pub(super) pool_switches: KeyedSerialGate<ProjectId>,
    /// Live pool workers `conversation_id -> project_id` for O(1) synchronous
    /// `Part::Projects` / Board metadata invalidation on phase changes.
    live_pool_workers: RefCell<HashMap<ConversationId, ProjectId>>,
    /// `member -> (private root, private parent)`
    /// for synchronous status propagation when a subagent tree changes phase.
    parents: RefCell<HashMap<ConversationId, (Option<ConversationId>, Option<ConversationId>)>>,
    /// A page's use of a private descendant's device lasts at most as long
    /// as this assignment at this placement. Dropping its guard ends that use.
    live_by_root: RefCell<HashMap<ConversationId, HashMap<ConversationId, tokio_util::sync::DropGuard>>>,
    /// Only the current assignment waits. Old children may outlive it.
    current: RefCell<HashMap<ConversationId, (u64, String)>>,
    waiting: RefCell<HashMap<RoundId, HashSet<RoundId>>>,
    /// A closed child releases its caller only when the handoff is durable.
    reports: RefCell<HashMap<ConversationId, HashMap<BlockId, Handoff>>>,
    /// Projects whose pages are about to be told of a change of the pool, so
    /// the changes until then are told as one.
    pool_marks: RefCell<HashSet<ProjectId>>,
    /// Running subagents whose configured profile is currently deleted or
    /// unavailable so they continue on their last resolved setup.
    profile_unavailable: RefCell<HashSet<ConversationId>>,
}

impl SubagentRuntime {
    /// Whether `sub` belongs to a project's currently active worker pool.
    pub(crate) fn is_active_pool_subagent(&self, sub: &SubagentConversationRecord) -> bool {
        sub.enrolled
    }

    /// Returns the owning project id if `id` is tracked as a live pool worker.
    pub(crate) fn pool_project_of(&self, id: &ConversationId) -> Option<ProjectId> {
        self.live_pool_workers.borrow().get(id).cloned()
    }

    // Only a live setup or a committed transition sets ancestry. Metadata
    // may have read a different binding before it awaited device names.
    fn remember_ancestry(&self, sub: &SubagentConversationRecord) {
        self.parents.borrow_mut().insert(
            sub.conversation_id.clone(),
            (
                sub.private_root.clone(),
                sub.private_parent_id.clone().filter(|_| !sub.enrolled),
            ),
        );
    }

    /// Install a single committed view without awaiting between rows.
    pub(super) fn replace_roster(&self, roster: Roster) -> Vec<SubagentConversationRecord> {
        self.live_pool_workers.borrow_mut().clear();
        let mut previous = self.live_by_root.take();
        let rounds = self.current.take();
        self.waiting.borrow_mut().clear();
        // An unrelated device or project can trigger reconciliation. Keep
        // the loan only for the same assignment under the same private root.
        for member in &roster.live {
            let guard = member.private_root.as_ref()
                .filter(|_| !member.unproven && rounds.get(&member.conversation_id)
                    .is_some_and(|(round, lifetime)| *round == member.round && lifetime == &member.role.lifetime))
                .and_then(|root| previous.get_mut(root))
                .and_then(|live| live.remove(&member.conversation_id));
            self.install_member(member, guard);
        }
        roster.live
    }

    /// Records parent/child relationships and live status for an authoritative
    /// state transition (`hydrate`, `spawn`, `reopen`, `end`, `abort`).
    ///
    /// Active pool workers are tracked in `live_pool_workers` rather than
    /// `live_by_root` so they never block top-level conversations from resting,
    /// editing, or archiving. A member can wait on either kind of child.
    pub(crate) fn remember_subagent(&self, sub: &SubagentConversationRecord) {
        self.install_member(sub, None);
    }

    fn install_member(&self, sub: &SubagentConversationRecord, guard: Option<tokio_util::sync::DropGuard>) {
        self.remember_ancestry(sub);
        if sub.is_running() {
            if let Some((previous, _)) = self.current.borrow_mut().insert(sub.conversation_id.clone(), (sub.round, sub.role.lifetime.clone()))
                && previous != sub.round
            {
                self.waiting.borrow_mut().remove(&RoundId { conversation: sub.conversation_id.clone(), round: previous });
            }
            if let Some(caller) = sub.caller.as_ref().and_then(Caller::id) {
                self.waiting.borrow_mut().entry(caller).or_default().insert(sub.id());
            }
            self.install_placement(sub, guard);
        } else {
            self.mark_ended(sub);
        }
    }

    fn is_current(&self, sub: &SubagentConversationRecord) -> bool {
        self.current.borrow().get(&sub.conversation_id).is_some_and(|(round, lifetime)|
            *round == sub.round && lifetime == &sub.role.lifetime)
    }

    fn page_placement(&self, sub: &SubagentConversationRecord) -> Option<CancellationToken> {
        if !sub.is_running() || sub.unproven || !self.is_current(sub) || self.is_active_pool_subagent(sub) {
            return None;
        }
        let live = self.live_by_root.borrow();
        let guard = live.get(sub.private_root.as_ref()?)?.get(&sub.conversation_id)?;
        Some(guard.token().clone())
    }

    pub(crate) fn moved(&self, id: &ConversationId) {
        if let Some((Some(root), _)) = self.parents_of(id)
            && let Some(guard) = self.live_by_root.borrow_mut().get_mut(&root).and_then(|live| live.get_mut(id))
        {
            *guard = CancellationToken::new().drop_guard();
        }
    }

    fn install_placement(&self, sub: &SubagentConversationRecord, guard: Option<tokio_util::sync::DropGuard>) {
        let id = &sub.conversation_id;
        if let Some(project) = sub.project_id.as_ref().filter(|_| sub.enrolled) {
            self.live_pool_workers.borrow_mut().insert(id.clone(), project.clone());
        } else {
            self.live_pool_workers.borrow_mut().remove(id);
            if let Some(root) = &sub.private_root {
                self.live_by_root.borrow_mut().entry(root.clone()).or_default()
                    .insert(id.clone(), guard.unwrap_or_else(|| CancellationToken::new().drop_guard()));
            }
        }
    }

    // Closing a pool can move a running private child back under a different
    // root without changing its assignment. Neither start work from this
    // snapshot nor touch the waits of an assignment that survived the switch.
    fn rebind(&self, sub: &SubagentConversationRecord) {
        if !self.is_current(sub) { return }
        self.remember_ancestry(sub);
        if self.page_placement(sub).is_some() { return }
        self.live_by_root.borrow_mut().retain(|_, children| {
            children.remove(&sub.conversation_id);
            !children.is_empty()
        });
        self.install_placement(sub, None);
    }

    fn remove_from_live_root(&self, root: &ConversationId, id: &ConversationId) {
        let mut map = self.live_by_root.borrow_mut();
        if let Some(set) = map.get_mut(root) {
            set.remove(id);
            if set.is_empty() { map.remove(root); }
        }
    }

    pub(super) fn remove_waits(&self, sub: &SubagentConversationRecord) {
        if let Some(caller) = sub.caller.as_ref().and_then(Caller::id) {
            let mut map = self.waiting.borrow_mut();
            if let Some(set) = map.get_mut(&caller) {
                set.remove(&sub.id());
                if set.is_empty() {
                    map.remove(&caller);
                }
            }
        }
        self.waiting.borrow_mut().remove(&sub.id());
    }

    /// Records whether `id`'s profile is currently unavailable.
    pub(crate) fn set_profile_unavailable(&self, id: &ConversationId, unavailable: bool) {
        let mut set = self.profile_unavailable.borrow_mut();
        if unavailable {
            set.insert(id.clone());
        } else {
            set.remove(id);
        }
    }

    /// Whether `id`'s profile could not be resolved on the latest profile/workflow refresh.
    pub(crate) fn is_profile_unavailable(&self, id: &ConversationId) -> bool {
        self.profile_unavailable.borrow().contains(id)
    }

    pub(super) fn has_assignment(&self, id: &ConversationId) -> bool {
        self.current.borrow().contains_key(id)
    }

    /// The caller can also end services and hold schedules unless a newer
    /// assignment has already taken them over.
    pub(super) fn mark_ended(&self, sub: &SubagentConversationRecord) -> bool {
        self.remove_waits(sub);
        if self.current.borrow().get(&sub.conversation_id).is_some_and(|(round, lifetime)| *round != sub.round || lifetime != &sub.role.lifetime) {
            return false;
        }
        self.current.borrow_mut().remove(&sub.conversation_id);
        self.profile_unavailable
            .borrow_mut()
            .remove(&sub.conversation_id);
        self.live_pool_workers
            .borrow_mut()
            .remove(&sub.conversation_id);
        if let Some(root) = &sub.private_root {
            self.remove_from_live_root(root, &sub.conversation_id);
        }
        true
    }

    pub(super) fn await_report(&self, report: &Handoff) -> bool {
        self.reports.borrow_mut().entry(report.to.clone()).or_default()
            .insert(report.message.clone(), report.clone()).is_none()
    }

    pub(super) fn release_report(&self, to: &ConversationId, message: &BlockId) -> bool {
        let mut reports = self.reports.borrow_mut();
        let Some(pending) = reports.get_mut(to) else { return false };
        let removed = pending.remove(message).is_some();
        if pending.is_empty() { reports.remove(to); }
        removed
    }

    /// Only the actual enrollment exempts a top-level caller from waiting.
    /// A switch can enroll a child between closing it and handing off its report.
    fn reconcile_reports(&self, committed: Vec<Handoff>) -> HashSet<ConversationId> {
        let mut released = HashSet::new();
        let mut reports = self.reports.borrow_mut();
        for report in committed {
            if let Some(pending) = reports.get_mut(&report.to).and_then(|p| p.get_mut(&report.message)) {
                if report.enrolled && !pending.enrolled && pending.round.is_none() {
                    released.insert(report.to.clone());
                }
                pending.enrolled = report.enrolled;
            }
        }
        released
    }

    pub(super) fn active_rounds(&self) -> Vec<(RoundId, String)> {
        self.current.borrow().iter().map(|(id, (round, lifetime))|
            (RoundId { conversation: id.clone(), round: *round }, lifetime.clone())).collect()
    }

    /// Removes a deleted conversation and the placements it owned.
    pub(crate) fn forget(&self, id: &ConversationId) {
        self.forget_member(id);
        self.live_by_root.borrow_mut().remove(id);
    }

    /// An independent conversation returning from a pool keeps its private children.
    pub(super) fn forget_member(&self, id: &ConversationId) {
        self.live_pool_workers.borrow_mut().remove(id);
        if let Some((Some(root), _)) = self.parents.borrow_mut().remove(id) {
            self.remove_from_live_root(&root, id);
        }
        self.reports.borrow_mut().retain(|to, pending| {
            pending.retain(|_, report| report.child != *id);
            to != id && !pending.is_empty()
        });
        self.current.borrow_mut().remove(id);
        self.waiting.borrow_mut().retain(|round, children| {
            children.retain(|child| &child.conversation != id);
            &round.conversation != id && !children.is_empty()
        });
        self.profile_unavailable.borrow_mut().remove(id);
    }

    /// Returns the root and caller or private parent if `id` is a
    /// known subagent conversation.
    pub(crate) fn parents_of(
        &self,
        id: &ConversationId,
    ) -> Option<(Option<ConversationId>, Option<ConversationId>)> {
        self.parents.borrow().get(id).cloned()
    }

    /// Synchronous check whether `conversation` currently has any live children.
    ///
    /// - For a subagent or pool worker (`parents` or `live_pool_workers` entry),
    ///   any live child it spawned counts so waiting parent workers do not
    ///   complete prematurely.
    /// - For a top-level conversation, active pool workers are excluded so the
    ///   top-level conversation never blocks on the shared project pool.
    pub(crate) fn has_live_children_sync(&self, conversation: &ConversationId) -> bool {
        let current = self.current.borrow().get(conversation).map(|(round, _)| *round);
        if let Some(pending) = self.reports.borrow().get(conversation) {
            if pending.values().any(|report| report.round == current && (current.is_some() || !report.enrolled)) {
                return true;
            }
        }
        if let Some(round) = current {
            return self.waiting.borrow().contains_key(&RoundId { conversation: conversation.clone(), round });
        }
        self.live_by_root.borrow().get(conversation).is_some_and(|set| !set.is_empty())
    }

    /// Synchronous descendant check (`node` is below `parent`).
    pub(crate) fn is_below(&self, parent: &ConversationId, node: &ConversationId) -> bool {
        if parent == node {
            return false;
        }
        let parents = self.parents.borrow();
        let mut current = node;
        let mut visited = HashSet::new();
        while let Some((root, caller)) = parents.get(current) {
            if root.as_ref() == Some(parent) || caller.as_ref() == Some(parent) {
                return true;
            }
            // Pool peers can borrow each other in successive rounds.
            let Some(caller) = caller else { break };
            if !visited.insert(current) { break }
            current = caller;
        }
        false
    }
}

/// Product implementation of [`AgentCoordinator`] backed by [`Shard`].
pub(crate) struct ShardAgentCoordinator {
    pub(crate) shard: Weak<Shard>,
}

impl ShardAgentCoordinator {
    fn shard(&self) -> Result<Rc<Shard>, String> {
        self.shard
            .upgrade()
            .ok_or_else(|| "the backend is shutting down".to_owned())
    }
}

impl AgentCoordinator for ShardAgentCoordinator {
    fn issued(&self, turn: &jush_agent_session::AssignmentPermit) -> bool {
        self.shard.upgrade().is_some_and(|s| s.delegation.issued(turn))
    }

    fn abort_turn<'a>(
        &'a self, root: &'a NodeId, turn: jush_agent_session::ActiveTurn,
    ) -> LocalBoxFuture<'a, Result<jush_agent_session::Stopped, String>> {
        Box::pin(async move { self.shard()?.delegation().abort_turn(conversation_of(root), turn).await })
    }

    fn reply_scope<'a>(
        &'a self, root: &'a NodeId,
    ) -> LocalBoxFuture<'a, Result<jush_agent_store::ReplyScope, String>> {
        Box::pin(async move {
            let shard = self.shard()?;
            shard.services().control.assignments().reply_scope(shard.user().clone(), conversation_of(root))
                .await.map_err(|error| error.to_string())
        })
    }

    fn resume_local<'a>(&'a self, root: &'a NodeId) -> LocalBoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let shard = self.shard()?;
            let id = conversation_of(root);
            if shard.services().control.assignments().resume_local(id.clone()).await.map_err(|e| e.to_string())? {
                shard.schedules_changed(&id);
            }
            Ok(())
        })
    }

    fn begin_turn<'a>(
        &'a self, root: &'a NodeId, turn: TurnId, source: TurnSource,
    ) -> LocalBoxFuture<'a, Result<jush_agent_store::ReplyAddress, String>> {
        Box::pin(async move { self.shard()?.delegation().admit_turn(conversation_of(root), turn, source).await })
    }

    fn root_setup<'a>(
        &'a self,
        root: &'a NodeId,
    ) -> LocalBoxFuture<'a, Result<Option<AgentRootSetup>, String>> {
        Box::pin(async move {
            let shard = self.shard()?;
            shard.subagent_root_setup(&conversation_of(root)).await
        })
    }

    fn move_role<'a>(
        &'a self, caller: &'a NodeId, call: AgentCall, subject: MoveRef, destination: MoveTo,
    ) -> LocalBoxFuture<'a, Result<AgentMoved, String>> {
        Box::pin(async move {
            let shard = self.shard()?;
            let caller = conversation_of(caller);
            let delegation = shard.delegation();
            delegation.run(async move { shard.delegation().move_role(caller, call, subject, destination).await }).await
        })
    }

    fn profile_owner<'a>(
        &'a self, caller: &'a NodeId, parent: MoveRef,
    ) -> LocalBoxFuture<'a, Result<NodeId, String>> {
        Box::pin(async move {
            let shard = self.shard()?;
            let actor = conversation_of(caller);
            if shard.moving_agent(&actor).await?.is_none() { return Err(roles::Refusal::Unavailable.to_string()) }
            let parent = shard.services().control.assignments().prospective_parent(shard.user().clone(), actor, parent)
                .await.map_err(|e| e.to_string())?;
            shard.binding_parent(&parent).await?;
            Ok(root_of(&parent.subagent.and_then(|m| m.private_root).unwrap_or(parent.id)))
        })
    }

    fn spawn<'a>(
        &'a self,
        caller: &'a NodeId,
        call: AgentCall,
        prompt: String,
        profile: Option<String>,
        description: Option<String>,
        cwd: Option<String>,
    ) -> LocalBoxFuture<'a, Result<AgentStarted, String>> {
        Box::pin(async move {
            let shard = self.shard()?;
            let caller = conversation_of(caller);
            let owner = shard.clone();
            shard.delegation().run(async move {
                owner.spawn_subagent(&caller, call, prompt, profile, description, cwd).await
            }).await
        })
    }

    fn send<'a>(
        &'a self,
        caller: &'a NodeId,
        call: AgentCall,
        target: String,
        message: String,
        profile: Option<String>,
    ) -> LocalBoxFuture<'a, Result<AgentSent, String>> {
        Box::pin(async move {
            let shard = self.shard()?;
            let caller = conversation_of(caller);
            let owner = shard.clone();
            shard.delegation().run(async move {
                owner.send_subagent(&caller, call, target, message, profile).await
            }).await
        })
    }

    fn list<'a>(
        &'a self,
        caller: &'a NodeId,
        all: bool,
    ) -> LocalBoxFuture<'a, Result<Vec<AgentListRow>, String>> {
        Box::pin(async move {
            let shard = self.shard()?;
            shard.list_subagents(&conversation_of(caller), all).await
        })
    }

    fn show<'a>(
        &'a self,
        caller: &'a NodeId,
        target: String,
    ) -> LocalBoxFuture<'a, Result<AgentShown, String>> {
        Box::pin(async move {
            let shard = self.shard()?;
            shard.show_subagent(&conversation_of(caller), target).await
        })
    }

    fn abort<'a>(
        &'a self,
        caller: &'a NodeId,
        call: AgentCall,
        target: String,
    ) -> LocalBoxFuture<'a, Result<u64, String>> {
        Box::pin(async move {
            let shard = self.shard()?;
            let caller = conversation_of(caller);
            let owner = shard.clone();
            shard.delegation().run(async move {
                owner.abort_subagent_by_caller(&caller, call, target).await
            }).await
        })
    }

    fn cwd<'a>(
        &'a self,
        caller: &'a NodeId,
        dir: Option<String>,
    ) -> LocalBoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let shard = self.shard()?;
            shard.subagent_cwd(&conversation_of(caller), dir).await
        })
    }

    fn abort_all_for_user<'a>(&'a self, root: &'a NodeId) -> LocalBoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            self.shard()?.abort_all_subagents_for_user(&conversation_of(root)).await.map_err(|e| e.to_string())
        })
    }

    fn abort_one_for_user<'a>(
        &'a self,
        root: &'a NodeId,
        subagent_id: &'a NodeId,
        round: Option<u64>,
    ) -> LocalBoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            self.shard()?
                .abort_one_subagent_for_user(&conversation_of(root), &conversation_of(subagent_id), round)
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn has_live_children<'a>(&'a self, root: &'a NodeId) -> LocalBoxFuture<'a, bool> {
        Box::pin(async move {
            let Ok(shard) = self.shard() else {
                return false;
            };
            shard.has_live_children(&conversation_of(root)).await
        })
    }

    fn has_subagents<'a>(&'a self, root: &'a NodeId) -> LocalBoxFuture<'a, bool> {
        Box::pin(async move {
            let Ok(shard) = self.shard() else {
                return false;
            };
            shard.has_any_subagents(&conversation_of(root)).await
        })
    }

    fn is_below(&self, parent: &NodeId, node: &NodeId) -> bool {
        let Some(shard) = self.shard.upgrade() else {
            return false;
        };
        shard
            .subagents()
            .is_below(&conversation_of(parent), &conversation_of(node))
    }

    fn running_children<'a>(&'a self, owner: &'a NodeId) -> LocalBoxFuture<'a, Vec<(u64, String)>> {
        Box::pin(async move {
            let Ok(shard) = self.shard() else {
                return Vec::new();
            };
            shard.running_children_for_compaction(&conversation_of(owner)).await
        })
    }

    fn is_pool_mode<'a>(&'a self, root: &'a NodeId) -> LocalBoxFuture<'a, bool> {
        Box::pin(async move {
            let Ok(shard) = self.shard() else {
                return false;
            };
            matches!(
                shard.effective_workflow(&conversation_of(root)).await,
                Ok(EffectiveWorkflow::ProjectPool { .. })
            )
        })
    }
}

impl Shard {
    /// Hydrates the shard's in-memory live subagent indices from SQLite on
    /// shard startup so restart/cold-start checks stay accurate before any
    /// page opens a conversation.
    pub(super) async fn hydrate_subagent_runtime(&self) -> Result<Vec<SubagentConversationRecord>, StorageError> {
        let roster = self.services().control.assignments().roster(self.user().clone()).await?;
        let live = self.subagents().replace_roster(roster);
        let mut roots = HashSet::new();
        let mut pool_projects = HashSet::new();
        for sub in &live {
            if self.subagents().is_active_pool_subagent(sub) {
                if let Some(pid) = &sub.project_id {
                    pool_projects.insert(pid.clone());
                }
            } else if let Some(root) = &sub.private_root {
                roots.insert(root.clone());
            }
        }
        for root in roots {
            self.mark(Part::Conversation(root.clone()));
            self.mark(Part::Metadata(root));
        }
        if !pool_projects.is_empty() {
            self.mark(Part::Projects);
            self.mark(Part::ConversationOrder);
        }
        Ok(live)
    }

    /// Resolves the effective workflow governing `id` now: its project's active
    /// `pool_workflow_id` when in pool mode, else its own stored workflow choice.
    pub(crate) async fn effective_workflow(
        &self,
        id: &ConversationId,
    ) -> Result<EffectiveWorkflow, String> {
        let control = &self.services().control;
        let record = control
            .conversation(id.clone())
            .await
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "the conversation is gone".to_owned())?;
        self.effective_workflow_for_record(&record).await
    }

    /// Resolves the effective workflow from an already-loaded `ConversationRecord`.
    pub(crate) async fn effective_workflow_for_record(
        &self,
        record: &ConversationRecord,
    ) -> Result<EffectiveWorkflow, String> {
        self.effective_workflow_of(record)
            .await
            .map_err(|error| error.to_string())
    }

    /// Resolves the effective workflow from an already-loaded `ConversationRecord`,
    /// preserving `StorageError`.
    pub(crate) async fn effective_workflow_of(
        &self,
        record: &ConversationRecord,
    ) -> Result<EffectiveWorkflow, StorageError> {
        if let Some(pool) = &record.pool {
            return Ok(EffectiveWorkflow::ProjectPool {
                project_id: pool.project_id.clone(),
                workflow_id: pool.workflow_id.clone(),
                is_worker: true,
            });
        }
        if let Some(member) = &record.subagent {
            // A private exception still spawns into the matching project pool.
            // Its own membership, not the spawn destination, controls dispatch.
            if let (Some(project), Some(workflow)) = (&member.project_id, &member.workflow_id)
                && self.services().control.project(project.clone()).await?.is_some_and(|p|
                    !p.deleted && p.pool_workflow_id.as_ref() == Some(workflow))
            {
                return Ok(EffectiveWorkflow::ProjectPool {
                    project_id: project.clone(), workflow_id: workflow.clone(), is_worker: false,
                });
            }
            let choice = match &member.workflow_id {
                Some(id) => WorkflowChoice::Workflow {
                    id: id.clone(),
                    worktree: matches!(&record.workflow, WorkflowChoice::Workflow { id: own, worktree: true } if own == id),
                },
                None => WorkflowChoice::Default,
            };
            return Ok(EffectiveWorkflow::Conversation(choice));
        }
        if let Selection::Project { project_id, .. } = &record.target
            && let Some(project) = self
                .services()
                .control
                .project(project_id.clone())
                .await?
            && !project.deleted
            && let Some(workflow_id) = project.pool_workflow_id
        {
            return Ok(EffectiveWorkflow::ProjectPool {
                project_id: project.id,
                workflow_id,
                is_worker: false,
            });
        }
        Ok(EffectiveWorkflow::Conversation(record.workflow.clone()))
    }

    /// The owning project of `record` (its active pool project, its subagent's
    /// project, or its project target).
    pub(crate) fn effective_project_of(record: &ConversationRecord) -> Option<ProjectId> {
        roles::home_project(record).cloned()
    }

    pub(super) async fn moving_agent(&self, id: &ConversationId) -> Result<Option<ConversationRecord>, String> {
        let record = self.services().control.conversation(id.clone()).await.map_err(|e| e.to_string())?
            .filter(|r| r.owner == *self.user() && !r.archived() && r.subagent.is_none());
        if record.is_some() && self.agent().spawning_allowed(&root_of(id)).await == Some(true) { Ok(record) }
        else { Ok(None) }
    }

    pub(super) async fn role_setup(&self, plan: &roles::Plan) -> Result<Option<SubagentSetupUpdate>, String> {
        if self.agent().spawning_allowed(&root_of(&plan.actor.id)).await != Some(true) {
            return Err(roles::Refusal::Unavailable.to_string());
        }
        let (parent, profile) = match plan.destination() {
            MoveTo::Independent => return Ok(None),
            MoveTo::Parent { profile, .. } => (plan.parent.as_ref().expect("checked parent"), profile.as_deref()),
            MoveTo::Pool { profile, .. } => (&plan.actor, Some(profile.as_str())),
        };
        let base = self.binding_parent(parent).await?;
        if !plan.changed { return Ok(None) }
        let owner = parent.subagent.as_ref().and_then(|m| m.private_root.as_ref()).unwrap_or(&parent.id);
        let setup = self.agent().resolve_spawn_setup(&root_of(owner), base.model, base.context_limit,
            base.instructions, base.web_search, profile, SetupFor::Spawn).await
            .map_err(|error| format!("role_invalid: {error}"))?;
        Ok(Some(setup_update(profile, &setup.child)))
    }

    // A lasting relationship must not inherit either permission or settings
    // from a one-assignment override. Live dispatch uses the caller instead.
    async fn binding_parent(&self, parent: &ConversationRecord) -> Result<jush_agent_store::NodeSetup, String> {
        if let Some(member) = &parent.subagent {
            let setup = self.default_node(member).await.map_err(|error| format!("role_invalid: {error}"))?;
            if !setup.can_spawn_subagents { return Err(roles::Refusal::Unavailable.to_string()) }
            return Ok(setup);
        }
        Ok(jush_agent_store::NodeSetup {
            model: self.current_model_of(&parent.id, parent).await.map_err(|error| format!("role_invalid: {error}"))?,
            context_limit: None, instructions: None, web_search: true, can_spawn_subagents: true,
        })
    }

    async fn child_setup(
        &self, parent: &ConversationRecord, profile: Option<&str>, purpose: SetupFor,
    ) -> Result<Setup, String> {
        let member = parent.subagent.as_ref();
        let owner = member.and_then(|m| m.private_root.as_ref()).unwrap_or(&parent.id);
        self.agent().resolve_spawn_setup(
            &root_of(owner), self.current_model_of(&parent.id, parent).await?,
            member.and_then(|m| u32::try_from(m.context_limit?).ok()),
            member.and_then(|m| m.instructions.clone()), member.is_none_or(|m| m.web_search),
            profile, purpose,
        ).await
    }

    pub(super) async fn default_setup(&self, member: &SubagentConversationRecord) -> Result<SubagentSetupUpdate, String> {
        let child = self.default_node(member).await?;
        Ok(setup_update(member.default_profile.as_deref(), &child))
    }

    async fn default_node(&self, member: &SubagentConversationRecord) -> Result<jush_agent_store::NodeSetup, String> {
        let profile = member.default_profile.as_deref();
        let setup = if member.enrolled {
            // A chat or schedule has no borrower to inherit a model from.
            let model = member.own_model.clone().ok_or("this worker has no independent model")?;
            self.agent().resolve_spawn_setup(&root_of(&member.conversation_id), model, None, None, true,
                profile, SetupFor::Reopen).await?
        } else {
            let parent = member.private_parent_id.clone().ok_or("this member has no parent")?;
            let record = self.services().control.conversation(parent).await.map_err(|e| e.to_string())?
                .filter(|r| !r.archived() && r.owner == *self.user()).ok_or("this member's parent is unavailable")?;
            self.child_setup(&record, profile, SetupFor::Reopen).await?
        };
        Ok(setup.child)
    }

    /// Returns the subagent root setup if `id` is a subagent conversation, or
    /// `Ok(None)` if `id` is a top-level conversation.
    pub(crate) async fn subagent_root_setup(
        &self,
        id: &ConversationId,
    ) -> Result<Option<AgentRootSetup>, String> {
        let control = &self.services().control;
        let Some(sub) = control
            .subagent_conversation(id.clone())
            .await
            .map_err(|error| error.to_string())?
        else {
            return Ok(None);
        };
        self.subagents().remember_ancestry(&sub);
        let round = if sub.started_at.is_none() {
            AgentRound::Available
        } else if sub.is_running() {
            AgentRound::Running {
                commands: control.round_jobs(sub.id(), sub.started_at.expect("a running assignment has started")).await.map_err(|error| error.to_string())?.0,
                first_input: sub.first_input.clone(),
            }
        } else if sub.outcome == Some(SubagentOutcome::Aborted) {
            AgentRound::Stopped
        } else {
            AgentRound::Ended
        };
        let conv = control
            .conversation(id.clone())
            .await
            .map_err(|error| error.to_string())?;
        let model = conv.as_ref().and_then(|record| record.model.clone());
        let in_pool = conv.as_ref().is_some_and(|record| record.pool.is_some());
        let preamble = if sub.caller.is_none() {
            if in_pool {
                format!("You are worker #{} in this project's worker pool.", sub.number)
            } else {
                format!("You are agent {} of this conversation.", sub.number)
            }
        } else if in_pool {
            let dispatcher = match sub.caller_id() {
                Some(spawner) => match control.subagent_conversation(spawner.clone()).await.ok().flatten() {
                    Some(parent_sub) => format!("worker #{}", parent_sub.number),
                    None => format!("conversation {spawner}"),
                },
                None => "the project".to_owned(),
            };
            format!(
                "You are worker #{} in this project's worker pool, dispatched by {dispatcher}: its messages reach you as user messages, and what you write reaches it when you finish.",
                sub.number
            )
        } else {
            let spawner_number = match &sub.private_parent_id {
                Some(spawner) if Some(spawner) != sub.root_conversation_id.as_ref() => control
                    .subagent_conversation(spawner.clone())
                    .await
                    .ok()
                    .flatten()
                    .map_or(0, |record| record.number),
                _ => 0,
            };
            format!(
                "You are agent {} of this conversation, a subagent of agent {}: its messages reach you as user messages, and what you write reaches it.",
                sub.number, spawner_number
            )
        };
        Ok(Some(AgentRootSetup {
            preamble,
            instructions: sub.instructions,
            can_spawn: sub.can_spawn,
            web_search: sub.web_search,
            context_limit: sub.context_limit.and_then(|value| u32::try_from(value).ok()),
            model,
            round,
        }))
    }

    /// Whether `id` currently has any live blocking child subagents.
    ///
    /// Top-level conversations ignore active pool workers; a subagent or pool
    /// worker always waits on live children it spawned directly.
    pub(crate) async fn has_live_children(&self, id: &ConversationId) -> bool {
        if self.subagents().has_live_children_sync(id) {
            return true;
        }
        let control = &self.services().control;
        match control.subagent_conversation(id.clone()).await {
            Ok(Some(member)) => member.is_running() && control.waits_for_report(member.id()).await.unwrap_or(true),
            Ok(None) => control.live_children_of_root(id.clone()).await
                .map(|live| !live.is_empty())
                .unwrap_or(true) || control.root_awaits_report(id.clone()).await.unwrap_or(true),
            Err(_) => true,
        }
    }

    /// Whether `id` owns any subagents (live or ended), checking its active
    /// scope (project worker pool when in pool mode, else its root conversation).
    pub(crate) async fn has_any_subagents(&self, id: &ConversationId) -> bool {
        let control = &self.services().control;
        if let Ok(EffectiveWorkflow::ProjectPool {
            project_id,
            workflow_id,
            ..
        }) = self.effective_workflow(id).await
        {
            if control.pool_has_workers(project_id, workflow_id).await.unwrap_or(false) { return true }
        }
        let root_id = match control.subagent_conversation(id.clone()).await {
            Ok(Some(sub)) => sub.private_root.unwrap_or_else(|| id.clone()),
            _ => id.clone(),
        };
        control.root_has_subagents(root_id).await.unwrap_or(false)
    }

    /// Returns `(number, description)` of live children directly spawned by `owner`.
    pub(crate) async fn running_children_for_compaction(
        &self,
        owner: &ConversationId,
    ) -> Vec<(u64, String)> {
        let control = &self.services().control;
        let Ok(children) = control.live_children_of_spawner(owner.clone()).await else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for sub in children {
            if let Ok(Some(conv)) = control.conversation(sub.conversation_id).await {
                out.push((sub.number, conv.title.unwrap_or_default()));
            }
        }
        out.sort_by_key(|(number, _)| *number);
        out
    }

    /// Spawns a new subagent conversation on behalf of `caller`.
    async fn spawn_subagent(
        self: &Rc<Self>,
        caller: &ConversationId,
        call: AgentCall,
        prompt: String,
        profile: Option<String>,
        description: Option<String>,
        cwd: Option<String>,
    ) -> Result<AgentStarted, String> {
        let delegation = self.delegation();
        let command = delegation.assignment_command(caller, &call).await?;
        if let Some(previous) = &command.previous {
            return Ok(AgentStarted { number: previous.number, conversation_id: previous.target.to_string() });
        }
        let control = &self.services().control;
        let caller_record = control
            .conversation(caller.clone())
            .await
            .map_err(|error| error.to_string())?
            .filter(|record| record.owner == *self.user())
            .ok_or_else(|| "the calling conversation no longer exists".to_owned())?;
        if caller_record.archived() {
            return Err("cannot spawn a subagent from an archived conversation".to_owned());
        }

        let effective = self.effective_workflow_for_record(&caller_record).await?;
        let pool_scope = match &effective {
            EffectiveWorkflow::ProjectPool {
                project_id,
                workflow_id,
                ..
            } => Some((project_id.clone(), workflow_id.clone())),
            EffectiveWorkflow::Conversation(_) => None,
        };
        let caller_sub = control
            .subagent_conversation(caller.clone())
            .await
            .map_err(|error| error.to_string())?;
        let from = delegation.dispatching(caller, caller_sub.as_ref(), call).await?;
        let (
            root_id_opt,
            profile_owner,
            depth,
            project_id,
            workflow_id,
            parent_context_limit,
            parent_instructions,
            parent_web_search,
        ) = match &caller_sub {
            Some(sub) => {
                if !sub.can_spawn {
                    return Err("this subagent profile does not allow spawning subagents".to_owned());
                }
                let depth = if pool_scope.is_some() {
                    0
                } else {
                    control
                        .subagent_depth(caller.clone())
                        .await
                        .map_err(|error| error.to_string())?
                };
                let (pid, wf) = match &pool_scope {
                    Some((pid, wf)) => (Some(pid.clone()), Some(wf.clone())),
                    None => (sub.project_id.clone(), sub.workflow_id.clone()),
                };
                let profile_owner = if pool_scope.is_some() {
                    caller.clone()
                } else {
                    sub.root_conversation_id
                        .clone()
                        .unwrap_or_else(|| caller.clone())
                };
                (
                    sub.root_conversation_id.clone(),
                    profile_owner,
                    depth,
                    pid,
                    wf,
                    sub.context_limit.and_then(|v| u32::try_from(v).ok()),
                    sub.instructions.clone(),
                    sub.web_search,
                )
            }
            None => {
                let (pid, wf) = match &pool_scope {
                    Some((pid, wf)) => (Some(pid.clone()), Some(wf.clone())),
                    None => {
                        let project_id = match &caller_record.target {
                            Selection::Project { project_id, .. } => Some(project_id.clone()),
                            _ => None,
                        };
                        let workflow_id = match &caller_record.workflow {
                            WorkflowChoice::Workflow { id, .. } => Some(id.clone()),
                            _ => None,
                        };
                        (project_id, workflow_id)
                    }
                };
                (Some(caller.clone()), caller.clone(), 0, pid, wf, None, None, true)
            }
        };

        let caller_model = self.current_model_of(caller, &caller_record).await?;
        let setup = self
            .agent()
            .resolve_spawn_setup(
                &root_of(&profile_owner),
                caller_model,
                parent_context_limit,
                parent_instructions,
                parent_web_search,
                profile.as_deref(),
                SetupFor::Spawn,
            )
            .await?;

        // Flat project worker pool does not impose max_depth.
        if pool_scope.is_none() {
            let new_depth = depth + 1;
            if let Some(max_depth) = setup.limits.max_depth
                && new_depth > max_depth.get() as usize
            {
                return Err(format!(
                    "subagent depth limit ({max_depth}) reached; do this work yourself or let an ancestor spawn it"
                ));
            }
        }

        let max_live = setup.limits.max_live.map(|n| n.get() as usize);
        let target = self
            .resolve_child_target(&caller_record, cwd.as_deref())
            .await?;
        let title = description
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| first_line_preview(&prompt));

        let child_id = ConversationId::try_from(uuid::Uuid::new_v4().to_string())
            .expect("a UUID is not empty");
        let child_workflow = match &pool_scope {
            Some((_, wf)) => WorkflowChoice::Workflow {
                id: wf.clone(),
                worktree: false,
            },
            None => caller_record.workflow.clone(),
        };
        let new = NewSubagentConversation {
            id: child_id.clone(),
            owner: self.user().clone(),
            workspace: caller_record.workspace.clone(),
            title,
            target,
            model: Some(setup.child.model.clone()),
            workflow: child_workflow,
            root_conversation_id: root_id_opt.clone(),
            dispatch: command.dispatch(from, Membership::of_pool(&pool_scope), prompt),
            project_id,
            workflow_id,
            max_live,
            forked_from_number: None,
            profile: profile.clone(),
            can_spawn: setup.child.can_spawn_subagents,
            web_search: setup.child.web_search,
            context_limit: setup.child.context_limit.map(u64::from),
            instructions: setup.child.instructions.clone(),
        };
        let sub = delegation.spawn(new).await?;
        tracing::info!(
            event = "subagent.spawned",
            root = ?root_id_opt,
            spawner = %caller,
            subagent = %child_id,
            number = sub.number,
            pool = pool_scope.is_some(),
            profile = ?sub.profile,
            "spawned an independent subagent conversation"
        );
        Ok(AgentStarted {
            number: sub.number,
            conversation_id: child_id.to_string(),
        })
    }

    /// Sends a message to a subagent (live or ended) or `"parent"`.
    async fn send_subagent(
        self: &Rc<Self>,
        caller: &ConversationId,
        call: AgentCall,
        target: String,
        message: String,
        profile: Option<String>,
    ) -> Result<AgentSent, String> {
        let delegation = self.delegation();
        let command = delegation.assignment_command(caller, &call).await?;
        if let Some(previous) = &command.previous && previous.operation != Operation::Appending {
            return Ok(AgentSent {
                number: previous.number,
                reopened: previous.operation == Operation::Reopen,
                stdout: format!("Message already sent to agent #{}.\n", previous.number),
            });
        }
        let control = &self.services().control;
        let caller_record = control
            .conversation(caller.clone())
            .await
            .map_err(|error| error.to_string())?
            .filter(|record| record.owner == *self.user())
            .ok_or_else(|| "the calling conversation no longer exists".to_owned())?;
        let caller_sub = control
            .subagent_conversation(caller.clone())
            .await
            .map_err(|error| error.to_string())?;
        let from = delegation.dispatching(caller, caller_sub.as_ref(), call).await?;

        let effective = self.effective_workflow_for_record(&caller_record).await?;
        let pool_scope = match &effective {
            EffectiveWorkflow::ProjectPool {
                project_id,
                workflow_id,
                ..
            } => Some((project_id.clone(), workflow_id.clone())),
            EffectiveWorkflow::Conversation(_) => None,
        };

        let (number, description, round) = match &caller_sub {
            Some(sub) => (sub.number, caller_record.title.clone().unwrap_or_default(), sub.round),
            None => (0, "root session".to_owned(), 1),
        };
        let mut sender = Sender {
            id: root_of(caller),
            number,
            description,
            round,
            conversation: None,
        };

        // `jush agent send parent "<message>"` (or `0` from a subagent/worker)
        if target.trim().eq_ignore_ascii_case("parent") || (target.trim() == "0" && caller_sub.is_some()) {
            let Some(sub) = caller_sub else {
                return Err("only a subagent can send to parent".to_owned());
            };
            if profile.is_some() {
                return Err("--profile can only be used when reopening an ended child".to_owned());
            }
            let parent = sub.caller.as_ref()
                .ok_or_else(|| "this assignment has no parent conversation".to_owned())?;
            let append = delegation.parent(parent).await?;
            let parent_number = append.number();
            let receipt = append.send(&command, sender, &message, from).await?;
            let stdout = match receipt.waits_until {
                Some(until) => format!("{}\n", delivered("parent", until)),
                None => "Message sent to parent.\n".to_owned(),
            };
            return Ok(AgentSent {
                number: parent_number,
                reopened: false,
                stdout,
            });
        }

        let (target_sub, _target_conv) = self
            .resolve_agent_target(caller, &caller_sub, &pool_scope, &target)
            .await?;
        let number = target_sub.number;
        let child_id = target_sub.conversation_id.clone();
        if child_id == *caller {
            return Err("cannot send a message to yourself".to_owned());
        }

        let scope = target_sub.membership();
        let reopen = match delegation.destination(&command, &target_sub, caller, scope).await? {
            Destination::Reopen(reopen) => reopen,
            Destination::Append(append) => {
                if profile.is_some() {
                    return Err(format!(
                        "subagent #{number} is currently running; wait for it to finish before switching its profile"
                    ));
                }
                // Agent 0 is its own parent to it: another conversation, such as a
                // pool's peer or its parent's parent, says which it is.
                if caller_sub.is_none() && append.caller_id() != Some(caller) {
                    sender.conversation = Some(SenderConversation {
                        id: root_of(caller),
                        title: caller_record.title.clone(),
                        wakes: false,
                    });
                }
                let receipt = append.send(&command, sender, &message, from).await?;
                return Ok(AgentSent {
                    number,
                    reopened: false,
                    stdout: match receipt.waits_until {
                        Some(until) => format!("{}\n", delivered(&format!("subagent #{number}"), until)),
                        None => format!("Message sent to subagent #{number}.\n"),
                    },
                });
            }
        };
        let current_sub = reopen.previous();
        let root_id = if current_sub.enrolled {
            caller.clone()
        } else {
            caller_sub
                .as_ref()
                .and_then(|sub| sub.root_conversation_id.clone())
                .unwrap_or_else(|| caller.clone())
        };
        let requested_profile = profile.as_deref().or(current_sub.default_profile.as_deref());
        let setup = self.child_setup(&caller_record, requested_profile, SetupFor::Reopen).await?;

        let max_live = setup.limits.max_live.map(|limit| limit.get() as usize);
        let update = setup_update(requested_profile, &setup.child);
        let reopened = reopen.dispatch(&command, from, message, max_live, update).await?;
        tracing::info!(
            event = "subagent.reopened",
            root = %root_id,
            spawner = %caller,
            subagent = %child_id,
            number,
            round = reopened.round,
            "reopened a finished subagent conversation"
        );
        Ok(AgentSent {
            number,
            reopened: true,
            stdout: format!("Reopened subagent #{number} (round {}).\n", reopened.round),
        })
    }

    /// Lists subagent conversations visible to `caller`.
    async fn list_subagents(
        &self,
        caller: &ConversationId,
        all: bool,
    ) -> Result<Vec<AgentListRow>, String> {
        let control = &self.services().control;
        let effective = self.effective_workflow(caller).await?;
        let pool = match effective {
            EffectiveWorkflow::ProjectPool { project_id, workflow_id, .. } => Some((project_id, workflow_id)),
            EffectiveWorkflow::Conversation(_) => None,
        };
        let caller_sub = control.subagent_conversation(caller.clone()).await.map_err(|e| e.to_string())?;
        let root = private_scope(caller, &caller_sub);
        let rows = control.visible_agents(root, pool.clone(), None, None).await.map_err(|e| e.to_string())?;
        let moving = caller_sub.is_none() && self.moving_agent(caller).await?.is_some();
        let number_by_id: HashMap<ConversationId, u64> = rows
            .iter()
            .map(|row| (row.subagent.conversation_id.clone(), row.subagent.number))
            .collect();
        let filtered: Vec<ListedSubagent> = rows
            .into_iter()
            .filter(|row| all || (row.subagent.ended_at.is_none()
                && pool.as_ref().is_none_or(|(_, wf)| row.subagent.workflow_id.as_ref() == Some(wf))))
            .collect();
        if filtered.is_empty() {
            return Ok(Vec::new());
        }
        let preferences = control.preferences(self.user().clone()).await.ok();
        let now = self.services().clock.now();
        let mut out = Vec::with_capacity(filtered.len());
        for ListedSubagent { subagent: sub, title, model: selection, .. } in filtered {
            let live_tree = self.agent().tree(&root_of(&sub.conversation_id));
            let status = status_label(&sub, live_tree.as_ref().map(|t| t.root().session().phase()));
            let (model, effort, context_window) =
                runs_on_summary(selection.as_ref(), sub.context_limit, preferences.as_ref());
            let (execution, elapsed_secs_opt, idle_secs_opt) = if let Some(started) = sub.started_at.filter(|_| sub.is_running()) {
                let (exec, last_event) = match &live_tree {
                    Some(tree) => {
                        let exec = match tree.root().session().execution() {
                            Execution::Idle
                                if self.subagents().has_live_children_sync(&sub.conversation_id) =>
                            {
                                Execution::Waiting
                            }
                            other => other,
                        };
                        (exec, tree.last_event_at())
                    }
                    None => (Execution::Waiting, started),
                };
                (
                    Some(exec.as_str().to_owned()),
                    Some(elapsed_secs(now, started)),
                    Some(elapsed_secs(now, last_event)),
                )
            } else {
                (None, None, None)
            };
            let spawner_number = sub.caller_id().or(sub.private_parent_id.as_ref())
                .map(|id| number_by_id.get(id).copied().unwrap_or(0));
            let profile_unavailable = sub.is_running()
                && self.subagents().is_profile_unavailable(&sub.conversation_id);
            out.push(AgentListRow {
                kind: sub.kind(),
                move_ref: (moving && roles::controls(caller, &sub)).then(|| sub.role.reference(&sub.conversation_id)),
                default_profile: sub.default_profile,
                number: sub.number,
                conversation_id: sub.conversation_id.to_string(),
                spawner_number,
                status,
                profile: sub.profile,
                profile_unavailable,
                model,
                effort,
                context_window,
                execution,
                elapsed_secs: elapsed_secs_opt,
                idle_secs: idle_secs_opt,
                description: title.unwrap_or_default(),
            });
        }
        Ok(out)
    }

    /// Shows bounded status and telemetry of one subagent conversation (omitting
    /// assistant text body; ending with the history command to read blocks).
    async fn show_subagent(
        &self,
        caller: &ConversationId,
        target: String,
    ) -> Result<AgentShown, String> {
        let control = &self.services().control;
        let caller_sub = control
            .subagent_conversation(caller.clone())
            .await
            .map_err(|error| error.to_string())?;
        let effective = self.effective_workflow(caller).await?;
        let pool_scope = match &effective {
            EffectiveWorkflow::ProjectPool {
                project_id,
                workflow_id,
                ..
            } => Some((project_id.clone(), workflow_id.clone())),
            EffectiveWorkflow::Conversation(_) => None,
        };
        let (sub, conv) = self
            .resolve_agent_target(caller, &caller_sub, &pool_scope, &target)
            .await?;
        let root_id = sub
            .root_conversation_id
            .clone()
            .unwrap_or_else(|| caller.clone());
        let parent = match sub.caller_id().or(sub.private_parent_id.as_ref()) {
            Some(spawner) if *spawner != root_id => control
                .subagent_conversation(spawner.clone())
                .await
                .ok()
                .flatten()
                .map_or(0, |record| record.number),
            _ => 0,
        };
        let preferences = control.preferences(self.user().clone()).await.ok();
        let (model, effort, context_window) =
            runs_on_summary(conv.model.as_ref(), sub.context_limit, preferences.as_ref());
        let child_root = root_of(&sub.conversation_id);
        let live_tree = self.agent().tree(&child_root);
        let status = status_label(&sub, live_tree.as_ref().map(|t| t.root().session().phase()));
        let resolved = self
            .device_shard()
            .resolve_target(&conv)
            .await
            .map_err(|error| error.to_string())?;
        let root_device = match control.conversation(root_id.clone()).await {
            Ok(Some(root_rec)) => self
                .device_shard()
                .resolve_target(&root_rec)
                .await
                .ok()
                .and_then(|target| target.device().cloned()),
            _ => None,
        };
        let device = if resolved.device() != root_device.as_ref() {
            match resolved.device() {
                Some(dev_id) => Some(self.device_name(dev_id).await),
                None => Some("Cloud".to_owned()),
            }
        } else {
            None
        };
        let now = self.services().clock.now();
        let is_live = sub.is_running();
        let profile_unavailable =
            is_live && self.subagents().is_profile_unavailable(&sub.conversation_id);

        let (
            context_used,
            elapsed_secs_opt,
            execution,
            execution_for_secs,
            last_event_at,
            idle_secs,
            activity,
            tools,
        ) = if let Some(started) = sub.started_at.filter(|_| is_live) {
            let (context_used, exec, exec_since, last_event, tail_blocks) = match &live_tree {
                Some(tree) => {
                    let ctx = tree
                        .agents()
                        .1
                        .into_iter()
                        .find(|entry| entry.id == child_root)
                        .and_then(|entry| entry.context.map(|c| c.tokens));
                    let (raw_exec, raw_since) = tree.execution_since();
                    let exec = match raw_exec {
                        Execution::Idle
                            if self.subagents().has_live_children_sync(&sub.conversation_id) =>
                        {
                            Execution::Waiting
                        }
                        other => other,
                    };
                    let blocks = tree.root().session().latest_page(SHOW_TAIL_BLOCKS).blocks;
                    (ctx, exec, raw_since, tree.last_event_at(), blocks)
                }
                None => (
                    None,
                    Execution::Waiting,
                    started,
                    started,
                    Vec::new(),
                ),
            };
            let mut recent_tools = Vec::new();
            let mut in_flight: Option<(String, Timestamp)> = None;
            for block in &tail_blocks {
                if let Block::ToolCall(call) = block {
                    let title = tool_title(call);
                    let status_str = match call.status {
                        ToolCallStatus::Executing => {
                            in_flight = Some((title.clone(), call.created_at));
                            "executing"
                        }
                        ToolCallStatus::Completed => "completed",
                        ToolCallStatus::Error => "error",
                    };
                    recent_tools.push(AgentToolSnapshot {
                        title,
                        status: status_str.to_owned(),
                        started_at: call.created_at,
                        duration_secs: elapsed_secs(call.ended_at.unwrap_or(now), call.created_at),
                        ended_at: call.ended_at,
                    });
                }
            }
            if recent_tools.len() > SHOW_RECENT_TOOLS {
                let drop_n = recent_tools.len() - SHOW_RECENT_TOOLS;
                recent_tools.drain(..drop_n);
            }
            let (activity_str, effective_since) = match (exec, in_flight) {
                (Execution::ToolExecuting, Some((title, started))) => (title, started),
                (Execution::ProviderStreaming, _) => ("streaming".to_owned(), exec_since),
                (other, _) => (other.as_str().to_owned(), exec_since),
            };
            (
                context_used,
                Some(elapsed_secs(now, started)),
                Some(exec.as_str().to_owned()),
                Some(elapsed_secs(now, effective_since)),
                Some(last_event),
                Some(elapsed_secs(now, last_event)),
                Some(activity_str),
                recent_tools,
            )
        } else {
            (None, None, None, None, None, None, None, Vec::new())
        };

        let moving = caller_sub.is_none() && roles::controls(caller, &sub) && self.moving_agent(caller).await?.is_some();
        Ok(AgentShown {
            kind: sub.kind(),
            move_ref: moving.then(|| sub.role.reference(&sub.conversation_id)),
            default_profile: sub.default_profile,
            number: sub.number,
            conversation_id: sub.conversation_id.to_string(),
            parent,
            description: conv.title.unwrap_or_default(),
            profile: sub.profile,
            profile_unavailable,
            model,
            effort,
            context_window,
            context_used,
            status,
            is_live,
            round: sub.started_at.map(|_| sub.round),
            cwd: resolved.path().to_owned(),
            device,
            started_at: sub.started_at,
            ended_at: sub.ended_at,
            elapsed_secs: elapsed_secs_opt,
            execution,
            execution_for_secs,
            last_event_at,
            idle_secs,
            activity,
            tools,
            failure: sub.error,
        })
    }

    async fn abort_subagent_by_caller(
        &self,
        caller: &ConversationId,
        call: AgentCall,
        target: String,
    ) -> Result<u64, String> {
        let delegation = self.delegation();
        let command = delegation.assignment_command(caller, &call).await?;
        if let Some(previous) = &command.previous {
            return Ok(previous.number);
        }
        let control = &self.services().control;
        let caller_sub = control
            .subagent_conversation(caller.clone())
            .await
            .map_err(|error| error.to_string())?;
        let from = delegation.dispatching(caller, caller_sub.as_ref(), call).await?;
        let effective = self.effective_workflow(caller).await?;
        let pool_scope = match &effective {
            EffectiveWorkflow::ProjectPool {
                project_id,
                workflow_id,
                ..
            } => Some((project_id.clone(), workflow_id.clone())),
            EffectiveWorkflow::Conversation(_) => None,
        };
        let (sub, _) = match self.resolve_agent_target(caller, &caller_sub, &pool_scope, &target).await {
            Ok(found) => found,
            Err(_) if pool_scope.is_none() => return Err("not one of your running children".to_owned()),
            Err(err) => return Err(err),
        };
        if sub.conversation_id == *caller {
            return Err("cannot abort yourself".to_owned());
        }
        if sub.started_at.is_none() { return Err(format!("agent #{} has no assignment to stop", sub.number)) }
        if !sub.is_running() && sub.enrolled {
            return Err(format!("worker #{} is not running", sub.number));
        }
        let scope = sub.membership();
        if !sub.is_running() || !scope.may_direct(&sub, caller) {
            return Err("not one of your running children".to_owned());
        }
        delegation.abort(&command, scope, from, sub.id()).await
    }

    /// Numbers are local to the visible roster. Never select by liveness.
    pub(super) async fn resolve_agent_target(
        &self,
        caller: &ConversationId,
        caller_sub: &Option<SubagentConversationRecord>,
        pool_scope: &Option<(ProjectId, String)>,
        target: &str,
    ) -> Result<(SubagentConversationRecord, ConversationRecord), String> {
        let control = &self.services().control;
        let (number, id) = match ConversationId::try_from(target.trim()) {
            Ok(id) => (None, Some(id)),
            Err(_) => (Some(parse_agent_number(target)?), None),
        };
        let mut rows = control.visible_agents(private_scope(caller, caller_sub), pool_scope.clone(), number, id)
            .await.map_err(|e| e.to_string())?;
        if rows.len() > 1 { return Err(format!("agent {target} is ambiguous; use the conversation ID")) }
        let member = rows.pop().ok_or_else(|| format!("no visible agent {target}"))?.subagent;
        let record = control.conversation(member.conversation_id.clone()).await.map_err(|e| e.to_string())?
            .filter(|record| record.role == member.role && !record.archived())
            .ok_or_else(|| "the agent changed; list agents again".to_owned())?;
        Ok((member, record))
    }

    /// Stops all live subagents below `owner` (top-level conversation or middle
    /// subagent) for a UI Stop All action.
    async fn abort_all_subagents_for_user(&self, owner: &ConversationId) -> Result<(), StorageError> {
        let descendants = self.descendant_subagents_of(owner).await?;
        let live: Vec<_> = descendants.iter().map(|row| &row.subagent).filter(|sub| sub.is_running()).collect();
        let parents: HashSet<_> = live.iter().map(|sub| &sub.conversation_id).collect();
        let targets = live.into_iter().filter(|sub| sub.private_parent_id.as_ref().is_none_or(|id| !parents.contains(id)))
            .map(|sub| sub.id()).collect();
        self.delegation().stop(targets, Membership::Private).await?;
        Ok(())
    }

    /// Stops one live subagent below `owner` (top-level conversation or middle
    /// subagent) for a UI Stop action.
    async fn abort_one_subagent_for_user(
        &self,
        owner: &ConversationId,
        subagent_id: &ConversationId,
        round: Option<u64>,
    ) -> Result<(), StorageError> {
        let descendants = self.descendant_subagents_of(owner).await?;
        if let Some(row) = descendants.iter().find(|row| row.subagent.conversation_id == *subagent_id)
            && row.subagent.is_running() && round.is_none_or(|r| r == row.subagent.round)
        {
            self.delegation().stop(vec![row.subagent.id()], Membership::Private).await?;
        }
        Ok(())
    }

    /// Returns all subagent rows below `owner` (all subagents of `owner` when
    /// `owner` is a top-level conversation, or all descendants spawned under
    /// `owner` when `owner` is itself a middle subagent).
    async fn descendant_subagents_of(
        &self,
        owner: &ConversationId,
    ) -> Result<Vec<ListedSubagent>, StorageError> {
        let control = &self.services().control;
        control.visible_agents(owner.clone(), None, None, None).await
    }

    /// Reads or updates `caller`'s working directory (`jush agent cwd`).
    async fn subagent_cwd(
        &self,
        caller: &ConversationId,
        dir: Option<String>,
    ) -> Result<String, String> {
        let control = &self.services().control;
        let record = control
            .conversation(caller.clone())
            .await
            .map_err(|error| error.to_string())?
            .filter(|record| record.owner == *self.user())
            .ok_or_else(|| "the calling conversation no longer exists".to_owned())?;
        let resolved = self
            .device_shard()
            .resolve_target(&record)
            .await
            .map_err(|error| error.to_string())?;
        let Some(dir) = dir else {
            return Ok(resolved.path().to_owned());
        };
        let Some(sub) = control
            .subagent_conversation(caller.clone())
            .await
            .map_err(|error| error.to_string())?
        else {
            return Err(ROOT_CWD_REFUSAL.to_owned());
        };
        let new_target = self
            .resolve_child_target(&record, Some(dir.as_str()))
            .await?;
        control
            .set_subagent_target(caller.clone(), new_target)
            .await
            .map_err(|error| error.to_string())?;
        self.project_files().release(caller);
        self.agent().placement_changed(&root_of(caller)).await;
        self.notify_subagent_parents(&sub);
        let updated = control
            .conversation(caller.clone())
            .await
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "the calling conversation no longer exists".to_owned())?;
        let updated_resolved = self
            .device_shard()
            .resolve_target(&updated)
            .await
            .map_err(|error| error.to_string())?;
        Ok(updated_resolved.path().to_owned())
    }

    /// Re-evaluates all running subagents under `root_id` after a workflow
    /// switch, workflow file change, or user profile change, updating their
    /// stored setup, live model, commands, and `profile_unavailable` state.
    pub(crate) async fn read_live_subagent_profiles(&self, root_id: &ConversationId) {
        let control = &self.services().control;
        let Ok(Some(root_record)) = control.conversation(root_id.clone()).await else {
            return;
        };
        // A shared worker starts a private family even when it still has a
        // return address. Resolve its assignment before its private children.
        let worker = root_record.subagent.as_ref().filter(|sub| sub.enrolled && sub.is_running());
        let Ok(live) = control.live_children_of_root(root_id.clone()).await else {
            return;
        };
        if worker.is_none() && live.is_empty() {
            return;
        }
        let Ok(root_model) = self.current_model_of(root_id, &root_record).await else {
            return;
        };

        // Order parents before children so inherited setups propagate top-down.
        let mut by_id: HashMap<ConversationId, SubagentConversationRecord> = live
            .into_iter()
            .map(|sub| (sub.conversation_id.clone(), sub))
            .collect();
        let mut ordered: Vec<_> = worker.into_iter().cloned().collect();
        while !by_id.is_empty() {
            let ready: Vec<ConversationId> = by_id
                .iter()
                .filter(|(_, sub)| {
                    sub.caller_id().or(sub.private_parent_id.as_ref())
                        .is_none_or(|spawner| !by_id.contains_key(spawner))
                })
                .map(|(id, _)| id.clone())
                .collect();
            if ready.is_empty() {
                ordered.extend(by_id.into_values());
                break;
            }
            for id in ready {
                if let Some(sub) = by_id.remove(&id) {
                    ordered.push(sub);
                }
            }
        }

        // Track effective parent setups as we walk top-down.
        struct ParentState {
            model: ModelSelection,
            context_limit: Option<u32>,
            instructions: Option<String>,
            web_search: bool,
        }
        let mut parent_states: HashMap<ConversationId, ParentState> = HashMap::new();
        parent_states.insert(
            root_id.clone(),
            ParentState {
                model: worker.and_then(|sub| sub.own_model.clone()).unwrap_or(root_model),
                context_limit: None,
                instructions: None,
                web_search: true,
            },
        );

        for sub in ordered {
            let model = if sub.enrolled {
                root_record.model.clone()
            } else if let Ok(Some(record)) = control.conversation(sub.conversation_id.clone()).await {
                record.model
            } else {
                continue;
            };
            let spawner_id = sub.caller_id().or_else(|| {
                if sub.enrolled { None } else { sub.private_parent_id.as_ref() }
            }).unwrap_or(root_id).clone();
            if !parent_states.contains_key(&spawner_id) {
                // In pool mode a peer top-level conversation can spawn or
                // reopen a worker rooted elsewhere: look up its own model so
                // workflow refreshes do not overwrite the worker's model with
                // `root_id`'s.
                let peer_model = match control.conversation(spawner_id.clone()).await {
                    Ok(Some(peer_rec)) => self
                        .current_model_of(&spawner_id, &peer_rec)
                        .await
                        .ok()
                        .or_else(|| model.clone()),
                    _ => model.clone(),
                };
                if let Some(model) = peer_model {
                    parent_states.insert(
                        spawner_id.clone(),
                        ParentState {
                            model,
                            context_limit: None,
                            instructions: None,
                            web_search: true,
                        },
                    );
                }
            }
            let parent = match parent_states.get(&spawner_id) {
                Some(state) => state,
                None => parent_states.get(root_id).expect("root state inserted"),
            };
            let resolved = self
                .agent()
                .resolve_spawn_setup(
                    &root_of(root_id),
                    parent.model.clone(),
                    parent.context_limit,
                    parent.instructions.clone(),
                    parent.web_search,
                    sub.profile.as_deref(),
                    SetupFor::Reopen,
                )
                .await;
            self.apply_profile(&sub, model.as_ref(), resolved.as_ref().ok()).await;
            let state = match resolved {
                Err(_) => ParentState {
                    model: model.unwrap_or_else(|| parent.model.clone()),
                    context_limit: sub.context_limit.and_then(|v| u32::try_from(v).ok()),
                    instructions: sub.instructions,
                    web_search: sub.web_search,
                },
                Ok(setup) => ParentState {
                    model: setup.child.model,
                    context_limit: setup.child.context_limit,
                    instructions: setup.child.instructions,
                    web_search: setup.child.web_search,
                },
            };
            parent_states.insert(sub.conversation_id, state);
        }
    }

    async fn apply_profile(
        &self, sub: &SubagentConversationRecord, model: Option<&ModelSelection>, setup: Option<&Setup>,
    ) {
        if !self.subagents().is_current(sub) { return }
        self.subagents().set_profile_unavailable(&sub.conversation_id, setup.is_none());
        if let Some(setup) = setup {
            let child = &setup.child;
            let changed = sub.can_spawn != child.can_spawn_subagents || sub.web_search != child.web_search
                || sub.context_limit != child.context_limit.map(u64::from) || sub.instructions != child.instructions
                || model != Some(&child.model);
            if changed {
                let update = setup_update(sub.profile.as_deref(), child);
                if let Err(error) = self.delegation().refresh_setup(sub.id(), update).await {
                    tracing::warn!(event = "subagent.profile_refresh_failed", subagent = %sub.conversation_id, %error);
                }
            } else if sub.root_conversation_id.is_none() {
                return;
            }
        }
        self.notify_subagent_parents(sub);
    }

    /// Builds `ConversationMetadata.subagents` for a top-level conversation or
    /// for a middle subagent that spawned its own children.
    pub(crate) async fn subagent_summaries(
        &self,
        owner_record: &ConversationRecord,
        owner_resolved: &ExecutionTarget,
        effective: &EffectiveWorkflow,
    ) -> Result<Vec<SubagentConversationSummary>, StorageError> {
        let control = &self.services().control;
        let mut rows = self.descendant_subagents_of(&owner_record.id).await?;
        if let EffectiveWorkflow::ProjectPool { workflow_id, .. } = effective {
            rows.retain(|row| Membership::Private.active_for(&row.subagent, Some(workflow_id)));
        }
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<ConversationId> = rows
            .iter()
            .map(|row| row.subagent.conversation_id.clone())
            .collect();
        let costs = control.conversation_root_costs(ids).await?;
        let targets = control
            .execution_targets(
                owner_record.owner.clone(),
                rows.iter()
                    .map(|row| (row.subagent.conversation_id.clone(), row.target.clone()))
                    .collect(),
            )
            .await?;
        // Each device's name is read once, however many work on it.
        let mut device_names: HashMap<DeviceId, String> = HashMap::new();
        let selections: Vec<ModelSelection> = rows
            .iter()
            .filter_map(|row| row.model.clone())
            .collect();
        let models = runs_on(self.services(), self.user(), &selections).await;
        let mut model_iter = models.into_iter();

        // Build index of each subagent's (spawner, started_by) so `on_path`
        // walks the full ancestor chain (including grandchildren) against each
        // spawner's own transcript, memoizing per (spawner, block_id).
        let ancestry: HashMap<ConversationId, (Option<ConversationId>, Option<BlockId>)> = rows
            .iter()
            .map(|row| {
                (
                    row.subagent.conversation_id.clone(),
                    (
                        row.subagent.private_parent_id.clone(),
                        row.subagent.private_origin.clone(),
                    ),
                )
            })
            .collect();
        let mut holds_cache: HashMap<(ConversationId, BlockId), bool> = HashMap::new();
        let mut out = Vec::with_capacity(rows.len());

        for (row, resolved) in rows.into_iter().zip(targets) {
            let ListedSubagent { subagent: sub, title, model, .. } = row;
            let job_model = if model.is_some() {
                model_iter.next().unwrap_or_else(fallback_job_model)
            } else {
                fallback_job_model()
            };
            let mut on_path = true;
            let mut cursor = Some(sub.conversation_id.clone());
            let mut visited = HashSet::new();
            while let Some(id) = cursor {
                if !visited.insert(id.clone()) {
                    break;
                }
                let Some((spawner_opt, started_by_opt)) = ancestry.get(&id) else {
                    break;
                };
                let spawner_id = spawner_opt
                    .clone()
                    .unwrap_or_else(|| owner_record.id.clone());
                if let Some(block_id) = started_by_opt {
                    let key = (spawner_id.clone(), block_id.clone());
                    let held = if let Some(&cached) = holds_cache.get(&key) {
                        cached
                    } else {
                        let spawner_node = root_of(&spawner_id);
                        let result = if let Some(tree) = self.agent().tree(&spawner_node) {
                            tree.root().session().holds_call(block_id)
                        } else {
                            let block = block_id.clone();
                            self.services()
                                .conversations
                                .read(&spawner_id, move |conn| {
                                    tree::holds_block(conn, &spawner_node, &block)
                                })
                                .await
                                .ok()
                                .flatten()
                                .unwrap_or(true)
                        };
                        holds_cache.insert(key, result);
                        result
                    };
                    if !held {
                        on_path = false;
                        break;
                    }
                }
                if spawner_id == owner_record.id {
                    break;
                }
                cursor = Some(spawner_id);
            }
            let child_root = root_of(&sub.conversation_id);
            let live_child = self.agent().tree(&child_root);
            let (session_phase, context) = match &live_child {
                Some(tree) => {
                    let phase = tree.root().session().phase();
                    let context = tree
                        .agents()
                        .1
                        .into_iter()
                        .find(|entry| entry.id == child_root)
                        .and_then(|entry| entry.context);
                    (phase, context)
                }
                None => (SessionPhase::Idle, None),
            };
            let state = job_phase_of(&sub);
            let device = if resolved.device() != owner_resolved.device() {
                match resolved.device() {
                    Some(id) => Some(match device_names.get(id) {
                        Some(name) => name.clone(),
                        None => {
                            let name = self.device_name(id).await;
                            device_names.insert(id.clone(), name.clone());
                            name
                        }
                    }),
                    None => Some("Cloud".to_owned()),
                }
            } else {
                None
            };
            let (cost, first_call_at) = costs
                .get(&sub.conversation_id)
                .copied()
                .unwrap_or_default();
            let profile_unavailable = sub.is_running()
                && self.subagents().is_profile_unavailable(&sub.conversation_id);
            let device_id = self.subagents().page_placement(&sub).and_then(|_| resolved.device().cloned());
            out.push(SubagentConversationSummary {
                id: sub.conversation_id.clone(),
                lifetime: sub.role.lifetime,
                number: sub.number,
                spawner_id: sub
                    .private_parent_id
                    .unwrap_or_else(|| owner_record.id.clone()),
                description: title.unwrap_or_default(),
                profile: sub.profile,
                profile_unavailable,
                model: job_model,
                round: sub.started_at.map(|_| sub.round),
                forked_from: sub.forked_from_number,
                state,
                session_phase,
                started_at: sub.started_at,
                ended_at: sub.ended_at,
                cwd: resolved.path().to_owned(),
                device,
                device_id,
                on_path,
                cost,
                first_call_at,
                context,
                workflow_id: sub.workflow_id,
            });
        }
        Ok(out)
    }

    pub(crate) fn conversation_role(
        &self, record: &ConversationRecord,
    ) -> (ConversationRole, Option<AgentAssignment>) {
        let revision = record.role.revision;
        let Some(sub) = &record.subagent else { return (ConversationRole::Conversation { revision }, None) };
        let assignment = sub.started_at.map(|started_at| AgentAssignment {
            round: sub.round, started_at, caller_id: sub.caller_id().cloned(), profile: sub.profile.clone(),
            ended_at: sub.ended_at, outcome: sub.outcome.map(SubagentOutcome::to_pool_outcome), error: sub.error.clone(),
        });
        let number = sub.number;
        let default_profile = sub.default_profile.clone();
        let role = match &record.pool {
            Some(pool) => {
                let home = match &sub.private_parent_id {
                    Some(id) => AgentHome::Private { parent_id: id.clone(), default_profile: sub.private_profile.clone() },
                    None if sub.home == jush_backend_database::subagent_conversations::HomeKind::Independent => AgentHome::Independent,
                    None => AgentHome::Unproven,
                };
                ConversationRole::PoolWorker { revision, number, project_id: pool.project_id.clone(),
                    workflow_id: pool.workflow_id.clone(), default_profile, home }
            }
            None => ConversationRole::Subagent { revision, number, parent_id: sub.private_parent_id.clone(),
                project_id: sub.project_id.clone(), default_profile },
        };
        (role, assignment)
    }

    /// Marks metadata and sidebar summary dirty for `sub`'s own conversation,
    /// its private ancestors, and (when in active pool mode) the
    /// project's pool list, summary, and peer metadata.
    pub(crate) fn notify_subagent_parents(&self, sub: &SubagentConversationRecord) {
        self.mark(Part::Conversation(sub.conversation_id.clone()));
        self.mark(Part::Metadata(sub.conversation_id.clone()));
        if self.subagents().is_active_pool_subagent(sub) {
            self.mark(Part::ConversationOrder);
            self.mark(Part::Projects);
            if let Some(project_id) = sub.project_id.clone() {
                self.mark_project_pool_metadata_async(project_id);
            }
            return;
        }
        if sub.project_id.is_some() {
            // Keep `ProjectDto.running_subagents` fresh for Enable Pool warnings.
            self.mark(Part::Projects);
        }
        if let Some(root) = &sub.private_root {
            self.mark(Part::Metadata(root.clone()));
            self.mark(Part::Conversation(root.clone()));
        }
        if let Some(caller) = sub.caller_id()
            && sub.private_root.as_ref() != Some(caller) && sub.private_parent_id.as_ref() != Some(caller)
        {
            self.mark(Part::Metadata(caller.clone()));
        }
        let Some(parent) = &sub.private_parent_id else { return };
        if sub.private_root.as_ref() == Some(parent) { return }
        self.mark(Part::Metadata(parent.clone()));
        let Some(root) = &sub.private_root else { return };
        // A middle page also lists the live devices of its descendants. Its
        // parent may be idle and absent from the runtime after a restart.
        let mut open = self.services().sync.followed_conversations(self.user());
        open.retain(|id| id != parent && id != root && id != &sub.conversation_id);
        if open.is_empty() { return }
        let (shard, parent, root) = (self.this(), parent.clone(), root.clone());
        self.tasks().spawn_local(async move {
            match shard.services().control.private_ancestors(parent, root).await {
                Ok(path) => open.retain(|id| path.contains(id)),
                // On a failed lookup, refresh rather than leave a stale loan.
                Err(error) => tracing::warn!(event = "subagent.ancestors_unread", %error),
            }
            for id in open { shard.mark(Part::Metadata(id)); }
        });
    }

    /// Marks the metadata of the project's open conversations soon, so their
    /// Board cells and pool members show the change; one mark stands for every
    /// change until it is made.
    pub(crate) fn mark_project_pool_metadata_async(&self, project_id: ProjectId) {
        if !self.subagents().pool_marks.borrow_mut().insert(project_id.clone()) {
            return;
        }
        let shard = self.this();
        self.tasks().spawn_local(async move {
            shard.subagents().pool_marks.borrow_mut().remove(&project_id);
            shard.mark_project_pool_metadata(&project_id).await;
        });
    }

    /// Marks the metadata of the project's conversations and subagents that a
    /// page has open.
    pub(crate) async fn mark_project_pool_metadata(&self, project_id: &ProjectId) {
        for id in self.open_project_members(project_id).await {
            self.mark(Part::Metadata(id));
        }
    }

    /// The project's conversations and subagents, running or ended, that a page
    /// has open. A pool keeps every worker it ever had, so a change of the pool
    /// is told to these alone.
    async fn open_project_members(&self, project_id: &ProjectId) -> Vec<ConversationId> {
        let open = self.services().sync.followed_conversations(self.user());
        if open.is_empty() {
            return Vec::new();
        }
        self.services()
            .control
            .project_members_among(project_id.clone(), open)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(event = "pool.open_members_unread", project = %project_id, %error, "the open conversations of a project were not told of a change of its pool");
                Vec::new()
            })
    }

    /// Reconciles in-memory project pool tracking with SQLite after project
    /// merges, device removals, or home resolution, aborting any running
    /// subagents that no longer match their merged project's active pool.
    pub(crate) async fn reconcile_project_pools_runtime(&self) {
        if let Err(error) = self.delegation().reconcile().await {
            tracing::warn!(event = "delegation.reconcile_failed", %error);
        }
        if let Ok(released) = self.refresh_report_memberships().await {
            for id in released { self.delegation().settle_parent_if_waiting(&id); }
        }
        let mut changed = Vec::new();
        for root in self.agent().live_roots() {
            let id = conversation_of(&root);
            if self.agent().tree(&root).is_some_and(|tree| tree.is_subagent()) {
                self.agent().invalidate_role(&root);
                if let Ok(None) = self.services().control.subagent_conversation(id.clone()).await {
                    self.subagents().forget_member(&id);
                    self.schedules_changed(&id);
                }
                changed.push(id);
            }
        }
        self.delegation().refresh_roles(changed, None).await;
    }

    async fn refresh_report_memberships(&self) -> Result<HashSet<ConversationId>, StorageError> {
        if self.subagents().reports.borrow().is_empty() { return Ok(HashSet::new()) }
        let reports = self.services().control.assignments().handoffs(self.user().clone()).await?;
        Ok(self.subagents().reconcile_reports(reports))
    }

    /// Enriches a slice of `ProjectRecord`s with live `ProjectPoolSummary`
    /// values (workflow display name/unavailable status, running count,
    /// working indicator, history count, and per-workflow live subagent counts).
    pub(crate) async fn enrich_project_dtos(
        &self,
        projects: Vec<ProjectRecord>,
    ) -> Result<Vec<ProjectDto>, StorageError> {
        let control = &self.services().control;
        let overview = control.pool_overview_for_user(self.user().clone()).await?;
        let running_by_wf = control
            .running_subagents_by_project_workflow(self.user().clone())
            .await?;
        let mut out = Vec::with_capacity(projects.len());
        for project in projects {
            out.push(
                self.enrich_one_project_dto(project, &overview, &running_by_wf)
                    .await,
            );
        }
        Ok(out)
    }

    /// Enriches a single `ProjectRecord` into a `ProjectDto`.
    pub async fn project_dto(&self, project: ProjectRecord) -> Result<ProjectDto, StorageError> {
        let control = &self.services().control;
        let overview = control.pool_overview_for_user(self.user().clone()).await?;
        let running_by_wf = control
            .running_subagents_by_project_workflow(self.user().clone())
            .await?;
        Ok(self
            .enrich_one_project_dto(project, &overview, &running_by_wf)
            .await)
    }

    /// Lists all non-deleted projects of this user as enriched `ProjectDto`s.
    pub async fn project_dtos(&self) -> Result<Vec<ProjectDto>, StorageError> {
        let projects = self
            .services()
            .control
            .projects(self.user().clone())
            .await?;
        self.enrich_project_dtos(projects).await
    }

    async fn enrich_one_project_dto(
        &self,
        project: ProjectRecord,
        overview: &HashMap<ProjectId, (Vec<ConversationId>, u32)>,
        running_by_wf: &HashMap<ProjectId, Vec<(Option<String>, u32)>>,
    ) -> ProjectDto {
        let pool_wf = project.pool_workflow_id.clone();
        let project_id = project.id.clone();
        let (workflow_name, unavailable) = match &pool_wf {
            Some(wf_id) => self.cached_project_pool_workflow_info(&project, wf_id).await,
            None => (None, None),
        };
        let mut dto = project.dto();
        if let Some(counts) = running_by_wf.get(&project_id) {
            dto.running_subagents = counts
                .iter()
                .map(|(wf_id, count)| RunningWorkflowCount {
                    workflow_id: wf_id.clone(),
                    count: *count,
                })
                .collect();
        }
        if let Some(wf_id) = pool_wf {
            let (running_ids, history_count) = overview
                .get(&project_id)
                .map(|(ids, hist)| (ids.as_slice(), *hist))
                .unwrap_or((&[], 0));
            let working = running_ids.iter().any(|cid| {
                self.agent()
                    .tree(&root_of(cid))
                    .is_some_and(|tree| tree.is_running())
            });
            dto.pool = Some(ProjectPoolSummary {
                workflow_id: wf_id,
                workflow_name,
                unavailable,
                running_count: u32::try_from(running_ids.len()).unwrap_or(u32::MAX),
                working,
                history_count,
            });
        }
        dto
    }

    async fn cached_project_pool_workflow_info(
        &self,
        project: &ProjectRecord,
        workflow_id: &str,
    ) -> (Option<String>, Option<String>) {
        if let Some(found) = self
            .project_files()
            .workflows
            .held(&project.device, project.path.clone())
        {
            return workflow_info_from(&found, workflow_id);
        }
        if let Ok(Some(stored)) = self
            .services()
            .control
            .device_workflows(project.device.clone(), project.path.clone())
            .await
        {
            if let Some(reason) = stored.list.unavailable {
                return (None, Some(reason));
            }
            if let Some(wf) = stored.list.workflows.into_iter().find(|w| w.id == workflow_id) {
                if let Some(reason) = wf.unavailable {
                    return (wf.name, Some(reason));
                }
                if !wf.pool {
                    return (
                        wf.name,
                        Some(format!(
                            "workflow \"{workflow_id}\" no longer enables a worker pool"
                        )),
                    );
                }
                return (wf.name, None);
            }
            return (
                None,
                Some("it is no longer in the project's .jush/workflows/".to_owned()),
            );
        }
        (None, None)
    }

    /// Current workers and any ended ones needed to resolve Board cells
    /// or disambiguate a number shared with a private member.
    ///
    /// Never every worker: a pool keeps all it ever had, and each open page of
    /// the project reads this again whenever one of them changes. A page reads
    /// an ended worker that a message links from the pool's history.
    pub(crate) async fn pool_agents(
        &self,
        effective: &EffectiveWorkflow,
        board: Option<&ConversationBoard>,
        private: &[SubagentConversationSummary],
    ) -> Result<Vec<PoolAgentEntry>, StorageError> {
        let EffectiveWorkflow::ProjectPool {
            project_id,
            workflow_id,
            ..
        } = effective
        else {
            return Ok(Vec::new());
        };
        let mut numbers: BTreeSet<_> = private.iter().map(|child| child.number).collect();
        let mut bound = BTreeSet::new();
        for cell in board.iter().flat_map(|board| &board.rows).flat_map(|row| row.cells.values()) {
            if let BoardCellValue::Subagent { number, conversation_id } = cell {
                if let Some(id) = conversation_id {
                    bound.insert(id.clone());
                } else {
                    numbers.insert(*number);
                }
            }
        }
        let rows = self
            .services()
            .control
            .pool_workers_shown(project_id.clone(), workflow_id.clone(), numbers, bound)
            .await?;
        let mut pool_agents = Vec::with_capacity(rows.len());
        for ListedSubagent { subagent: sub, title, .. } in rows {
            let running = sub.is_running();
            let working = running
                && self
                    .agent()
                    .tree(&root_of(&sub.conversation_id))
                    .is_some_and(|tree| tree.is_running());
            pool_agents.push(PoolAgentEntry {
                round: sub.started_at.map(|_| sub.round),
                number: sub.number,
                conversation_id: sub.conversation_id,
                title: title.unwrap_or_default(),
                profile: sub.profile,
                running,
                working,
                outcome: sub.outcome.map(SubagentOutcome::to_pool_outcome),
                started_at: sub.started_at,
                ended_at: sub.ended_at,
            });
        }
        Ok(pool_agents)
    }

    /// Confirmed project-wide Worker Pool transition (`PUT /projects/:id/pool`):
    /// enables, switches, or leaves pool mode.
    pub async fn set_project_pool(
        &self,
        project_id: &ProjectId,
        target_workflow_id: Option<String>,
        initiating: Option<InitiatingWorkflowChoice>,
    ) -> Result<ProjectDto, PoolSwitchError> {
        let _gate = self
            .subagents()
            .pool_switches
            .acquire(project_id.clone())
            .await;
        let control = &self.services().control;
        let project = control
            .project(project_id.clone())
            .await?
            .filter(|p| p.user == *self.user() && !p.deleted)
            .ok_or(PoolSwitchError::ProjectNotFound)?;

        // Validate target workflow when enabling or switching.
        if let Some(ref wf_id) = target_workflow_id {
            let workflows = self
                .project_workflows_for_project(&project)
                .await
                .map_err(PoolSwitchError::DeviceUnavailable)?;
            let Some(file) = workflows.get(wf_id) else {
                return Err(PoolSwitchError::InvalidWorkflow(format!(
                    "Workflow \"{wf_id}\" was not found in this project's .jush/workflows/"
                )));
            };
            if let Some(reason) = file.reason() {
                return Err(PoolSwitchError::InvalidWorkflow(format!(
                    "Workflow \"{wf_id}\" cannot be used: {reason}"
                )));
            }
            if !file.read.as_ref().is_ok_and(|wf| wf.pool) {
                return Err(PoolSwitchError::InvalidWorkflow(format!(
                    "Workflow \"{wf_id}\" does not declare `pool: true`"
                )));
            }
        }

        // Validate initiating workflow choice when leaving pool mode.
        let initiating_pair = if target_workflow_id.is_none() {
            if let Some(init) = initiating {
                if let WorkflowChoice::Workflow { ref id, worktree } = init.choice {
                    if !worktree && project.pool_workflow_id.as_deref() == Some(id.as_str()) {
                        return Err(PoolSwitchError::InvalidWorkflow(format!(
                            "Workflow \"{id}\" enables a worker pool and cannot be chosen when leaving pool mode"
                        )));
                    }
                    let is_pool = if worktree {
                        self.project_workflows(&init.conversation_id, true)
                            .await
                            .ok()
                            .is_some_and(|wfs| {
                                wfs.get(id)
                                    .is_some_and(|file| file.read.as_ref().is_ok_and(|wf| wf.pool))
                            })
                    } else {
                        match self.project_workflows_for_project(&project).await {
                            Ok(workflows) => workflows
                                .get(id)
                                .is_some_and(|file| file.read.as_ref().is_ok_and(|wf| wf.pool)),
                            Err(_) => control
                                .device_workflows(project.device.clone(), project.path.clone())
                                .await
                                .ok()
                                .flatten()
                                .is_some_and(|stored| {
                                    stored
                                        .list
                                        .workflows
                                        .iter()
                                        .any(|wf| wf.id == *id && wf.pool)
                                }),
                        }
                    };
                    if is_pool {
                        return Err(PoolSwitchError::InvalidWorkflow(format!(
                            "Workflow \"{id}\" enables a worker pool and cannot be chosen when leaving pool mode"
                        )));
                    }
                }
                Some((init.conversation_id, init.choice))
            } else {
                None
            }
        } else {
            None
        };

        let (updated, change, live) = match control
            .set_project_pool_workflow(
                self.user().clone(),
                project_id.clone(),
                target_workflow_id.clone(),
                initiating_pair,
            )
            .await?
        {
            SetProjectPoolOutcome::Updated { project, change, live } => (project, change, live),
            SetProjectPoolOutcome::NotFound => return Err(PoolSwitchError::ProjectNotFound),
            SetProjectPoolOutcome::InvalidInitiatingConversation => {
                return Err(PoolSwitchError::InvalidWorkflow(
                    "The initiating conversation is no longer an active top-level conversation in this project"
                        .to_owned(),
                ));
            }
        };
        // Revoke the old bindings before a stop can wait on a busy worker.
        for sub in &live { self.subagents().rebind(sub); }
        for stopped in &change.stopped {
            if self.subagents().is_current(&stopped.member) {
                self.subagents().moved(&stopped.member.conversation_id);
            }
        }
        let mut unblocked_parents = self.delegation().apply_scope_change(change).await;
        unblocked_parents.extend(self.refresh_report_memberships().await?);

        // A worker that joined the pool releases its top-level parent, but a
        // nested caller still waits for the report of the work it dispatched.
        for sub in live {
            if !sub.enrolled || !self.subagents().is_current(&sub) { continue }
            if let Some(root) = &sub.root_conversation_id {
                unblocked_parents.insert(root.clone());
            }
            if let Some(spawner) = sub.caller_id().or(sub.private_parent_id.as_ref())
                && control.subagent_conversation(spawner.clone()).await.ok().flatten().is_none()
            {
                unblocked_parents.insert(spawner.clone());
            }
            let _ = self.agent().adopt_tree_commands(&root_of(&sub.conversation_id)).await;
        }
        for parent in unblocked_parents {
            self.delegation().settle_parent_if_waiting(&parent);
        }

        // Refresh commands & metadata for every live conversation in the project
        // so `jush agent` capabilities, Board, and pool UI update immediately.
        let project_convs = control
            .project_top_level_conversation_ids(self.user().clone(), project_id.clone())
            .await
            .unwrap_or_default();
        for cid in &project_convs {
            if self.agent().tree(&root_of(cid)).is_some() {
                let _ = self.agent().adopt_tree_commands(&root_of(cid)).await;
            }
            self.mark(Part::Conversation(cid.clone()));
        }
        // Available workers have no assignment and may never have had a
        // running tree. Finished ones only need a refresh on an open page.
        let workers = control.unfinished_project_members(project_id.clone()).await?;
        for id in workers.into_iter().chain(self.open_project_members(project_id).await) {
            self.mark(Part::Conversation(id));
        }
        // A worker whose conversation is archived belongs to it again once the
        // pool is left, and its schedules are held with it until the pool is on.
        self.rearm_schedules();
        self.mark(Part::ConversationOrder);
        self.mark(Part::Projects);
        self.mark(Part::StartingChoices);
        Ok(self.project_dto(updated).await?)
    }

    /// Returns finished pool workers for `project_id`'s active pool workflow
    /// (or an explicit `workflow_override`), newest ended first.
    pub async fn pool_history(
        &self,
        project_id: &ProjectId,
        workflow_override: Option<String>,
    ) -> Result<PoolHistory, PoolSwitchError> {
        let control = &self.services().control;
        let project = control
            .project(project_id.clone())
            .await?
            .filter(|p| p.user == *self.user() && !p.deleted)
            .ok_or(PoolSwitchError::ProjectNotFound)?;
        let Some(workflow_id) = workflow_override.or(project.pool_workflow_id) else {
            return Ok(PoolHistory {
                workflow_id: String::new(),
                entries: Vec::new(),
            });
        };
        let mut rows = control
            .subagents_for_project_workflow(project_id.clone(), workflow_id.clone())
            .await?;
        rows.retain(|row| row.subagent.ended_at.is_some());
        rows.sort_by(|a, b| {
            (b.subagent.ended_at, b.subagent.number).cmp(&(a.subagent.ended_at, a.subagent.number))
        });
        let entries = rows
            .into_iter()
            .filter_map(|ListedSubagent { subagent: sub, title, .. }| {
                let ended_at = sub.ended_at?;
                let outcome = sub.outcome?.to_pool_outcome();
                Some(PoolHistoryEntry {
                    conversation_id: sub.conversation_id,
                    number: sub.number,
                    title: title.unwrap_or_default(),
                    profile: sub.profile,
                    started_at: sub.started_at?,
                    ended_at,
                    outcome,
                    error: sub.error,
                })
            })
            .collect();
        Ok(PoolHistory {
            workflow_id,
            entries,
        })
    }

    /// Aborts every running worker in `project_id`'s active worker pool
    /// (`POST /projects/:id/pool/stop-all`), notifying their dispatching agents.
    pub async fn stop_all_pool_workers(
        &self,
        project_id: &ProjectId,
    ) -> Result<u32, PoolSwitchError> {
        let control = &self.services().control;
        let project = control
            .project(project_id.clone())
            .await?
            .filter(|p| p.user == *self.user() && !p.deleted)
            .ok_or(PoolSwitchError::ProjectNotFound)?;
        let Some(wf_id) = project.pool_workflow_id else {
            return Ok(0);
        };
        let targets = control.running_subagents_for_project(project_id.clone()).await?.into_iter()
            .filter(|sub| sub.enrolled && sub.workflow_id.as_ref() == Some(&wf_id))
            .map(|sub| sub.id()).collect();
        let stopped = self.delegation().stop(targets, Membership::Pool(project_id.clone(), wf_id)).await? as u32;
        self.mark(Part::ConversationOrder);
        self.mark(Part::Projects);
        self.mark_project_pool_metadata(project_id).await;
        Ok(stopped)
    }

    /// Aborts one running worker in `project_id`'s active worker pool
    /// (`POST /projects/:id/pool/:conversationId/stop`).
    pub async fn stop_pool_worker(
        &self,
        project_id: &ProjectId,
        worker_id: &ConversationId,
        round: Option<u64>,
    ) -> Result<(), PoolSwitchError> {
        let control = &self.services().control;
        let project = control
            .project(project_id.clone())
            .await?
            .filter(|p| p.user == *self.user() && !p.deleted)
            .ok_or(PoolSwitchError::ProjectNotFound)?;
        let Some(wf_id) = project.pool_workflow_id else {
            return Err(PoolSwitchError::ProjectNotFound);
        };
        let Some((sub, _)) = control
            .subagent_by_project_workflow_id(project_id.clone(), wf_id.clone(), worker_id.clone())
            .await?
        else {
            return Err(PoolSwitchError::ProjectNotFound);
        };
        if sub.is_running() && round.is_none_or(|r| r == sub.round) {
            self.delegation().stop(vec![sub.id()], Membership::Pool(project_id.clone(), wf_id)).await?;
        }
        Ok(())
    }

    /// Only the page borrows a descendant's device. A shell must still attach
    /// it. Resolve just the live private placements, never the history of a root.
    pub(crate) async fn page_placement_on(
        &self,
        owner: &ConversationRecord,
        device: &DeviceId,
    ) -> Result<Option<CancellationToken>, StorageError> {
        let runtime = self.subagents();
        let root = private_scope(&owner.id, &owner.subagent);
        let candidates: Vec<_> = runtime.live_by_root.borrow().get(&root).into_iter().flatten()
            .filter(|(id, _)| **id != owner.id)
            .map(|(id, guard)| (id.clone(), guard.token().clone()))
            .collect();
        if candidates.is_empty() { return Ok(None) }
        let control = &self.services().control;
        let rows = control.live_placements(
            owner.owner.clone(), owner.id.clone(), candidates.iter().map(|(id, _)| id.clone()).collect(),
        ).await?;
        Ok(candidates.into_iter().zip(rows).find_map(|((_, lease), row)| {
            let (sub, target) = row?;
            (target.device() == Some(device) && !lease.is_cancelled() && runtime.page_placement(&sub).is_some())
                .then_some(lease)
        }))
    }

    /// Resolves the model selection currently used by `id`.
    async fn current_model_of(
        &self,
        id: &ConversationId,
        record: &ConversationRecord,
    ) -> Result<ModelSelection, String> {
        if let Some(tree) = self.agent().tree(&root_of(id)) {
            return Ok(tree.root().session().latest_model());
        }
        if let Some(model) = &record.model {
            return Ok(model.clone());
        }
        Err("could not determine the calling conversation's model".to_owned())
    }

    /// Resolves the target `Selection` for a spawned child or `jush agent cwd`.
    async fn resolve_child_target(
        &self,
        caller_record: &ConversationRecord,
        cwd: Option<&str>,
    ) -> Result<Selection, String> {
        let resolved = self
            .device_shard()
            .resolve_target(caller_record)
            .await
            .map_err(|error| error.to_string())?;
        let Some(dir) = cwd.map(str::trim).filter(|dir| !dir.is_empty()) else {
            // Inherit parent's exact working directory. For Cloud with path=None,
            // pin the parent's concrete path so the child works in the same folder.
            return Ok(match &caller_record.target {
                Selection::Cloud { path: None } => Selection::Cloud {
                    path: Some(resolved.path().to_owned()),
                },
                other => other.clone(),
            });
        };
        let base_path = resolved.path().to_owned();
        let target_device = resolved.device().cloned();
        let cancel = CancellationToken::new();
        let checked = self
            .device_shard()
            .with_device(&caller_record.id, target_device.as_ref(), &cancel, async |device| {
                let path = device.device.identity().paths.resolve(&base_path, dir);
                match device.device.fs().stat(&path).await {
                    Ok(stat) if stat.kind == FileKind::Directory => Ok(path),
                    Ok(_) => Err(format!("{path}: not a directory")),
                    Err(error) if error.code() == Some("ENOENT") => {
                        Err(format!("{path}: no such directory on this agent's device"))
                    }
                    Err(error) => Err(format!("{path}: {error}")),
                }
            })
            .await
            .map_err(|error| error.to_string())??;

        if checked == base_path {
            return Ok(match &caller_record.target {
                Selection::Cloud { path: None } => Selection::Cloud {
                    path: Some(checked),
                },
                other => other.clone(),
            });
        }
        Ok(match resolved {
            ExecutionTarget::Cloud { .. } => Selection::Cloud {
                path: Some(checked),
            },
            ExecutionTarget::Device { device_id, .. } => Selection::Directory {
                device_id,
                path: checked,
            },
            ExecutionTarget::Project {
                project_id,
                device_id,
                ..
            } => Selection::Project {
                project_id,
                device_id,
                path: checked,
                worktree: None,
            },
        })
    }
}

fn runs_on_summary(
    model: Option<&ModelSelection>,
    own_limit: Option<u64>,
    preferences: Option<&jush_web_api_protocol::settings::Preferences>,
) -> (String, Option<String>, Option<u32>) {
    let Some(selection) = model else {
        return (String::new(), None, None);
    };
    let own = own_limit.and_then(|value| u32::try_from(value).ok());
    let pref_limit = preferences.and_then(|prefs| {
        prefs
            .context_limits
            .iter()
            .find(|(provider, _)| provider.as_str() == selection.provider_id)
            .and_then(|(_, models)| models.get(&selection.model.id))
            .copied()
    });
    let window = session_context_window(selection.model.context_window, own, pref_limit);
    let context_window = (window > 0).then_some(window);
    let effort = selection.thinking_effort().map(|effort| {
        if effort == jush_shared_types::THINKING_OFF {
            "off".to_owned()
        } else {
            effort.to_owned()
        }
    });
    (selection.model.id.clone(), effort, context_window)
}

fn tool_title(call: &jush_shared_types::ToolCallBlock) -> String {
    serde_json::from_str::<serde_json::Value>(&call.input)
        .ok()
        .and_then(|value| {
            value
                .get("description")
                .and_then(|v| v.as_str())
                .map(jush_shared_types::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| call.tool_name.clone())
}

fn private_scope(caller: &ConversationId, member: &Option<SubagentConversationRecord>) -> ConversationId {
    member.as_ref().and_then(|m| m.private_root.clone())
        .unwrap_or_else(|| caller.clone())
}

fn job_phase_of(sub: &SubagentConversationRecord) -> JobPhase {
    if sub.started_at.is_none() { return JobPhase::Available }
    if sub.is_running() {
        JobPhase::Running
    } else {
        match sub.outcome {
            Some(SubagentOutcome::Completed) | None => JobPhase::Completed,
            Some(SubagentOutcome::Aborted) => JobPhase::Aborted,
            Some(SubagentOutcome::Error) => JobPhase::Error,
        }
    }
}

fn status_label(sub: &SubagentConversationRecord, live_phase: Option<SessionPhase>) -> String {
    if sub.started_at.is_none() { return "available".to_owned() }
    if sub.is_running() {
        match live_phase {
            Some(SessionPhase::Compacting | SessionPhase::CompactingIdle) => "compacting".to_owned(),
            _ => "running".to_owned(),
        }
    } else {
        match sub.outcome {
            Some(SubagentOutcome::Completed) | None => "completed".to_owned(),
            Some(SubagentOutcome::Aborted) => "aborted".to_owned(),
            Some(SubagentOutcome::Error) => "error".to_owned(),
        }
    }
}

fn parse_agent_number(raw: &str) -> Result<u64, String> {
    let trimmed = raw.trim().trim_start_matches('#');
    let number: u64 = trimmed
        .parse()
        .map_err(|_| format!("{raw}: expected a subagent number"))?;
    if number == 0 {
        return Err("subagent numbers start at 1".to_owned());
    }
    Ok(number)
}

fn first_line_preview(prompt: &str) -> String {
    let line = prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("Subagent");
    line.chars().take(DESCRIPTION_CHARS).collect()
}

fn fallback_job_model() -> JobModel {
    JobModel {
        provider_id: String::new(),
        provider: String::new(),
        model: String::new(),
        effort: None,
        fast: false,
    }
}

fn elapsed_secs(now: Timestamp, then: Timestamp) -> u64 {
    let diff = now.as_millisecond().saturating_sub(then.as_millisecond());
    u64::try_from(diff / 1000).unwrap_or(0)
}

fn workflow_info_from(
    workflows: &super::workflows::ProjectWorkflows,
    workflow_id: &str,
) -> (Option<String>, Option<String>) {
    if let Some(reason) = &workflows.unavailable {
        return (None, Some(reason.clone()));
    }
    let Some(file) = workflows.get(workflow_id) else {
        return (
            None,
            Some("it is no longer in the project's .jush/workflows/".to_owned()),
        );
    };
    match &file.read {
        Ok(wf) if wf.pool => (Some(wf.name.clone()), None),
        Ok(wf) => (
            Some(wf.name.clone()),
            Some("its file no longer enables `pool: true`".to_owned()),
        ),
        Err(reason) => (None, Some(reason.clone())),
    }
}
