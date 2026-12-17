//! Waking an agent of the tree from outside its work: a schedule's run, the
//! notice that a message's work in another conversation ended, and a message
//! from another conversation to one of its agents.
//!
//! A wake goes to the agent it is for:
//!
//! ```text
//!   live ──────────────────────────────► it takes the message
//!   closing ─► waited for ─┐
//!   ended by itself, parent live ──────► goes on: a new round, the
//!                          │             message first, as its parent's
//!                          │             `jush agent send` makes it
//!   stopped, parent ended, ┴ refused ──► the nearest live agent above
//!                                        takes it, after a line that
//!                                        names the agent it was for
//! ```

use std::rc::Rc;

use jush_agent_session::{AdmissionError, AgentMessageError};
use jush_agent_store::ClosePhase;
use jush_agent_tools::DeviceResolver;
use jush_shared_types::{AgentMessage, NodeId, QueuedMessage, UserContentBlock};

use super::supervisor::{FirstInput, StartError, StartInput};
use super::{Reach, Tree};

/// What wakes an agent.
pub enum Wake<'a> {
    /// A schedule's run's message, queued as the composer queues one; with
    /// `steer`, sent into the agent's running turn.
    Queued { message: QueuedMessage, steer: bool },
    /// An agent message, which the function makes for the agent that takes
    /// it.
    Notice(&'a dyn Fn(&NodeId) -> AgentMessage),
}

/// Whether an ended agent went on.
enum GoOn {
    Went,
    /// Another start made it live first: it takes the message as it is.
    Live,
    /// It did not, for the reason the line before the message gives; none
    /// for a side question, whose work is the main agent's.
    Not(Option<String>),
}

impl<H: DeviceResolver> Tree<H> {
    /// The agent of the tree that [`Self::wake`] would give a message for
    /// `agent` to now: `agent` itself when it is live or would go on, else the
    /// nearest live ancestor above it.
    pub(crate) async fn wake_recipient(&self, agent: &NodeId) -> Result<NodeId, String> {
        let root = self.root.id();
        if agent == root || self.live_agent(agent).is_some() {
            return Ok(agent.clone());
        }
        if let Some(record) = self.store.node(agent).await.map_err(|error| error.to_string())?
            && record.side.is_none()
            && !record
                .closed
                .as_ref()
                .is_some_and(|close| matches!(close.phase, ClosePhase::Aborted))
            && record
                .parent
                .as_ref()
                .is_some_and(|parent| self.live_agent(parent).is_some())
        {
            return Ok(agent.clone());
        }
        let mut current = agent.clone();
        loop {
            current = match self.store.node(&current).await.map_err(|error| error.to_string())? {
                Some(record) => record.parent.unwrap_or_else(|| root.clone()),
                None => root.clone(),
            };
            if current == *root || self.live_agent(&current).is_some() {
                return Ok(current);
            }
        }
    }

    /// Gives `wake` to the agent `agent`, or to the nearest live agent above
    /// it when that one cannot take it, and answers the agent that took it.
    pub(crate) async fn wake(self: &Rc<Self>, agent: &NodeId, wake: Wake<'_>) -> Result<NodeId, String> {
        let root = self.root.id().clone();
        let line = loop {
            if self.give(agent, &wake, None).await? {
                return Ok(agent.clone());
            }
            if agent == &root {
                return Err("the conversation's root is closing".into());
            }
            // One that is closing is waited for, as a send waits for it; a
            // live one that refused the message stopped with its tree, which
            // sends no close.
            let present = self.child(agent).or_else(|| self.leaving.borrow().get(agent).cloned());
            if let Some(child) = present {
                if !child.closing.get() && self.child(agent).is_some() {
                    return Err("the conversation's tree is closing".into());
                }
                child.wait_closed().await;
                continue;
            }
            match self.go_on(agent, &wake).await? {
                GoOn::Went => return Ok(agent.clone()),
                GoOn::Live => {}
                GoOn::Not(line) => break line,
            }
        };
        let line = line.as_deref();
        let mut current = agent.clone();
        loop {
            current = match self.store.node(&current).await.map_err(|error| error.to_string())? {
                Some(record) => record.parent.unwrap_or_else(|| root.clone()),
                // A node the tree no longer knows: the root owns its work.
                None => root.clone(),
            };
            if self.give(&current, &wake, line).await? {
                return Ok(current);
            }
            if current == root {
                return Err("the conversation's root is closing".into());
            }
        }
    }

