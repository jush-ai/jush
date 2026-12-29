//! The messages stream (`crates/command-protocol/src/messages.rs`): the
//! handler tells the plugin of its package what changed in the state it
//! keeps for a conversation through its [`Messages`], and the runner answers
//! each message once its connection to the backend took it.

use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex, OnceLock},
};

use tokio::sync::{Notify, mpsc};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::ResidentError;
use crate::asking::{Answered, Asked, Asker, Pending};
use jush_command_protocol::{MessageAnswer, PluginMessage, ProtocolError};

/// The messages stream's kind of request.
pub struct MessagesAsk;

impl Asked for MessagesAsk {
    type Request = PluginMessage;
    type Answer = MessageAnswer;
    type Reply = ();
    /// A message is answered at once.
    type Progress = std::convert::Infallible;
    const NAME: &'static str = "messages";

    fn with_id(message: PluginMessage, id: u64) -> PluginMessage {
        PluginMessage { id, ..message }
    }

    fn request_id(message: &PluginMessage) -> u64 {
        message.id
    }

    fn check(message: &PluginMessage) -> Result<(), ProtocolError> {
        message.validate()
    }

    fn answer(id: u64, result: Result<(), String>) -> MessageAnswer {
        MessageAnswer::new(id, result)
    }

    fn progress(_id: u64, progress: std::convert::Infallible) -> MessageAnswer {
        match progress {}
    }

    fn answer_id(answer: &MessageAnswer) -> u64 {
        answer.id
    }

    fn answered(answer: &MessageAnswer) -> Result<Answered<Self>, ProtocolError> {
        answer.outcome().map(Answered::Outcome)
    }
}

/// A message waiting for the runner to take it.
pub type Told = Pending<MessagesAsk>;

/// Tells the plugin of the resident's package what changed. Cloning shares
/// the one stream.
#[derive(Clone)]
pub struct Messages {
    asker: Asker<MessagesAsk>,
}

impl Messages {
    /// A sender whose messages arrive at the returned receiver, where the
    /// resident's messages stream, or a test, takes them.
    pub fn channel() -> (Self, mpsc::Receiver<Told>) {
        let (asker, told) = Asker::channel();
        (Self { asker }, told)
    }

    /// Sends `message` about `conversation` to the plugin, and returns once
    /// the runner's connection took it. A message sent before the runner
    /// opened the stream waits for it, and one sent while the runner has no
    /// connection waits for the next.
    pub async fn send(
        &self,
        conversation: &str,
        message: serde_json::Value,
    ) -> Result<(), ResidentError> {
        // Checked here, where the caller learns why, rather than where the
        // runner reads it and breaks the stream.
        let message = PluginMessage {
            id: 0,
            conversation: conversation.to_owned(),
            message,
        };
        message.validate()?;
        self.asker
            .ask(message, None)
            .await
            .ok_or_else(|| ResidentError::Messages("the messages stream has ended".into()))?
            .map_err(ResidentError::Messages)
    }
}

/// Tells the plugin which conversations' state changed, once per burst: a
/// change while the last message is on its way goes out with the next.
pub struct Announcer {
    shared: Arc<Announced>,
}

#[derive(Default)]
struct Announced {
    pending: Mutex<BTreeSet<String>>,
    wake: Notify,
    messages: OnceLock<Messages>,
    attached: Notify,
}

impl Announcer {
    /// Announces on `tasks` until `stopping`; `message` is what a
    /// conversation's plugin is told, made as it is sent.
    pub fn start(
        tasks: &TaskTracker,
        stopping: CancellationToken,
        message: impl Fn(&str) -> serde_json::Value + Send + 'static,
    ) -> Self {
        let shared = Arc::<Announced>::default();
        let told = shared.clone();
        tasks.spawn(async move { stopping.run_until_cancelled(announce(&told, message)).await });
        Self { shared }
    }

    /// Where the messages go. The SDK gives it once per connection, before
    /// any call.
    pub fn attach(&self, messages: Messages) {
        let _first = self.shared.messages.set(messages);
        self.shared.attached.notify_one();
    }

    pub fn announce(&self, conversation: &str) {
        self.shared
            .pending
            .lock()
            .expect("the pending set is intact")
            .insert(conversation.to_owned());
        self.shared.wake.notify_one();
    }
}

async fn announce(shared: &Announced, message: impl Fn(&str) -> serde_json::Value) {
    // A resident whose runner never opens the messages stream, as in a test
    // without a plugin, has nobody to tell.
    let messages = loop {
        if let Some(messages) = shared.messages.get() {
            break messages;
        }
        shared.attached.notified().await;
    };
    loop {
        let next = shared.pending.lock().expect("the pending set is intact").pop_first();
        let Some(conversation) = next else {
            shared.wake.notified().await;
            continue;
        };
        if let Err(error) = messages.send(&conversation, message(&conversation)).await {
            // The stream ends with the resident; nobody is left to tell.
            tracing::warn!(event = "plugin.announce_failed", %conversation, %error, "the plugin was not told of a conversation's change");
            return;
        }
    }
}
