//! Native wiring for a single core. Its commands outlive a live tree, but
//! cannot keep a closing core alive. The index remains the authority across
//! evictions and restarts.

use std::any::Any;
use std::rc::{Rc, Weak};
use std::collections::{HashMap, HashSet};

use futures_util::future::LocalBoxFuture;
use jush_agent_server::{ConversationControl, ExecutionSetup, Recovery};
use jush_agent_session::{AgentSession, InputPermit, InputPolicy, Stopped, TurnAdmission, TurnSource};
use jush_conversation_lane_protocol::ClientFrame;
use jush_core::control::{Control, Transcript};
use jush_core_device_access::{conversation_of, root_of};
use jush_core_sync::Part;
use jush_plugin_interface::{AgentFacts, AncestorAgent, CallingAgent};
use jush_shared_types::{AgentMessage, InputGuard, NodeId, TurnId};

use jush_core::Core;
use jush_core_store::StorageError;
use jush_web_api_protocol::ids::ConversationId;

use crate::index::{Index, Member, Membership, Outcome, ScopeChange};
use crate::delegation::text;
use crate::host::policy;

pub struct Runtime {
    pub(crate) core: Weak<Core>,
    pub index: Index,
    pub(crate) program: Option<crate::program::Installation>,
    pub(crate) state: crate::delegation::State,
    pub(crate) refreshing: tokio::sync::Mutex<()>,
    pub(crate) unavailable: std::cell::RefCell<HashSet<ConversationId>>,
    pub(crate) activity: crate::activity::Activity,
    pub(crate) changed: Option<fn(&Rc<Core>, &Member)>,
}

impl Runtime {
    pub fn new(core: Weak<Core>, index: Index) -> Self {
        Self {
            core, index, program: None, state: Default::default(), refreshing: Default::default(),
            unavailable: Default::default(), activity: Default::default(), changed: None,
        }
    }

    /// A host can include a member in other views of work than the two
    /// endpoints of the assignment. Changes are hints to reread those views.
    pub fn on_change(mut self, changed: fn(&Rc<Core>, &Member)) -> Self {
        self.changed = Some(changed);
        self
    }

    /// A disabled owner can still block work, but has no public commands.
    pub fn of(core: &Core) -> Option<&Self> {
        Self::installed(core).filter(|owner| owner.enabled())
    }

    pub(crate) fn installed(core: &Core) -> Option<&Self> {
        let control: &dyn Any = core.control().as_ref();
        control.downcast_ref::<Self>()
    }

    pub(crate) fn core(&self) -> Result<Rc<Core>, String> {
        self.core.upgrade().ok_or_else(|| "the backend is shutting down".to_owned())
    }

    pub fn settings<'a>(&'a self, core: &'a Core) -> crate::Settings<'a> {
        crate::Settings { core, index: &self.index }
    }

    pub async fn numbered(&self, id: &ConversationId) -> Result<Vec<(ConversationId, u64)>, StorageError> {
        Ok(self.index.rooted(id.clone()).await?.into_iter()
            .map(|member| (member.conversation_id, member.number)).collect())
    }
}

impl Runtime {
    async fn ready(&self, id: &ConversationId) -> Result<(), String> {
        if !self.has_index() { return Ok(()) }
        if !self.enabled() {
            let owned = self.index.owns(id.clone()).await.map_err(text)?;
            // Registration may have completed while the index answered.
            if !self.enabled() {
                return if owned {
                    Err("the subagents plugin is disabled; its work remains on hold".to_owned())
                } else { Ok(()) };
            }
        }
        self.delegation()?.await_recovery(id).await;
        if self.core()?.is_closing() { return Err("the backend is shutting down".to_owned()) }
        Ok(())
    }

    /// A reply's authority belongs to the job that requested it. The
    /// actual recipient rechecks the address under its own input permit.
    pub async fn reply(
        &self, to: &ConversationId, guard: Option<InputGuard>, message: &AgentMessage,
    ) -> Result<bool, String> {
        self.delegation()?.send_reply(to, guard, message).await
    }

    pub async fn stop(
        &self, targets: Vec<crate::index::RoundId>, scope: Membership,
    ) -> Result<usize, StorageError> {
        self.delegation().map_err(|_| StorageError::Closed)?.stop(targets, scope).await
    }

    pub async fn apply(&self, change: ScopeChange) -> Result<(), String> {
        let owner = self.delegation()?;
        for released in owner.apply_scope_change(change).await {
            owner.settle_parent_if_waiting(&released);
        }
        Ok(())
    }

