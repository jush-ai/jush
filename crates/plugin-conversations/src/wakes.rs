//! Waking the agent whose message started work in another conversation, once
//! that work ends (`--wake-when-done`).
//!
//! A message that asks for it has a wake, a value `wake.<conversation it went
//! to>.<message>`. The work ends when the conversation stops running after the
//! message, its subagents and commands done: the wake then keeps a notice of how
//! the main agent's last turn there ended, with its answer.
//!
//! ```text
//!   keep ─► send ─► sent ──┐
//!                          ├─► settle: the notice kept ─► sent to the agent
//!   the conversation stops ┘   that asked ─► the wake removed
//! ```
//!
//! - The wake is kept before the message goes, so no stop comes too early for
//!   it. While the message is on its way, a stop's settling waits. A wake found
//!   not sent is one whose command was cut off: the conversation's agents say
//!   whether one of them holds the message.
//! - The work ended once the message's turn did (`PortMessage::Turn`) and the
//!   conversation stopped after it: a stop says which turn of the main agent
//!   ended last, and for a subagent's turn, or after a restart, the conversation
//!   itself is asked whether it still runs (`PortMessage::Running`).
//! - The notice is kept before it goes, and its id names the end and the agent
//!   it wakes. A delivery that failed is tried again as the same message, at the
//!   next stop of any conversation and when the core opens, and the agent takes
//!   it once.
//! - A message an edit removed, and the conversation's deletion, wake the
//!   agent to say so. An agent whose own conversation is archived or deleted
//!   wakes for nothing: its wake goes.

use jush_conversation_list_protocol::{ListedFacts, listed};
use jush_plugin_interface::{Delivery, EndedTurn, PluginError, PluginPort, PortFailure, PortRefusal, StoredValue, TurnStanding};
use jush_shared_types::{Attribution, Labels, NodeId, TurnId};
use jush_web_api_protocol::ids::ConversationId;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::State;
use crate::message::{Notice, Sender, Told, notice_lead};

/// What every wake's key starts with.
const PREFIX: &str = "wake.";

/// A message whose sender wakes when the work it started ends.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Wake {
    /// The conversation the message went to, and its title then.
    pub recipient: ConversationId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub message: TurnId,
    /// The subagent that took it, or that it was sent to while it is on its
    /// way; none for the main agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<NodeId>,
    /// The agent that sent it, of the conversation `sender`.
    pub sender: ConversationId,
    pub sender_agent: NodeId,
    /// Whether the recipient took the message.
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

/// What became of the message a wake waits for.
enum Taken {
    /// It waits, or its turn runs.
    Works,
    /// Its turn ended.
    Ended(EndedTurn),
    /// The conversation no longer holds it.
    Removed,
    /// It never reached the conversation.
    Unsent,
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

impl State {
    /// Sends `text` from `sender` to `agent` of `recipient`, titled `title`,
    /// its main agent for none; with `wakes`, `sender` wakes when the work it
    /// starts ends. Answers the agent that took it, or why none did.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn send(
        &self,
        port: &PluginPort,
        sender: &Sender,
        attribution: Attribution,
        recipient: &ConversationId,
        title: Option<&str>,
        agent: Option<NodeId>,
        text: &str,
        wakes: bool,
    ) -> Result<NodeId, String> {
        let id = TurnId::try_from(uuid::Uuid::new_v4().to_string()).expect("a UUID is not empty");
        let settling = self.settling(recipient);
        let held = if wakes { Some(settling.lock().await) } else { None };
        let kept = if wakes {
            let wake = Wake {
                recipient: recipient.clone(),
                title: title.map(str::to_owned),
                message: id.clone(),
                agent: agent.clone(),
                sender: sender.conversation.clone(),
                sender_agent: sender.agent.clone(),
                sent: false,
                labels: attribution.labels.clone(),
                assignment: attribution.assignment_id.clone(),
                notice: None,
            };
            let revision = port.write_value(wake.key(), wake.value(), None).await.map_err(|error| error.to_string())?;
            Some(Stored { wake, revision })
        } else {
            None
        };
        let sent = port
            .send_message(
                recipient.clone(),
                agent,
                id.clone(),
                text.to_owned(),
                Delivery::Join { lead: Some(sender.lead(wakes)), continues: false },
                attribution.labels,
                attribution.assignment_id,
                sender.facts(),
            )
            .await;
        let took = match sent {
            Ok(took) => took,
            Err(error) => {
                if let Some(Stored { wake, revision }) = kept
                    && let Err(error) = port.remove_value(wake.key(), revision).await
                {
                    tracing::warn!(event = "wake.not_forgotten", conversation = %recipient, message = %id, %error, "the wake of a message that was not sent stays until the conversation stops");
                }
                return Err(error.to_string());
            }
        };
        tracing::info!(
            event = "conversation_message.sent",
            conversation = %sender.conversation,
            from_node = %sender.agent,
            to_conversation = %recipient,
            to_node = %took,
            message = %id,
            "an agent's message to another conversation was accepted"
        );
        if let Some(Stored { mut wake, revision }) = kept {
            // The main agent's node has its conversation's id.
            wake.agent = (took.as_str() != recipient.as_str()).then(|| took.clone());
            wake.sent = true;
            // The wake kept as not sent stands for the message as well: it is
            // looked for once the conversation stops.
            if let Err(error) = port.write_value(wake.key(), wake.value(), Some(revision)).await {
                tracing::warn!(event = "wake.not_marked_sent", conversation = %recipient, message = %id, %error, "a message was delivered, but its wake does not say so");
            }
            drop(held);
            // A conversation deleted as it took the message has no stop to
            // come, and its deletion left a wake that was not sent.
            if matches!(port.conversation(recipient.clone()).await, Ok(None)) {
                let recipient = recipient.clone();
                self.spawn(async move |state, port| state.stopped(&port, &recipient, None).await);
            }
        }
        Ok(took)
    }

