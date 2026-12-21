//! The credential requests that wait for the user, in the plugin's memory
//! while their commands wait, as the waits themselves are.
//!
//! ```text
//! jush credentials request ... -> request held, the command waits
//!                                     | the user: Save / Decline
//!                          the credential saved, the command returns
//! ```
//!
//! A request is gone once answered or declined, and once its command stops
//! waiting, however it stops, as when the user stops the turn. A restart of
//! the server ends every command, and a command the runner sends again asks
//! again.
//!
//! Each request keeps its command's port, through which a change marks the
//! request's conversation: the page that shows the conversation reads its
//! requests again.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use jush_plugin_interface::{PluginPort, Scope};
use jush_web_api_protocol::ids::ConversationId;
use tokio::sync::oneshot;

use crate::protocol::{CredentialField, CredentialRequest, Keep};
use crate::store::Stored;

/// What a request asks for beside the name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ask {
    /// Why the agent asks; empty for no reason.
    pub reason: String,
    pub fields: Vec<CredentialField>,
    /// How long the credential is kept once saved, as the agent decided.
    pub keep: Keep,
}

/// How a request was answered, which its waiting command returns.
#[derive(Debug)]
pub(crate) enum Answer {
    /// The user saved the credential.
    Saved(Stored),
    /// The user declined.
    Declined,
}

/// One waiting request.
struct Waiting {
    id: String,
    conversation: ConversationId,
    name: String,
    ask: Ask,
    /// The command's port, which marks the request's conversation.
    port: PluginPort,
    answer: oneshot::Sender<Answer>,
}

/// The waiting requests, oldest first.
#[derive(Default)]
pub(crate) struct Requests(Rc<RefCell<Vec<Waiting>>>);

/// A command's wait for the answer to its request, which takes the request
/// away however the command ends: an answered request has gone already,
/// and one nobody answered goes, its conversation marked.
pub(crate) struct Wait {
    requests: Rc<RefCell<Vec<Waiting>>>,
    id: String,
    pub answered: oneshot::Receiver<Answer>,
}

impl Drop for Wait {
    fn drop(&mut self) {
        let mut requests = self.requests.borrow_mut();
        let Some(index) = requests.iter().position(|waiting| waiting.id == self.id) else {
            return;
        };
        let port = requests.remove(index).port;
        drop(requests);
        tokio::task::spawn_local(async move { mark(&port).await });
    }
}

/// Marks the conversation of the request whose command's port is `port`.
async fn mark(port: &PluginPort) {
    if let Err(error) = port.changed(Scope::Conversation).await {
        tracing::warn!(event = "credential_request.mark_failed", %error, "a conversation's credential requests were not marked as changed");
    }
}

impl Requests {
    /// Holds the request of the command whose port is `port`, of
    /// `conversation`, for the credential `name`, and answers its wait. Its
    /// conversation is not marked yet.
    pub fn ask(&self, port: &PluginPort, conversation: ConversationId, name: String, ask: Ask) -> (String, Wait) {
        let id = uuid::Uuid::new_v4().to_string();
        let (answer, answered) = oneshot::channel();
        self.0.borrow_mut().push(Waiting {
            id: id.clone(),
            conversation,
            name,
            ask,
            port: port.clone(),
            answer,
        });
        let wait = Wait {
            requests: self.0.clone(),
            id: id.clone(),
            answered,
        };
        (id, wait)
    }

    /// The conversation's requests, each with whether `saved` holds a
    /// credential of its name.
    pub fn of(&self, conversation: &ConversationId, saved: &[Stored]) -> Vec<CredentialRequest> {
        self.0
            .borrow()
            .iter()
            .filter(|waiting| &waiting.conversation == conversation)
            .map(|waiting| {
                let name = waiting.name.to_lowercase();
                CredentialRequest {
                    id: waiting.id.clone(),
                    name: waiting.name.clone(),
                    reason: waiting.ask.reason.clone(),
                    fields: waiting.ask.fields.clone(),
                    keep: waiting.ask.keep,
                    renewal: saved.iter().any(|stored| stored.record.name.to_lowercase() == name),
                }
            })
            .collect()
    }

    /// The name and the ask of the conversation's request `id`.
    pub fn asked(&self, conversation: &ConversationId, id: &str) -> Option<(String, Ask)> {
        self.0
            .borrow()
            .iter()
            .find(|waiting| waiting.id == id && &waiting.conversation == conversation)
            .map(|waiting| (waiting.name.clone(), waiting.ask.clone()))
    }

    /// Answers the conversation's request `id`, which goes; whether it was
    /// there. Its command marks nothing: whoever answers marks.
    pub fn answer(&self, conversation: &ConversationId, id: &str, answer: Answer) -> bool {
        let mut requests = self.0.borrow_mut();
        let Some(index) = requests
            .iter()
            .position(|waiting| waiting.id == id && &waiting.conversation == conversation)
        else {
            return false;
        };
        // A command that stopped waiting meanwhile drops the answer.
        let _ = requests.remove(index).answer.send(answer);
        true
    }

    /// Marks the conversation of each request of a name among `names`,
    /// whatever its case, whose renewal follows the credential of the name.
    pub async fn mark_named(&self, names: &[&str]) {
        let wanted: Vec<String> = names.iter().map(|name| name.to_lowercase()).collect();
        let mut ports: BTreeMap<ConversationId, PluginPort> = BTreeMap::new();
        for waiting in self.0.borrow().iter() {
            if wanted.contains(&waiting.name.to_lowercase()) {
                ports.entry(waiting.conversation.clone()).or_insert_with(|| waiting.port.clone());
            }
        }
        for port in ports.values() {
            mark(port).await;
        }
    }
}