    /// An existing assignment may have become independent of its root.
    /// This changes the root's wait, not the caller round of a nested loan.
    pub async fn sharing_changed(&self) -> Result<(), StorageError> {
        let owner = self.delegation().map_err(|_| StorageError::Closed)?;
        let mut parents = HashSet::new();
        for (member, scope) in self.index.active().await? {
            if self.activity.rescope(&member, &scope) && let Some(id) = member.root_conversation_id {
                parents.insert(id);
            }
        }
        for handoff in self.index.handoffs().await? {
            let scope = self.index.access(handoff.child.clone()).await?.unwrap_or_default().membership;
            self.activity.sharing(&handoff.child, &scope);
            parents.insert(handoff.to);
        }
        for id in parents { owner.settle_parent_if_waiting(&id); }
        Ok(())
    }

    async fn setup_for(&self, id: &ConversationId) -> Result<Option<ExecutionSetup>, String> {
        self.ready(id).await?;
        if !self.enabled() { return Ok(None) }
        let Some(member) = self.index.member(id.clone()).await.map_err(text)? else { return Ok(None) };
        self.activity.remember(&member);
        let recovery = if member.is_running() {
            Recovery::Active {
                commands: self.index.round_jobs(member.id(), member.started_at).await.map_err(text)?.0,
                first_input: member.first_input.clone(),
            }
        } else if member.outcome == Some(Outcome::Aborted) {
            Recovery::Stopped
        } else {
            Recovery::Ended
        };
        let model = self.core()?.store().conversation(id.clone()).await.map_err(text)?.and_then(|r| r.model);
        let shared = self.index.access(id.clone()).await.map_err(text)?.is_some_and(|a| matches!(a.membership, Membership::Shared(_)));
        let number = member.number;
        let preamble = if let Some(caller) = member.caller_id() {
            let parent = self.index.member(caller.clone()).await.map_err(text)?;
            if shared {
                let from = parent.map_or_else(|| format!("conversation {caller}"), |p| format!("worker #{}", p.number));
                format!("You are worker #{number} in this project's worker pool, dispatched by {from}: its messages reach you as user messages, and what you write reaches it when you finish.")
            } else {
                let from = parent.map_or(0, |p| p.number);
                format!("You are agent {number} of this conversation, a subagent of agent {from}: its messages reach you as user messages, and what you write reaches it.")
            }
        } else if shared {
            format!("You are worker #{number} in this project's worker pool.")
        } else {
            format!("You are agent {number} of this conversation.")
        };
        Ok(Some(ExecutionSetup {
            number, preamble, instructions: member.instructions, web_search: member.web_search,
            context_limit: member.context_limit, model, recovery,
        }))
    }

    /// The private subtree exposed by this conversation, not every agent
    /// its user can see, nor every agent a project lets it direct.
    pub async fn descendants(&self, id: &ConversationId) -> Result<Vec<Member>, StorageError> {
        let member = self.index.member(id.clone()).await?;
        let Some(member) = member else { return self.index.private_members(id.clone()).await };
        let Some(root) = member.root_conversation_id else { return Ok(Vec::new()) };
        let mut rows = self.index.private_members(root).await?;
        let parents: HashMap<_, _> = rows.iter().filter_map(|m| {
            Some((m.conversation_id.clone(), m.private_parent_id.clone()?))
        }).collect();
        rows.retain(|row| {
            let mut here = &row.conversation_id;
            let mut seen = HashSet::new();
            while let Some(parent) = parents.get(here) {
                if !seen.insert(here) { break }
                if parent == id { return true }
                here = parent;
            }
            false
        });
        Ok(rows)
    }

    async fn stop_private(&self, id: &ConversationId, frame: &ClientFrame) -> Result<(), String> {
        self.ready(id).await?;
        if !self.enabled() { return Err("the subagents plugin is disabled".to_owned()) }
        let descendants = self.descendants(id).await.map_err(text)?;
        let mut live: Vec<_> = descendants.iter().filter(|member| member.is_running()).collect();
        match frame {
            ClientFrame::AbortSubagent { subagent_id, round } => live.retain(|m| {
                m.conversation_id.as_str() == subagent_id.as_str() && round.is_none_or(|expected| expected == m.round)
            }),
            ClientFrame::AbortSubagents {} => {
                let parents: HashSet<_> = live.iter().map(|m| &m.conversation_id).collect();
                live.retain(|m| m.private_parent_id.as_ref().is_none_or(|p| !parents.contains(p)));
            }
            _ => return Err("the command is not available".to_owned()),
        }
        let owner = self.delegation()?;
        let targets = live.into_iter().map(Member::id).collect();
        owner.clone().run(async move { owner.stop(targets, Membership::Private).await.map(drop).map_err(text) }).await
    }
}

