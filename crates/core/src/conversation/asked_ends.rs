//! The ends of the turns the user asked for, which mark a conversation
//! unread.
//!
//! Such an end is a turn of the root that the user asked for and that ends,
//! with an answer or an error, judged once the conversation no longer runs.
//! It is kept on the conversation's row, which marks the conversation unread
//! in the sidebar, and handed to the plugins that follow the conversation
//! (`Request::ConversationRunning`), one of which may tell the user: a dot
//! and what a plugin tells never disagree.
//!
//! A turn that a plugin's message or another conversation's started is none
//! (`jush_agent_session::AgentSession::take_turn_ends_asked_by_user`). A
//! plugin's message queued behind the user's turn never hides that turn (§
//! Telling turns apart).
//!
//! Nor is one judged when the user stopped the last turn, since the user was
//! there. The end of a turn that answers an ACP client's prompt, while that
//! client follows the conversation or once it was told the end, is none
//! either: the client shows it (`crate::acp::ShownTurns`).
//!
//! # Telling turns apart
//!
//! A turn's end is told apart from the turns that ended before by the turn that
//! had ended last when the tree started to work, which the core keeps while it
//! works. The session keeps the ends of turns the user asked for, judged as
//! each turn's inputs and end arrived, and the core takes them at each rest:
//! the latest of those it took at the rest after work that no ACP client
//! shows is the one that counts, so a turn that starts after it never stands
//! in for it, and a compaction or a retry since changes nothing.
//!
//! - A turn that starts and ends between two status changes still counts.
//! - Work that ends no turn, such as a compaction or a retry the user stopped,
//!   leaves the conversation as it was.

use std::cell::RefCell;
use std::collections::HashMap;

use jush_agent_session::AgentSession;
use jush_core_device_access::root_of;
use jush_core_store::conversation_index::AskedEnd;
use jush_core_sync::Part;
use jush_plugin_interface::{EndedTurn, TurnError};
use jush_shared_types::BlockId;
use jush_web_api_protocol::conversations::TurnOutcome;
use jush_web_api_protocol::ids::ConversationId;

use crate::Core;

/// What the core keeps to judge the ends of its conversations' turns.
#[derive(Default)]
pub(crate) struct AskedEnds {
    /// Each conversation whose tree works, with the block that ended its
    /// latest ended turn when the work started.
    working: RefCell<HashMap<ConversationId, Option<BlockId>>>,
}

impl Core {
    /// Whether the conversation's tree works on something whose rest
    /// `follow_turn_end` has yet to judge.
    pub(crate) fn rest_pending(&self, conversation: &ConversationId) -> bool {
        self.asked_ends.working.borrow().contains_key(conversation)
    }

    /// Follows the conversation's status: as its tree starts to run, notes
    /// the turn that had ended last; as it rests after work that ended a
    /// turn, marks the conversation unread by the latest turn the user asked
    /// for that ended since and no ACP client shows, unless the user stopped
    /// the last one, and answers that turn. Called on each change of the
    /// tree's status.
    pub(crate) fn follow_turn_end(&self, conversation: &ConversationId) -> Option<EndedTurn> {
        if self.is_closing() {
            return None;
        }
        let tree = self.agent().tree(&root_of(conversation));
        let mut working = self.asked_ends.working.borrow_mut();
        match tree {
            Some(tree) if tree.is_running() => {
                working
                    .entry(conversation.clone())
                    .or_insert_with(|| tree.root().session().ended_turn());
                None
            }
            // A tree no longer loaded did not end a turn as it closed.
            None => {
                working.remove(conversation);
                None
            }
            Some(tree) => {
                let session = tree.root().session();
                // Taken at every rest, whatever follows, so a turn counts
                // at most once, and only at the rest after it.
                // A turn an ACP client shows is the client's, as a page in
                // front of the user shows it.
                let ends = session.take_turn_ends_asked_by_user();
                let taken = ends.len();
                let asked = self.shown_turns().unshown(conversation, ends);
                if taken > 0 && asked.is_none() {
                    tracing::info!(event = "conversation.turn_end_shown", %conversation, "an ACP client shows the ends of the turns it asked for");
                }
                let before = working.remove(conversation)?;
                let last = last_ended_turn(&session)?;
                if before.as_ref() == Some(&last.id) {
                    return None;
                }
                // A turn the user stopped last says the user was there.
                if last.outcome == TurnOutcome::Stopped {
                    return None;
                }
                let ended = ended_turn(asked?.end);
                let failed = ended.outcome == TurnOutcome::Failed;
                let this = self.this();
                let conversation = conversation.clone();
                self.tasks().spawn_local(async move {
                    this.mark_asked_end(&conversation, failed).await;
                });
                Some(ended)
            }
        }
    }

    /// Keeps the end of a turn the user asked for, `failed` or answered, on
    /// the conversation's row, which marks it unread until the user reads
    /// it: the output revision at this rest holds the turn's end.
    async fn mark_asked_end(&self, conversation: &ConversationId, failed: bool) {
        let end = AskedEnd {
            revision: self.summary_facts(conversation).await.revision,
            failed,
        };
        match self.store().keep_asked_end(conversation.clone(), end).await {
            Ok(true) => self.mark(Part::Conversation(conversation.clone())),
            Ok(false) => {}
            Err(error) => tracing::warn!(
                event = "conversation.asked_end_unsaved",
                %conversation,
                %error,
                "the end of a turn the user asked for was not kept, so it shows as read"
            ),
        }
    }
}

/// `session`'s last ended turn, a failed one with its error's message, as a
/// plugin reads it.
pub(crate) fn last_ended_turn(session: &AgentSession) -> Option<EndedTurn> {
    session.ended_turn_result().map(ended_turn)
}

/// The end `end` of a turn as a plugin reads it.
pub(crate) fn ended_turn(end: jush_agent_session::EndedTurn) -> EndedTurn {
    EndedTurn {
        id: end.id,
        at: end.at,
        outcome: match end.outcome {
            jush_agent_session::TurnOutcome::Answered => TurnOutcome::Finished,
            jush_agent_session::TurnOutcome::Failed => TurnOutcome::Failed,
            jush_agent_session::TurnOutcome::Stopped => TurnOutcome::Stopped,
        },
        answer: end.answer,
        error: end.error.map(|error| TurnError { message: error.message, code: error.code }),
    }
}

