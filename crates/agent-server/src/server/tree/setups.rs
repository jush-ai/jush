//! What a child runs on follows its profile, or its parent when it inherits:
//! its model, effort, Context, instructions and spawning right.
//!
//! The profile owns them, and a parent owns its inheriting children's. A
//! child's record keeps what the child last took, which it runs on while it
//! cannot follow: its profile was deleted, or cannot be used now (its entry
//! gone, its model dropped, its effort no longer offered), and only a spawn
//! refuses those.
//!
//! A child takes its setup as it is now:
//!
//! - when the user creates, saves, deletes or renames one of their profiles:
//!   each live child of every open tree;
//! - when the conversation's model changes: each child of the root;
//! - when a message reaches it (`jush agent send`, a grant's notice); a
//!   workflow's profile lives in its file on a device, which is read then,
//!   not watched;
//! - when a send reopens it, and when its tree restores it;
//! - and whenever its parent's setup changed by any of these, so an
//!   inheriting child follows its parent.
//!
//! A profile's name means what the conversation's Workflow menu means by it
//! now, as `jush agent send --profile` reads it: a child of a workflow's
//! profile whose conversation chose another workflow follows that one's
//! profile of the name, or the user's, and keeps its setup when none has it.
//!
//! What it took lands as the conversation's model does: at its next request.
//! The model's runtime is built first, so one that cannot be built leaves the
//! child as it was. The record takes the setup next, so a restore finds it;
//! the session's switch brings the model, compacting first when the history
//! is over the new window; the system prompt reads the instructions and
//! `node_capabilities` advertises the active spawning right at each request.
//!
//! ```text
//! profile saved ───► follow_later(root, All) ─┐
//! model switched ──► follow_later(root)      ├─► each child: setup_now
//! message ─────────► follow_from(child)      ─┘   (profile or parent),
//!                                                  runtime, record, node,
//!                                                  session.update_model;
//!                                                  its children when it
//!                                                  changed
//! ```
//!
//! One pass runs at a time in a tree, so two never write one child's record
//! in turn with what each read before the other. A child that starts, by a
//! spawn, a reopen or a restore, resolves its setup before it joins the tree,
//! and follows once it has joined when a pass ran meanwhile.

use std::rc::Rc;

use jush_agent_session::ModelSwitch;
use jush_agent_store::{NodeRecord, NodeSetup};
use jush_agent_tools::DeviceResolver;
use jush_provider_common::ProviderRuntime;
use jush_shared_types::NodeId;

use super::{
    Tree,
    profiles::{SetupFor, inherited},
    supervisor::{Child, RuntimeError, runs_on, subagent_preamble},
};
use crate::{
    Node,
    node::Origin,
    server::AgentServer,
};

/// Which children below where a pass starts it looks at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reach {
    /// Every one, as when the profiles changed.
    All,
    /// Each one whose parent's setup changed, and the root's children.
    Changed,
}

impl<H: DeviceResolver> Tree<H> {
    /// What the child `record` of `owner` runs on now: its profile's, or
    /// `owner`'s when it inherits; why it cannot follow its profile when it
    /// cannot.
    pub(super) async fn setup_now(
        &self,
        server: &AgentServer<H>,
        owner: &Node<H>,
        record: &NodeRecord,
    ) -> Result<NodeSetup, String> {
        match record.profile.as_deref() {
            Some(name) => Ok(self
                .spawn_setup(server, owner, Some(name), SetupFor::Reopen)
                .await?
                .child),
            None => Ok(inherited(owner)),
        }
    }