impl ConversationControl for Runtime {
    fn retain(&self, root: &NodeId) -> bool {
        let id = conversation_of(root);
        self.activity.assigned(&id) || self.activity.waiting(&id)
    }

    fn issued(&self, permit: &InputPermit) -> bool { self.enabled() && self.state.issued(permit) }

    fn setup<'a>(&'a self, root: &'a NodeId) -> LocalBoxFuture<'a, Result<Option<ExecutionSetup>, String>> {
        Box::pin(async move { self.setup_for(&conversation_of(root)).await })
    }

    fn input_policy<'a>(&'a self, root: &'a NodeId) -> LocalBoxFuture<'a, Result<InputPolicy, String>> {
        Box::pin(async move {
            let id = conversation_of(root);
            self.ready(&id).await?;
            if !self.enabled() { return Ok(InputPolicy::Local) }
            self.index.reply_scope(id).await.map(policy).map_err(text)
        })
    }

    fn begin_turn<'a>(
        &'a self, root: &'a NodeId, turn: TurnId, source: TurnSource,
    ) -> LocalBoxFuture<'a, Result<TurnAdmission, String>> {
        Box::pin(async move {
            let id = conversation_of(root);
            self.ready(&id).await?;
            if !self.enabled() || self.index.member(id.clone()).await.map_err(text)?.is_none() {
                if matches!(source, TurnSource::Reply(_) | TurnSource::AfterFailure(Some(_)) | TurnSource::Committed) {
                    return Err("the assignment is no longer available".to_owned());
                }
                return Ok(TurnAdmission::Local);
            }
            let owner = self.delegation()?.admit_turn(id, turn, source).await?;
            Ok(TurnAdmission::Owned(Box::new(owner)))
        })
    }

    fn stop<'a>(&'a self, root: &'a NodeId, session: &'a AgentSession) -> LocalBoxFuture<'a, Result<Stopped, String>> {
        Box::pin(async move {
            let id = conversation_of(root);
            if self.activity.assigned(&id) && let Some(turn) = session.active_turn() {
                return self.delegation()?.abort_turn(id, turn).await;
            }
            Ok(session.abort_with_save().await)
        })
    }

    fn check_edit<'a>(&'a self, root: &'a NodeId) -> LocalBoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let id = conversation_of(root);
            self.ready(&id).await?;
            if self.enabled() && (self.working(&id) || self.index.waiting(id).await.map_err(text)?) {
                return Err("Cannot edit while subagents are running".to_owned());
            }
            Ok(())
        })
    }

    fn command<'a>(&'a self, root: &'a NodeId, frame: &'a ClientFrame) -> LocalBoxFuture<'a, Result<(), String>> {
        Box::pin(async move { self.stop_private(&conversation_of(root), frame).await })
    }

    fn is_response(&self, recipient: &NodeId, sender: &NodeId) -> bool {
        self.activity.below(&conversation_of(recipient), &conversation_of(sender))
    }

    fn running_notes<'a>(&'a self, root: &'a NodeId) -> LocalBoxFuture<'a, Vec<String>> {
        Box::pin(async move {
            if !self.enabled() { return Vec::new() }
            let id = conversation_of(root);
            let Ok(members) = self.index.visible(id.clone()).await else { return Vec::new() };
            members.into_iter().filter(|m| m.is_running() && m.caller_id() == Some(&id))
                .map(|member| format!("Subagent {} is still running.", member.number)).collect()
        })
    }
}

impl Control for Runtime {
    fn started(&self) {
        // A switch can't turn off an owner with work. An already recovered
        // owner that comes back has nothing to recover again.
        if self.state.ready.get() { return }
        if let Ok(owner) = self.delegation() && let Ok(core) = self.core() {
            core.tasks().spawn_local(owner.recover());
        }
    }

    fn offers_changed<'a>(&'a self, roots: Option<&'a [ConversationId]>) -> LocalBoxFuture<'a, ()> {
        Box::pin(self.refresh_profiles(roots))
    }

