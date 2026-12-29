//! A rest groups executions while a tree waits for its commands and
//! other work. It produces no answer. Take the execution's terminal ID once,
//! then read that exact end from the saved path. Only the session saves;
//! retries never submit an action. Delivery runs outside the source's order.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Display;

use jush_agent_session::AgentSession;
use jush_core_store::StorageError;
use jush_core_store::tree::{self, EndedTurn, Terminal};
use jush_core_device_access::root_of;
use jush_shared_types::{BlockId, Timestamp};
use jush_web_api_protocol::ids::ConversationId;

use crate::Core;
use jush_plugin_interface::{EndedTurn as PluginEnd, SavedRest, TurnError};

#[derive(Default)]
pub(crate) struct Rest {
    /// For ACP disconnects only. A client can leave before its last reply
    /// is judged, but its presence never decides whether work ended.
    unjudged: RefCell<HashSet<ConversationId>>,
    /// Enqueue before spawning: task scheduling must not give a later
    /// rest the first chance to bind an outstanding message.
    checking: RefCell<HashMap<ConversationId, VecDeque<Check>>>,
    held: RefCell<HashMap<ConversationId, Ends>>,
}

struct Ends {
    execution: BlockId,
    asked: Option<BlockId>,
}

struct Check {
    at: Timestamp,
    execution: Option<(AgentSession, Ends)>,
}

impl Core {
    pub fn rest_pending(&self, conversation: &ConversationId) -> bool {
        self.rest.unjudged.borrow().contains(conversation)
    }

    /// Revisit a wait when the owner tells us it changed. The session
    /// supplies the end exactly once, even if the work finished between
    /// two status changes or another check is already saving its result.
    pub fn follow_turn_end(&self, conversation: &ConversationId) {
        if self.is_closing() { return }
        let tree = self.agent().tree(&root_of(conversation));
        let running = self.control().working(conversation) || tree.as_ref().is_some_and(|tree| tree.is_running());
        if !running && tree.as_ref().is_some_and(|tree| !tree.rests()) { return }
        let last = tree.as_ref().and_then(|tree| last_ended_turn(tree.root().session()));
        self.plugins().conversation_running(conversation, running, last);
        if running {
            self.rest.unjudged.borrow_mut().insert(conversation.clone());
            return;
        }
        self.rest.unjudged.borrow_mut().remove(conversation);
        let execution = tree.and_then(|tree| {
            let session = tree.root().session();
            let execution = session.take_execution_end()?;
            let asked = self.starter().unshown(conversation, session.take_turn_ends_asked_by_user());
            Some((session.clone(), Ends { execution, asked: asked.map(|end| end.id) }))
        });
        let mut checking = self.rest.checking.borrow_mut();
        let check = Check { at: self.services().clock.now(), execution };
        if let Some(queue) = checking.get_mut(conversation) {
            // A wake can arrive before an earlier read of the wait returns.
            if check.execution.is_some() || queue.back().is_none_or(|last| last.execution.is_some()) {
                queue.push_back(check);
            }
            return;
        }
        if check.execution.is_none() && !self.rest.held.borrow().contains_key(conversation) { return }
        checking.insert(conversation.clone(), VecDeque::from([check]));
        let core = self.this();
        let conversation = conversation.clone();
        self.tasks().spawn_local(async move {
            loop {
                let check = core.rest.checking.borrow_mut().get_mut(&conversation).and_then(VecDeque::pop_front);
                let Some(Check { at, execution }) = check else { break };
                let previous = core.rest.held.borrow_mut().remove(&conversation);
                let ends = if let Some((session, mut ends)) = execution {
                    if ends.asked.is_none() { ends.asked = previous.and_then(|previous| previous.asked) }
                    if core.save_session("save", &conversation, &session).await.is_none() { break }
                    ends
                } else if let Some(previous) = previous { previous } else { continue };
                let Some(waiting) = core.retry_handoff("wait", &conversation, || core.control().waiting(&conversation)).await else { break };
                if waiting {
                    core.rest.held.borrow_mut().insert(conversation.clone(), ends);
                    continue;
                }
                let Some((end, asked, revision)) = core.saved_ends(&conversation, &ends.execution, ends.asked).await else { continue };
                let saved = SavedRest { end: as_plugin_end(end), at, revision };
                core.plugins().conversation_saved(&conversation, saved, asked.map(as_plugin_end), core.closing.clone()).await;
            }
            core.rest.checking.borrow_mut().remove(&conversation);
        });
    }

    /// A silent schedule can follow the user's answer before rest. Only
    /// the earlier answer belongs in the notification. Read both ends and
    /// the output revision from one snapshot of the selected path.
    async fn saved_ends(
        &self, conversation: &ConversationId, id: &BlockId, asked: Option<BlockId>,
    ) -> Option<(EndedTurn, Option<EndedTurn>, u64)> {
        self.retry_handoff("read", conversation, || {
            let (root, id, asked) = (root_of(conversation), id.clone(), asked.clone());
            self.store().databases().read(conversation, move |db| {
                let Some(end) = tree::saved_turn(db, &root, &id)? else { return Ok(None) };
                let notify = match asked.filter(|_| end.outcome != Terminal::Abort) {
                    Some(asked) if asked == id => Some(end.clone()),
                    Some(asked) => tree::saved_turn(db, &root, &asked)?,
                    None => None,
                };
                Ok(Some((end, notify, tree::output_revision(db)?)))
            })
        }).await??
    }

