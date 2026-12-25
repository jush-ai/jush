//! The wakes a message to another conversation asked for (`jush conversation
//! send --wake-when-done`), kept from the message's delivery until its sender
//! is woken, so a restart of the backend loses none
//! (`crates/backend-user-shard/src/conversation/wakes.rs`).
//!
//! A wake is first open: the work the message started runs. Once it ends,
//! the wake holds the notice to deliver, which a failed delivery keeps, so
//! the next try sends the same message, which the sender's agent takes once.
//! Either conversation's deletion drops it.

use jush_shared_types::{AgentMessage, BlockId, NodeId};
use jush_web_api_protocol::ids::{ConversationId, UserId};
use rusqlite::{Row, params};

use super::StorageError;
use super::columns::{decode, json, to_json};
use super::control::ControlService;

const TABLE: &str = "pending_wakes";

const COLUMNS: &str = "recipient_id, message_id, sender_id, sender_node, notice, recipient_node, wake_kind";

/// What kind of work created a wake, determining how its completion notice is formatted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WakeKind {
    /// From `jush conversation send --wake-when-done` or `jush conversation new --wake-when-done`.
    #[default]
    Conversation,
    /// From `jush agent spawn` or `jush agent send` reopening a subagent conversation.
    Subagent,
}

impl WakeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Conversation => "conversation",
            Self::Subagent => "subagent",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "conversation" => Some(Self::Conversation),
            "subagent" => Some(Self::Subagent),
            _ => None,
        }
    }
}

/// A wake a message asked for, until its sender is woken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingWake {
    /// The conversation the message went to, and its block there.
    pub recipient: ConversationId,
    pub message: BlockId,
    /// The recipient's agent the message reached; none for its main agent.
    pub recipient_node: Option<NodeId>,
    /// The conversation that sent it, and its agent that the end wakes.
    pub sender: ConversationId,
    pub sender_node: NodeId,
    /// The notice to deliver, once the work the message started ended.
    pub notice: Option<AgentMessage>,
    /// Whether this wake originated from cross-conversation send or a subagent round.
    pub kind: WakeKind,
}

impl ControlService {
    /// Keeps `wake`, open; a repeated one changes nothing.
    pub async fn keep_wake(&self, wake: PendingWake) -> Result<(), StorageError> {
        self.call(move |connection, _| {
            connection.execute(
                "INSERT OR IGNORE INTO pending_wakes (recipient_id, message_id, sender_id, sender_node, notice, recipient_node, wake_kind)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    wake.recipient.as_str(),
                    wake.message.as_str(),
                    wake.sender.as_str(),
                    wake.sender_node.as_str(),
                    wake.notice.as_ref().map(to_json),
                    wake.recipient_node.as_ref().map(NodeId::as_str),
                    wake.kind.as_str(),
                ],
            )?;
            Ok(())
        })
        .await
    }

    /// Drops every pending wake waiting on any conversation in `recipients`
    /// (used when batch-aborting subagents so stopped children never wake their spawner).
    pub async fn forget_wakes_for_conversations(
        &self,
        recipients: Vec<ConversationId>,
    ) -> Result<(), StorageError> {
        if recipients.is_empty() {
            return Ok(());
        }
        self.call(move |connection, _| {
            let tx = connection.transaction()?;
            let mut stmt = tx.prepare_cached("DELETE FROM pending_wakes WHERE recipient_id = ?1")?;
            for recipient in &recipients {
                stmt.execute([recipient.as_str()])?;
            }
            drop(stmt);
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// The wakes the messages `recipient` took asked for, in the order they
    /// were kept.
    pub async fn pending_wakes(&self, recipient: ConversationId) -> Result<Vec<PendingWake>, StorageError> {
        self.call(move |connection, _| {
            let mut statement = connection
                .prepare_cached(&format!("SELECT {COLUMNS} FROM pending_wakes WHERE recipient_id = ?1 ORDER BY rowid"))?;
            let mut rows = statement.query(params![recipient.as_str()])?;
            let mut wakes = Vec::new();
            while let Some(row) = rows.next()? {
                wakes.push(wake(row)?);
            }
            Ok(wakes)
        })
        .await
    }

    /// The wakes of `user`'s conversations whose notice waits for delivery.
    pub async fn undelivered_wakes(&self, user: UserId) -> Result<Vec<PendingWake>, StorageError> {
        self.call(move |connection, _| {
            let mut statement = connection.prepare_cached(&format!(
                "SELECT {COLUMNS} FROM pending_wakes
                 WHERE notice IS NOT NULL
                   AND sender_id IN (SELECT id FROM conversations WHERE user_id = ?1)
                 ORDER BY rowid"
            ))?;
            let mut rows = statement.query(params![user.as_str()])?;
            let mut wakes = Vec::new();
            while let Some(row) = rows.next()? {
                wakes.push(wake(row)?);
            }
            Ok(wakes)
        })
        .await
    }

    /// Gives the wake of `recipient`'s message `message` the notice to
    /// deliver.
    pub async fn settle_wake(
        &self,
        recipient: ConversationId,
        message: BlockId,
        notice: AgentMessage,
    ) -> Result<(), StorageError> {
        self.call(move |connection, _| {
            connection.execute(
                "UPDATE pending_wakes SET notice = ?3 WHERE recipient_id = ?1 AND message_id = ?2",
                params![recipient.as_str(), message.as_str(), to_json(&notice)],
            )?;
            Ok(())
        })
        .await
    }

    /// Drops the wake of `recipient`'s message `message`, once its sender
    /// is woken or gone.
    pub async fn forget_wake(&self, recipient: ConversationId, message: BlockId) -> Result<(), StorageError> {
        self.call(move |connection, _| {
            connection.execute(
                "DELETE FROM pending_wakes WHERE recipient_id = ?1 AND message_id = ?2",
                params![recipient.as_str(), message.as_str()],
            )?;
            Ok(())
        })
        .await
    }
}

fn wake(row: &Row<'_>) -> Result<PendingWake, StorageError> {
    Ok(PendingWake {
        recipient: decode(TABLE, "recipient_id", ConversationId::try_from(row.get::<_, String>("recipient_id")?))?,
        message: decode(TABLE, "message_id", BlockId::try_from(row.get::<_, String>("message_id")?))?,
        recipient_node: row
            .get::<_, Option<String>>("recipient_node")?
            .map(|node| decode(TABLE, "recipient_node", NodeId::try_from(node)))
            .transpose()?,
        sender: decode(TABLE, "sender_id", ConversationId::try_from(row.get::<_, String>("sender_id")?))?,
        sender_node: decode(TABLE, "sender_node", NodeId::try_from(row.get::<_, String>("sender_node")?))?,
        notice: row
            .get::<_, Option<String>>("notice")?
            .map(|text| json(TABLE, "notice", &text))
            .transpose()?,
        kind: WakeKind::parse(&row.get::<_, String>("wake_kind")?).ok_or_else(|| StorageError::Corrupt {
            table: TABLE,
            column: "wake_kind",
            reason: "unknown wake kind".into(),
        })?,
    })
}