    /// Gives `wake` to `id` while it takes messages, after `line` when it
    /// is for another agent; false when it does not, or closed meanwhile.
    async fn give(&self, id: &NodeId, wake: &Wake<'_>, line: Option<&str>) -> Result<bool, String> {
        // A message reaches a child on its setup as it is now, taken before
        // the check that it is live, so nothing comes between that check and
        // the message's admission.
        if id != self.root.id() && self.live_agent(id).is_some() {
            self.follow_from(id, Reach::Changed).await;
        }
        let Some(node) = self.live_agent(id) else {
            return Ok(false);
        };
        let session = node.session();
        match wake {
            Wake::Queued { message, steer } => {
                let message = queued_after(message.clone(), line);
                let turn = message.id.clone();
                match session.send_message(message) {
                    Ok(_) => {}
                    Err(AdmissionError::Closed) => return Ok(false),
                    Err(error) => return Err(error.to_string()),
                }
                // A message that waits behind a running turn reaches it, as
                // the composer's Steer does; one that started a turn at once
                // waits for nothing, and the call changes nothing.
                if *steer {
                    session.send_queued_message(&turn);
                }
                Ok(true)
            }
            Wake::Notice(build) => match session.accept_agent_message(notice_after(build(id), line)).await {
                Ok(()) => Ok(true),
                Err(AgentMessageError::Closed) => Ok(false),
                Err(error) => Err(error.to_string()),
            },
        }
    }

    /// Makes the ended agent `id` go on with `wake`, as its parent's
    /// `jush agent send` does, when it ended by itself and its parent is
    /// live.
    async fn go_on(self: &Rc<Self>, id: &NodeId, wake: &Wake<'_>) -> Result<GoOn, String> {
        let Some(record) = self.store.node(id).await.map_err(|error| error.to_string())? else {
            return Ok(GoOn::Not(Some("For an agent this conversation no longer has.".to_owned())));
        };
        if record.side.is_some() {
            return Ok(GoOn::Not(None));
        }
        let named = match record.description.trim() {
            "" => format!("agent {}", record.number),
            description => format!("agent {} ({description})", record.number),
        };
        let not = |why: &str| Ok(GoOn::Not(Some(format!("For {named}, {why}."))));
        if record.closed.as_ref().is_some_and(|close| matches!(close.phase, ClosePhase::Aborted)) {
            return not("which was stopped");
        }
        let Some(parent) = record.parent.clone().filter(|parent| self.live_agent(parent).is_some()) else {
            return not("whose parent has ended");
        };
        let first = match wake {
            Wake::Queued { message, .. } => FirstInput::Queued(message.clone()),
            Wake::Notice(build) => {
                let notice = build(id);
                // A notice it took before goes nowhere again, as a retry
                // of a delivery that failed after the take sends it.
                let held = self.store.session_store(id).position(&notice.id).await;
                if held.map_err(|error| error.to_string())?.is_some() {
                    return Ok(GoOn::Went);
                }
                FirstInput::Notice(notice)
            }
        };
        let input = StartInput::Reopen {
            id: id.clone(),
            first,
            profile_name: None,
        };
        match self.start(&parent, input).await {
            Ok(_) => Ok(GoOn::Went),
            Err(StartError::Live) => Ok(GoOn::Live),
            Err(StartError::Refused(reason)) => not(&format!("which could not go on: {reason}")),
        }
    }
}

/// `message` after `line`, which names the agent it was for, as its first
/// text.
fn queued_after(mut message: QueuedMessage, line: Option<&str>) -> QueuedMessage {
    if let Some(line) = line {
        message.content.insert(0, UserContentBlock::Text { text: line.to_owned() });
    }
    message
}

/// `notice` after `line`, which names the agent it was for.
fn notice_after(mut notice: AgentMessage, line: Option<&str>) -> AgentMessage {
    if let Some(line) = line {
        notice.content = format!("{line}\n\n{}", notice.content);
    }
    notice
}
