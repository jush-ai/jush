//! A conversation as the pages list it: the list's row with what the core
//! says of the conversation.

use std::collections::HashMap;

use jush_backend_product_store::conversations::ListedRecord;
use jush_core::Core;
use jush_core_store::StorageError;
use jush_core_store::conversation_index::ConversationRecord;
use jush_shared_types::Timestamp;
use jush_web_api_protocol::conversations::ConversationSummary;
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use jush_web_api_protocol::listed::{ListedConversation, ListedTarget};

use super::ConversationList;
use super::targets::listed_target;

/// The user's conversations as the sidebar orders them: the archived ones
/// (`Some(true)`), the others (`Some(false)`), or both, the others first.
///
/// One that only one side has is left out: it is being made, or it was
/// deleted meanwhile.
pub async fn listed_conversations(core: &Core, archived: Option<bool>) -> Result<Vec<ListedConversation>, StorageError> {
    let rows = ConversationList::of(core).store().sidebar(archived).await?;
    let mut records: HashMap<ConversationId, ConversationRecord> = core
        .store()
        .conversations()
        .await?
        .into_iter()
        .map(|record| (record.id.clone(), record))
        .collect();
    let (rows, records): (Vec<ListedRecord>, Vec<ConversationRecord>) =
        rows.into_iter().filter_map(|row| records.remove(&row.id).map(|record| (row, record))).unzip();
    let waits: Vec<Vec<Timestamp>> = records.iter().map(|record| record.waits.clone()).collect();
    let summaries = core.summaries_of(records).await?;
    let homes: HashMap<DeviceId, String> = core
        .store()
        .devices()
        .await?
        .into_iter()
        .filter_map(|device| device.home.map(|home| (device.id, home)))
        .collect();
    Ok(rows
        .into_iter()
        .zip(waits)
        .zip(summaries)
        .map(|((row, waits), summary)| {
            let home = homes.get(&summary.target.device);
            joined(core, row, &waits, home, summary)
        })
        .collect())
}

/// The user's conversation `id` as the pages list it; none for one the user
/// does not have.
pub async fn listed_conversation(core: &Core, id: &ConversationId) -> Result<Option<ListedConversation>, StorageError> {
    one(core, id, false).await
}

/// A page may keep an unlisted member open. Its summary must still leave
/// the sidebar as soon as it stops or its project switches pools.
pub(crate) async fn one(core: &Core, id: &ConversationId, sidebar: bool) -> Result<Option<ListedConversation>, StorageError> {
    let Some(row) = ConversationList::of(core).store().conversation(id.clone()).await?.filter(|row| !sidebar || row.listed) else {
        return Ok(None);
    };
    let Some(record) = core.store().conversation(id.clone()).await? else {
        return Ok(None);
    };
    let waits = record.waits.clone();
    let device = core.store().device(record.target.device.clone()).await?;
    let home = device.and_then(|device| device.home);
    Ok(Some(joined(core, row, &waits, home.as_ref(), core.conversation_summary(record).await?)))
}

/// `row` beside `summary`, whose calls that wait for the user said so at
/// `waits`, and whose device has the home `home`, none before it reported one.
fn joined(
    core: &Core,
    row: ListedRecord,
    waits: &[Timestamp],
    home: Option<&String>,
    summary: ConversationSummary,
) -> ListedConversation {
    let revision = row.revision(summary.revision);
    let unread = row.unread();
    let unread_waits_for_user = row.unread_waits(waits);
    let archived = row.archived();
    let (target, worktree) = match row.project {
        Some(project) => (ListedTarget::Project { project_id: project.id }, project.worktree),
        None => {
            let cloud = ConversationList::of(core).store().cloud();
            (listed_target(cloud.as_ref(), &summary.id, home, summary.target), None)
        }
    };
    ListedConversation {
        id: summary.id,
        workspace_id: row.workspace,
        title: row.title,
        archived,
        archived_at: row.archived_at,
        pinned: row.pinned,
        read_revision: row.read_revision,
        target,
        worktree,
        created_at: summary.created_at,
        updated_at: summary.updated_at,
        status: summary.status,
        revision,
        unread,
        waits_for_user: summary.waits_for_user,
        unread_waits_for_user,
        work: summary.work,
        pool: row.pool,
    }
}
