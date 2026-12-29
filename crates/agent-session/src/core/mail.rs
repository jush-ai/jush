//! Admission of agent messages. A fresh ordinary send has no earlier
//! receipt to recover. Commit it before it can reach a turn. A notice
//! with its own recovery path can go straight to the live queue.

use jush_agent_store::{InputPurpose, PendingAgentInput};
use jush_shared_types::{AgentMessage, AgentMessageEvent, Block, TurnId};

use super::{Activity, SessionCore};
use crate::{
    ActionKind, AgentMessageDelivery, AgentMessageError, AgentSession, Notice, SessionEvent,
    input::Input, persist,
};

impl AgentSession {
    /// Accepts an agent message once. A fresh ordinary message that fails
    /// admission hasn't reached a turn. A missing answer proves nothing:
    /// the session finishes any write it has started.
    pub async fn accept_agent_message(
        &self,
        notice: Notice<'_>,
        mut message: AgentMessage,
    ) -> Result<AgentMessageDelivery, AgentMessageError> {
        if let Err(report) = garde::Validate::validate(&message) {
            return Err(AgentMessageError::Invalid(report.to_string()));
        }
        let s = &self.shared;
        let ordinary = notice.ordinary(&message);
        let purpose = notice.admit(&message, |turn, path| s.runtime.holds_input(turn, path))?;
        // Keep the window fixed across a lookup. Two ordinary sends with
        // the same ID must also check in commit order, even in the window.
        let order = if ordinary || s.read(|core| core.transcript.start() > 0) {
            Some(s.persist_gate.acquire().await)
        } else {
            None
        };
        let lookup = order.is_some() && s.read(|core| {
            core.transcript.position(&message.id).is_none() && !core.inputs.contains(message.id.as_str())
        });
        let stored = if lookup { s.store.received_input(&message.id).await? } else { None };
        let delivery = s.update(|core| {
            if let Some(receipt) = core.received(&mut message, &purpose, stored.as_ref())? {
                return Ok::<_, AgentMessageError>(Some(receipt));
            }
            let turn_id = match &core.activity {
                Activity::Running(run) => run.turn.clone(),
                _ => TurnId::try_from(message.id.as_str()).expect("a message id is never empty"),
            };
            let input = PendingAgentInput { turn_id, purpose, model: core.model.clone(), message };
            if ordinary {
                core.posting = Some(Box::new(input));
                Ok(None)
            } else {
                Ok(Some(core.receive(input)))
            }
        })?;
        if let Some(receipt) = delivery {
            drop(order);
            if !ordinary { self.flush().await? }
            return Ok(receipt);
        }

        let s = s.clone();
        tokio::task::spawn_local(async move {
            let _order = order.expect("an ordinary send holds the save order");
            let saved = persist::write_if_dirty(&s).await;
            let (receipt, taken) = s.update(|core| {
                let input = *core.posting.take().expect("the write owns the reservation");
                saved?;
                // The queue already contains this ID on disk. Only taking
                // it, not publishing it, should make another save due.
                core.published.agent_inputs.push(input.message.id.clone());
                let receipt = core.receive(input);
                Ok::<_, AgentMessageError>((receipt, !core.inputs.has_agent_input()))
            })?;
            // An idle failed turn can take the message synchronously.
            // Failing to save that move can't undo the earlier delivery.
            if taken && let Err(error) = persist::write_if_dirty(&s).await {
                s.emit(SessionEvent::Error { report: error.into() });
            }
            Ok(receipt)
        }).await.expect("the session finishes delivery")
    }
}

impl SessionCore {
    /// Check a duplicate against its own place in the history, not just
    /// whether the last turn failed.
    fn received(
        &mut self, message: &mut AgentMessage, purpose: &InputPurpose, stored: Option<&Block>,
    ) -> Result<Option<AgentMessageDelivery>, AgentMessageError> {
        if message.recipient_id != self.id {
            return Err(AgentMessageError::Recipient);
        }
        if self.disposing {
            return Err(AgentMessageError::Closed);
        }
        if self.preparing_edit() {
            return Err(AgentMessageError::Editing);
        }
        let written = self.transcript.find(&message.id).or(stored);
        let existing = self.inputs.agent_message(&message.id).or_else(|| {
            written.and_then(|block| match block {
                Block::AgentMessage(block) => Some(&block.message),
                _ => None,
            })
        });
        if let Some(existing) = existing {
            // The host stamps a plugin send on arrival. The plugin can't
            // repeat that time when it retries after losing its receipt.
            if matches!(purpose, InputPurpose::Message) && matches!(message.event, AgentMessageEvent::Plugin { .. }) {
                message.timestamp = existing.timestamp;
            }
            if existing != message || self.inputs.agent_inputs().any(|input| {
                input.message.id == message.id && &input.purpose != purpose
            }) {
                return Err(AgentMessageError::DifferentContent);
            }
            if self.inputs.agent_message(&message.id).is_some() {
                self.wake();
                return Ok(Some(self.agent_message_delivery()));
            }
            if self.no_turn_follows()
                && let Some(failure) = self.transcript.turn_failure()
                && self.written_after(&failure.id, &message.id)
            {
                return Ok(Some(AgentMessageDelivery::HeldByFailure));
            }
            return Ok(Some(AgentMessageDelivery::Woke));
        }
        if self.inputs.contains(message.id.as_str()) || written.is_some()
            || self.posting.as_ref().is_some_and(|pending| pending.message.id == message.id)
        {
            return Err(AgentMessageError::Conflict);
        }
        Ok(None)
    }

    fn receive(&mut self, input: PendingAgentInput) -> AgentMessageDelivery {
        let message = &input.message;
        let from_product = message.event.is_from_product();
        session_log!(
            self,
            info,
            event = "input.admitted",
            node = %self.id,
            turn = %input.turn_id,
            input = %message.id,
            kind = "agent_message",
            from_node = message.sender.as_ref().map(|sender| sender.id.to_string()),
            path = match (&self.activity, !from_product && self.failed_turn_holds()) {
                (Activity::Running(run), _) if !matches!(run.kind.as_ref(), ActionKind::Compact { .. }) => "pending_for_boundary",
                (_, true) => "failed_turn",
                (_, false) => "starts_turn",
            },
            held = self.held,
            "an agent message was admitted"
        );
        self.inputs.note_admitted(message.id.as_str(), self.clock.now());
        self.inputs.add(Input::Agent(input));
        if from_product {
            self.wake_for_product();
        } else {
            self.wake();
        }
        self.agent_message_delivery()
    }
}