    fn tools<'a>(
        &'a self, root: &'a NodeId, side: bool, named: Option<&'a jush_device_interface::CommandList>,
    ) -> LocalBoxFuture<'a, Result<jush_core::control::NativeTools, String>> {
        Box::pin(self.native_tools(root, side, named))
    }

    fn working(&self, id: &ConversationId) -> bool { self.activity.waiting(id) }

    fn waiting<'a>(&'a self, id: &'a ConversationId) -> LocalBoxFuture<'a, Result<bool, StorageError>> {
        Box::pin(async move {
            if !self.has_index() { return Ok(false) }
            if !self.enabled() { return self.index.owns(id.clone()).await }
            self.index.waiting(id.clone()).await
        })
    }

    fn recheck(&self, id: &ConversationId) {
        if let Ok(owner) = self.delegation() { owner.recheck(id.clone()) }
    }

    fn outstanding(&self) -> LocalBoxFuture<'_, Result<Vec<ConversationId>, String>> {
        Box::pin(async move {
            if !self.enabled() { return Ok(Vec::new()) }
            Ok(self.index.live().await.map_err(text)?.into_iter().map(|m| m.conversation_id).collect())
        })
    }

    fn before_restore<'a>(&'a self, id: &'a ConversationId) -> LocalBoxFuture<'a, Result<(), String>> {
        Box::pin(self.ready(id))
    }

    fn remove<'a>(
        &'a self, store: &'a jush_core_store::store::CoreStore, id: ConversationId,
    ) -> LocalBoxFuture<'a, Result<Vec<jush_core_store::deletions::Removed>, StorageError>> {
        Box::pin(async move {
            if !self.has_index() { return store.remove(id).await }
            // An explicit user deletion still owns its private records
            // when the program omits the commands. It runs no assignments.
            let (removed, released) = if self.enabled() { self.index.remove(id).await? } else {
                Index::new(store.clone(), std::sync::Arc::new(())).remove(id).await?
            };
            let gone: HashSet<_> = removed.iter().map(|r| &r.id).collect();
            self.activity.forget(&gone);
            self.unavailable.borrow_mut().retain(|id| !gone.contains(id));
            if let Ok(owner) = self.delegation() {
                for id in released { owner.settle_parent_if_waiting(&id); }
            }
            Ok(removed)
        })
    }

    fn usage_changed(&self, id: &ConversationId) {
        if let Some(root) = self.activity.root(id) && let Ok(core) = self.core() {
            core.mark(Part::Metadata(root));
        }
    }

    fn agents<'a>(&'a self, id: &'a ConversationId) -> LocalBoxFuture<'a, Result<Vec<AgentFacts>, String>> {
        Box::pin(async move {
            let mut agents = vec![AgentFacts { id: root_of(id), number: 0, description: String::new() }];
            if self.enabled() {
                agents.extend(self.descendants(id).await.map_err(text)?.into_iter().map(|m| AgentFacts {
                    id: root_of(&m.conversation_id), number: m.number, description: m.description,
                }));
            }
            Ok(agents)
        })
    }

    fn caller<'a>(&'a self, id: &'a ConversationId) -> LocalBoxFuture<'a, Result<CallingAgent, String>> {
        Box::pin(async move {
            let mut agent = CallingAgent { id: root_of(id), number: 0, profile: None, description: String::new(), ancestors: Vec::new() };
            if !self.enabled() { return Ok(agent) }
            let Some(member) = self.index.member(id.clone()).await.map_err(text)? else { return Ok(agent) };
            agent.number = member.number;
            agent.profile = member.profile;
            agent.description = member.description;
            let mut parent = member.private_parent_id;
            let mut seen = HashSet::from([id.clone()]);
            while let Some(above) = parent {
                if !seen.insert(above.clone()) { return Err("a subagent is its own ancestor".to_owned()) }
                let member = self.index.member(above.clone()).await.map_err(text)?;
                parent = member.as_ref().and_then(|m| m.private_parent_id.clone());
                agent.ancestors.push(AncestorAgent {
                    id: root_of(&above), number: member.as_ref().map_or(0, |m| m.number),
                    profile: member.as_ref().and_then(|m| m.profile.clone()),
                    description: member.map_or_else(String::new, |m| m.description),
                });
            }
            Ok(agent)
        })
    }

    fn transcript<'a>(&'a self, id: &'a ConversationId, number: Option<u64>) -> LocalBoxFuture<'a, Result<Option<Transcript>, String>> {
        Box::pin(async move {
            if !self.enabled() {
                return Ok(matches!(number, None | Some(0)).then(|| Transcript { conversation: id.clone(), author: "user" }));
            }
            let target = match number {
                None => self.index.member(id.clone()).await.map_err(text)?,
                Some(0) => return Ok(Some(Transcript { conversation: id.clone(), author: "user" })),
                Some(number) => {
                    let members = self.index.visible(id.clone()).await.map_err(text)?;
                    let Some(member) = members.into_iter().find(|m| m.number == number) else { return Ok(None) };
                    Some(member)
                }
            };
            Ok(Some(match target {
                Some(member) => Transcript { conversation: member.conversation_id, author: "parent" },
                None => Transcript { conversation: id.clone(), author: "user" },
            }))
        })
    }
}
