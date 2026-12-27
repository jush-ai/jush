//! Unified orchestration of independent subagent conversations.
//!
//! Every subagent is a first-class conversation (`conversations` row + own
//! SQLite database) linked to its origin via `subagent_conversations`. This
//! module implements [`jush_agent_tools::AgentCoordinator`] once on the user's
//! shard, handling:
//!
//! - `jush agent spawn`, `send`, `list`, `show`, `abort`, and `cwd`;
//! - UI stop-one / stop-all actions;
//! - automatic completion reporting and durable wake delivery when a subagent
//!   conversation rests;
//! - live child tracking so parent conversations remain non-idle and
//!   non-editable while their children work;
//! - `ConversationMetadata.subagents` and `ConversationMetadata.subagent`
//!   projection.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};

use jush_agent_server::{SetupFor, Wake};
use jush_agent_session::{EndedTurn, Execution, TurnOutcome};
use jush_agent_transcript::INTERRUPTED_CODE;
use jush_agent_tools::{
    AgentAborted, AgentCoordinator, AgentListRow, AgentRootSetup, AgentSent, AgentShown,
    AgentStarted, AgentToolSnapshot,
};
use jush_backend_database::StorageError;
use jush_backend_database::conversation_index::{ConversationRecord, ExecutionTarget};
use jush_backend_database::projects::{ProjectRecord, SetProjectPoolOutcome};
use jush_backend_database::Selection;
use jush_backend_database::subagent_conversations::ListedSubagent;
use jush_backend_database::subagent_conversations::{
    NewSubagentConversation, ReopenSubagent, SubagentConversationRecord, SubagentCreation,
    SubagentOutcome, SubagentSetupUpdate,
};
use jush_backend_database::tree::{self, SummaryFacts, Terminal};
use jush_backend_database::wakes::{PendingWake, WakeKind};
use jush_backend_device_access::{conversation_of, root_of};
use jush_backend_page_sync::Part;
use jush_conversation_lane_protocol::{JobModel, JobPhase};
use jush_device_interface::{Device as _, FileKind};
use jush_shared_gates::KeyedSerialGate;
use jush_shared_types::{
    AgentMessage, AgentMessageEvent, Block, BlockId, BoardCellValue, CompletionId,
    CompletionOutcome, ConversationBoard, ModelSelection, NodeId, QueuedMessage, Sender,
    SenderConversation, SessionPhase, Timestamp, ToolCallStatus,
    TurnId, UserContentBlock, WorkflowChoice, session_context_window,
};
use jush_web_api_protocol::conversations::{
    SubagentConversationSummary, SubagentCostEntry, SubagentIdentity,
};
use jush_web_api_protocol::ids::{ConversationId, DeviceId, ProjectId};
use jush_web_api_protocol::projects::{
    InitiatingWorkflowChoice, PoolAgentEntry, PoolHistory, PoolHistoryEntry, ProjectDto,
    ProjectPoolSummary, RunningWorkflowCount,
};
use futures_util::future::LocalBoxFuture;
use tokio_util::sync::CancellationToken;

use super::failure_waits::FailureLook;
use super::organize::{Delivery, delivered};
use super::runs_on::runs_on;
use crate::shard::Shard;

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
/// This struct holds only in-memory concurrency controls (in-flight `max_live`
/// admission, per-subagent and per-project serialization) and warm indices for
/// synchronous checks (`is_below`, live-children status, pool project status,
/// and parent metadata invalidation).
#[derive(Default)]
pub(crate) struct SubagentRuntime {
    /// Spawns/reopens that passed `max_live` and have not yet committed to SQLite.
    admitted: Cell<usize>,
    /// Serializes reopen, rest-end, and abort transitions per subagent conversation.
    serial: KeyedSerialGate<ConversationId>,
    /// Serializes project worker pool enable/switch/leave transitions per project.
    pool_switches: KeyedSerialGate<ProjectId>,
    /// Active `project_id -> pool_workflow_id` mirror hydrated on startup and
    /// updated on every pool transition or project deletion.
    active_pool_projects: RefCell<HashMap<ProjectId, String>>,
    /// Live pool workers `conversation_id -> project_id` for O(1) synchronous
    /// `Part::Projects` / Board metadata invalidation on phase changes.
    live_pool_workers: RefCell<HashMap<ConversationId, ProjectId>>,
    /// Known `parent_conversation_id -> child_conversation_ids` edges (live or ended)
    /// for synchronous `SessionRuntime::is_below`.
    links: RefCell<HashMap<ConversationId, HashSet<ConversationId>>>,
    /// `child_conversation_id -> (root_conversation_id, spawner_conversation_id)`
    /// for synchronous status propagation when a subagent tree changes phase.
    parents: RefCell<HashMap<ConversationId, (Option<ConversationId>, Option<ConversationId>)>>,
    /// Currently running non-pool subagents grouped by `root_conversation_id`.
    live_by_root: RefCell<HashMap<ConversationId, HashSet<ConversationId>>>,
    /// Currently running non-pool subagents grouped by `spawner_conversation_id`.
    live_by_spawner: RefCell<HashMap<ConversationId, HashSet<ConversationId>>>,
    /// Subagent conversations with a pending direct-user UI turn (Send/Retry/etc.)
    /// waiting for `phase_changed` to admit the turn.
    direct_turn_intents: RefCell<HashSet<ConversationId>>,
    /// Subagent conversations whose current running round was started directly
    /// by the user on `/chat/<id>` rather than by a spawner agent; their rest
    /// updates status without waking the spawner.
    direct_turns: RefCell<HashSet<ConversationId>>,
    /// Projects whose pages are about to be told of a change of the pool, so
    /// the changes until then are told as one.
    pool_marks: RefCell<HashSet<ProjectId>>,
    /// Running subagents whose configured profile is currently deleted or
    /// unavailable so they continue on their last resolved setup.
    profile_unavailable: RefCell<HashSet<ConversationId>>,
}

impl SubagentRuntime {
    /// Updates the in-memory active pool workflow mirror for `project_id`.
    pub(crate) fn set_active_pool_project(&self, project_id: ProjectId, workflow_id: Option<String>) {
        let mut map = self.active_pool_projects.borrow_mut();
        match workflow_id {
            Some(wf) => {
                map.insert(project_id, wf);
            }
            None => {
                map.remove(&project_id);
            }
        }
    }

    /// Whether `sub` belongs to a project's currently active worker pool.
    pub(crate) fn is_active_pool_subagent(&self, sub: &SubagentConversationRecord) -> bool {
        let (Some(pid), Some(wf)) = (&sub.project_id, &sub.workflow_id) else {
            return false;
        };
        self.active_pool_projects
            .borrow()
            .get(pid)
            .is_some_and(|active| active == wf)
    }

    /// Returns the owning project id if `id` is tracked as a live pool worker.
    pub(crate) fn pool_project_of(&self, id: &ConversationId) -> Option<ProjectId> {
        self.live_pool_workers.borrow().get(id).cloned()
    }

    /// Records static parent/child ancestry without modifying live sets.
    ///
    /// Read-only metadata projections call this so a stale snapshot read before
    /// an `.await` can never re-insert an ended subagent into the live sets.
    pub(crate) fn remember_ancestry(&self, sub: &SubagentConversationRecord) {
        self.parents.borrow_mut().insert(
            sub.conversation_id.clone(),
            (
                sub.root_conversation_id.clone(),
                sub.spawner_conversation_id.clone(),
            ),
        );
        if let Some(spawner) = &sub.spawner_conversation_id {
            self.remember_link(spawner, &sub.conversation_id);
        }
        if let Some(root) = &sub.root_conversation_id {
            self.remember_link(root, &sub.conversation_id);
        }
    }

    /// Replaces the entire active project pool map (used after project merges
    /// or deletions to reconcile runtime tracking with SQLite).
    pub(crate) fn replace_active_pool_projects(&self, map: HashMap<ProjectId, String>) {
        *self.active_pool_projects.borrow_mut() = map;
    }

    /// Clears all live sets prior to rebuilding them from SQLite.
    pub(crate) fn clear_live_sets(&self) {
        self.live_pool_workers.borrow_mut().clear();
        self.live_by_root.borrow_mut().clear();
        self.live_by_spawner.borrow_mut().clear();
    }

    /// Records parent/child relationships and live status for an authoritative
    /// state transition (`hydrate`, `spawn`, `reopen`, `end`, `abort`).
    ///
    /// Active pool workers are tracked in `live_pool_workers` rather than
    /// `live_by_root` so they never block top-level conversations from resting,
    /// editing, or archiving. `live_by_spawner` always records every live child
    /// so a pool worker that spawns another worker and ends its turn still
    /// waits for its child to finish (`has_live_children_sync`).
    pub(crate) fn remember_subagent(&self, sub: &SubagentConversationRecord) {
        self.remember_ancestry(sub);
        if sub.is_running() {
            if let Some(spawner) = &sub.spawner_conversation_id {
                self.live_by_spawner
                    .borrow_mut()
                    .entry(spawner.clone())
                    .or_default()
                    .insert(sub.conversation_id.clone());
            }
            if self.is_active_pool_subagent(sub) {
                self.remove_from_live_root(sub);
                if let Some(pid) = &sub.project_id {
                    self.live_pool_workers
                        .borrow_mut()
                        .insert(sub.conversation_id.clone(), pid.clone());
                }
            } else {
                self.live_pool_workers
                    .borrow_mut()
                    .remove(&sub.conversation_id);
                if let Some(root) = &sub.root_conversation_id {
                    self.live_by_root
                        .borrow_mut()
                        .entry(root.clone())
                        .or_default()
                        .insert(sub.conversation_id.clone());
                }
            }
        } else {
            self.mark_ended(sub);
        }
    }

