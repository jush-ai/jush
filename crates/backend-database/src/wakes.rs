//! The wakes a message to another conversation asked for (`jush conversation
//! send --wake-when-done`), kept from the message's delivery until its sender
//! is woken, so a restart of the backend loses none
//! (`crates/backend-user-shard/src/conversation/wakes.rs`).
//!
//! Bind a waiting message to its saved end before preparing attachments.
//! Only a stored notice can be delivered. A failed delivery keeps it, so
//! the next try sends the same message, which the sender's agent takes once.
//! Either conversation's deletion drops it.
//!
//! Automatic reports share the table, not the admission rules. Only
//! `Assignments` can prepare and acknowledge an addressed handoff.

use jush_shared_types::{AgentMessage, BlockId, NodeId};
use jush_web_api_protocol::ids::{ConversationId, ProjectId, UserId};
use rusqlite::{Row, params};

use super::StorageError;
use super::columns::{decode, integer, json, to_json};
use super::control::ControlService;
use super::delegation::Assignments;

const TABLE: &str = "pending_wakes";

const COLUMNS: &str = "recipient_id, message_id, sender_id, sender_node, notice, recipient_node, end_id";

// A report belongs to one assignment even while its member is on loan.
// A legacy report with an unproven address is never deliverable.
const ADDRESSED: &str = "wake_kind = 'subagent' AND recipient_id = ?1 AND message_id = ?2
    AND sender_id = ?3 AND sender_round IS ?4 AND report IN ('prepare', 'ready')";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportPhase {
    Prepare,
    Ready,
}

