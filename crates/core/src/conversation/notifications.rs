//! The push notifications of the user's conversations.
//!
//! Three things notify:
//!
//! - a turn of the root that the user asked for and that ends, with an
//!   answer or an error, once the conversation no longer runs;
//! - an agent's request for a credential;
//! - what the agent sends with `jush notify send`.
//!
//! The core decides what notifies; its starter decides where each goes and
//! delivers it, and says whether a page already showed it.
//!
//! A turn notifies only when the user asked for it: one a schedule's message
//! or another conversation's started notifies nothing
//! (`jush_agent_session::AgentSession::take_turn_ends_asked_by_user`), and its
//! agent tells what is worth telling with `jush notify send`. A schedule's
//! run queued behind the user's turn never hides it (§ Telling turns apart).
//! The same end, kept on the conversation's row, is what alone marks the
//! conversation unread in the sidebar, so a dot and a notification never
//! disagree.
//!
//! A turn the user stopped notifies nothing, since the user was there. The
//! end of a turn that answers an ACP client's prompt, while that client
//! follows the conversation or once it was told the end, neither notifies nor
//! marks the conversation unread: the client shows it
//! (`crate::acp::ShownTurns`).
//!
//! # Telling turns apart
//!
//! A turn's end is told apart from the turns that ended before by the turn that
//! had ended last when the tree started to work, which the core keeps while it
//! works. The session keeps the ends of turns the user asked for, judged as
//! each turn's inputs and end arrived, and the core takes them at each rest:
//! the latest of those it took at the rest after work that no ACP client
//! shows is the one notified of, so a turn that starts after it never stands
//! in for it, and a compaction or a retry since changes nothing.
//!
//! - A turn that starts and ends between two status changes still notifies.
//! - Work that ends no turn, such as a compaction or a retry the user stopped,
//!   notifies nothing.

use std::cell::RefCell;
use std::collections::HashMap;

use jush_agent_session::{EndedTurn, TurnOutcome};
use jush_core_device_access::root_of;
use jush_core_store::conversation_index::AskedEnd;
use jush_core_sync::Part;
use jush_shared_types::BlockId;
use jush_web_api_protocol::ids::ConversationId;
use jush_web_api_protocol::credential_requests::CredentialRequestId;
use jush_web_api_protocol::push::{ANSWER_START_CHARS, PushMessage};

use crate::Core;

/// What the core keeps for the notifications of its conversations.
#[derive(Default)]
pub(crate) struct Notifications {
    /// Each conversation whose tree works, with the block that ended its
    /// latest ended turn when the work started.
    working: RefCell<HashMap<ConversationId, Option<BlockId>>>,
}

impl Core {
    /// Whether the conversation's tree works on something whose rest
    /// `follow_turn_end` has yet to judge.
    pub(crate) fn rest_pending(&self, conversation: &ConversationId) -> bool {
        self.notifications.working.borrow().contains_key(conversation)
    }

    /// Follows the conversation's status: as its tree starts to run, notes
    /// the turn that had ended last; as it rests after work that ended a
    /// turn, runs the schedules that wait for it to finish
    /// (`Core::fire_done`), and notifies of the latest turn the user asked
    /// for that ended since and no ACP client shows, unless the user stopped
    /// the last one. Called on each change of the tree's status.
    pub(crate) fn follow_turn_end(&self, conversation: &ConversationId) {
        if self.is_closing() {
            return;
        }
        let tree = self.agent().tree(&root_of(conversation));
        let mut working = self.notifications.working.borrow_mut();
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
                let session = tree.root().session();
                // Taken at every rest, whatever follows, so a turn is
                // notified of at most once, and only at the rest after it.
                // A turn an ACP client shows is the client's, as a page in
                // front of the user shows it.
                let ends = session.take_turn_ends_asked_by_user();
                let taken = ends.len();
                let asked = self.shown_turns().unshown(conversation, ends);
                if taken > 0 && asked.is_none() {
                    tracing::info!(event = "conversation.turn_end_shown", %conversation, "an ACP client shows the ends of the turns it asked for");
                }
                let Some(before) = working.remove(conversation) else {
                    return;
                };
                let Some(last) = session.ended_turn_result() else {
                    return;
                };
                if before.as_ref() == Some(&last.id) {
                    return;
                }
                let error = match last.outcome {
                    TurnOutcome::Failed => session.failed_turn().map(|failure| failure.message),
                    _ => None,
                };
                self.fire_done(conversation, last.clone(), error.clone());
                self.settle_wakes_at_rest(conversation, last.clone(), error);
                // A turn the user stopped last says the user was there.
                if last.outcome == TurnOutcome::Stopped {
                    return;
                }
                let Some(ended) = asked.map(|asked| asked.end) else {
                    return;
                };
                let this = self.this();
                let conversation = conversation.clone();
                self.tasks().spawn_local(async move {
                    this.mark_asked_end(&conversation, &ended).await;
                    this.notify_turn_end(conversation, ended).await;
                });
            }
        }
    }

    /// Keeps `ended` on the conversation's row, which marks it unread until
    /// the user reads it: the output revision at this rest holds the turn's
    /// end.
    async fn mark_asked_end(&self, conversation: &ConversationId, ended: &EndedTurn) {
        let end = AskedEnd {
            revision: self.summary_facts(conversation).await.revision,
            failed: ended.outcome == TurnOutcome::Failed,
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

    /// Notifies of `ended`, a turn the user asked for that the
    /// conversation's root ended with an answer or an error.
    async fn notify_turn_end(&self, conversation: ConversationId, ended: EndedTurn) {
        let Some(title) = self.conversation_title(&conversation).await else {
            return;
        };
        let turn = ended.id.as_str().to_owned();
        let message = match ended.outcome {
            TurnOutcome::Answered => PushMessage::TurnFinished {
                conversation_id: conversation,
                title,
                turn,
                answer_start: ended
                    .answer
                    .map(|answer| answer.chars().take(ANSWER_START_CHARS).collect()),
            },
            TurnOutcome::Failed => PushMessage::TurnFailed {
                conversation_id: conversation,
                title,
                turn,
            },
            TurnOutcome::Stopped => return,
        };
        self.notify(message).await;
    }

    /// Sends `message` to the user through the starter; a failure is logged.
    async fn notify(&self, message: PushMessage) {
        if let Err(error) = self.starter().notify(message).await {
            tracing::warn!(event = "notification.failed", user = %self.user(), error = &error as &dyn std::error::Error, "a notification was not sent");
        }
    }

    /// Notifies that an agent of the conversation asks the user to save the
    /// credential `name`.
    pub(crate) fn notify_asked(&self, conversation: &ConversationId, request: CredentialRequestId, name: String) {
        let this = self.this();
        let conversation = conversation.clone();
        self.tasks().spawn_local(async move {
            let Some(title) = this.conversation_title(&conversation).await else {
                return;
            };
            let message = PushMessage::CredentialRequest {
                conversation_id: conversation,
                title,
                request,
                name,
            };
            this.notify(message).await;
        });
    }

    /// The conversation's title, null while it has none; none when the
    /// conversation is gone or cannot be read.
    async fn conversation_title(&self, conversation: &ConversationId) -> Option<Option<String>> {
        match self.store().conversation(conversation.clone()).await {
            Ok(record) => record.map(|record| record.title),
            Err(error) => {
                tracing::warn!(event = "notification.conversation_read_failed", %conversation, %error, "a conversation was not read for its notification");
                None
            }
        }
    }
}