    fn remove_from_live_root(&self, sub: &SubagentConversationRecord) {
        if let Some(root) = &sub.root_conversation_id {
            let mut map = self.live_by_root.borrow_mut();
            if let Some(set) = map.get_mut(root) {
                set.remove(&sub.conversation_id);
                if set.is_empty() {
                    map.remove(root);
                }
            }
        }
    }

    fn remove_from_blocking_live_sets(&self, sub: &SubagentConversationRecord) {
        self.remove_from_live_root(sub);
        if let Some(spawner) = &sub.spawner_conversation_id {
            let mut map = self.live_by_spawner.borrow_mut();
            if let Some(set) = map.get_mut(spawner) {
                set.remove(&sub.conversation_id);
                if set.is_empty() {
                    map.remove(spawner);
                }
            }
        }
    }

    /// Marks that a human UI frame on `/chat/<id>` is about to start a turn on `id`.
    pub(crate) fn mark_direct_turn_intent(&self, id: &ConversationId) {
        self.direct_turn_intents.borrow_mut().insert(id.clone());
    }

    /// Clears any pending direct-turn intent (used before agent/wake/schedule turns).
    pub(crate) fn clear_direct_turn_intent(&self, id: &ConversationId) {
        self.direct_turn_intents.borrow_mut().remove(id);
    }

    /// Consumes a pending direct-turn intent for `id`.
    pub(crate) fn take_direct_turn_intent(&self, id: &ConversationId) -> bool {
        self.direct_turn_intents.borrow_mut().remove(id)
    }

    /// Marks `id` as currently running a direct user turn.
    pub(crate) fn mark_direct_turn(&self, id: &ConversationId) {
        self.direct_turns.borrow_mut().insert(id.clone());
    }

    /// Clears any direct-turn marker for `id` (returning true if one was set).
    pub(crate) fn take_direct_turn(&self, id: &ConversationId) -> bool {
        self.direct_turns.borrow_mut().remove(id)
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

    /// Records a parent -> child edge for synchronous `is_below` checks.
    pub(crate) fn remember_link(&self, parent: &ConversationId, child: &ConversationId) {
        self.links
            .borrow_mut()
            .entry(parent.clone())
            .or_default()
            .insert(child.clone());
    }

    /// Removes `sub` from the in-memory live-child sets.
    pub(crate) fn mark_ended(&self, sub: &SubagentConversationRecord) {
        self.profile_unavailable
            .borrow_mut()
            .remove(&sub.conversation_id);
        self.live_pool_workers
            .borrow_mut()
            .remove(&sub.conversation_id);
        self.remove_from_blocking_live_sets(sub);
    }

    /// Removes a deleted subagent from all in-memory maps.
    pub(crate) fn forget(&self, id: &ConversationId) {
        self.live_pool_workers.borrow_mut().remove(id);
        if let Some((root, spawner)) = self.parents.borrow_mut().remove(id) {
            if let Some(root) = root {
                if let Some(set) = self.live_by_root.borrow_mut().get_mut(&root) {
                    set.remove(id);
                }
                if let Some(set) = self.links.borrow_mut().get_mut(&root) {
                    set.remove(id);
                }
            }
            if let Some(spawner) = spawner {
                if let Some(set) = self.live_by_spawner.borrow_mut().get_mut(&spawner) {
                    set.remove(id);
                }
                if let Some(set) = self.links.borrow_mut().get_mut(&spawner) {
                    set.remove(id);
                }
            }
        }
        self.links.borrow_mut().remove(id);
        self.live_by_root.borrow_mut().remove(id);
        self.live_by_spawner.borrow_mut().remove(id);
        self.direct_turns.borrow_mut().remove(id);
        self.direct_turn_intents.borrow_mut().remove(id);
        self.profile_unavailable.borrow_mut().remove(id);
    }

    /// Returns `(root_conversation_id, spawner_conversation_id)` if `id` is a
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
        let is_subagent = self.parents.borrow().contains_key(conversation)
            || self.live_pool_workers.borrow().contains_key(conversation);
        if is_subagent {
            return self
                .live_by_spawner
                .borrow()
                .get(conversation)
                .is_some_and(|set| !set.is_empty());
        }
        if self
            .live_by_root
            .borrow()
            .get(conversation)
            .is_some_and(|set| !set.is_empty())
        {
            return true;
        }
        let pool_workers = self.live_pool_workers.borrow();
        self.live_by_spawner
            .borrow()
            .get(conversation)
            .is_some_and(|set| set.iter().any(|child| !pool_workers.contains_key(child)))
    }

    /// Synchronous descendant check (`node` is below `parent`).
    pub(crate) fn is_below(&self, parent: &ConversationId, node: &ConversationId) -> bool {
        if parent == node {
            return false;
        }
        let links = self.links.borrow();
        let mut stack = vec![parent];
        let mut visited = HashSet::new();
        while let Some(current) = stack.pop() {
            if !visited.insert(current) {
                continue;
            }
            if let Some(children) = links.get(current) {
                if children.contains(node) {
                    return true;
                }
                for child in children {
                    stack.push(child);
                }
            }
        }
        false
    }
}

/// RAII guard holding one in-flight `max_live` slot while a subagent is being
/// created or reopened in SQLite.
struct LiveAdmitGuard {
    shard: Rc<Shard>,
}

impl LiveAdmitGuard {
    fn acquire(shard: Rc<Shard>) -> Self {
        let count = shard.subagents().admitted.get();
        shard.subagents().admitted.set(count + 1);
        Self { shard }
    }
}

