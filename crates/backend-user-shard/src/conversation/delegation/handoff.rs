//! A close has chosen the address. Recheck that exact recipient, never
//! choose another. Only acceptance holds the recipient's turn. A session
//! might itself need that turn before it can consume and save the input.

use std::time::Duration;

use jush_backend_database::{StorageError, tree::Delivery};
use jush_backend_database::wakes::{Handoff, PendingReport, PendingWake, ReportPhase};
use jush_backend_device_access::root_of;
use jush_shared_types::AgentMessage;

use super::{Delegation, Pending, Target, retry, text};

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
            let recipient = target.recipient().await?;
            recipient.release_failure().await;
            if !self.may_reply(wake).await.map_err(text)? { return Ok(false) }
            recipient.accept_reply(notice.clone(), wake.reply_to).await?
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
        let Some((result, pending)) = target.receive(report, payload).await? else { return Ok(()) };
        // A top-level recipient can have no other reason to be opened at
        // startup. Keep the report discoverable until the session has saved
        // the block. The session itself may need the gate to take the input.
        if let Some(pending) = pending {
            if !pending.saved(&self.host).await? { return Ok(()) }
            if self.host.delivery(to, report.message.clone(), None).await? != Delivery::Written {
                return Err("the recipient closed before saving the report".to_owned());
            }
        }
        control.acknowledge(report).await.map_err(text)?;
        tracing::info!(event = "delegation.handoff", child = %report.child, message = %report.message, %to, result);
        Ok(())
    }
}

impl Target {
    async fn receive(
        self, report: &Handoff, payload: PendingReport,
    ) -> Result<Option<(&'static str, Option<Pending>)>, String> {
        let host = self.host();
        let control = host.control();
        let PendingReport { mut notice, site, phase } = payload;
        let to = self.id();
        let received = host.delivery(&to, report.message.clone(), Some(notice.clone())).await?;
        if received == Delivery::Conflict {
            tracing::error!(event = "delegation.receipt_conflict", child = %report.child, message = %report.message, %to,
                "the saved input differs from the report; keeping both for inspection");
            return Err("a conflicting receipt prevents delivery".to_owned());
        }
        let mut pending = None;
        let result = if received == Delivery::Written {
            "already_received"
        } else if !control.report_waiting(report).await.map_err(text)? {
            "recipient_changed"
        } else {
            let recipient = self.recipient().await?;
            if received == Delivery::Queued {
                // Restoring the tree continues its checkpoint. Do not
                // offer the message again or start a second turn.
                pending = Some(recipient.pending());
                "already_received"
            } else if let Some(origin) = &site && !recipient.contains(origin).await? {
                "branch_changed"
            } else {
                if phase == ReportPhase::Prepare {
                    notice.content = self.carry(&report.child, &notice.content).await?;
                    if !control.prepare_report(report, &notice).await.map_err(text)? {
                        return Ok(None);
                    }
                }
                recipient.release_failure().await;
                if !control.report_waiting(report).await.map_err(text)? {
                    "recipient_changed"
                } else {
                    // A legacy notice still carries the original call site.
                    notice.origin = None;
                    pending = Some(recipient.accept_report(notice).await?);
                    "received"
                }
            }
        };
        Ok(Some((result, pending)))
    }
}
