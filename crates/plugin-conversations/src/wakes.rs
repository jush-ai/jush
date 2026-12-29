//! `--wake-when-done` asks for a reply after delivery. Failure to register
//! cannot undo the send. A rest that came first is checked on registration.
//!
//! ```text
//! saved input -> register with original address -> bind saved end
//!                -> prepare attachments and timestamp -> save notice
//!                -> deliver until written or address revoked -> forget
//! ```
//!
//! The rest waits only for binding. Never keep its lock while opening the
//! sender or waiting for a turn. Each prepared notice retries independently,
//! by its own key and revision, without sending the original input again.

use jush_conversation_list_protocol::listed;
use jush_shared_gates::retry_handoff;
use jush_plugin_interface::{EndedTurn, PluginError, PluginPort, PortFailure, PortRefusal, StoredValue, TurnStanding};
use jush_shared_types::{AgentMessage, AgentMessageEvent, Attribution, BlockId, InputGuard, Labels, NodeId, SentBy, Timestamp, TurnId};
use jush_web_api_protocol::ids::ConversationId;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::State;
use crate::protocol::{Post, Posted, ToServer, ask};
use crate::message::{Notice, Sender, Told, notice_lead};

/// What every wake's key starts with.
const PREFIX: &str = "wake.";

/// A message whose sender wakes when the work it started ends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Wake {
    /// The conversation the message went to, and its title then.
    pub recipient: ConversationId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub message: TurnId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<BlockId>,
    /// Identifies the work that asked for the reply, not the work that
    /// happens to be running when the reply arrives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard: Option<InputGuard>,
    /// A former child node in the same database. New sends always name
    /// the receiving conversation, including an independent member.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<NodeId>,
    /// The agent that sent it, of the conversation `sender`.
    pub sender: ConversationId,
    pub sender_agent: NodeId,
    /// Older releases registered before sending. Never repeat such a send.
    pub sent: bool,
    /// Those of the message, which the notice carries on.
    #[serde(default, skip_serializing_if = "Labels::is_empty")]
    pub labels: Labels,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment: Option<TurnId>,
    /// What wakes the sender, once the work ended and until it took it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<Notice>,
}

impl Wake {
    /// The key of the value that keeps it.
    pub fn key(&self) -> String {
        format!("{PREFIX}{}.{}", self.recipient, self.message)
    }

    fn value(&self) -> Value {
        serde_json::to_value(self).expect("a wake encodes as JSON")
    }
}

/// A wake as it is stored.
struct Stored {
    wake: Wake,
    revision: u64,
}

/// The user's wakes; one that does not read is logged and left.
async fn all(port: &PluginPort) -> Result<Vec<Stored>, PortFailure> {
    let values = port.values().await?;
    Ok(values
        .into_iter()
        .filter(|(key, _)| key.starts_with(PREFIX))
        .filter_map(|(key, StoredValue { value, revision })| match serde_json::from_value(value) {
            Ok(wake) => Some(Stored { wake, revision }),
            Err(error) => {
                tracing::warn!(event = "wake.unreadable", key, %error, "a wake does not read");
                None
            }
        })
        .collect())
}

/// `result`, none when another write of the value came first: whoever wrote
/// it settled or removed the wake.
fn unless_changed<T>(result: Result<T, PortFailure>) -> Result<Option<T>, PortFailure> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(PortFailure::Refused(PortRefusal::Conflict)) => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) enum SendError {
    Rejected(String),
    Unknown(String),
    NoReply(String),
}

impl SendError {
    pub(crate) fn explain(self) -> String {
        match self {
            Self::Rejected(reason) => format!("message not sent. You can retry after fixing the problem: {reason}"),
            Self::Unknown(reason) => format!("delivery is unknown. Check the recipient before sending again: {reason}"),
            Self::NoReply(reason) => format!("the message was delivered. Don't send it again: {reason}"),
        }
    }
}

