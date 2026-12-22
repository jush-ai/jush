//! The turns ACP clients show: those that answer a client's prompt, while
//! that client follows the conversation, and those whose end the client was
//! told before it left. Such an end marks nothing unread and notifies
//! nothing, since the client shows it as a page in front of the user does;
//! the end of one whose client left untold marks and notifies as any other
//! turn the user asked for.
//!
//! A turn answers the latest message before its end, so a turn a subagent's
//! report wakes after a prompt's answer is shown by the client too. A session
//! adds its prompt's message before the message goes to the conversation, so
//! no end of it can come first. The ends are judged at the tree's rest
//! (`Core::follow_turn_end`), which may come after the client left: the
//! session's connection may be gone while its task still waits, and a
//! schedule's turn queued behind may delay the rest. A message is forgotten
//! once its session lets go of the conversation and nothing it told waits
//! for a rest, or once a rest judged an end answering a later `user` block
//! of its session after one answering it.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};

use jush_agent_session::AskedTurnEnd;
use jush_shared_types::{BlockId, TurnId};
use jush_web_api_protocol::ids::ConversationId;
use tokio_util::sync::CancellationToken;

use jush_core::Core;

use crate::server_starter::ServerSide;

/// By conversation, the messages ACP sessions sent, each with whether its
/// session follows the conversation and the ends the client was told.
#[derive(Default)]
pub(crate) struct ShownTurns {
    messages: RefCell<HashMap<ConversationId, HashMap<TurnId, Asked>>>,
    /// The number of the next session.
    next: Cell<u64>,
}

struct Asked {
    session: u64,
    /// The session's connection while the session follows; none once it let
    /// the conversation go.
    following: Option<CancellationToken>,
    /// A rest judged an end answering it.
    answered: bool,
    told: HashSet<BlockId>,
}

impl Asked {
    fn follows(&self) -> bool {
        self.following.as_ref().is_some_and(|ended| !ended.is_cancelled())
    }
}

impl ShownTurns {
    /// The turns ACP clients show of `core`'s conversations.
    pub(crate) fn of(core: &Core) -> &Self {
        &ServerSide::of(core).shown_turns
    }

    /// A number for a new session, which names it in [`add`](Self::add).
    pub(crate) fn session(&self) -> u64 {
        let number = self.next.get();
        self.next.set(number + 1);
        number
    }

    /// The session `session`, following `conversation` on the connection
    /// `ended` cancels, sends `message`.
    pub(crate) fn add(&self, conversation: &ConversationId, session: u64, message: &TurnId, ended: &CancellationToken) {
        let asked = Asked {
            session,
            following: Some(ended.clone()),
            answered: false,
            told: HashSet::new(),
        };
        self.messages.borrow_mut().entry(conversation.clone()).or_default().insert(message.clone(), asked);
    }

    /// Whether `message` of `conversation` is still kept.
    pub(crate) fn holds(&self, conversation: &ConversationId, message: &TurnId) -> bool {
        self.messages.borrow().get(conversation).is_some_and(|messages| messages.contains_key(message))
    }

    /// The conversation did not take `message`.
    pub(crate) fn remove(&self, conversation: &ConversationId, message: &TurnId) {
        self.change(conversation, |messages| {
            messages.remove(message);
        });
    }

    /// The client of the session that sent `message` was told `end`, an end
    /// of a turn answering it, while its connection lasts.
    pub(crate) fn told(&self, conversation: &ConversationId, message: &TurnId, end: &BlockId) {
        let mut all = self.messages.borrow_mut();
        let asked = all.get_mut(conversation).and_then(|messages| messages.get_mut(message));
        if let Some(asked) = asked.filter(|asked| asked.follows()) {
            asked.told.insert(end.clone());
        }
    }

    /// The session that sent `sent` no longer follows `conversation`. What
    /// its client was told stays for the rest that judges it, unless that
    /// rest was `judged` already.
    pub(crate) fn release(&self, conversation: &ConversationId, sent: &[TurnId], judged: bool) {
        self.change(conversation, |messages| {
            for message in sent {
                let Some(asked) = messages.get_mut(message) else {
                    continue;
                };
                if judged || asked.told.is_empty() {
                    messages.remove(message);
                } else {
                    asked.following = None;
                }
            }
        });
    }

    /// The newest of `ends`, taken at a rest of `conversation`, that no
    /// client shows; none when clients show them all. What the clients were
    /// told is forgotten then, as are the messages of sessions that no longer
    /// follow, and each answered message of a session but the one its newest
    /// end answers: a later `user` block came after it, so only a rewrite of
    /// the path, as the page's Regenerate makes, answers it again.
    pub(crate) fn unshown(&self, conversation: &ConversationId, ends: Vec<AskedTurnEnd>) -> Option<AskedTurnEnd> {
        let mut all = self.messages.borrow_mut();
        let Some(messages) = all.get_mut(conversation) else {
            return ends.into_iter().last();
        };
        // The ends are in the order of the path.
        let mut latest = HashMap::<u64, TurnId>::new();
        for request in ends.iter().filter_map(|end| end.request.as_ref()) {
            if let Some(asked) = messages.get_mut(request) {
                asked.answered = true;
                latest.insert(asked.session, request.clone());
            }
        }
        let shown = |end: &AskedTurnEnd| {
            let asked = end.request.as_ref().and_then(|request| messages.get(request));
            asked.is_some_and(|asked| asked.told.contains(&end.end.id) || asked.follows())
        };
        let unshown = ends.into_iter().rev().find(|end| !shown(end));
        messages.retain(|message, asked| {
            asked.told.clear();
            let passed = asked.answered && latest.get(&asked.session).is_some_and(|latest| latest != message);
            asked.follows() && !passed
        });
        if messages.is_empty() {
            all.remove(conversation);
        }
        unshown
    }

    fn change(&self, conversation: &ConversationId, change: impl FnOnce(&mut HashMap<TurnId, Asked>)) {
        let mut all = self.messages.borrow_mut();
        let Some(messages) = all.get_mut(conversation) else {
            return;
        };
        change(messages);
        if messages.is_empty() {
            all.remove(conversation);
        }
    }
}
