//! A requested wake binds one message to the work that asked. At rest the
//! saved path must hold that message before the execution's end. Check a
//! late or recovered request in the same way, also requiring saved rest.
//!
//!   admitted message -> waiting -> bound end -> saved notice -> receipt
//!                           |                      ^
//!                           +-- input or end gone -+
//!
//! Bind in the source's rest order. Copy attachments and deliver outside
//! that order. Never hold up the next rest for a slow recipient. Deletion
//! reads the outstanding requests before removing them with the source.

use std::collections::HashMap;

use jush_backend_database::{StorageError, tree::{self, EndedTurn, InputResult, Terminal}};
use jush_backend_database::wakes::{PendingWake, WakeState};
use jush_backend_device_access::root_of;
use jush_shared_types::{
    AgentMessage, AgentMessageEvent, BlockId, CompletionOutcome, Sender, SenderConversation, Timestamp, done_id,
};
use jush_web_api_protocol::ids::ConversationId;

use crate::schedules::message::{Finished, turn_end};
use crate::shard::Shard;

pub(super) struct DeletionReplies {
    round: u64,
    answers: HashMap<BlockId, AgentMessage>,
}

enum Told {
    Ended(EndedTurn),
    Removed,
    Deleted,
}

impl Shard {
    pub(crate) async fn recover_wakes(&self) {
        let control = &self.services().control;
        if let Some(wakes) = self.retry_handoff("recover wakes", self.user(), || control.recover_wakes(self.user().clone())).await {
            for wake in wakes { self.check_kept_wake(wake) }
        }
    }

    /// The recipient may have rested between admission and keeping the
    /// request. Without a new execution only this request can be due.
    pub(super) fn check_kept_wake(&self, wake: PendingWake) {
        let shard = self.this();
        self.tasks().spawn_local(async move {
            if let WakeState::Ready(notice) = &wake.state {
                shard.deliver_wake(&wake, notice.clone()).await;
                return;
            }
            let _binding = shard.rest.binding.acquire(wake.recipient.clone()).await;
            shard.check_wake(wake, None).await;
        });
    }

    pub(super) async fn bind_wakes(&self, conversation: &ConversationId, end: &BlockId) {
        let control = &self.services().control;
        let Some(wakes) = self.retry_handoff("read wakes", conversation, || control.conversation_wakes(conversation.clone())).await else { return };
        for wake in wakes {
            if wake.state == WakeState::Waiting { self.check_wake(wake, Some(end)).await }
        }
    }

    async fn still_waiting(&self, wake: &PendingWake) -> bool {
        let owner = self.delegation();
        let allowed = self.retry_handoff("check return address", &wake.message, || owner.may_reply(wake)).await;
        if allowed == Some(false) { self.settle_reply(wake, false).await; }
        allowed == Some(true)
    }

    async fn check_wake(&self, mut wake: PendingWake, end: Option<&BlockId>) {
        let control = &self.services().control;
        let read = self.retry_handoff("read wake input", &wake.message, || self.wake_result(&wake, end)).await;
        let Some((round, told)) = read.flatten() else { return };
        if let Told::Ended(end) = &told && wake.state == WakeState::Waiting {
            let bound = self.retry_handoff("bind wake", &wake.message, || control.bind_wake(&wake, end)).await;
            if bound != Some(true) { return }
            wake.state = WakeState::Bound(end.id.clone());
        }
        let shard = self.this();
        self.tasks().spawn_local(async move {
            let control = &shard.services().control;
            let source = shard.retry_handoff("read wake source", &wake.message, || control.conversation(wake.recipient.clone())).await;
            let Some(source) = source.flatten() else { return };
            if !shard.still_waiting(&wake).await { return }
            let mut notice = notice(&wake, source.title.as_deref(), round, &told, control.now());
            notice.content = shard.carry_attachments_of_notice(&wake.recipient, &wake.sender, notice.content).await;
            let stored = shard.retry_handoff("save wake notice", &wake.message, || control.settle_wake(&wake, &notice)).await;
            if stored == Some(true) { shard.deliver_wake(&wake, notice).await }
        });
    }

    async fn wake_result(
        &self, wake: &PendingWake, end: Option<&BlockId>,
    ) -> Result<Option<(u64, Told)>, StorageError> {
        let conversation = &wake.recipient;
        let root = root_of(conversation);
        let end = match &wake.state {
            WakeState::Ready(_) => return Ok(None),
            WakeState::Bound(id) => Some(id.clone()),
            WakeState::Waiting => end.cloned(),
        };
        if end.is_none() && (self.restart_resumes().contains(conversation)
            || self.agent().tree(&root).is_some_and(|tree| tree.is_running())
            || self.has_live_children(conversation).await)
        {
            return Ok(None);
        }
        let (node, message) = (wake.recipient_node.clone(), wake.message.clone());
        let result = self.services().conversations.read(conversation, move |db| {
            let result = tree::message_result(db, &root, node.as_ref(), &message, end.as_ref())?;
            let round = tree::node_record(db, &root)?.map_or(1, |node| node.round);
            Ok((round, result))
        }).await?;
        let Some((round, result)) = result else { return Ok(None) };
        let told = match result {
            InputResult::Pending => return Ok(None),
            InputResult::Missing => Told::Removed,
            InputResult::Ended(end) => Told::Ended(end),
        };
        Ok(Some((round, told)))
    }

