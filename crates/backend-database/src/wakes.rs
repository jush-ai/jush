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

use jush_agent_store::ReplyAddress;
use jush_shared_types::{AgentMessage, BlockId, NodeId};
use jush_web_api_protocol::ids::{ConversationId, ProjectId, UserId};
use rusqlite::{Row, params};

use super::StorageError;
use super::columns::{decode, integer, json, to_json};
use super::control::ControlService;
use super::delegation::{Assignments, can_request_reply};

const TABLE: &str = "pending_wakes";

const COLUMNS: &str = "recipient_id, message_id, sender_id, sender_node, sender_round, reply_generation, notice, recipient_node, end_id";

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
    /// The sending job's address, not the latest one at delivery.
    pub reply_to: Option<ReplyAddress>,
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
    /// A user can stop just the current turn. The assignment can still
    /// have children, so it may have no terminal outcome for some time.
    pub async fn stop_replies(&self, sender: ConversationId) -> Result<(), StorageError> {
        self.0.call(move |db, _| {
            let tx = db.transaction()?;
            tx.execute("UPDATE subagent_conversations SET reply_generation = reply_generation + 1 WHERE conversation_id = ?1",
                [sender.as_str()])?;
            revoke_replies(&tx, &sender, "turn_stopped")?;
            tx.commit()?;
            Ok(())
        }).await
    }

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

pub(crate) fn revoke_replies(
    db: &rusqlite::Connection, sender: &ConversationId, reason: &'static str,
) -> Result<(), StorageError> {
    let count = db.execute("DELETE FROM pending_wakes WHERE sender_id = ?1 AND wake_kind = 'conversation'",
        [sender.as_str()])?;
    if count != 0 {
        tracing::info!(event = "wake.revoked", %sender, count, reason, "withdrawing requests for the previous assignment");
    }
    Ok(())
}

impl ControlService {
    /// Accepting the outgoing message and registering its return address
    /// are separate writes. A stop or a new assignment can come between.
    pub async fn keep_wake(&self, wake: PendingWake, job: String) -> Result<bool, StorageError> {
        self.call(move |connection, _| {
            let tx = connection.transaction()?;
            if let Some(asked) = wake.reply_to
                && !can_request_reply(&tx, &wake.sender, asked, &job)?
            {
                return Ok(false);
            }
            let kept = tx.execute(
                "INSERT OR IGNORE INTO pending_wakes
                   (recipient_id, message_id, sender_id, sender_node, recipient_node, sender_round, reply_generation, wake_kind)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'conversation')",
                params![wake.recipient.as_str(), wake.message.as_str(), wake.sender.as_str(), wake.sender_node.as_str(),
                        wake.recipient_node.as_ref().map(NodeId::as_str), wake.reply_to.map(|a| integer(a.round)),
                        wake.reply_to.map(|a| integer(a.generation))],
            )?;
            tx.commit()?;
            Ok(kept == 1)
        }).await
    }

    /// The wakes the messages `recipient` took asked for, in the order they
    /// were kept.
    pub async fn conversation_wakes(&self, recipient: ConversationId) -> Result<Vec<PendingWake>, StorageError> {
        self.call(move |db, _| conversation_wakes(db, &recipient)).await
    }

    /// An old request can predate assignment addresses or the extraction
    /// of a child into its own conversation. Retire it even if its source
    /// never answers. A top-level request needs no assignment.
    pub async fn recover_wakes(&self, user: UserId) -> Result<Vec<PendingWake>, StorageError> {
        self.call(move |connection, _| {
            let tx = connection.transaction()?;
            let mut wakes = Vec::new();
            let mut unproven = Vec::new();
            {
                let from = recovery_join(&tx, &user)?;
                let mut statement = tx.prepare_cached(&format!(
                    "SELECT {COLUMNS}, w.rowid AS request_row, sender_round IS NULL AND EXISTS (
                         SELECT 1 FROM subagent_conversations WHERE conversation_id = w.sender_id) AS unproven
                       FROM {from}
                      WHERE c.user_id = ?1 AND w.sender_id = c.id AND w.wake_kind = 'conversation'
                      ORDER BY w.rowid"
                ))?;
                let mut rows = statement.query([user.as_str()])?;
                while let Some(row) = rows.next()? {
                    if row.get("unproven")? { unproven.push(row.get::<_, i64>("request_row")?); }
                    else { wakes.push(wake(row)?); }
                }
            }
            if !unproven.is_empty() {
                let mut remove = tx.prepare("DELETE FROM pending_wakes WHERE rowid = ?1")?;
                for row in &unproven { remove.execute([row])?; }
            }
            tx.commit()?;
            if !unproven.is_empty() {
                tracing::info!(event = "wake.revoked", count = unproven.len(), reason = "unproven_assignment");
            }
            Ok(wakes)
        }).await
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

    /// A receipt or a revoked address settles only the original request.
    pub async fn forget_wake(&self, wake: &PendingWake) -> Result<(), StorageError> {
        let (recipient, message, sender, asked) = (wake.recipient.clone(), wake.message.clone(), wake.sender.clone(), wake.reply_to);
        self.call(move |connection, _| {
            connection.execute(
                "DELETE FROM pending_wakes WHERE recipient_id = ?1 AND message_id = ?2
                   AND sender_id = ?3 AND sender_round IS ?4 AND reply_generation IS ?5 AND wake_kind = 'conversation'",
                params![recipient.as_str(), message.as_str(), sender.as_str(), asked.map(|a| integer(a.round)),
                        asked.map(|a| integer(a.generation))],
            )?;
            Ok(())
        }).await
    }
}

/// A user can have years of history and no pending replies, or just one
/// conversation while other users have many pending replies. Walk the two
/// indexes together until one runs out. Drive the join from that side, not
/// from a database-wide estimate of the average user's share.
fn recovery_join(db: &rusqlite::Connection, user: &UserId) -> Result<&'static str, StorageError> {
    let mut owners = db.prepare_cached("SELECT 1 FROM conversations INDEXED BY conversations_sidebar WHERE user_id = ?1")?;
    let mut requests = db.prepare_cached("SELECT 1 FROM pending_wakes INDEXED BY pending_wakes_by_sender")?;
    let mut owned = owners.query([user.as_str()])?;
    let mut pending = requests.query([])?;
    while pending.next()?.is_some() {
        if owned.next()?.is_none() {
            return Ok("conversations c INDEXED BY conversations_sidebar CROSS JOIN pending_wakes w INDEXED BY pending_wakes_by_sender");
        }
    }
    Ok("pending_wakes w CROSS JOIN conversations c")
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
        reply_to: row.get::<_, Option<i64>>("sender_round")?.map(|round| {
            Ok::<_, StorageError>(ReplyAddress {
                round: decode(TABLE, "sender_round", u64::try_from(round))?,
                generation: decode(TABLE, "reply_generation", u64::try_from(row.get::<_, i64>("reply_generation")?))?,
            })
        }).transpose()?,
        sender_node: decode(TABLE, "sender_node", NodeId::try_from(row.get::<_, String>("sender_node")?))?,
        state: match (row.get::<_, Option<String>>("notice")?, row.get::<_, Option<String>>("end_id")?) {
            (Some(text), _) => WakeState::Ready(json(TABLE, "notice", &text)?),
            (None, Some(end)) => WakeState::Bound(decode(TABLE, "end_id", BlockId::try_from(end))?),
            (None, None) => WakeState::Waiting,
        },
    })
}