    /// What the stored child `origin` of `owner`, which its tree restores,
    /// starts on: its setup as it is now, written into the store, when that
    /// changed and its model's runtime can be built; else the setup its record
    /// holds. With the runtime it starts on and the switch to its record's
    /// model.
    pub(super) async fn restore_on_setup_now(
        &self,
        server: &AgentServer<H>,
        owner: &Node<H>,
        origin: Origin,
    ) -> Result<(Origin, Box<dyn ProviderRuntime>, Option<ModelSwitch>), (Origin, RuntimeError)> {
        let record = origin.record().clone();
        match self.setup_now(server, owner, &record).await {
            Ok(setup) if record.setup().as_ref() != Some(&setup) => {
                match self.runtime_for(server, owner, origin.model(), &setup.model).await {
                    Ok((runtime, switch)) => match self.store.set_setup(&record.id, &setup).await {
                        Ok(()) => {
                            self.followed(&record);
                            match self.stored(&record.id).await {
                                Ok(origin) => return Ok((origin, runtime, switch)),
                                Err(error) => {
                                    discard(runtime, switch).await;
                                    return Err((origin, RuntimeError::Unbuilt(error)));
                                }
                            }
                        }
                        Err(error) => {
                            self.report(format!("subagent {} did not take its setup: {error}", record.id));
                            discard(runtime, switch).await;
                        }
                    },
                    Err(RuntimeError::OwnerClosing) => return Err((origin, RuntimeError::OwnerClosing)),
                    Err(RuntimeError::Unbuilt(reason)) => self.unfollowed(&record, &reason),
                }
            }
            Ok(_) => self.followed(&record),
            Err(reason) => self.unfollowed(&record, &reason),
        }
        // A child whose round ended before its first request landed its
        // switch still has the record's model to land.
        match self.runtime_for(server, owner, origin.model(), origin.target()).await {
            Ok((runtime, switch)) => Ok((origin, runtime, switch)),
            Err(error) => Err((origin, error)),
        }
    }

    /// Follows from `from` once the tree is free to, without waiting for it.
    pub(crate) fn follow_later(self: &Rc<Self>, from: NodeId, reach: Reach) {
        let tree = self.clone();
        self.lifecycle.spawn_local(async move { tree.follow_from(&from, reach).await });
    }

    /// `from`, when it is a child, takes its setup as it is now, and so does
    /// each live child below it as `reach` says, each parent before its
    /// children.
    pub(crate) async fn follow_from(&self, from: &NodeId, reach: Reach) {
        let Some(server) = self.server.upgrade() else {
            return;
        };
        let _pass = self.setups.lock().await;
        self.setups_epoch.set(self.setups_epoch.get() + 1);
        let mut next: Vec<NodeId> = match self.child(from) {
            Some(child) => {
                let changed = self.follow(&server, &child).await;
                if changed || reach == Reach::All { vec![from.clone()] } else { Vec::new() }
            }
            None => vec![from.clone()],
        };
        while let Some(owner) = next.pop() {
            for child in self.children_of(&owner) {
                if self.disposing.get() {
                    return;
                }
                if self.follow(&server, &child).await || reach == Reach::All {
                    next.push(child.node.id().clone());
                }
            }
        }
    }

    /// The bump of the passes that have run in the tree, which a child that
    /// starts reads before it resolves its setup (`follows_after_start`).
    pub(super) fn setups_epoch(&self) -> u64 {
        self.setups_epoch.get()
    }

    /// The child `id`, which started on a setup it resolved at `epoch`, takes
    /// its setup as it is now when a pass ran since, and so do the children it
    /// restored.
    pub(super) async fn follow_after_start(&self, id: &NodeId, epoch: u64) {
        if self.setups_epoch.get() != epoch {
            self.follow_from(id, Reach::Changed).await;
        }
    }