    /// `conversation` stopped running, its main agent's last turn ended as
    /// `end`: each wake whose work ended settles, and each notice not
    /// delivered yet is tried again.
    pub(crate) async fn stopped(&self, port: &PluginPort, conversation: &ConversationId, end: Option<EndedTurn>) {
        self.settle(port, conversation, end.as_ref()).await;
        self.deliver(port).await;
    }

    /// The wakes a closed core left: those whose work ended as it closed
    /// settle, and reading a message that still waits or runs opens its
    /// conversation, so its end is told.
    pub(crate) async fn settle_left(&self, port: &PluginPort) {
        let left = match all(port).await {
            Ok(left) => left,
            Err(error) => {
                tracing::warn!(event = "wake.read_failed", %error, "the wakes a closed core left were not read");
                return;
            }
        };
        let mut conversations: Vec<ConversationId> = Vec::new();
        for Stored { wake, .. } in left {
            if wake.notice.is_none() && !conversations.contains(&wake.recipient) {
                conversations.push(wake.recipient);
            }
        }
        for conversation in conversations {
            self.settle(port, &conversation, None).await;
        }
        self.deliver(port).await;
    }

    /// Keeps a notice on each wake that waits for `conversation` and whose
    /// work is over, its main agent's last turn ended as `end` when that is
    /// known.
    async fn settle(&self, port: &PluginPort, conversation: &ConversationId, end: Option<&EndedTurn>) {
        let settling = self.settling(conversation);
        let _held = settling.lock().await;
        if let Err(error) = self.settle_held(port, conversation, end).await {
            // The wakes stay; the next stop reads them again.
            tracing::warn!(event = "wake.not_settled", %conversation, %error, "the wakes that wait for a conversation were not settled");
        }
    }

    async fn settle_held(&self, port: &PluginPort, conversation: &ConversationId, end: Option<&EndedTurn>) -> Result<(), PortFailure> {
        let mut waiting = all(port).await?;
        waiting.retain(|Stored { wake, .. }| wake.recipient == *conversation && wake.notice.is_none());
        if waiting.is_empty() {
            return Ok(());
        }
        let facts = listed(port, conversation).await?;
        for Stored { wake, revision } in waiting {
            let message = wake.message.clone();
            let settled = match &facts {
                Some(facts) => settle_one(port, facts, wake, revision, end).await,
                None if wake.sent => tell(port, wake, revision, None, Told::Deleted).await,
                None => unless_changed(port.remove_value(wake.key(), revision).await).map(drop),
            };
            // One that fails holds up no other, and stays for the next stop.
            if let Err(error) = settled {
                tracing::warn!(event = "wake.not_settled", %conversation, %message, %error, "a wake was not settled");
            }
        }
        Ok(())
    }

