//! The answers to the package's offers. A task that connects to Skydive names
//! itself in the package's message; the plugin fetches what it offers, has
//! the Providers service open the session with the user's subscription
//! (`PluginPort::start_realtime`), and hands the answer back.

use std::cell::RefCell;
use std::collections::HashSet;

use jush_command_package_skydive_protocol::skydive::{
    Answer, AnswerInput, AnswerResult, Offer, OfferInput, OfferResult, SkydiveOperation, TaskId,
};
use jush_plugin_interface::{
    CallKind, MediaRefusal, PluginError, PluginPort, PortFailure, PortRefusal, RealtimeAsk, RealtimeRefusal,
};
use jush_shared_types::RealtimeKind;

use crate::page;

#[derive(Default)]
pub(crate) struct Offers {
    /// The attempts being answered: the package names an offer again in each
    /// message until it has the answer.
    answering: RefCell<HashSet<String>>,
}

impl Offers {
    /// Has what `task` offers answered.
    pub async fn answer(&self, task: &TaskId, port: &PluginPort) -> Result<(), PluginError> {
        let input = OfferInput { id: task.clone() };
        let offered: OfferResult = page::run(port, SkydiveOperation::Offer, input, CallKind::Operates).await?;
        let Some(Offer { attempt, session, sdp }) = offered.offer else {
            return Ok(());
        };
        if !self.answering.borrow_mut().insert(attempt.clone()) {
            return Ok(());
        }
        let ask = RealtimeAsk { kind: RealtimeKind::Skydive, session, sdp };
        let answer = match port.start_realtime(ask).await {
            Ok(session) => Answer::Opened { sdp: session.sdp },
            Err(failure) => Answer::Refused { reason: words(failure) },
        };
        let input = AnswerInput { id: task.clone(), attempt: attempt.clone() };
        let handed = page::run_reading::<AnswerResult, _>(port, SkydiveOperation::Answer, input, &answer).await;
        self.answering.borrow_mut().remove(&attempt);
        handed?;
        Ok(())
    }
}

/// Why no session was opened, as the agent and the user read it after "sd1
/// failed after 2 s: ".
fn words(failure: PortFailure) -> String {
    match failure {
        PortFailure::Refused(PortRefusal::Realtime { refusal }) => match refusal {
            RealtimeRefusal::NoSubscription => {
                "it needs a ChatGPT subscription; sign in to ChatGPT in Settings › Providers".to_owned()
            }
            // The vendor says no more than that it is forbidden, at times also
            // to a place it serves a moment later.
            RealtimeRefusal::Place { vendor } => format!(
                "{vendor} refused the connection; try again, and if it still refuses, it may not offer Skydive where the request comes from: in Settings › Providers, set {vendor}'s Connect Through to a device in another place"
            ),
            RealtimeRefusal::Vendor { refusal } => vendor_words(&refusal),
        },
        failure => PluginError::from(failure).to_string(),
    }
}

fn vendor_words(refusal: &MediaRefusal) -> String {
    match refusal {
        MediaRefusal::UsedUp { vendor, resets_at: Some(moment), trace } => {
            format!("{vendor}'s usage limit is reached, resetting at {moment}{}", trace.told(vendor))
        }
        MediaRefusal::UsedUp { vendor, trace, .. }
        | MediaRefusal::Refused { vendor, trace, .. }
        | MediaRefusal::Limited { vendor, trace }
        | MediaRefusal::Unanswered { vendor, trace, .. } => format!("{refusal}{}", trace.told(vendor)),
        MediaRefusal::Expired { account: Some(account), vendor } => {
            format!("the {vendor} sign-in for {account} has expired; sign in again in Settings › Providers")
        }
        refusal => refusal.to_string(),
    }
}