    /// Capture answers before stopping the tree without claiming delivery.
    /// If preparation or deletion fails, the normal sender still owns them.
    pub(super) async fn prepare_wakes_for_deletion(
        &self, conversation: &ConversationId, title: Option<&str>,
    ) -> Result<DeletionReplies, StorageError> {
        let control = &self.services().control;
        let round = self.agent().tree(&root_of(conversation)).map_or(1, |tree| tree.root().record().round);
        let mut answers = HashMap::new();
        for wake in control.conversation_wakes(conversation.clone()).await? {
            if let Some((round, told @ Told::Ended(_))) = self.wake_result(&wake, None).await?
                && self.delegation().may_reply(&wake).await?
            {
                let mut answer = notice(&wake, title, round, &told, control.now());
                answer.content = self.carry_attachments_of_notice(conversation, &wake.sender, answer.content).await;
                answers.insert(wake.message, answer);
            }
        }
        Ok(DeletionReplies { round, answers })
    }

    pub(super) fn wake_after_deletion(&self, wake: PendingWake, title: Option<&str>, replies: &mut DeletionReplies) {
        // Only requests removed by the transaction count. A notice or end
        // saved while the tree stopped takes precedence over the preview.
        let outgoing = match &wake.state {
            WakeState::Ready(notice) => Some(notice.clone()),
            WakeState::Bound(end) => replies.answers.remove(&wake.message)
                .filter(|answer| answer.id == done_id(&root_of(&wake.recipient), end, &wake.sender_node)),
            WakeState::Waiting => replies.answers.remove(&wake.message),
        }.unwrap_or_else(|| notice(&wake, title, replies.round, &Told::Deleted, self.services().control.now()));
        let shard = self.this();
        self.tasks().spawn_local(async move { shard.deliver_wake(&wake, outgoing).await });
    }

    async fn deliver_wake(&self, wake: &PendingWake, notice: AgentMessage) {
        let owner = self.delegation();
        let delivered = self.retry_handoff("deliver wake", &wake.message, || owner.send_reply(wake, &notice)).await;
        let Some(delivered) = delivered else { return };
        if self.settle_reply(wake, delivered).await && delivered {
            tracing::info!(event = "wake.delivered", conversation = %wake.recipient, to_conversation = %wake.sender,
                message = %wake.message, notice = %notice.id, "a message's sender was woken");
        }
    }

    async fn settle_reply(&self, wake: &PendingWake, delivered: bool) -> bool {
        if !delivered {
            tracing::info!(event = "wake.revoked", sender = %wake.sender, message = %wake.message,
                asked = ?wake.reply_to, reason = "return_address_unavailable");
        }
        let control = &self.services().control;
        self.retry_handoff("acknowledge wake", &wake.message, || control.forget_wake(wake)).await.is_some()
    }
}

/// The notice that wakes `wake`'s sender with `told`, from the root of the
/// recipient, whose title is `title` and whose round is `round`; a notice of
/// no end is dated `now`.
fn notice(wake: &PendingWake, title: Option<&str>, round: u64, told: &Told, now: Timestamp) -> AgentMessage {
    let root = root_of(&wake.recipient);
    let name = Finished::name_of(&wake.recipient, title);
    let (end, at, outcome, content) = match told {
        Told::Ended(end) => (
            end.id.clone(),
            end.created_at,
            completion(end),
            format!(
                "The work a message from this agent started in {name} ended; its last turn {}",
                turn_end(&wake.recipient, end)
            ),
        ),
        Told::Removed => (
            wake.message.clone(),
            now,
            CompletionOutcome::Aborted,
            format!("The user edited {name} before the work this agent requested could be reported."),
        ),
        Told::Deleted => (
            wake.message.clone(),
            now,
            CompletionOutcome::Aborted,
            format!("The {name} was deleted before the work a message from this agent started ended."),
        ),
    };
    AgentMessage {
        id: done_id(&root, &end, &wake.sender_node),
        sender: Some(Sender {
            id: root.clone(),
            number: 0,
            description: "root session".to_owned(),
            round,
            conversation: Some(SenderConversation { id: root, title: title.map(str::to_owned), wakes: false }),
        }),
        recipient_id: wake.sender_node.clone(),
        timestamp: at,
        content,
        event: AgentMessageEvent::Completion { outcome },
        // The notice opens the conversation, at its end.
        origin: None,
    }
}

/// How a turn's end reads as a completion.
fn completion(end: &EndedTurn) -> CompletionOutcome {
    match end.outcome {
        Terminal::Response => CompletionOutcome::Completed,
        Terminal::Error => CompletionOutcome::Failed,
        Terminal::Abort => CompletionOutcome::Aborted,
    }
}
