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
use jush_web_api_protocol::ids::{ConversationId, ProjectId, UserId};
use rusqlite::{Row, params};

use super::StorageError;
use super::columns::{decode, json, to_json};
use super::control::ControlService;

const TABLE: &str = "pending_wakes";

const COLUMNS: &str = "recipient_id, message_id, sender_id, sender_node, notice, recipient_node, wake_kind, sender_round, report";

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

/// Only reports have these phases. Open conversation wakes have no notice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Report {
    Prepare,
    Ready,
    Unproven,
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
    pub sender_round: Option<u64>,
    pub report: Option<Report>,
}

/// Only the address travels with a close or a restart. Read the payload by
/// key when the receiving conversation is ready, not once per sibling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handoff {
    pub child: ConversationId,
    pub message: BlockId,
    pub to: ConversationId,
    pub round: Option<u64>,
    pub pool: Option<(ProjectId, String)>,
}

impl ControlService {
    pub async fn handoffs(&self, user: UserId) -> Result<Vec<Handoff>, StorageError> {
        self.call(move |db, _| {
            let mut query = db.prepare_cached(
                "SELECT w.recipient_id, w.message_id, w.sender_id, w.sender_round, w.report, sc.project_id, sc.workflow_id
                   FROM pending_wakes w JOIN conversations c ON c.id = w.sender_id
                   JOIN subagent_conversations sc ON sc.conversation_id = w.recipient_id
                  WHERE c.user_id = ?1 AND w.wake_kind = 'subagent' ORDER BY w.rowid")?;
            let mut rows = query.query([user.as_str()])?;
            let mut result = Vec::new();
            while let Some(row) = rows.next()? {
                let child = decode(TABLE, "recipient_id", ConversationId::try_from(row.get::<_, String>(0)?))?;
                let message = decode(TABLE, "message_id", BlockId::try_from(row.get::<_, String>(1)?))?;
                if !matches!(row.get::<_, Option<String>>(4)?.as_deref(), Some("prepare" | "ready")) {
                    tracing::warn!(event = "delegation.report_unproven", %child, %message, "the receiving round cannot be proven");
                    continue;
                }
                let project = row.get::<_, Option<String>>(5)?
                    .map(|id| decode("subagent_conversations", "project_id", ProjectId::try_from(id))).transpose()?;
                result.push(Handoff {
                    child, message,
                    to: decode(TABLE, "sender_id", ConversationId::try_from(row.get::<_, String>(2)?))?,
                    round: row.get::<_, Option<i64>>(3)?.map(|round| decode(TABLE, "sender_round", u64::try_from(round))).transpose()?,
                    pool: project.zip(row.get(6)?),
                });
            }
            Ok(result)
        }).await
    }

    pub async fn pending_report(
        &self, child: ConversationId, message: BlockId,
    ) -> Result<Option<(PendingWake, Option<BlockId>)>, StorageError> {
        self.call(move |db, _| {
            let mut statement = db.prepare_cached(&format!(
                "SELECT {COLUMNS}, dispatch_site FROM pending_wakes WHERE recipient_id = ?1 AND message_id = ?2
                  AND report IN ('prepare', 'ready')"))?;
            let mut rows = statement.query(params![child.as_str(), message.as_str()])?;
            let Some(row) = rows.next()? else { return Ok(None) };
            let site = row.get::<_, Option<String>>("dispatch_site")?
                .map(|site| decode(TABLE, "dispatch_site", BlockId::try_from(site))).transpose()?;
            Ok(Some((wake(row)?, site)))
        }).await
    }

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

    /// Fixes the attachment numbers before any delivery attempt. A scope
    /// change or another attempt may have taken the report in the meantime.
    pub async fn prepare_report(
        &self, child: ConversationId, notice: AgentMessage,
    ) -> Result<bool, StorageError> {
        self.call(move |db, _| {
            Ok(db.execute(
                "UPDATE pending_wakes SET notice = ?3, report = 'ready'
                  WHERE recipient_id = ?1 AND message_id = ?2 AND report = 'prepare'",
                params![child.as_str(), notice.id.as_str(), to_json(&notice)],
            )? == 1)
        }).await
    }

    /// A snapshot is not permission to deliver. Recheck a report
    /// after opening the receiving tree and acquiring its admission gate.
    pub async fn report_waiting(&self, wake: PendingWake) -> Result<bool, StorageError> {
        self.call(move |db, _| {
            Ok(db.query_row(
                "SELECT EXISTS(SELECT 1 FROM pending_wakes w
                   JOIN conversations c ON c.id = w.sender_id
                   LEFT JOIN subagent_conversations sc ON sc.conversation_id = w.sender_id
                  WHERE recipient_id = ?1 AND message_id = ?2 AND sender_id = ?3 AND report IN ('prepare', 'ready')
                    AND c.archived_at IS NULL AND sc.round IS w.sender_round AND sc.ended_at IS NULL)",
                params![wake.recipient.as_str(), wake.message.as_str(), wake.sender.as_str()], |row| row.get(0),
            )?)
        }).await
    }

    /// The wakes the messages `recipient` took asked for, in the order they
    /// were kept.
    pub async fn conversation_wakes(&self, recipient: ConversationId) -> Result<Vec<PendingWake>, StorageError> {
        self.call(move |connection, _| {
            let mut statement = connection
                .prepare_cached(&format!("SELECT {COLUMNS} FROM pending_wakes WHERE recipient_id = ?1 AND wake_kind = 'conversation' ORDER BY rowid"))?;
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
        self.notices(user, None).await
    }

    pub async fn notices(&self, user: UserId, kind: Option<WakeKind>) -> Result<Vec<PendingWake>, StorageError> {
        self.call(move |connection, _| {
            let mut statement = connection.prepare_cached(&format!(
                "SELECT {COLUMNS} FROM pending_wakes
                 WHERE notice IS NOT NULL AND (?2 IS NULL OR wake_kind = ?2)
                   AND sender_id IN (SELECT id FROM conversations WHERE user_id = ?1)
                 ORDER BY rowid"
            ))?;
            let mut rows = statement.query(params![user.as_str(), kind.map(WakeKind::as_str)])?;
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
        sender_round: row.get::<_, Option<i64>>("sender_round")?
            .map(|r| decode(TABLE, "sender_round", u64::try_from(r))).transpose()?,
        report: match row.get::<_, Option<String>>("report")?.as_deref() {
            Some("prepare") => Some(Report::Prepare),
            Some("ready") => Some(Report::Ready),
            Some("unproven") => Some(Report::Unproven),
            None => None,
            Some(_) => return Err(StorageError::Corrupt {
                table: TABLE, column: "report", reason: "unknown report phase".to_owned(),
            }),
        },
        kind: WakeKind::parse(&row.get::<_, String>("wake_kind")?).ok_or_else(|| StorageError::Corrupt {
            table: TABLE,
            column: "wake_kind",
            reason: "unknown wake kind".into(),
        })?,
    })
}