pub struct PendingReport {
    pub notice: AgentMessage,
    pub site: Option<BlockId>,
    pub phase: ReportPhase,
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
    pub state: WakeState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WakeState {
    Waiting,
    Bound(BlockId),
    Ready(AgentMessage),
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

impl Handoff {
    fn key(&self) -> impl rusqlite::Params + '_ {
        (self.child.as_str(), self.message.as_str(), self.to.as_str(), self.round.map(integer))
    }
}

impl Assignments<'_> {
    pub async fn handoffs(&self, user: UserId) -> Result<Vec<Handoff>, StorageError> {
        self.0.call(move |db, _| {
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

    pub async fn pending_report(&self, handoff: &Handoff) -> Result<Option<PendingReport>, StorageError> {
        let address = handoff.clone();
        self.0.call(move |db, _| {
            let mut statement = db.prepare_cached(&format!(
                "SELECT notice, dispatch_site, report FROM pending_wakes WHERE {ADDRESSED}"))?;
            let mut rows = statement.query(address.key())?;
            let Some(row) = rows.next()? else { return Ok(None) };
            let notice = json(TABLE, "notice", &row.get::<_, String>(0)?)?;
            let site = row.get::<_, Option<String>>(1)?
                .map(|site| decode(TABLE, "dispatch_site", BlockId::try_from(site))).transpose()?;
            let phase = match row.get::<_, String>(2)?.as_str() {
                "prepare" => ReportPhase::Prepare,
                "ready" => ReportPhase::Ready,
                _ => return Err(StorageError::Corrupt {
                    table: TABLE, column: "report", reason: "unknown report phase".to_owned(),
                }),
            };
            Ok(Some(PendingReport { notice, site, phase }))
        }).await
    }

    pub async fn acknowledge(&self, handoff: &Handoff) -> Result<(), StorageError> {
        let address = handoff.clone();
        self.0.call(move |db, _| {
            db.execute(&format!("DELETE FROM pending_wakes WHERE {ADDRESSED}"), address.key())?;
            Ok(())
        }).await
    }

    /// Fix the attachment numbers before delivery. A scope change can
    /// withdraw this report while the attachments are being copied.
    pub async fn prepare_report(&self, handoff: &Handoff, notice: &AgentMessage) -> Result<bool, StorageError> {
        let address = handoff.clone();
        let notice = to_json(notice);
        self.0.call(move |db, _| {
            Ok(db.execute(&format!(
                "UPDATE pending_wakes SET notice = ?5, report = 'ready' WHERE {ADDRESSED} AND report = 'prepare'"),
                params![address.child.as_str(), address.message.as_str(), address.to.as_str(), address.round.map(integer), notice],
            )? == 1)
        }).await
    }

    /// A snapshot is not permission to deliver. Recheck a report after
    /// opening the receiving tree and acquiring its admission gate.
    pub async fn report_waiting(&self, handoff: &Handoff) -> Result<bool, StorageError> {
        let address = handoff.clone();
        self.0.call(move |db, _| {
            Ok(db.query_row(&format!(
                "SELECT EXISTS(SELECT 1 FROM pending_wakes w
                   JOIN conversations c ON c.id = w.sender_id
                   LEFT JOIN subagent_conversations sc ON sc.conversation_id = w.sender_id
                  WHERE {ADDRESSED} AND c.archived_at IS NULL AND sc.round IS w.sender_round AND sc.ended_at IS NULL)"),
                address.key(), |row| row.get(0),
            )?)
        }).await
    }
}

impl ControlService {
    /// A repeated request leaves the original notice alone.
    pub async fn keep_wake(&self, wake: PendingWake) -> Result<(), StorageError> {
        self.call(move |connection, _| {
            connection.execute(
                "INSERT OR IGNORE INTO pending_wakes (recipient_id, message_id, sender_id, sender_node, recipient_node, wake_kind)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'conversation')",
                params![wake.recipient.as_str(), wake.message.as_str(), wake.sender.as_str(), wake.sender_node.as_str(),
                        wake.recipient_node.as_ref().map(NodeId::as_str)],
            )?;
            Ok(())
        }).await
    }

    /// The wakes the messages `recipient` took asked for, in the order they
    /// were kept.
    pub async fn conversation_wakes(&self, recipient: ConversationId) -> Result<Vec<PendingWake>, StorageError> {
        self.call(move |db, _| conversation_wakes(db, &recipient)).await
    }

    /// The requests to check at startup, including those still waiting for
    /// the first write of their notice.
    pub async fn pending_wakes(&self, user: UserId) -> Result<Vec<PendingWake>, StorageError> {
        self.call(move |connection, _| {
            let mut statement = connection.prepare_cached(&format!(
                "SELECT {COLUMNS} FROM pending_wakes
                 WHERE wake_kind = 'conversation'
                   AND sender_id IN (SELECT id FROM conversations WHERE user_id = ?1)
                 ORDER BY rowid"
            ))?;
            let mut rows = statement.query([user.as_str()])?;
            let mut wakes = Vec::new();
            while let Some(row) = rows.next()? {
                wakes.push(wake(row)?);
            }
            Ok(wakes)
        })
        .await
    }

    /// The first qualifying rest wins, even if a later answer arrives
    /// before this one's notice can be saved.
    pub async fn bind_wake(&self, wake: &PendingWake, end: &super::tree::EndedTurn) -> Result<bool, StorageError> {
        let (recipient, message, end) = (wake.recipient.clone(), wake.message.clone(), end.id.clone());
        self.call(move |db, _| {
            Ok(db.execute(
                "UPDATE pending_wakes SET end_id = ?3 WHERE recipient_id = ?1 AND message_id = ?2
                   AND wake_kind = 'conversation' AND end_id IS NULL AND notice IS NULL",
                params![recipient.as_str(), message.as_str(), end.as_str()],
            )? == 1)
        }).await
    }

    /// A removed message has no terminal block. In either case, only the
    /// writer that stored this exact notice may start its delivery.
    pub async fn settle_wake(&self, wake: &PendingWake, notice: &AgentMessage) -> Result<bool, StorageError> {
        let (recipient, message) = (wake.recipient.clone(), wake.message.clone());
        let end = match &wake.state {
            WakeState::Waiting => None,
            WakeState::Bound(end) => Some(end.clone()),
            WakeState::Ready(_) => return Ok(false),
        };
        let notice = to_json(notice);
        self.call(move |db, _| {
            Ok(db.execute(
                "UPDATE pending_wakes SET notice = ?3, end_id = NULL WHERE recipient_id = ?1 AND message_id = ?2
                   AND wake_kind = 'conversation' AND notice IS NULL AND end_id IS ?4",
                params![recipient.as_str(), message.as_str(), notice, end.as_ref().map(BlockId::as_str)],
            )? == 1)
        }).await
    }

    /// Drops the wake of `recipient`'s message `message`, once its sender
    /// is woken or gone.
    pub async fn forget_wake(&self, recipient: ConversationId, message: BlockId) -> Result<(), StorageError> {
        self.call(move |connection, _| {
            connection.execute(
                "DELETE FROM pending_wakes WHERE recipient_id = ?1 AND message_id = ?2 AND wake_kind = 'conversation' AND notice IS NOT NULL",
                params![recipient.as_str(), message.as_str()],
            )?;
            Ok(())
        })
        .await
    }
}

pub(crate) fn conversation_wakes(db: &rusqlite::Connection, recipient: &ConversationId) -> Result<Vec<PendingWake>, StorageError> {
    let mut statement = db.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM pending_wakes WHERE recipient_id = ?1 AND wake_kind = 'conversation' ORDER BY rowid"
    ))?;
    let mut rows = statement.query([recipient.as_str()])?;
    let mut wakes = Vec::new();
    while let Some(row) = rows.next()? { wakes.push(wake(row)?) }
    Ok(wakes)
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
        state: match (row.get::<_, Option<String>>("notice")?, row.get::<_, Option<String>>("end_id")?) {
            (Some(text), _) => WakeState::Ready(json(TABLE, "notice", &text)?),
            (None, Some(end)) => WakeState::Bound(decode(TABLE, "end_id", BlockId::try_from(end))?),
            (None, None) => WakeState::Waiting,
        },
    })
}
