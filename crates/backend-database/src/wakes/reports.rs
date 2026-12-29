//! An automatic report stays discoverable until the input is a saved
//! block or its original recipient or dispatch is gone. A queued message
//! may still need recovery to open the recipient. It authorizes a wait,
//! not deletion. Neither a wait nor its result retains the answer text.

use std::sync::Arc;

use jush_shared_types::{AgentMessage, BlockId, NodeId};
use jush_web_api_protocol::ids::{ConversationId, ProjectId, UserId};
use rusqlite::params;

use super::{Assignments, StorageError, TABLE, decode, integer, json, to_json};
use crate::contents::Hash;
use crate::conversations::ConversationStores;
use crate::tree::{self, Delivery};

// A report belongs to one assignment even while its member is on loan.
// A legacy report with an unproven address is never deliverable.
const ADDRESSED: &str = "wake_kind = 'subagent' AND recipient_id = ?1 AND message_id = ?2
    AND sender_id = ?3 AND sender_round IS ?4 AND report IN ('prepare', 'ready')";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReportPhase {
    Prepare,
    Ready,
}

pub struct PendingReport {
    address: Handoff,
    notice: Arc<AgentMessage>,
    site: Option<BlockId>,
    phase: ReportPhase,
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

    fn remove(&self, db: &rusqlite::Connection) -> Result<(), StorageError> {
        db.execute(&format!("DELETE FROM pending_wakes WHERE {ADDRESSED}"), self.key())?;
        Ok(())
    }

    async fn delivery(
        &self, stores: &ConversationStores, matches: impl FnOnce(AgentMessage) -> bool + Send + 'static,
    ) -> Result<Delivery, String> {
        let root = NodeId::try_from(self.to.as_str()).expect("a conversation ID is a node ID");
        let id = self.message.clone();
        let delivery = stores.read(&self.to, move |db| tree::checked_delivery(db, &root, &id, matches))
            .await.map_err(|e| e.to_string())?.unwrap_or(Delivery::Absent);
        if delivery == Delivery::Conflict {
            let Self { to, child, message, .. } = self;
            tracing::error!(event = "delegation.receipt_conflict", %child, %message, %to,
                "the saved input differs from the report; keeping both for inspection");
            return Err("a conflicting receipt prevents delivery".to_owned());
        }
        Ok(delivery)
    }
}

/// Only the live recipient can see the entire selected path, including
/// changes not yet on disk. It holds that path through admission.
pub trait ReportInbox {
    type Pending;

    fn recipient(&self) -> &NodeId;
    fn pending(&self) -> Self::Pending;
    fn contains(&self, site: &BlockId) -> impl Future<Output = Result<bool, String>>;
    fn carry(&self, from: &ConversationId, content: &str) -> impl Future<Output = Result<String, String>>;
    fn before_admission(&self) -> impl Future<Output = ()>;
    fn admit(self, notice: AgentMessage) -> impl Future<Output = Result<Self::Pending, String>>;
}

