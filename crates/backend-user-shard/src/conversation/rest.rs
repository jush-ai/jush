//! A tree's change from working to resting. This is a signal, not the
//! authority to close an assignment. A delayed or missing notification
//! cannot decide the outcome of work.

use std::cell::RefCell;
use std::collections::HashMap;

use jush_agent_session::TurnOutcome;
use jush_backend_device_access::root_of;
use jush_shared_types::BlockId;
use jush_web_api_protocol::ids::ConversationId;

use crate::shard::Shard;

#[derive(Default)]
pub(crate) struct Rest {
    working: RefCell<HashMap<ConversationId, Option<BlockId>>>,
}

impl Shard {
    /// Whether the conversation's tree works on something whose rest
    /// `follow_turn_end` has yet to judge.
    pub(crate) fn rest_pending(&self, conversation: &ConversationId) -> bool {
        self.rest.working.borrow().contains_key(conversation)
    }

    /// A turn can finish before its tree rests. Schedules, explicit wakes and
    /// unread state follow that rest, not each intermediate answer.
    pub(crate) fn follow_turn_end(&self, conversation: &ConversationId) {
        if self.is_closing() {
            return;
        }
        let tree = self.agent().tree(&root_of(conversation));
        let mut working = self.rest.working.borrow_mut();
        match tree {
            Some(tree) if tree.is_running() => {
                working
                    .entry(conversation.clone())
                    .or_insert_with(|| tree.root().session().ended_turn());
            }
            // A tree no longer loaded did not end a turn as it closed.
            None => {
                working.remove(conversation);
            }
            Some(tree) => {
                // Keep waiting while this conversation still has live child
                // subagents: it is not truly at rest until its children settle.
                if self.subagents().has_live_children_sync(conversation) {
                    return;
                }
                let is_subagent = tree.is_subagent() || self.subagents().parents_of(conversation).is_some();
                let session = tree.root().session();
                let asked = self.unshown_end(conversation, session.take_turn_ends_asked_by_user());
                let Some(before) = working.remove(conversation) else {
                    return;
                };
                let ended = session.ended_turn_result().filter(|last| before.as_ref() != Some(&last.id));
                let Some(last) = ended else { return };
                let error = match last.outcome {
                    TurnOutcome::Failed => session.failed_turn().map(|failure| failure.message),
                    _ => None,
                };
                self.fire_done(conversation, last.clone(), error.clone());
                self.settle_wakes_at_rest(conversation, last.clone(), error);
                if !is_subagent && last.outcome != TurnOutcome::Stopped && let Some(asked) = asked {
                    self.announce_end(conversation.clone(), asked);
                }
            }
        }
    }
}