impl State {
    /// When the recipient can go on, if it is waiting for its provider.
    pub(crate) async fn send(
        &self, port: &PluginPort, sender: &Sender, attribution: Attribution,
        recipient: &ConversationId, title: Option<&str>, text: &str, wakes: bool,
    ) -> Result<Option<Timestamp>, SendError> {
        let id = TurnId::try_from(uuid::Uuid::new_v4().to_string()).expect("a UUID is not empty");
        let post = Post {
            from: sender.conversation.clone(), to: recipient.clone(), id: id.clone(),
            text: text.to_owned(), lead: sender.lead(wakes), facts: sender.facts(),
            labels: attribution.labels.clone(), assignment: attribution.assignment_id.clone(),
        };
        let posted = ask(port, ToServer::Post { post: Box::new(post) }).await
            .map_err(|error| SendError::Unknown(error.to_string()))?;
        let waits_until = match posted {
            Posted::Rejected(reason) => return Err(SendError::Rejected(reason)),
            Posted::Delivered { waits_until } => waits_until,
        };
        tracing::info!(event = "conversation_message.sent", conversation = %sender.conversation,
            to_conversation = %recipient, message = %id, waits_until_ms = waits_until.map(|until| until.as_millisecond()));
        if wakes {
            let wake = Wake {
                recipient: recipient.clone(), title: title.map(str::to_owned), message: id,
                agent: None, end: None, guard: None, sender: sender.conversation.clone(),
                sender_agent: sender.agent.clone(), sent: true, labels: attribution.labels,
                assignment: attribution.assignment_id, notice: None,
            };
            let record = ToServer::Register { job: sender.job.clone(), wake: Box::new(wake) };
            let registered: bool = ask(port, record).await.map_err(|error| {
                SendError::NoReply(format!("the request for a reply could not be confirmed: {error}"))
            })?;
            if !registered { return Err(SendError::NoReply("the sending job can no longer request a reply".to_owned())) }
            let recipient = recipient.clone();
            self.spawn(async move |state, port| state.settle(&port, &recipient, None).await);
        }
        Ok(waits_until)
    }

    pub(crate) async fn bind(&self, port: &PluginPort, conversation: &ConversationId, end: &EndedTurn) {
        self.settle(port, conversation, Some(end)).await;
    }

    pub(crate) async fn settle_left(&self, port: &PluginPort) {
        let Some(left) = retry_handoff(port.cancelled(), || all(port), |error| {
            tracing::warn!(event = "wake.read_failed", %error);
        }).await else { return };
        let mut conversations = std::collections::HashSet::new();
        for Stored { wake, revision } in left {
            if wake.notice.is_some() { self.queue(wake, revision, None); }
            else { conversations.insert(wake.recipient); }
        }
        for conversation in conversations {
            self.spawn(async move |state, port| state.settle(&port, &conversation, None).await);
        }
    }

    async fn settle(&self, port: &PluginPort, conversation: &ConversationId, end: Option<&EndedTurn>) {
        let _held = self.settling.acquire(conversation.clone()).await;
        retry_handoff(port.cancelled(), || self.settle_held(port, conversation, end), |error| {
            tracing::warn!(event = "wake.not_settled", %conversation, %error);
        }).await;
    }

    async fn settle_held(
        &self, port: &PluginPort, conversation: &ConversationId, end: Option<&EndedTurn>,
    ) -> Result<(), PortFailure> {
        let mut waiting = all(port).await?;
        waiting.retain(|stored| stored.wake.recipient == *conversation && stored.wake.notice.is_none());
        if waiting.is_empty() { return Ok(()) }
        let facts = listed(port, conversation).await?;
        for Stored { mut wake, mut revision } in waiting {
            if !current(port, &wake).await? || (!wake.sent && (facts.is_none() || !taken(port, &mut wake).await?)) {
                unless_changed(port.remove_value(wake.key(), revision).await)?;
                continue;
            }
            let told = if let Some(facts) = &facts {
                let status = ask::<Option<TurnStanding>>(port, ToServer::MessageResult {
                    conversation: wake.recipient.clone(), child: wake.agent.clone(),
                    message: BlockId::try_from(wake.message.as_str()).expect("a message has an id"),
                    end: wake.end.clone().or_else(|| end.map(|turn| turn.id.clone())),
                }).await?;
                wake.title.clone_from(&facts.title);
                wake.sent = true;
                match status {
                    Some(TurnStanding::Ended { turn }) => {
                        if wake.end.is_none() {
                            wake.end = Some(turn.id.clone());
                            let Some(bound) = unless_changed(port.write_value(wake.key(), wake.value(), Some(revision)).await)? else { continue };
                            revision = bound;
                        }
                        Told::Ended(turn)
                    }
                    None => Told::Removed,
                    Some(TurnStanding::Running | TurnStanding::Queued) => continue,
                }
            } else { Told::Deleted };
            self.queue(wake, revision, Some(told));
        }
        Ok(())
    }