pub enum ReportAction<P> {
    Done(&'static str),
    Wait(ReportInput, P),
}

/// A wait can outlive the recipient's turn. Keep the fields that must
/// match the block, without holding a second copy of the answer.
pub struct ReportInput {
    address: Handoff,
    result: &'static str,
    fields: AgentMessage,
    content: Hash,
}

impl ReportInput {
    fn new(address: Handoff, result: &'static str, notice: &mut AgentMessage) -> Self {
        let text = std::mem::take(&mut notice.content);
        let fields = notice.clone();
        notice.content = text;
        Self { address, result, fields, content: Hash::of(notice.content.as_bytes()) }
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
            Ok(Some(PendingReport { address, notice: Arc::new(notice), site, phase }))
        }).await
    }

    /// Check the saved input before cancellation. Opening a tree is lazy:
    /// a receipt or a withdrawn address needs no session. Keep the check
    /// and admission together so a missing receipt cannot be used later
    /// against a new assignment of the same member.
    pub async fn receive_report<I: ReportInbox>(
        &self, report: PendingReport, stores: &ConversationStores, open: impl Future<Output = Result<I, String>>,
    ) -> Result<Option<ReportAction<I::Pending>>, String> {
        let PendingReport { address, notice, site, phase } = report;
        let expected = notice.clone();
        let delivery = address.delivery(stores, move |saved| tree::same_message(saved, &expected)).await?;
        if delivery == Delivery::Written {
            self.remove_report(address).await?;
            return Ok(Some(ReportAction::Done("already_received")));
        }
        if self.retire_if_ineligible(&address).await? {
            return Ok(Some(ReportAction::Done("recipient_changed")));
        }
        let inbox = open.await?;
        if inbox.recipient().as_str() != address.to.as_str() {
            return Err("the report belongs to another recipient".to_owned());
        }
        let mut notice = Arc::unwrap_or_clone(notice);
        if delivery == Delivery::Queued {
            // Restoring the tree continues its checkpoint. Don't offer
            // the input again, even if the user edited away the call.
            let input = ReportInput::new(address, "already_received", &mut notice);
            return Ok(Some(ReportAction::Wait(input, inbox.pending())));
        }
        if let Some(site) = site && !inbox.contains(&site).await? {
            // The path can change again as soon as the inbox is dropped.
            self.remove_report(address).await?;
            return Ok(Some(ReportAction::Done("branch_changed")));
        }
        if phase == ReportPhase::Prepare {
            notice.content = inbox.carry(&address.child, &notice.content).await?;
            if !self.prepare_report(&address, &notice).await.map_err(|e| e.to_string())? { return Ok(None) }
        }
        inbox.before_admission().await;
        if self.retire_if_ineligible(&address).await? {
            return Ok(Some(ReportAction::Done("recipient_changed")));
        }
        // A legacy notice still carries the caller's dispatch site.
        notice.origin = None;
        let input = ReportInput::new(address, "received", &mut notice);
        Ok(Some(ReportAction::Wait(input, inbox.admit(notice).await?)))
    }

    pub async fn confirm_report(&self, input: ReportInput, stores: &ConversationStores) -> Result<&'static str, String> {
        let ReportInput { address, result, fields, content } = input;
        let delivery = address.delivery(stores, move |mut saved| {
            let text = std::mem::take(&mut saved.content);
            tree::same_message(saved, &fields) && Hash::of(text.as_bytes()) == content
        }).await?;
        if delivery != Delivery::Written {
            return Err("the recipient closed before saving the report".to_owned());
        }
        self.remove_report(address).await?;
        Ok(result)
    }

    async fn remove_report(&self, address: Handoff) -> Result<(), String> {
        self.0.call(move |db, _| address.remove(db)).await.map_err(|e| e.to_string())
    }

    async fn prepare_report(&self, handoff: &Handoff, notice: &AgentMessage) -> Result<bool, StorageError> {
        let address = handoff.clone();
        let notice = to_json(notice);
        self.0.call(move |db, _| {
            Ok(db.execute(&format!(
                "UPDATE pending_wakes SET notice = ?5, report = 'ready' WHERE {ADDRESSED} AND report = 'prepare'"),
                params![address.child.as_str(), address.message.as_str(), address.to.as_str(), address.round.map(integer), notice],
            )? == 1)
        }).await
    }

    /// A recipient can become eligible again. Retire an ineligible
    /// address in the same transaction that observed the change.
    async fn retire_if_ineligible(&self, handoff: &Handoff) -> Result<bool, String> {
        let address = handoff.clone();
        self.0.call(move |db, _| {
            let tx = db.transaction()?;
            let waiting: bool = tx.query_row(&format!(
                "SELECT EXISTS(SELECT 1 FROM pending_wakes w
                   JOIN conversations c ON c.id = w.sender_id
                   LEFT JOIN subagent_conversations sc ON sc.conversation_id = w.sender_id
                  WHERE {ADDRESSED} AND c.archived_at IS NULL AND sc.round IS w.sender_round AND sc.ended_at IS NULL)"),
                address.key(), |row| row.get(0),
            )?;
            if !waiting { address.remove(&tx)?; }
            tx.commit()?;
            Ok(!waiting)
        }).await.map_err(|e| e.to_string())
    }
}
