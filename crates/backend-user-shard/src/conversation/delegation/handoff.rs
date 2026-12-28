//! A close has chosen the address. Recheck that exact recipient, never
//! choose another. Only acceptance holds the recipient's turn. A session
//! might itself need that turn before it can consume and save the input.

use std::time::Duration;

use jush_backend_database::{StorageError, tree::Delivery};
use jush_backend_database::wakes::{Handoff, PendingWake, ReportAction};
use jush_backend_device_access::root_of;
use jush_shared_types::AgentMessage;

use super::{Delegation, retry, text};

impl Delegation {
    pub(in crate::conversation) async fn may_reply(&self, wake: &PendingWake) -> Result<bool, StorageError> {
        if wake.sender_node != root_of(&wake.sender) { return Ok(false) }
        let scope = self.host.control().reply_scope(self.host.user().clone(), wake.sender.clone()).await?;
        Ok(scope.accepts(wake.reply_to))
    }

    /// The saved notice can outlive both the source conversation and the
    /// asking assignment. Never substitute the member's latest assignment.
    pub(in crate::conversation) async fn send_reply(
        &self, wake: &PendingWake, notice: &AgentMessage,
    ) -> Result<bool, String> {
        if notice.recipient_id != wake.sender_node { return Ok(false) }
        let to = &wake.sender;
        self.await_recovery(to).await;
        let pending = {
            let target = self.target(to).await;
            if !self.may_reply(wake).await.map_err(text)? { return Ok(false) }
            match self.host.delivery(to, notice.id.clone(), Some(notice.clone())).await? {
                Delivery::Written => return Ok(true),
                Delivery::Conflict => {
                    tracing::error!(event = "wake.conflict", %to, notice = %notice.id);
                    return Err("a different message has the wake's ID".to_owned());
                }
                Delivery::Queued | Delivery::Absent => {}
            }
            let recipient = target.for_reply().await?;
            if !self.may_reply(wake).await.map_err(text)? { return Ok(false) }
            recipient.accept(notice.clone(), wake.reply_to).await?
        };
        // The session can need the very same turn to open the continuation.
        if !pending.saved(&self.host).await? { return Err("the backend is shutting down".to_owned()) }
        if self.host.delivery(to, notice.id.clone(), Some(notice.clone())).await? == Delivery::Written {
            return Ok(true);
        }
        if !self.may_reply(wake).await.map_err(text)? { return Ok(false) }
        Err("the sender has not saved the reply".to_owned())
    }

    /// Replace the live wait with a handoff before publishing the close.
    /// Read by key, including on retries: a reused member may have many
    /// outstanding reports, each addressed to a different assignment.
    pub(super) fn queue_report(&self, report: Handoff) {
        if !self.host.await_report(&report) { return }
        let work = self.clone();
        self.host.submit(async move {
            work.await_recovery(&report.to).await;
            let mut delay = Duration::from_secs(1);
            while !work.host.stopping() {
                match work.hand_off(&report).await {
                    Ok(()) => {
                        if work.host.release_report(&report.to, &report.message) {
                            work.settle_parent_if_waiting(&report.to);
                        }
                        return;
                    }
                    Err(error) => {
                        tracing::warn!(event = "delegation.delivery_failed", child = %report.child, message = %report.message, %error);
                        if !retry(&work.host, &mut delay).await { return }
                    }
                }
            }
        });
    }

    async fn hand_off(&self, report: &Handoff) -> Result<(), String> {
        let control = self.host.control();
        let Some(payload) = control.pending_report(report).await.map_err(text)? else { return Ok(()) };
        let to = &report.to;
        let target = self.target(to).await;
        let Some(received) = target.receive(payload).await? else { return Ok(()) };
        // Taking the input may itself need the recipient's turn. Neither
        // the turn nor the selected path can escape receive().
        let result = match received {
            ReportAction::Done(result) => result,
            ReportAction::Wait(input, pending) => {
                if !pending.saved(&self.host).await? { return Ok(()) }
                self.host.confirm_report(input).await?
            }
        };
        tracing::info!(event = "delegation.handoff", child = %report.child, message = %report.message, %to, result);
        Ok(())
    }
}