    pub async fn saved_end(
        &self, conversation: &ConversationId, id: BlockId,
    ) -> Result<Option<PluginEnd>, StorageError> {
        let root = root_of(conversation);
        let end = self.store().databases().read(conversation, move |db| tree::saved_turn(db, &root, &id)).await?;
        Ok(end.flatten().map(as_plugin_end))
    }

    /// Settle from the saved path, including when a later turn already
    /// runs. Don't open an archived or otherwise inactive session to look.
    pub async fn saved_input_result(
        &self, conversation: &ConversationId, input: jush_shared_types::TurnId,
    ) -> Result<Option<jush_plugin_interface::TurnStanding>, StorageError> {
        use jush_plugin_interface::TurnStanding;
        let root = root_of(conversation);
        if let Some(tree) = self.agent().ready_tree(&root).await {
            let session = tree.root().session();
            if session.phase() == jush_shared_types::SessionPhase::Idle {
                self.save_session("save input result", &input, session).await.ok_or(StorageError::Closed)?;
            }
        }
        let result = self.store().databases().read(conversation, move |db| tree::input_result(db, &root, &input)).await?;
        Ok(match result {
            Some(tree::InputResult::Ended(end)) => Some(TurnStanding::Ended { turn: as_plugin_end(end) }),
            Some(tree::InputResult::Pending) => Some(TurnStanding::Queued),
            Some(tree::InputResult::Missing) | None => None,
        })
    }

    /// Resolve an unbound request only at rest. A bound request instead
    /// reads the named end, even if another question is running by now.
    pub async fn saved_message_result(
        &self, conversation: &ConversationId, child: Option<jush_shared_types::NodeId>,
        message: BlockId, end: Option<BlockId>,
    ) -> Result<Option<jush_plugin_interface::TurnStanding>, StorageError> {
        use jush_plugin_interface::TurnStanding;
        let root = root_of(conversation);
        if end.is_none() && (self.restart_resumes().contains(conversation)
            || self.agent().tree(&root).is_some_and(|tree| tree.is_running())
            || self.control().working(conversation)
            || self.control().waiting(conversation).await?)
        {
            return Ok(Some(TurnStanding::Running));
        }
        let result = self.store().databases().read(conversation, move |db| {
            tree::message_result(db, &root, child.as_ref(), &message, end.as_ref())
        }).await?;
        Ok(match result {
            Some(tree::InputResult::Ended(end)) => Some(TurnStanding::Ended { turn: as_plugin_end(end) }),
            Some(tree::InputResult::Missing) => None,
            None | Some(tree::InputResult::Pending) => Some(TurnStanding::Queued),
        })
    }

    pub async fn save_session(
        &self, operation: &'static str, id: &impl Display, session: &AgentSession,
    ) -> Option<()> {
        if self.is_closing() { return None }
        session.flush_until(self.closed(), failed(operation, id)).await
    }

    pub async fn retry_handoff<T, E: Display, F: Future<Output = Result<T, E>>>(
        &self, operation: &'static str, id: &impl Display, attempt: impl FnMut() -> F,
    ) -> Option<T> {
        if self.is_closing() { return None }
        jush_shared_gates::retry_handoff(self.closed(), attempt, failed(operation, id)).await
    }
}

fn failed<E: Display>(operation: &'static str, id: &impl Display) -> impl Fn(&E) {
    move |error| tracing::warn!(event = "rest.check_failed", operation, %id, %error)
}

fn as_plugin_end(end: EndedTurn) -> PluginEnd {
    PluginEnd {
        id: end.id, at: end.created_at, outcome: super::outcome(end.outcome), answer: end.answer,
        error: end.error_message.map(|message| TurnError { message, code: end.error_code }),
    }
}

pub(crate) fn last_ended_turn(session: &AgentSession) -> Option<PluginEnd> {
    session.ended_turn_result().map(ended_turn)
}

/// The end `end` of a turn as a plugin reads it.
pub(crate) fn ended_turn(end: jush_agent_session::EndedTurn) -> PluginEnd {
    PluginEnd {
        id: end.id,
        at: end.at,
        outcome: match end.outcome {
            jush_agent_session::TurnOutcome::Answered => jush_web_api_protocol::conversations::TurnOutcome::Finished,
            jush_agent_session::TurnOutcome::Failed => jush_web_api_protocol::conversations::TurnOutcome::Failed,
            jush_agent_session::TurnOutcome::Stopped => jush_web_api_protocol::conversations::TurnOutcome::Stopped,
        },
        answer: end.answer,
        error: end.error.map(|error| TurnError { message: error.message, code: error.code }),
    }
}