impl Drop for LiveAdmitGuard {
    fn drop(&mut self) {
        let count = self.shard.subagents().admitted.get();
        self.shard.subagents().admitted.set(count.saturating_sub(1));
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
    fn root_setup<'a>(
        &'a self,
        root: &'a NodeId,
    ) -> LocalBoxFuture<'a, Result<Option<AgentRootSetup>, String>> {
        Box::pin(async move {
            let shard = self.shard()?;
            shard.subagent_root_setup(&conversation_of(root)).await
        })
    }

    fn spawn<'a>(
        &'a self,
        caller: &'a NodeId,
        started_by: Option<BlockId>,
        prompt: String,
        profile: Option<String>,
        description: Option<String>,
        cwd: Option<String>,
    ) -> LocalBoxFuture<'a, Result<AgentStarted, String>> {
        Box::pin(async move {
            let shard = self.shard()?;
            shard
                .spawn_subagent(
                    &conversation_of(caller),
                    started_by,
                    prompt,
                    profile,
                    description,
                    cwd,
                )
                .await
        })
    }

    fn send<'a>(
        &'a self,
        caller: &'a NodeId,
        started_by: Option<BlockId>,
        target: String,
        message: String,
        profile: Option<String>,
    ) -> LocalBoxFuture<'a, Result<AgentSent, String>> {
        Box::pin(async move {
            let shard = self.shard()?;
            shard
                .send_subagent(&conversation_of(caller), started_by, target, message, profile)
                .await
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
        targets: Vec<String>,
    ) -> LocalBoxFuture<'a, Result<Vec<AgentAborted>, String>> {
        Box::pin(async move {
            let shard = self.shard()?;
            shard
                .abort_subagents_by_caller(&conversation_of(caller), targets)
                .await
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

    fn abort_all_for_user<'a>(&'a self, root: &'a NodeId) -> LocalBoxFuture<'a, ()> {
        Box::pin(async move {
            if let Ok(shard) = self.shard() {
                shard.abort_all_subagents_for_user(&conversation_of(root)).await;
            }
        })
    }

    fn abort_one_for_user<'a>(
        &'a self,
        root: &'a NodeId,
        subagent_id: &'a NodeId,
    ) -> LocalBoxFuture<'a, ()> {
        Box::pin(async move {
            if let Ok(shard) = self.shard() {
                shard
                    .abort_one_subagent_for_user(
                        &conversation_of(root),
                        &conversation_of(subagent_id),
                    )
                    .await;
            }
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
    pub(crate) async fn hydrate_subagent_runtime(self: Rc<Self>) {
        let control = &self.services().control;
        if let Ok(projects) = control.projects(self.user().clone()).await {
            for project in projects {
                if !project.deleted && let Some(wf) = project.pool_workflow_id {
                    self.subagents().set_active_pool_project(project.id, Some(wf));
                }
            }
        }
        let Ok(live) = control
            .live_subagents_for_user(self.user().clone())
            .await
        else {
            return;
        };
        let mut roots = HashSet::new();
        let mut pool_projects = HashSet::new();
        for sub in live {
            if self.subagents().is_active_pool_subagent(&sub) {
                if let Some(pid) = &sub.project_id {
                    pool_projects.insert(pid.clone());
                }
            } else if let Some(root) = &sub.root_conversation_id {
                roots.insert(root.clone());
            }
            self.subagents().remember_subagent(&sub);
        }
        for root in roots {
            self.mark(Part::Conversation(root.clone()));
            self.mark(Part::Metadata(root));
        }
        if !pool_projects.is_empty() {
            self.mark(Part::Projects);
            self.mark(Part::ConversationOrder);
        }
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
        if record.subagent.is_some() {
            return Ok(EffectiveWorkflow::Conversation(record.workflow.clone()));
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
        if let Some(pool) = &record.pool {
            return Some(pool.project_id.clone());
        }
        if let Some(sub) = &record.subagent
            && let Some(project_id) = &sub.project_id
        {
            return Some(project_id.clone());
        }
        match &record.target {
            Selection::Project { project_id, .. } => Some(project_id.clone()),
            _ => None,
        }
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
        let works_since = sub.is_running().then_some(sub.started_at);
        let conv = control
            .conversation(id.clone())
            .await
            .map_err(|error| error.to_string())?;
        let model = conv.as_ref().and_then(|record| record.model.clone());
        let in_pool = conv.as_ref().is_some_and(|record| record.pool.is_some());
        let preamble = if in_pool {
            let dispatcher = match &sub.spawner_conversation_id {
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
            let spawner_number = match &sub.spawner_conversation_id {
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
            works_since,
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
        let is_subagent = control
            .subagent_conversation(id.clone())
            .await
            .ok()
            .flatten()
            .is_some();
        if is_subagent {
            return control
                .live_children_of_spawner(id.clone())
                .await
                .is_ok_and(|live| !live.is_empty());
        }
        if let Ok(live) = control.live_children_of_root(id.clone()).await
            && live.iter().any(|sub| !self.subagents().is_active_pool_subagent(sub))
        {
            return true;
        }
        if let Ok(live) = control.live_children_of_spawner(id.clone()).await
            && live.iter().any(|sub| !self.subagents().is_active_pool_subagent(sub))
        {
            return true;
        }
        false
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
            return control.pool_has_workers(project_id, workflow_id).await.unwrap_or(false);
        }
        let root_id = match control.subagent_conversation(id.clone()).await {
            Ok(Some(sub)) => sub.root_conversation_id.unwrap_or_else(|| id.clone()),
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
        started_by: Option<BlockId>,
        prompt: String,
        profile: Option<String>,
        description: Option<String>,
        cwd: Option<String>,
    ) -> Result<AgentStarted, String> {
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
        let running = control
            .running_subagent_count_for_user(self.user().clone())
            .await
            .map_err(|error| error.to_string())?;
        let in_flight = self.subagents().admitted.get();
        if let Some(limit) = max_live
            && running + in_flight >= limit
        {
            return Err(format!(
                "subagent limit ({limit}) reached; wait for a running subagent to finish or abort one first"
            ));
        }
        let _admit = LiveAdmitGuard::acquire(self.clone());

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
            spawner_conversation_id: caller.clone(),
            project_id,
            workflow_id,
            expected_pool_workflow: pool_scope.clone(),
            max_live,
            started_by_block_id: started_by,
            forked_from_number: None,
            profile: profile.clone(),
            can_spawn: setup.child.can_spawn_subagents,
            web_search: setup.child.web_search,
            context_limit: setup.child.context_limit.map(u64::from),
            instructions: setup.child.instructions.clone(),
        };
        // Hold the child's serial gate across DB creation and initial prompt
        // delivery so a concurrent pool switch cannot abort the committed row
        // before `open_and_send_subagent` wakes its tree.
        let _child_turn = self.subagents().serial.acquire(child_id.clone()).await;
        let sub = match control
            .create_subagent_conversation(new)
            .await
            .map_err(|error| error.to_string())?
        {
            SubagentCreation::Created(_conv, sub) => sub,
            SubagentCreation::SpawnerEnded => {
                return Err(
                    "this subagent has already ended and cannot spawn children".to_owned(),
                );
            }
            SubagentCreation::RootUnavailable => {
                return Err("the parent conversation no longer exists".to_owned());
            }
            SubagentCreation::PoolChanged => {
                return Err(
                    "the project's worker pool workflow changed before the worker started".to_owned(),
                );
            }
            SubagentCreation::LimitReached { limit, .. } => {
                return Err(format!(
                    "subagent limit ({limit}) reached; wait for a running subagent to finish or abort one first"
                ));
            }
        };
        self.subagents().clear_direct_turn_intent(&child_id);
        self.subagents().remember_subagent(&sub);
        drop(_admit);

        // Open child tree and queue its initial prompt.
        let sent = async {
            let prompt = self.carry_attachments(caller, &child_id, &prompt).await?;
            self.open_and_send_subagent(&child_id, queued_message(&prompt)).await
        };
        if let Err(error) = sent.await {
            let _ = control
                .end_subagent_conversation(
                    child_id.clone(),
                    SubagentOutcome::Error,
                    Some(error.clone()),
                )
                .await;
            self.subagents().mark_ended(&sub);
            self.notify_subagent_parents(&sub);
            return Err(error);
        }
        drop(_child_turn);

        self.notify_subagent_parents(&sub);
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
        started_by: Option<BlockId>,
        target: String,
        message: String,
        profile: Option<String>,
    ) -> Result<AgentSent, String> {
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
            let parent_id = sub
                .spawner_conversation_id
                .clone()
                .or(sub.root_conversation_id.clone())
                .ok_or_else(|| "this subagent has no parent conversation".to_owned())?;
            let parent_number = match control
                .subagent_conversation(parent_id.clone())
                .await
                .ok()
                .flatten()
            {
                Some(parent_sub) => parent_sub.number,
                None => 0,
            };
            let message = self.carry_attachments(caller, &parent_id, &message).await?;
            self.subagents().remember_link(&parent_id, caller);
            let receipt = self
                .send_agent_message(&parent_id, sender, message, started_by)
                .await?;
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

        let free = self.subagents().serial.try_acquire(child_id.clone());
        // Whoever holds its turn may be ending it, up to the notice its parent
        // gets, which the sender has not read then.
        let may_be_ending = target_sub.is_running() || free.is_none();
        let _turn = match free {
            Some(turn) => turn,
            None => self.subagents().serial.acquire(child_id.clone()).await,
        };
        let current_sub = control
            .subagent_conversation(child_id.clone())
            .await
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("subagent #{number} no longer exists"))?;

        // A message written before that neither undoes the stop nor hides the
        // failure.
        if may_be_ending {
            let ended = match current_sub.outcome {
                Some(SubagentOutcome::Aborted) => Some("was stopped"),
                Some(SubagentOutcome::Error) => Some("failed"),
                _ => None,
            };
            if let Some(ended) = ended {
                return Err(format!(
                    "agent {number} {ended} as your message came, which it did not take; send again to have it go on"
                ));
            }
        }

        if current_sub.is_running() {
            if profile.is_some() {
                return Err(format!(
                    "subagent #{number} is currently running; wait for it to finish before switching its profile"
                ));
            }
            let message = self.carry_attachments(caller, &child_id, &message).await?;
            // An agent sending into a running subagent expects a completion report when it settles.
            self.subagents().clear_direct_turn_intent(&child_id);
            self.subagents().take_direct_turn(&child_id);
            // Agent 0 is its own parent to it: another conversation, such as a
            // pool's peer or its parent's parent, says which it is.
            if caller_sub.is_none() && current_sub.spawner_conversation_id.as_ref() != Some(caller) {
                sender.conversation = Some(SenderConversation {
                    id: root_of(caller),
                    title: caller_record.title.clone(),
                    wakes: false,
                });
            }
            // A running turn takes it at its next step, where a queued
            // message would wait for the turn's end.
            let receipt = self
                .send_agent_message(&child_id, sender, message, started_by)
                .await?;
            let stdout = match receipt.waits_until {
                Some(until) => format!("{}\n", delivered(&format!("subagent #{number}"), until)),
                None => format!("Message sent to subagent #{number}.\n"),
            };
            return Ok(AgentSent {
                number,
                reopened: false,
                stdout,
            });
        }

        // Ended -> reopen for a new round (spawner only outside pool mode; any
        // peer in the project pool may reopen any ended pool worker). After
        // leaving pool mode, a worker that was last reopened by a peer top-level
        // conversation returns to its `root_conversation_id`, so the root may
        // continue it whenever its previous spawner was not a subagent.
        if pool_scope.is_none() && current_sub.spawner_conversation_id.as_ref() != Some(caller) {
            let root_owns_after_pool = caller_sub.is_none()
                && current_sub.root_conversation_id.as_ref() == Some(caller)
                && match &current_sub.spawner_conversation_id {
                    Some(spawner) => control
                        .subagent_conversation(spawner.clone())
                        .await
                        .map_err(|error| error.to_string())?
                        .is_none(),
                    None => true,
                };
            if !root_owns_after_pool {
                return Err(format!(
                    "agent {number} has ended; only its parent can go on with it"
                ));
            }
        }
        // Recheck that a subagent spawner itself has not been aborted meanwhile.
        if caller_sub.is_some() {
            let caller_now = control
                .subagent_conversation(caller.clone())
                .await
                .map_err(|error| error.to_string())?;
            if !caller_now.is_some_and(|sub| sub.is_running()) {
                return Err("this subagent has already ended and cannot reopen children".to_owned());
            }
        }

        let root_id = if pool_scope.is_some() {
            caller.clone()
        } else {
            caller_sub
                .as_ref()
                .and_then(|sub| sub.root_conversation_id.clone())
                .unwrap_or_else(|| caller.clone())
        };
        let caller_model = self.current_model_of(caller, &caller_record).await?;
        let (parent_context_limit, parent_instructions, parent_web_search) = match &caller_sub {
            Some(sub) => (
                sub.context_limit.and_then(|v| u32::try_from(v).ok()),
                sub.instructions.clone(),
                sub.web_search,
            ),
            None => (None, None, true),
        };
        let requested_profile = profile
            .as_deref()
            .or(current_sub.profile.as_deref());
        let setup = self
            .agent()
            .resolve_spawn_setup(
                &root_of(&root_id),
                caller_model,
                parent_context_limit,
                parent_instructions,
                parent_web_search,
                requested_profile,
                SetupFor::Reopen,
            )
            .await?;

        let running = control
            .running_subagent_count_for_user(self.user().clone())
            .await
            .map_err(|error| error.to_string())?;
        let in_flight = self.subagents().admitted.get();
        if let Some(max_live) = setup.limits.max_live
            && running + in_flight >= max_live.get() as usize
        {
            return Err(format!(
                "subagent limit ({max_live}) reached; wait for a running subagent to finish or abort one first"
            ));
        }
        let _admit = LiveAdmitGuard::acquire(self.clone());
        let expected_pool = match &pool_scope {
            Some((pid, wf)) => Some((pid.clone(), Some(wf.clone()))),
            None => current_sub.project_id.clone().map(|pid| (pid, None)),
        };
        let message = self.carry_attachments(caller, &child_id, &message).await?;

        let reopened = match control
            .reopen_subagent_conversation(
                child_id.clone(),
                SubagentSetupUpdate {
                    profile: requested_profile.map(str::to_owned),
                    can_spawn: setup.child.can_spawn_subagents,
                    web_search: setup.child.web_search,
                    context_limit: setup.child.context_limit.map(u64::from),
                    instructions: setup.child.instructions.clone(),
                    model: Some(setup.child.model.clone()),
                    spawner_conversation_id: Some(caller.clone()),
                    started_by_block_id: started_by,
                    expected_pool,
                    began: None,
                },
            )
            .await
            .map_err(|error| error.to_string())?
        {
            ReopenSubagent::Reopened(sub) => sub,
            ReopenSubagent::NotEnded => {
                return Err(format!("subagent #{number} is already running"));
            }
            ReopenSubagent::PoolChanged => {
                return Err(
                    "the project's worker pool workflow changed before the worker reopened".to_owned(),
                );
            }
        };
        self.subagents().clear_direct_turn_intent(&child_id);
        self.subagents().take_direct_turn(&child_id);
        self.subagents().set_profile_unavailable(&child_id, false);
        self.subagents().remember_subagent(&reopened);
        // Those of a stopped one wake it again.
        self.schedules_changed(&child_id);
        drop(_admit);

        // Apply model/setup refresh if tree is already open, then send the message.
        let child_root = root_of(&child_id);
        if self.agent().tree(&child_root).is_some() {
            if let Ok(Some(switch)) = self
                .agent()
                .prepare_switch(&child_root, setup.child.model.clone())
                .await
            {
                self.agent().switch_model(&child_root, switch).await;
            }
            let _ = self.agent().adopt_tree_commands(&child_root).await;
        }
        let queued = queued_message(&message);
        if let Err(error) = self.open_and_send_subagent(&child_id, queued).await {
            let _ = control
                .end_subagent_conversation(
                    child_id.clone(),
                    SubagentOutcome::Error,
                    Some(error.clone()),
                )
                .await;
            self.subagents().mark_ended(&reopened);
            self.notify_subagent_parents(&reopened);
            return Err(error);
        }
        drop(_turn);

        self.notify_subagent_parents(&reopened);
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
        let rows = match effective {
            EffectiveWorkflow::ProjectPool {
                project_id,
                workflow_id,
                ..
            } => control
                .subagents_for_project_workflow(project_id, workflow_id)
                .await
                .map_err(|error| error.to_string())?,
            EffectiveWorkflow::Conversation(_) => {
                let root_id = match control
                    .subagent_conversation(caller.clone())
                    .await
                    .map_err(|error| error.to_string())?
                {
                    Some(sub) => sub.root_conversation_id.unwrap_or_else(|| caller.clone()),
                    None => caller.clone(),
                };
                control
                    .subagents_of_root(root_id)
                    .await
                    .map_err(|error| error.to_string())?
            }
        };
        let number_by_id: HashMap<ConversationId, u64> = rows
            .iter()
            .map(|row| (row.subagent.conversation_id.clone(), row.subagent.number))
            .collect();
        let filtered: Vec<ListedSubagent> = rows
            .into_iter()
            .filter(|row| all || row.subagent.is_running())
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
            let (execution, elapsed_secs_opt, idle_secs_opt) = if sub.is_running() {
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
                    None => (Execution::Waiting, sub.started_at),
                };
                (
                    Some(exec.as_str().to_owned()),
                    Some(elapsed_secs(now, sub.started_at)),
                    Some(elapsed_secs(now, last_event)),
                )
            } else {
                (None, None, None)
            };
            let spawner_number = sub
                .spawner_conversation_id
                .as_ref()
                .map(|id| number_by_id.get(id).copied().unwrap_or(0));
            let profile_unavailable = sub.is_running()
                && self.subagents().is_profile_unavailable(&sub.conversation_id);
            out.push(AgentListRow {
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
        let parent = match &sub.spawner_conversation_id {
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
        ) = if is_live {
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
                    sub.started_at,
                    sub.started_at,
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
                Some(elapsed_secs(now, sub.started_at)),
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

        Ok(AgentShown {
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
            round: sub.round,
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

    /// Aborts one or more subagents requested via `jush agent abort`.
    /// Outside pool mode, only the spawning session may abort its own running
    /// children; inside project worker pool mode, any conversation or worker in
    /// the project may abort any other running worker in the pool.
    async fn abort_subagents_by_caller(
        &self,
        caller: &ConversationId,
        targets: Vec<String>,
    ) -> Result<Vec<AgentAborted>, String> {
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
        let mut ids = Vec::with_capacity(targets.len());
        for target in targets {
            let (sub, _) = match self
                .resolve_agent_target(caller, &caller_sub, &pool_scope, &target)
                .await
            {
                Ok(found) => found,
                Err(_) if pool_scope.is_none() => {
                    return Err("not one of your running children".to_owned());
                }
                Err(err) => return Err(err),
            };
            if sub.conversation_id == *caller {
                return Err("cannot abort yourself".to_owned());
            }
            if !sub.is_running() {
                return Err(if pool_scope.is_some() {
                    format!("worker #{} is not running", sub.number)
                } else {
                    "not one of your running children".to_owned()
                });
            }
            if pool_scope.is_none() && sub.spawner_conversation_id.as_ref() != Some(caller) {
                return Err("not one of your running children".to_owned());
            }
            ids.push(sub.conversation_id);
        }
        let mut aborted = Vec::new();
        for child_id in ids {
            if let Some(done) = self.abort_subagent(&child_id, false).await? {
                aborted.push(done);
            }
        }
        Ok(aborted)
    }

    /// Resolves a target string (`1`, `#1`, or a conversation id in pool mode)
    /// against `caller`'s active scope.
    async fn resolve_agent_target(
        &self,
        caller: &ConversationId,
        caller_sub: &Option<SubagentConversationRecord>,
        pool_scope: &Option<(ProjectId, String)>,
        target: &str,
    ) -> Result<(SubagentConversationRecord, ConversationRecord), String> {
        let control = &self.services().control;
        if let Some((project_id, workflow_id)) = pool_scope {
            let trimmed = target.trim();
            if let Ok(number) = parse_agent_number(trimmed) {
                return control
                    .subagent_by_project_workflow_number(
                        project_id.clone(),
                        workflow_id.clone(),
                        number,
                    )
                    .await
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| format!("no worker #{number} in this project's pool"));
            }
            if let Ok(cid) = ConversationId::try_from(trimmed) {
                return control
                    .subagent_by_project_workflow_id(project_id.clone(), workflow_id.clone(), cid)
                    .await
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| format!("no worker {trimmed} in this project's pool"));
            }
            return Err(format!("invalid worker id '{trimmed}'"));
        }
        let number = parse_agent_number(target)?;
        let root_id = caller_sub
            .as_ref()
            .and_then(|sub| sub.root_conversation_id.clone())
            .unwrap_or_else(|| caller.clone());
        control
            .subagent_by_root_number(root_id, number)
            .await
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("no subagent #{number} in this conversation"))
    }

    /// Stops all live subagents below `owner` (top-level conversation or middle
    /// subagent) for a UI Stop All action.
    pub(crate) async fn abort_all_subagents_for_user(&self, owner: &ConversationId) {
        let Ok(descendants) = self.descendant_subagents_of(owner).await else {
            return;
        };
        // Abort direct live children first (cascading to their subtrees), then
        // any remaining live descendants whose intermediate spawner had ended.
        let mut direct = Vec::new();
        let mut rest = Vec::new();
        for ListedSubagent { subagent: sub, .. } in descendants {
            if !sub.is_running() {
                continue;
            }
            if sub.spawner_conversation_id.as_ref() == Some(owner) {
                direct.push(sub.conversation_id);
            } else {
                rest.push(sub.conversation_id);
            }
        }
        for child_id in direct {
            let _ = self.abort_subagent(&child_id, true).await;
        }
        for child_id in rest {
            let _ = self.abort_subagent(&child_id, true).await;
        }
    }

    /// Stops one live subagent below `owner` (top-level conversation or middle
    /// subagent) for a UI Stop action.
    pub(crate) async fn abort_one_subagent_for_user(
        &self,
        owner: &ConversationId,
        subagent_id: &ConversationId,
    ) {
        let Ok(descendants) = self.descendant_subagents_of(owner).await else {
            return;
        };
        if !descendants
            .iter()
            .any(|row| row.subagent.conversation_id == *subagent_id)
        {
            return;
        }
        let _ = self.abort_subagent(subagent_id, true).await;
    }

    /// Returns all subagent rows below `owner` (all subagents of `owner` when
    /// `owner` is a top-level conversation, or all descendants spawned under
    /// `owner` when `owner` is itself a middle subagent).
    async fn descendant_subagents_of(
        &self,
        owner: &ConversationId,
    ) -> Result<Vec<ListedSubagent>, StorageError> {
        let control = &self.services().control;
        let Some(owner_sub) = control.subagent_conversation(owner.clone()).await? else {
            return control.subagents_of_root(owner.clone()).await;
        };
        // Fast path: leaf subagents have no direct children.
        let direct = control.subagents_of_spawner(owner.clone()).await?;
        if direct.is_empty() {
            return Ok(Vec::new());
        }
        let Some(root_id) = owner_sub.root_conversation_id else {
            return Ok(direct);
        };
        let all = control.subagents_of_root(root_id).await?;
        let spawner_by_id: HashMap<ConversationId, Option<ConversationId>> = all
            .iter()
            .map(|row| {
                (
                    row.subagent.conversation_id.clone(),
                    row.subagent.spawner_conversation_id.clone(),
                )
            })
            .collect();
        let filtered = all
            .into_iter()
            .filter(|row| {
                let mut cursor = row.subagent.spawner_conversation_id.as_ref();
                let mut seen = HashSet::new();
                while let Some(spawner) = cursor {
                    if spawner == owner {
                        return true;
                    }
                    if !seen.insert(spawner) {
                        break;
                    }
                    cursor = spawner_by_id.get(spawner).and_then(|s| s.as_ref());
                }
                false
            })
            .collect();
        Ok(filtered)
    }

    /// Aborts a single running subagent conversation and recursively aborts
    /// any live children it spawned.
    pub(crate) fn abort_subagent<'a>(
        &'a self,
        child_id: &'a ConversationId,
        notify_parent: bool,
    ) -> LocalBoxFuture<'a, Result<Option<AgentAborted>, String>> {
        Box::pin(async move {
            let _turn = self.subagents().serial.acquire(child_id.clone()).await;
            let _ = self.subagents().take_direct_turn_intent(child_id);
            let control = &self.services().control;
            let Some(ended) = control
                .end_subagent_conversation(child_id.clone(), SubagentOutcome::Aborted, None)
                .await
                .map_err(|error| error.to_string())?
            else {
                return Ok(None);
            };
            // One a shutdown interrupted that waits to be resumed stays
            // stopped.
            control
                .take_interrupted_turn(child_id.clone())
                .await
                .map_err(|error| error.to_string())?;
            let was_pool_worker = self.subagents().is_active_pool_subagent(&ended);
            self.note_subagent_ended(&ended).await;
            self.agent()
                .abort_root_completely(&root_of(child_id))
                .await;

            // Outside flat pool mode, cascade-stop any live children spawned by
            // this subagent silently. In pool mode, workers are flat peers.
            if !was_pool_worker
                && let Ok(grandchildren) = control.live_children_of_spawner(child_id.clone()).await
            {
                for grand in grandchildren {
                    let _ = self.abort_subagent(&grand.conversation_id, false).await;
                }
            }

            self.notify_subagent_parents(&ended);
            if notify_parent {
                self.deliver_subagent_completion(&ended, String::new()).await;
            } else if let Some(spawner) = &ended.spawner_conversation_id {
                self.settle_parent_if_waiting(spawner);
            }
            Ok(Some(AgentAborted {
                number: ended.number,
                conversation_id: child_id.to_string(),
            }))
        })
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

    /// Called when a subagent conversation's root rests after a turn and has no
    /// live children of its own: transitions `subagent_conversations` to ended
    /// and delivers the completion report to its spawner.
    pub(crate) fn on_subagent_rest(
        &self,
        child_id: ConversationId,
        last: EndedTurn,
        error: Option<String>,
    ) {
        let shard = self.this();
        self.tasks().spawn_local(async move {
            let _turn = shard.subagents().serial.acquire(child_id.clone()).await;
            let control = &shard.services().control;
            let Ok(Some(sub)) = control.subagent_conversation(child_id.clone()).await else {
                return;
            };
            if !sub.is_running() {
                return;
            }
            // A failed turn that goes on with what it took is no end.
            if last.outcome == TurnOutcome::Failed
                && shard.look_at_failure(&child_id).await == FailureLook::GoesOn
            {
                return;
            }
            // If reopened or a new turn started while waiting for the lock, stay live.
            if let Some(tree) = shard.agent().tree(&root_of(&child_id))
                && tree.is_running()
            {
                return;
            }
            if shard.has_live_children(&child_id).await {
                return;
            }

            let outcome = match last.outcome {
                TurnOutcome::Answered => SubagentOutcome::Completed,
                TurnOutcome::Failed => SubagentOutcome::Error,
                TurnOutcome::Stopped => SubagentOutcome::Aborted,
            };
            let written = shard
                .read_subagent_written(&child_id, sub.started_at)
                .await;
            let Ok(Some(ended)) = control
                .end_subagent_conversation(child_id.clone(), outcome, error)
                .await
            else {
                return;
            };
            shard.note_subagent_ended(&ended).await;
            shard.end_services_of(&child_id);
            shard.notify_subagent_parents(&ended);
            let direct = shard.subagents().take_direct_turn(&child_id);
            if direct {
                if let Some(spawner) = &ended.spawner_conversation_id {
                    shard.settle_parent_if_waiting(spawner);
                }
            } else {
                shard.deliver_subagent_completion(&ended, written).await;
                if let Some(spawner) = &ended.spawner_conversation_id {
                    shard.settle_parent_if_waiting(spawner);
                }
            }
        });
    }

    /// Reopens an ended subagent conversation after `agent-server` has actually
    /// admitted a running turn (`phase_changed` -> `tree.is_running()`).
    ///
    /// This single hook covers every turn-starting path uniformly: direct UI
    /// `Send`, `SendSaved`, `Retry`, `Resume`, `Regenerate`, `Edit`, `wake_agent`
    /// (`conversation send`, `send parent`), schedules, and failed-turn
    /// auto-resume — without prematurely reopening a send that the session refuses.
    pub(crate) fn ensure_subagent_reopened_for_running_turn(&self, child_id: ConversationId) {
        let direct_intent = self.subagents().take_direct_turn_intent(&child_id);
        let began = self.services().clock.now();
        let shard = self.this();
        self.tasks().spawn_local(async move {
            let _turn = shard.subagents().serial.acquire(child_id.clone()).await;
            let control = &shard.services().control;
            let Ok(Some(current)) = control.subagent_conversation(child_id.clone()).await else {
                return;
            };
            if current.is_running() {
                return;
            }
            // Only a turn that still goes on reopens the subagent: the one
            // this was called for may have settled while we waited, or been
            // stopped by the abort that ended the subagent, whose tree runs
            // until that turn's end is saved.
            if !shard
                .agent()
                .tree(&root_of(&child_id))
                .is_some_and(|tree| tree.root().session().status().turn_goes_on)
            {
                return;
            }
            let model = control
                .conversation(child_id.clone())
                .await
                .ok()
                .flatten()
                .and_then(|rec| rec.model);
            let update = SubagentSetupUpdate {
                profile: current.profile.clone(),
                can_spawn: current.can_spawn,
                web_search: current.web_search,
                context_limit: current.context_limit,
                instructions: current.instructions.clone(),
                model,
                spawner_conversation_id: None,
                started_by_block_id: None,
                expected_pool: None,
                began: Some(began),
            };
            if let Ok(ReopenSubagent::Reopened(reopened)) = control
                .reopen_subagent_conversation(child_id.clone(), update)
                .await
            {
                if direct_intent {
                    shard.subagents().mark_direct_turn(&child_id);
                } else {
                    shard.subagents().take_direct_turn(&child_id);
                }
                shard.subagents().remember_subagent(&reopened);
                // Those of a stopped one wake it again.
                shard.schedules_changed(&child_id);
                shard.notify_subagent_parents(&reopened);
            }
        });
    }

    /// Re-evaluates all running subagents under `root_id` after a workflow
    /// switch, workflow file change, or user profile change, updating their
    /// stored setup, live model, commands, and `profile_unavailable` state.
    pub(crate) async fn refresh_live_subagent_profiles(&self, root_id: &ConversationId) {
        let control = &self.services().control;
        // A rootless pool worker whose own conversation received a workflow
        // watch event refreshes itself directly.
        if let Ok(Some(own)) = control.subagent_conversation(root_id.clone()).await
            && own.is_running()
            && own.root_conversation_id.is_none()
        {
            self.refresh_rootless_pool_worker(&own).await;
            return;
        }
        let Ok(live) = control.live_children_of_root(root_id.clone()).await else {
            return;
        };
        if live.is_empty() {
            return;
        }
        let Ok(Some(root_record)) = control.conversation(root_id.clone()).await else {
            return;
        };
        let Ok(root_model) = self.current_model_of(root_id, &root_record).await else {
            return;
        };

        // Order parents before children so inherited setups propagate top-down.
        let mut by_id: HashMap<ConversationId, SubagentConversationRecord> = live
            .into_iter()
            .map(|sub| (sub.conversation_id.clone(), sub))
            .collect();
        let mut ordered: Vec<SubagentConversationRecord> = Vec::with_capacity(by_id.len());
        let mut resolved_ids: HashSet<ConversationId> = HashSet::new();
        resolved_ids.insert(root_id.clone());
        while !by_id.is_empty() {
            let ready: Vec<ConversationId> = by_id
                .iter()
                .filter(|(_, sub)| {
                    sub.spawner_conversation_id
                        .as_ref()
                        .is_none_or(|spawner| !by_id.contains_key(spawner) || resolved_ids.contains(spawner))
                })
                .map(|(id, _)| id.clone())
                .collect();
            if ready.is_empty() {
                ordered.extend(by_id.into_values());
                break;
            }
            for id in ready {
                if let Some(sub) = by_id.remove(&id) {
                    resolved_ids.insert(id);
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
                model: root_model,
                context_limit: None,
                instructions: None,
                web_search: true,
            },
        );

        for sub in ordered {
            let Ok(Some(conv)) = control.conversation(sub.conversation_id.clone()).await else {
                continue;
            };
            let spawner_id = sub
                .spawner_conversation_id
                .clone()
                .unwrap_or_else(|| root_id.clone());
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
                        .or_else(|| conv.model.clone()),
                    _ => conv.model.clone(),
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
            match resolved {
                Err(_) => {
                    self.subagents()
                        .set_profile_unavailable(&sub.conversation_id, true);
                    let fallback_model = conv.model.clone().unwrap_or_else(|| parent.model.clone());
                    parent_states.insert(
                        sub.conversation_id.clone(),
                        ParentState {
                            model: fallback_model,
                            context_limit: sub.context_limit.and_then(|v| u32::try_from(v).ok()),
                            instructions: sub.instructions.clone(),
                            web_search: sub.web_search,
                        },
                    );
                    self.notify_subagent_parents(&sub);
                }
                Ok(setup) => {
                    self.subagents()
                        .set_profile_unavailable(&sub.conversation_id, false);
                    let new_limit = setup.child.context_limit.map(u64::from);
                    let changed = sub.can_spawn != setup.child.can_spawn_subagents
                        || sub.web_search != setup.child.web_search
                        || sub.context_limit != new_limit
                        || sub.instructions != setup.child.instructions
                        || conv.model.as_ref() != Some(&setup.child.model);
                    if changed {
                        let update = SubagentSetupUpdate {
                            profile: sub.profile.clone(),
                            can_spawn: setup.child.can_spawn_subagents,
                            web_search: setup.child.web_search,
                            context_limit: new_limit,
                            instructions: setup.child.instructions.clone(),
                            model: Some(setup.child.model.clone()),
                            spawner_conversation_id: None,
                            started_by_block_id: None,
                            expected_pool: None,
                            began: None,
                        };
                        let _ = control
                            .update_subagent_setup(sub.conversation_id.clone(), update)
                            .await;
                        let child_root = root_of(&sub.conversation_id);
                        if self.agent().tree(&child_root).is_some() {
                            if conv.model.as_ref() != Some(&setup.child.model)
                                && let Ok(Some(switch)) = self
                                    .agent()
                                    .prepare_switch(&child_root, setup.child.model.clone())
                                    .await
                            {
                                self.agent().switch_model(&child_root, switch).await;
                            }
                            let _ = self.agent().adopt_tree_commands(&child_root).await;
                        }
                    }
                    parent_states.insert(
                        sub.conversation_id.clone(),
                        ParentState {
                            model: setup.child.model,
                            context_limit: setup.child.context_limit,
                            instructions: setup.child.instructions,
                            web_search: setup.child.web_search,
                        },
                    );
                    self.notify_subagent_parents(&sub);
                }
            }
        }
    }

    /// Re-evaluates all running subagents across all roots (and any rootless
    /// pool workers whose originating root was deleted) for this user when
    /// user-level profiles or project workflows change.
    pub(crate) async fn refresh_all_live_subagent_profiles(&self) {
        let control = &self.services().control;
        let Ok(live) = control
            .live_subagents_for_user(self.user().clone())
            .await
        else {
            return;
        };
        let mut roots: HashSet<ConversationId> = HashSet::new();
        let mut rootless: Vec<SubagentConversationRecord> = Vec::new();
        for sub in live {
            if let Some(root_id) = sub.root_conversation_id {
                roots.insert(root_id);
            } else {
                rootless.push(sub);
            }
        }
        for root_id in roots {
            self.refresh_live_subagent_profiles(&root_id).await;
        }
        for sub in rootless {
            self.refresh_rootless_pool_worker(&sub).await;
        }
    }

    async fn refresh_rootless_pool_worker(&self, sub: &SubagentConversationRecord) {
        let control = &self.services().control;
        let Ok(Some(conv)) = control.conversation(sub.conversation_id.clone()).await else {
            return;
        };
        let Some(base_model) = conv.model.clone() else {
            return;
        };
        let resolved = self
            .agent()
            .resolve_spawn_setup(
                &root_of(&sub.conversation_id),
                base_model,
                None,
                None,
                true,
                sub.profile.as_deref(),
                SetupFor::Reopen,
            )
            .await;
        match resolved {
            Err(_) => {
                self.subagents()
                    .set_profile_unavailable(&sub.conversation_id, true);
                self.notify_subagent_parents(sub);
            }
            Ok(setup) => {
                self.subagents()
                    .set_profile_unavailable(&sub.conversation_id, false);
                let new_limit = setup.child.context_limit.map(u64::from);
                let changed = sub.can_spawn != setup.child.can_spawn_subagents
                    || sub.web_search != setup.child.web_search
                    || sub.context_limit != new_limit
                    || sub.instructions != setup.child.instructions
                    || conv.model.as_ref() != Some(&setup.child.model);
                if changed {
                    let update = SubagentSetupUpdate {
                        profile: sub.profile.clone(),
                        can_spawn: setup.child.can_spawn_subagents,
                        web_search: setup.child.web_search,
                        context_limit: new_limit,
                        instructions: setup.child.instructions.clone(),
                        model: Some(setup.child.model.clone()),
                        spawner_conversation_id: None,
                        started_by_block_id: None,
                        expected_pool: None,
                        began: None,
                    };
                    let _ = control
                        .update_subagent_setup(sub.conversation_id.clone(), update)
                        .await;
                    let child_root = root_of(&sub.conversation_id);
                    if self.agent().tree(&child_root).is_some() {
                        if let Ok(Some(switch)) = self
                            .agent()
                            .prepare_switch(&child_root, setup.child.model.clone())
                            .await
                        {
                            self.agent().switch_model(&child_root, switch).await;
                        }
                        let _ = self.agent().adopt_tree_commands(&child_root).await;
                    }
                    self.notify_subagent_parents(sub);
                }
            }
        }
    }

    /// Persists and delivers the completion report for an ended subagent to its
    /// spawner (walking up to root if the direct spawner has ended/gone).
    async fn deliver_subagent_completion(
        &self,
        ended: &SubagentConversationRecord,
        written: String,
    ) {
        let Some(recipient_conv) = self.completion_recipient(ended).await else {
            return;
        };
        let control = &self.services().control;
        let child_title = control
            .conversation(ended.conversation_id.clone())
            .await
            .ok()
            .flatten()
            .and_then(|record| record.title)
            .unwrap_or_default();
        let child_root = root_of(&ended.conversation_id);
        let completion_id = CompletionId {
            child: child_root.clone(),
            round: ended.round,
        };
        let (outcome, failure) = match ended.outcome {
            Some(SubagentOutcome::Completed) | None => (CompletionOutcome::Completed, None),
            Some(SubagentOutcome::Aborted) => (CompletionOutcome::Aborted, None),
            Some(SubagentOutcome::Error) => (CompletionOutcome::Failed, ended.error.as_deref()),
        };
        let content = std::iter::once(written.as_str())
            .chain(failure)
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        let content = self
            .carry_attachments_of_notice(&ended.conversation_id, &recipient_conv, content)
            .await;
        let notice = AgentMessage {
            id: completion_id.block_id(),
            sender: Some(Sender {
                id: child_root,
                number: ended.number,
                description: child_title,
                round: ended.round,
                conversation: None,
            }),
            recipient_id: root_of(&recipient_conv),
            timestamp: ended.ended_at.unwrap_or_else(|| self.services().clock.now()),
            content,
            event: AgentMessageEvent::Completion { outcome },
            origin: ended.started_by_block_id.clone(),
        };
        self.subagents()
            .remember_link(&recipient_conv, &ended.conversation_id);
        let wake = PendingWake {
            recipient: ended.conversation_id.clone(),
            message: notice.id.clone(),
            recipient_node: None,
            sender: recipient_conv.clone(),
            sender_node: root_of(&recipient_conv),
            notice: Some(notice.clone()),
            kind: WakeKind::Subagent,
        };
        if let Err(error) = control.keep_wake(wake.clone()).await {
            tracing::warn!(
                event = "subagent.wake_not_kept",
                subagent = %ended.conversation_id,
                to = %recipient_conv,
                %error,
                "could not persist subagent completion wake; delivering directly"
            );
        }
        self.deliver_wake(&wake, notice).await;
    }

    /// Resolves which ancestor conversation should receive `ended`'s completion
    /// notice: its direct spawner if still present/active, else its root.
    async fn completion_recipient(
        &self,
        ended: &SubagentConversationRecord,
    ) -> Option<ConversationId> {
        let control = &self.services().control;
        let mut current = ended.spawner_conversation_id.clone();
        let mut seen = HashSet::new();
        while let Some(candidate) = current {
            if !seen.insert(candidate.clone()) {
                break;
            }
            // If candidate is a top-level conversation, deliver to it.
            match control.subagent_conversation(candidate.clone()).await {
                Ok(None) => return Some(candidate),
                Ok(Some(parent_sub)) => {
                    if parent_sub.is_running() {
                        return Some(candidate);
                    }
                    // A stopped/ended intermediate subagent escalates to its parent.
                    current = parent_sub
                        .spawner_conversation_id
                        .or(parent_sub.root_conversation_id);
                }
                Err(_) => return Some(candidate),
            }
        }
        ended.root_conversation_id.clone()
    }

    /// Re-checks whether `parent` (which may have been waiting for its children
    /// to finish before settling) should now settle — including an intermediate
    /// subagent whose in-memory tree was evicted while waiting on its children.
    fn settle_parent_if_waiting(&self, parent: &ConversationId) {
        if self.subagents().has_live_children_sync(parent) {
            return;
        }
        if self.agent().tree(&root_of(parent)).is_some() {
            self.follow_turn_end(parent);
        }
        // If `parent` is itself a running middle subagent whose tree was
        // evicted (or not tracked in `notifications.working` after a restart),
        // settle it directly once its last child ends.
        self.settle_rested_subagent(parent.clone());
    }

    /// Whether the subagent `id` itself works or waits for a command. An open
    /// tree knows which commands it waits for; one that is closed keeps only
    /// that some run.
    async fn subagent_works(&self, id: &ConversationId) -> bool {
        match self.agent().tree(&root_of(id)) {
            Some(tree) => tree.is_running(),
            None => self
                .services()
                .conversations
                .read(id, tree::has_running_commands)
                .await
                .ok()
                .flatten()
                .unwrap_or(false),
        }
    }

    /// Settles the subagent `id`, whose tree a returning device opened, when
    /// nothing is left of its work but services, as after a crash during its
    /// turn. One whose turn the shutdown interrupted is its resume's to settle
    /// (`restart_resume.rs`).
    pub(crate) async fn settle_adopted_subagent(&self, id: &ConversationId) {
        let waits = self
            .agent()
            .tree(&root_of(id))
            .is_none_or(|tree| !tree.root().session().awaited_commands().is_empty());
        if waits || self.restart_resumes().contains(id) {
            return;
        }
        match self.services().control.interrupted_turns(self.user().clone()).await {
            Ok(marked) if marked.iter().all(|mark| mark.conversation != *id) => {
                self.settle_rested_subagent(id.clone());
            }
            _ => {}
        }
    }

    /// [`Self::settle_subagent_at_rest`] in a task of its own.
    pub(crate) fn settle_rested_subagent(&self, id: ConversationId) {
        let shard = self.this();
        self.tasks().spawn_local(async move { shard.settle_subagent_at_rest(&id, None).await });
    }

    /// Ends the subagent `id` when it still counts as running and nothing of
    /// it runs any more, by what its conversation keeps of the round: how its
    /// last turn ended, or aborted when no turn of the round left an end, such
    /// as a turn stopped before the model answered, whose message goes back to
    /// who wrote it. `unresumed` is why a turn the shutdown interrupted could
    /// not go on.
    pub(crate) async fn settle_subagent_at_rest(&self, id: &ConversationId, unresumed: Option<String>) {
        let _turn = self.subagents().serial.acquire(id.clone()).await;
        let control = &self.services().control;
        let Ok(Some(sub)) = control.subagent_conversation(id.clone()).await else {
            return;
        };
        if !sub.is_running() || self.subagent_works(id).await || self.has_live_children(id).await {
            return;
        }
        let facts = self.summary_facts(id).await;
        let (outcome, final_error) = settled_subagent_outcome(&facts, sub.started_at, unresumed);
        let written = match outcome {
            SubagentOutcome::Completed | SubagentOutcome::Error => {
                self.read_subagent_written(id, sub.started_at).await
            }
            SubagentOutcome::Aborted => String::new(),
        };
        let Ok(Some(ended)) = control
            .end_subagent_conversation(id.clone(), outcome, final_error)
            .await
        else {
            return;
        };
        self.note_subagent_ended(&ended).await;
        self.end_services_of(id);
        self.notify_subagent_parents(&ended);
        if !self.subagents().take_direct_turn(id) {
            self.deliver_subagent_completion(&ended, written).await;
        }
        if let Some(spawner) = &ended.spawner_conversation_id {
            self.settle_parent_if_waiting(spawner);
        }
    }

    /// Reads all assistant text blocks written by `child_id` since `since`.
    async fn read_subagent_written(&self, child_id: &ConversationId, since: Timestamp) -> String {
        let root = root_of(child_id);
        let read = self
            .services()
            .conversations
            .read(child_id, move |connection| {
                tree::agent_texts_since(connection, &root, since)
            })
            .await;
        match read {
            Ok(Some(texts)) => texts.join("\n\n"),
            Ok(None) => String::new(),
            Err(error) => {
                tracing::warn!(
                    event = "subagent.written_read_failed",
                    subagent = %child_id,
                    %error,
                    "could not read subagent transcript for completion report"
                );
                String::new()
            }
        }
    }

    /// Builds lightweight cost entries and conversation ids for every subagent
    /// rooted in `owner_id`, used when `pool_mode` hides the per-conversation
    /// `subagents` list so the context card totals and `first_call_at` stay
    /// consistent with `jush conversation cost`.
    pub(crate) async fn subagent_cost_entries(
        &self,
        owner_id: &ConversationId,
    ) -> Result<(Vec<SubagentCostEntry>, Vec<ConversationId>), StorageError> {
        let control = &self.services().control;
        let rows = self.descendant_subagents_of(owner_id).await?;
        if rows.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        let ids: Vec<ConversationId> = rows
            .iter()
            .map(|row| row.subagent.conversation_id.clone())
            .collect();
        let costs = control.conversation_root_costs(ids.clone()).await?;
        let entries = rows
            .into_iter()
            .map(|ListedSubagent { subagent: sub, .. }| {
                let cost = costs.get(&sub.conversation_id).cloned().unwrap_or_default();
                SubagentCostEntry {
                    number: sub.number,
                    profile: sub.profile,
                    cost,
                }
            })
            .collect();
        Ok((entries, ids))
    }

    /// Builds `ConversationMetadata.subagents` for a top-level conversation or
    /// for a middle subagent that spawned its own children.
    pub(crate) async fn subagent_summaries(
        &self,
        owner_record: &ConversationRecord,
        owner_resolved: &ExecutionTarget,
    ) -> Result<Vec<SubagentConversationSummary>, StorageError> {
        let control = &self.services().control;
        let rows = self.descendant_subagents_of(&owner_record.id).await?;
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
                        row.subagent.spawner_conversation_id.clone(),
                        row.subagent.started_by_block_id.clone(),
                    ),
                )
            })
            .collect();
        let mut holds_cache: HashMap<(ConversationId, BlockId), bool> = HashMap::new();
        let mut out = Vec::with_capacity(rows.len());

        for (row, resolved) in rows.into_iter().zip(targets) {
            let ListedSubagent { subagent: sub, title, model, .. } = row;
            // Read-only projection: record static ancestry only, never mutate
            // live sets with a snapshot read before `.await`s.
            self.subagents().remember_ancestry(&sub);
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
            let cost = costs
                .get(&sub.conversation_id)
                .copied()
                .unwrap_or_default();
            let profile_unavailable = sub.is_running()
                && self.subagents().is_profile_unavailable(&sub.conversation_id);
            out.push(SubagentConversationSummary {
                id: sub.conversation_id.clone(),
                number: sub.number,
                spawner_id: sub
                    .spawner_conversation_id
                    .unwrap_or_else(|| owner_record.id.clone()),
                description: title.unwrap_or_default(),
                profile: sub.profile,
                profile_unavailable,
                model: job_model,
                round: sub.round,
                forked_from: sub.forked_from_number,
                state,
                session_phase,
                started_at: sub.started_at,
                ended_at: sub.ended_at,
                cwd: resolved.path().to_owned(),
                device,
                on_path,
                cost,
                context,
                workflow_id: sub.workflow_id,
            });
        }
        Ok(out)
    }

    /// Builds `ConversationMetadata.subagent` when `record` is itself a subagent
    /// conversation.
    pub(crate) fn subagent_identity(
        &self,
        record: &ConversationRecord,
    ) -> Option<SubagentIdentity> {
        let sub = record.subagent.as_ref()?;
        self.subagents().remember_ancestry(sub);
        Some(SubagentIdentity {
            number: sub.number,
            root_conversation_id: sub.root_conversation_id.clone(),
            spawner_conversation_id: sub.spawner_conversation_id.clone(),
            project_id: sub.project_id.clone(),
            workflow_id: sub.workflow_id.clone(),
            profile: sub.profile.clone(),
            state: job_phase_of(sub),
            started_at: sub.started_at,
            ended_at: sub.ended_at,
            error: sub.error.clone(),
        })
    }

    /// Takes note that the subagent `ended` runs no more. The schedules of one
    /// that was stopped wake it no more either, until it goes on.
    async fn note_subagent_ended(&self, ended: &SubagentConversationRecord) {
        self.subagents().mark_ended(ended);
        if ended.outcome == Some(SubagentOutcome::Aborted) {
            self.schedules_held(&ended.conversation_id).await;
        }
    }

    /// Ends the services the subagent `id`, which came to rest and ended, left
    /// running. A turn that began as it ended reopens it and keeps its
    /// commands.
    fn end_services_of(&self, id: &ConversationId) {
        if let Some(tree) = self.agent().tree(&root_of(id)).filter(|tree| !tree.is_running()) {
            tree.end_commands_with_work();
        }
    }

    /// Marks metadata and sidebar summary dirty for `sub`'s own conversation,
    /// its parent/root conversations, and (when in active pool mode) the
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
        if let Some(root) = &sub.root_conversation_id {
            self.mark(Part::Metadata(root.clone()));
            self.mark(Part::Conversation(root.clone()));
        }
        if let Some(spawner) = &sub.spawner_conversation_id
            && sub.root_conversation_id.as_ref() != Some(spawner)
        {
            self.mark(Part::Metadata(spawner.clone()));
        }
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
        let control = &self.services().control;
        let Ok(projects) = control.projects(self.user().clone()).await else {
            return;
        };
        let mut active: HashMap<ProjectId, String> = HashMap::new();
        for proj in projects {
            if let Some(wf) = proj.pool_workflow_id {
                active.insert(proj.id, wf);
            }
        }
        self.subagents().replace_active_pool_projects(active.clone());
        self.subagents().clear_live_sets();

        let Ok(live) = control.live_subagents_for_user(self.user().clone()).await else {
            self.mark(Part::Projects);
            self.mark(Part::ConversationOrder);
            return;
        };
        let mut to_abort: Vec<ConversationId> = Vec::new();
        for sub in live {
            if let Some(pid) = &sub.project_id
                && let Some(pool_wf) = active.get(pid)
                && sub.workflow_id.as_deref() != Some(pool_wf.as_str())
            {
                to_abort.push(sub.conversation_id);
                continue;
            }
            self.subagents().remember_subagent(&sub);
        }
        if !to_abort.is_empty() {
            let _ = control.forget_wakes_for_conversations(to_abort.clone()).await;
            for cid in to_abort {
                let _ = self.abort_subagent(&cid, false).await;
            }
        }
        self.mark(Part::Projects);
        self.mark(Part::ConversationOrder);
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

    /// `ConversationMetadata.pool_agents`: the pool's running workers and those
    /// `board` names; none outside pool mode.
    ///
    /// Never every worker: a pool keeps all it ever had, and each open page of
    /// the project reads this again whenever one of them changes. A page reads
    /// an ended worker that a message links from the pool's history.
    pub(crate) async fn pool_agents(
        &self,
        effective: &EffectiveWorkflow,
        board: Option<&ConversationBoard>,
    ) -> Result<Vec<PoolAgentEntry>, StorageError> {
        let EffectiveWorkflow::ProjectPool {
            project_id,
            workflow_id,
            ..
        } = effective
        else {
            return Ok(Vec::new());
        };
        let named = board
            .iter()
            .flat_map(|board| &board.rows)
            .flat_map(|row| row.cells.values())
            .filter_map(|cell| match cell {
                BoardCellValue::Subagent { number } => Some(*number),
                _ => None,
            })
            .collect();
        let rows = self
            .services()
            .control
            .pool_workers_shown(project_id.clone(), workflow_id.clone(), named)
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

        // Commit the pool transition (and board carryover on enter / initiating
        // conversation update on leave) atomically FIRST so no concurrent spawn
        // or reopen can commit under the old pool state while we sweep workers.
        let updated = match control
            .set_project_pool_workflow(
                self.user().clone(),
                project_id.clone(),
                target_workflow_id.clone(),
                initiating_pair,
            )
            .await?
        {
            SetProjectPoolOutcome::Updated(updated) => updated,
            SetProjectPoolOutcome::NotFound => return Err(PoolSwitchError::ProjectNotFound),
            SetProjectPoolOutcome::InvalidInitiatingConversation => {
                return Err(PoolSwitchError::InvalidWorkflow(
                    "The initiating conversation is no longer an active top-level conversation in this project"
                        .to_owned(),
                ));
            }
        };
        self.subagents()
            .set_active_pool_project(project_id.clone(), target_workflow_id.clone());

        // Now sweep and stop any running subagents that do not belong to the
        // destination pool workflow (on enter/switch to W, keep live subagents
        // already on W running seamlessly; on leave, stop all running workers
        // of the departing pool workflow).
        let keep_workflow: Option<&str> = match (&project.pool_workflow_id, &target_workflow_id) {
            (_, Some(target)) => Some(target.as_str()),
            (Some(_), None) => None,
            (None, None) => None,
        };
        let should_stop = project.pool_workflow_id.is_some() || target_workflow_id.is_some();
        if should_stop {
            let stop_only_pool_wf = if target_workflow_id.is_none() {
                project.pool_workflow_id.as_deref()
            } else {
                None
            };
            self.abort_project_live_subagents(project_id, keep_workflow, stop_only_pool_wf, false)
                .await?;
        }

        // Move any surviving live subagents of `(project_id, target_workflow)`
        // from blocking root sets into `live_pool_workers` and unblock only
        // top-level parents (nested waiting subagents must stay waiting on
        // their own live children).
        if let Some(ref wf_id) = target_workflow_id
            && let Ok(live_workers) = control.running_subagents_for_project(project_id.clone()).await
        {
            let mut unblocked_parents = HashSet::new();
            for ListedSubagent { subagent: sub, .. } in live_workers {
                if sub.workflow_id.as_deref() == Some(wf_id.as_str()) {
                    if let Some(root) = &sub.root_conversation_id {
                        unblocked_parents.insert(root.clone());
                    }
                    if let Some(spawner) = &sub.spawner_conversation_id
                        && control
                            .subagent_conversation(spawner.clone())
                            .await
                            .ok()
                            .flatten()
                            .is_none()
                    {
                        unblocked_parents.insert(spawner.clone());
                    }
                    self.subagents().remember_subagent(&sub);
                    let _ = self.agent().adopt_tree_commands(&root_of(&sub.conversation_id)).await;
                }
            }
            for parent in unblocked_parents {
                self.settle_parent_if_waiting(&parent);
            }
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
        // The running workers enter or leave the sidebar with the pool, and an
        // open one shows whose it is; an ended one that no page has open is
        // shown nowhere. The workers the switch stopped were marked as they
        // ended.
        let running = control.running_subagents_for_project(project_id.clone()).await?;
        let workers = running.into_iter().map(|row| row.subagent.conversation_id);
        for id in workers.chain(self.open_project_members(project_id).await) {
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

    /// Aborts live subagents owned by `project_id` in reverse number order.
    ///
    /// - When `notify_parent` is `false` (leaving/switching pool mode or
    ///   deleting the project), drops pending wakes first and stops silently.
    /// - When `notify_parent` is `true` (explicit Stop All while staying in
    ///   pool mode), notifies each stopped worker's spawner and lets peer
    ///   `--wake-when-done` wakes settle.
    /// - When `keep_workflow` is `Some(wf)`, skips subagents whose `workflow_id == Some(wf)`.
    /// - When `only_workflow` is `Some(wf)`, aborts only subagents whose `workflow_id == Some(wf)`.
    pub(crate) async fn abort_project_live_subagents(
        &self,
        project_id: &ProjectId,
        keep_workflow: Option<&str>,
        only_workflow: Option<&str>,
        notify_parent: bool,
    ) -> Result<u32, StorageError> {
        let control = &self.services().control;
        let running = control
            .running_subagents_for_project(project_id.clone())
            .await?;
        let targets: Vec<ConversationId> = running
            .into_iter()
            .map(|row| row.subagent)
            .filter(|sub| {
                if let Some(keep) = keep_workflow
                    && sub.workflow_id.as_deref() == Some(keep)
                {
                    return false;
                }
                if let Some(only) = only_workflow
                    && sub.workflow_id.as_deref() != Some(only)
                {
                    return false;
                }
                true
            })
            .map(|sub| sub.conversation_id)
            .collect();
        if targets.is_empty() {
            return Ok(0);
        }
        if !notify_parent {
            let _ = control.forget_wakes_for_conversations(targets.clone()).await;
        }
        let mut stopped: u32 = 0;
        for cid in &targets {
            if let Ok(Some(_)) = self.abort_subagent(cid, notify_parent).await {
                stopped = stopped.saturating_add(1);
            }
        }
        Ok(stopped)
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
                    started_at: sub.started_at,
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
        let stopped = self
            .abort_project_live_subagents(project_id, None, Some(wf_id.as_str()), true)
            .await?;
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
            .subagent_by_project_workflow_id(project_id.clone(), wf_id, worker_id.clone())
            .await?
        else {
            return Err(PoolSwitchError::ProjectNotFound);
        };
        if sub.is_running() {
            let _ = self.abort_subagent(worker_id, true).await;
        }
        Ok(())
    }

    /// Gives the agent of the conversation `to` the message `content` from
    /// `sender`, whose call `origin` sends it.
    async fn send_agent_message(
        &self,
        to: &ConversationId,
        sender: Sender,
        content: String,
        origin: Option<BlockId>,
    ) -> Result<Delivery, String> {
        let id = BlockId::try_from(uuid::Uuid::new_v4().to_string()).expect("a UUID is not empty");
        let timestamp = self.services().clock.now();
        let message = |recipient: &NodeId| AgentMessage {
            id: id.clone(),
            sender: Some(sender.clone()),
            recipient_id: recipient.clone(),
            timestamp,
            content: content.clone(),
            event: AgentMessageEvent::Message {},
            origin: origin.clone(),
        };
        self.wake_agent(to, &root_of(to), &message).await
    }

    /// Opens `child_id`'s tree if not live.
    async fn open_subagent(&self, child_id: &ConversationId) -> Result<(), String> {
        if self.agent().tree(&root_of(child_id)).is_none() {
            let _opening = self.tree_openers().token();
            if self.is_closing() {
                return Err("the backend is shutting down".to_owned());
            }
            self.restore_tree(child_id).await?;
        }
        Ok(())
    }

    /// Opens `child_id`'s tree if not live and delivers `message` to its root.
    async fn open_and_send_subagent(
        &self,
        child_id: &ConversationId,
        message: QueuedMessage,
    ) -> Result<(), String> {
        self.open_subagent(child_id).await?;
        self.agent()
            .wake(&root_of(child_id), Wake::Message(message))
            .await
            .map(drop)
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

fn job_phase_of(sub: &SubagentConversationRecord) -> JobPhase {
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

fn queued_message(text: &str) -> QueuedMessage {
    QueuedMessage {
        comments: Vec::new(),
        id: TurnId::try_from(uuid::Uuid::new_v4().to_string()).expect("a UUID is not empty"),
        content: vec![UserContentBlock::Text {
            text: text.to_owned(),
        }],
        schedule: None,
    }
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

/// Determines the settled outcome and optional error text for a subagent
/// conversation that is at rest with no live children or running commands.
fn settled_subagent_outcome(
    facts: &SummaryFacts,
    started_at: Timestamp,
    explicit_error: Option<String>,
) -> (SubagentOutcome, Option<String>) {
    if let Some(error) = explicit_error {
        return (SubagentOutcome::Error, Some(error));
    }
    if facts.phase != SessionPhase::Idle || facts.has_pending_work {
        return (SubagentOutcome::Aborted, None);
    }
    let Some(turn) = facts.last_turn.as_ref().filter(|turn| turn.created_at >= started_at) else {
        return (SubagentOutcome::Aborted, None);
    };
    match turn.outcome {
        Terminal::Response => (SubagentOutcome::Completed, None),
        Terminal::Error => {
            if turn.error_code.as_deref() == Some(INTERRUPTED_CODE) {
                (SubagentOutcome::Aborted, None)
            } else {
                (SubagentOutcome::Error, turn.error_message.clone())
            }
        }
        Terminal::Abort => (SubagentOutcome::Aborted, None),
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