    /// Sends each notice that is not delivered yet, and removes its wake once
    /// the agent took it, or has no conversation to wake in.
    async fn deliver(&self, port: &PluginPort) {
        let _delivering = self.delivering.lock().await;
        let due = match all(port).await {
            Ok(due) => due,
            Err(error) => {
                tracing::warn!(event = "wake.read_failed", %error, "the notices waiting for delivery were not read");
                return;
            }
        };
        for Stored { wake, revision } in due {
            let Some(notice) = &wake.notice else {
                continue;
            };
            if let Err(error) = deliver_one(port, &wake, notice, revision).await {
                // The notice stays; the next try delivers it, and one the
                // agent took already is taken once.
                tracing::warn!(event = "wake.undelivered", conversation = %wake.recipient, to_conversation = %wake.sender, message = %wake.message, %error, "a wake's notice was not delivered");
            }
        }
    }

    /// `conversation` was deleted: the wakes of its own agents go, and each
    /// agent that waits for work there wakes to hear so.
    ///
    /// It waits for no message on its way there, since that message waits for
    /// the deletion: its wake is left to [`Self::send`].
    pub(crate) async fn deleted(&self, port: &PluginPort, conversation: &ConversationId) -> Result<(), PluginError> {
        for Stored { wake, revision } in all(port).await? {
            if wake.sender == *conversation {
                unless_changed(port.remove_value(wake.key(), revision).await)?;
            } else if wake.recipient == *conversation && wake.sent && wake.notice.is_none() {
                tell(port, wake, revision, None, Told::Deleted).await?;
            }
        }
        self.spawn(async move |state, port| state.deliver(&port).await);
        Ok(())
    }
}

/// Keeps the notice of `told` on `wake`, whose recipient `facts` tell of
/// unless it was deleted.
async fn tell(port: &PluginPort, mut wake: Wake, revision: u64, facts: Option<&ListedFacts>, told: Told) -> Result<(), PortFailure> {
    let title = facts.map_or(wake.title.as_deref(), |facts| facts.title.as_deref());
    wake.notice = Some(Notice::new(&wake.recipient, title, &wake.message, &wake.sender_agent, &told));
    unless_changed(port.write_value(wake.key(), wake.value(), Some(revision)).await).map(drop)
}

/// Settles `wake` when its work is over, its recipient's main agent having
/// ended its last turn as `end` when it stopped just now.
async fn settle_one(
    port: &PluginPort,
    facts: &ListedFacts,
    mut wake: Wake,
    revision: u64,
    end: Option<&EndedTurn>,
) -> Result<(), PortFailure> {
    let turn = match taken(port, &mut wake).await? {
        Taken::Works => return Ok(()),
        Taken::Unsent => return unless_changed(port.remove_value(wake.key(), revision).await).map(drop),
        Taken::Removed => return tell(port, wake, revision, Some(facts), Told::Removed).await,
        Taken::Ended(turn) => turn,
    };
    let end = match end {
        // The main agent's own turns tell that it stopped after the message.
        Some(end) if wake.agent.is_none() && end.at >= turn.at => end.clone(),
        _ => match port.running(wake.recipient.clone()).await? {
            (true, _) => return Ok(()),
            (false, last) => last.unwrap_or(turn),
        },
    };
    tell(port, wake, revision, Some(facts), Told::Ended(end)).await
}

/// Where the message of `wake` stands. One not known to be sent is looked for
/// with every agent, as one above the agent it was for may have taken it.
async fn taken(port: &PluginPort, wake: &mut Wake) -> Result<Taken, PortFailure> {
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
    Ok(match standing {
        None if wake.sent => Taken::Removed,
        None => Taken::Unsent,
        Some(TurnStanding::Queued | TurnStanding::Running) => Taken::Works,
        Some(TurnStanding::Ended { turn }) => Taken::Ended(turn),
    })
}

async fn deliver_one(port: &PluginPort, wake: &Wake, notice: &Notice, revision: u64) -> Result<(), PortFailure> {
    let sender = listed(port, &wake.sender).await?;
    if sender.is_some_and(|sender| !sender.archived) {
        port.send_message(
            wake.sender.clone(),
            Some(wake.sender_agent.clone()),
            notice.id.clone(),
            notice.text.clone(),
            Delivery::Join { lead: Some(notice_lead()), continues: true },
            wake.labels.clone(),
            wake.assignment.clone(),
            notice.facts.clone(),
        )
        .await?;
        tracing::info!(event = "wake.delivered", conversation = %wake.recipient, to_conversation = %wake.sender, message = %wake.message, notice = %notice.id, "a message's sender was woken");
    }
    port.remove_value(wake.key(), revision).await
}