    /// The live `child` takes its setup as it is now; whether that changed.
    async fn follow(&self, server: &Rc<AgentServer<H>>, child: &Rc<Child<H>>) -> bool {
        // A child that closes keeps what it closed with; one that closes
        // while the pass waits is let alone from then on.
        let gone = || child.closing.get() || self.disposing.get();
        if gone() {
            return false;
        }
        let record = child.node.record();
        let Some(had) = record.setup() else {
            return false;
        };
        let Some(owner) = record.parent.as_ref().and_then(|parent| self.live_agent(parent)) else {
            return false;
        };
        let setup = match self.setup_now(server, &owner, &record).await {
            Ok(setup) => setup,
            Err(reason) => {
                self.unfollowed(&record, &reason);
                return false;
            }
        };
        if setup == had || gone() {
            self.followed(&record);
            return false;
        }
        // Build the new model runtime before persisting setup so a failed
        // runtime leaves the child unchanged. The runtime is built for the
        // entry rather than forked from the parent's, which a request of the
        // parent holds.
        let switch = if setup.model == had.model {
            None
        } else {
            let runtime = if child.node.session().needs_runtime_for(&setup.model) {
                match server.deps.providers.runtime(self.root.id(), &setup.model).await {
                    Ok(runtime) => Some(runtime),
                    Err(error) => {
                        self.unfollowed(&record, &error.to_string());
                        return false;
                    }
                }
            } else {
                None
            };
            Some(ModelSwitch {
                model: Box::new(setup.model.clone()),
                runtime,
            })
        };
        if gone() {
            if let Some(switch) = switch {
                switch.discard().await;
            }
            return false;
        }
        let preamble = subagent_preamble(record.number, owner.record().number);
        if let Err(error) = child.node.take_setup(setup.clone(), preamble).await {
            if let Some(switch) = switch {
                switch.discard().await;
            }
            self.report(format!("subagent {} did not take its setup: {error}", record.id));
            return false;
        }
        if setup.can_spawn_subagents != had.can_spawn_subagents
            && let Err(error) = self.refresh_commands(server).await
        {
            self.report(format!("subagent {} could not update commands: {error}", record.id));
        }
        if let Some(switch) = switch
            && let Err(refused) = child.node.session().update_model(switch)
        {
            refused.discard().await;
        }
        self.followed(&record);
        let shown = runs_on(server.deps.subagents.as_ref(), &setup.model).await;
        child.runs_on.replace(shown.clone());
        // A close meanwhile shows the child as it closed.
        if !gone() {
            self.remember(&child.node.record(), &shown);
            // A pending model switch updates context usage when it lands; a
            // Context change on the active model has no switch, so refresh it
            // now.
            if setup.context_limit != had.context_limit
                && child.node.session().model() == setup.model
            {
                let usage = child.node.session().held_context_usage().await;
                if !gone() && child.node.session().model() == setup.model {
                    self.agents.change(child.node.id(), |entry| entry.context = usage);
                }
            }
        }
        tracing::info!(
            event = "subagent.setup_followed",
            conversation = %self.root.id(),
            node = %record.id,
            profile = record.profile.as_deref(),
            provider = %setup.model.provider_id,
            model = %setup.model.model.id,
            context_limit = setup.context_limit,
            "a subagent took its setup as it is now"
        );
        true
    }

    /// The child `record` goes on with the setup its record holds, for
    /// `reason`, and its entry says it cannot follow its profile.
    pub(super) fn unfollowed(&self, record: &NodeRecord, reason: &str) {
        if self.show_unavailable(record, true) {
            tracing::info!(
                event = "subagent.setup_kept",
                conversation = %self.root.id(),
                node = %record.id,
                profile = record.profile.as_deref(),
                %reason,
                "a subagent goes on with the setup it last took"
            );
        }
    }

    /// The child `record` follows its profile, or its parent.
    pub(super) fn followed(&self, record: &NodeRecord) {
        self.show_unavailable(record, false);
    }

    /// Whether the child `record` cannot follow its profile now, shown in its
    /// entry; whether that changed.
    fn show_unavailable(&self, record: &NodeRecord, unavailable: bool) -> bool {
        let shown = {
            let mut summaries = self.summaries.borrow_mut();
            match summaries.get_mut(&record.number) {
                Some(summary) if summary.profile_unavailable != unavailable => {
                    summary.profile_unavailable = unavailable;
                    Some((summary.record.clone(), summary.runs_on.clone()))
                }
                _ => None,
            }
        };
        let changed = shown.is_some();
        if let Some((record, runs_on)) = shown {
            self.show_subagent(&record, &runs_on);
        }
        changed
    }
}

/// Closes a runtime and a switch no child took.
async fn discard(mut runtime: Box<dyn ProviderRuntime>, switch: Option<ModelSwitch>) {
    runtime.close().await;
    if let Some(switch) = switch {
        switch.discard().await;
    }
}
