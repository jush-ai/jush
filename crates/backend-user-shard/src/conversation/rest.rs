//! A rest groups executions while a tree waits for its commands and
//! children. It produces no answer. Take the execution's terminal ID once,
//! then read that exact end from the saved path. Only the session saves;
//! retries never submit an action. Delivery runs outside the source's order.

use std::cell::RefCell;
use std::collections::HashSet;
use std::fmt::Display;
use std::time::Duration;

use jush_backend_database::tree::{self, EndedTurn, Terminal};
use jush_backend_device_access::root_of;
use jush_shared_gates::KeyedSerialGate;
use jush_shared_types::BlockId;
use jush_web_api_protocol::ids::ConversationId;

use crate::shard::Shard;

#[derive(Default)]
pub(crate) struct Rest {
    /// For ACP disconnects only. A client can leave before its last reply
    /// is judged, but its presence never decides whether work ended.
    unjudged: RefCell<HashSet<ConversationId>>,
    pub(super) binding: KeyedSerialGate<ConversationId>,
}

impl Shard {
    pub(crate) fn rest_pending(&self, conversation: &ConversationId) -> bool {
        self.rest.unjudged.borrow().contains(conversation)
    }

    pub(crate) fn follow_turn_end(&self, conversation: &ConversationId) {
        if self.is_closing() { return }
        let root = root_of(conversation);
        let Some(tree) = self.agent().tree(&root) else {
            self.rest.unjudged.borrow_mut().remove(conversation);
            return;
        };
        if tree.is_running() || self.subagents().has_live_children_sync(conversation) {
            self.rest.unjudged.borrow_mut().insert(conversation.clone());
            return;
        }
        let session = tree.root().session();
        self.rest.unjudged.borrow_mut().remove(conversation);
        let asked = self.unshown_end(conversation, session.take_turn_ends_asked_by_user());
        let Some(id) = session.take_execution_end() else { return };
        let asked = asked.filter(|_| !tree.is_subagent() && self.subagents().parents_of(conversation).is_none());
        let at = self.services().control.now();
        let session = session.clone();
        let shard = self.this();
        let conversation = conversation.clone();
        self.tasks().spawn_local(async move {
            // Reserve the first qualifying rest for each wake, even if its
            // save needs a retry. No other channel needs to wait its turn.
            let saved = async {
                shard.retry_handoff("save", &conversation, || session.flush()).await?;
                drop(session);
                let (end, notify) = shard.saved_ends(&conversation, &id, asked).await?;
                if let Some((asked, revision)) = notify { shard.announce_end(conversation.clone(), asked, revision) }
                shard.fire_done(conversation.clone(), end, at);
                Some(id)
            };
            let (_binding, end) = tokio::join!(shard.rest.binding.acquire(conversation.clone()), saved);
            if let Some(end) = end { shard.bind_wakes(&conversation, &end).await }
        });
    }

    /// A silent schedule can follow the user's answer before rest. Only
    /// the earlier answer belongs in the notification. Read both ends and
    /// the output revision from one snapshot of the selected path.
    async fn saved_ends(
        &self, conversation: &ConversationId, id: &BlockId, asked: Option<BlockId>,
    ) -> Option<(EndedTurn, Option<(EndedTurn, u64)>)> {
        self.retry_handoff("read", conversation, || {
            let (root, id, asked) = (root_of(conversation), id.clone(), asked.clone());
            self.services().conversations.read(conversation, move |db| {
                let Some(end) = tree::saved_turn(db, &root, &id)? else { return Ok(None) };
                let notify = match asked.filter(|_| end.outcome != Terminal::Abort) {
                    Some(asked) if asked == id => Some(end.clone()),
                    Some(asked) => tree::saved_turn(db, &root, &asked)?,
                    None => None,
                };
                let notify = match notify {
                    Some(answer) => Some((answer, tree::output_revision(db)?)),
                    None => None,
                };
                Ok(Some((end, notify)))
            })
        }).await??
    }

    /// Only for the idempotent step that failed. Do not interrupt a save
    /// in flight. A minute bounds the delay after a long storage outage.
    pub(crate) async fn retry_handoff<T, E: Display, F: Future<Output = Result<T, E>>>(
        &self, operation: &'static str, id: &impl Display, mut attempt: impl FnMut() -> F,
    ) -> Option<T> {
        let mut delay = Duration::from_secs(1);
        while !self.is_closing() {
            match attempt().await {
                Ok(value) => return Some(value),
                Err(error) => tracing::warn!(event = "rest.check_failed", operation, %id, %error),
            }
            tokio::select! {
                _ = self.closed() => break,
                _ = tokio::time::sleep(delay) => delay = (delay * 2).min(Duration::from_secs(60)),
            }
        }
        None
    }
}