    fn queue(&self, wake: Wake, revision: u64, told: Option<Told>) {
        let key = wake.key();
        let Some(hold) = self.delivering.try_acquire(key.clone()) else { return };
        self.spawn(async move |_, port| {
            let _hold = hold;
            retry_handoff(port.cancelled(), || deliver(&port, &key, &wake, revision, told.as_ref()), |error| {
                tracing::warn!(event = "wake.undelivered", conversation = %wake.recipient,
                    to_conversation = %wake.sender, message = %wake.message, %error);
            }).await;
        });
    }

    pub(crate) async fn deleted(&self, port: &PluginPort, conversation: &ConversationId) -> Result<(), PluginError> {
        for Stored { wake, revision } in all(port).await? {
            if wake.sender == *conversation {
                unless_changed(port.remove_value(wake.key(), revision).await)?;
            } else if wake.recipient == *conversation && wake.sent && wake.notice.is_none() {
                self.queue(wake, revision, Some(Told::Deleted));
            }
        }
        Ok(())
    }
}

async fn current(port: &PluginPort, wake: &Wake) -> Result<bool, PortFailure> {
    if wake.sender_agent.as_str() != wake.sender.as_str() { return Ok(false) }
    ask(port, ToServer::Waiting { sender: wake.sender.clone(), guard: wake.guard.clone() }).await
}

/// Where the message of `wake` stands. One not known to be sent is looked for
/// with every agent, as one above the agent it was for may have taken it.
async fn taken(port: &PluginPort, wake: &mut Wake) -> Result<bool, PortFailure> {
    let mut standing = port.turn(wake.recipient.clone(), wake.agent.clone(), wake.message.clone()).await?;
    if standing.is_none() && !wake.sent {
        for agent in port.agents(wake.recipient.clone()).await? {
            let agent = (agent.number != 0).then_some(agent.id);
            standing = port.turn(wake.recipient.clone(), agent.clone(), wake.message.clone()).await?;
            if standing.is_some() {
                wake.agent = agent;
                break;
            }
        }
    }
    Ok(standing.is_some())
}

/// Always reread after an uncertain write. In particular, a prepared
/// notice already has the numbers of the sender's files, not the source's.
async fn deliver(
    port: &PluginPort, key: &str, bound: &Wake, expected: u64, told: Option<&Told>,
) -> Result<(), PortFailure> {
    let Some(StoredValue { value, mut revision }) = port.value(key).await? else { return Ok(()) };
    let mut wake: Wake = serde_json::from_value(value)
        .map_err(|e| jush_device_interface::PortError::Failed(e.to_string()))?;
    if !current(port, &wake).await? {
        return unless_changed(port.remove_value(key, revision).await).map(drop);
    }
    if wake.notice.is_none() {
        let Some(told) = told.filter(|_| revision == expected) else { return Ok(()) };
        let mut notice = Notice::new(&wake.recipient, bound.title.as_deref(), &wake.message, &wake.sender_agent, told);
        let request = ToServer::Prepare { from: wake.recipient.clone(), to: wake.sender.clone(), text: notice.text };
        let (text, now): (String, Timestamp) = ask(port, request).await?;
        notice.text = text;
        notice.at.get_or_insert(now);
        wake.notice = Some(notice);
        let Some(saved) = unless_changed(port.write_value(key, wake.value(), Some(revision)).await)? else { return Ok(()) };
        revision = saved;
    } else if let Some(notice) = &mut wake.notice && notice.at.is_none() {
        let id = BlockId::try_from(notice.id.as_str()).expect("a notice has an id");
        notice.at = Some(ask(port, ToServer::PreparedAt { to: wake.sender.clone(), id }).await?);
        let Some(saved) = unless_changed(port.write_value(key, wake.value(), Some(revision)).await)? else { return Ok(()) };
        revision = saved;
    }
    let notice = wake.notice.expect("the notice is prepared");
    let sent_by = SentBy { plugin: crate::PLUGIN.to_owned(), unread: false, facts: notice.facts };
    let message = AgentMessage {
        id: BlockId::try_from(notice.id.as_str()).expect("a notice has an id"), sender: None,
        recipient_id: wake.sender_agent, timestamp: notice.at.expect("a prepared notice has its time"),
        content: notice.text, event: AgentMessageEvent::Plugin { sent_by, lead: Some(notice_lead()), continues: true },
        origin: None, labels: wake.labels, assignment_id: wake.assignment,
    };
    let delivered: bool = ask(port, ToServer::Reply {
        sender: wake.sender.clone(), guard: wake.guard, message: Box::new(message),
    }).await?;
    tracing::info!(event = "wake.settled", conversation = %wake.recipient, to_conversation = %wake.sender,
        message = %wake.message, %delivered);
    unless_changed(port.remove_value(key, revision).await).map(drop)
}
