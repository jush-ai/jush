//! A conversation's row: what the list shows of it beside what the core
//! says.
//!
//! - A title's origin says who may replace it: a placeholder, which holds no
//!   words, takes the first message's opening; that takes the small model's;
//!   and the user's own stays.
//! - An archived conversation changes in nothing but its restore and its
//!   deletion.
//! - A conversation is unread until the user acknowledges its latest
//!   answer, failure or notification. Calls that wait have their own mark.

use std::collections::BTreeSet;

use jush_core_store::StorageError;
use jush_core_store::columns::decode;
use jush_shared_types::Timestamp;
use jush_web_api_protocol::ids::{ConversationId, ProjectId, WorkspaceId};
use jush_web_api_protocol::listed::UnreadEnd;
use jush_web_api_protocol::projects::PoolMemberSummary;
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::places::join;
use crate::projects::ProjectsChanged;
use crate::store::{ProductStore, Settled};

const TABLE: &str = "conversations";

/// A conversation as the list keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedRecord {
    pub member: bool,
    pub listed: bool,
    /// A private member is archived with its root and marks that root
    /// unread. A shared worker has no such root, even while on loan.
    pub private_root: Option<ConversationId>,
    pub pool: Option<PoolMemberSummary>,
    pub id: ConversationId,
    /// The workspace it is in.
    pub workspace: WorkspaceId,
    /// Its title; none while it is the placeholder, which holds no words
    /// and which the page shows in the reader's language.
    pub title: Option<String>,
    /// When it was archived; none while it is not.
    pub archived_at: Option<Timestamp>,
    pub pinned: bool,
    /// The project it is in (`places.rs`), deleted or not; none outside
    /// projects.
    pub project: Option<ConversationProject>,
    /// The last revision the user acknowledged, notifications included.
    pub read_revision: u64,
    /// The latest answer, failure or explicit notification.
    pub unread_revision: u64,
    pub unread_failed: bool,
    notified: u64,
    /// When the newest wait for the user that the user has read was said.
    pub waits_read_at: Option<Timestamp>,
    /// The revision of the conversation's draft, 0 before its first save.
    pub draft_revision: u64,
    /// How many messages the conversation shows as saved for later.
    pub saved: u64,
    /// The revision of that list, 0 before its first change.
    pub saved_revision: u64,
}

impl ListedRecord {
    /// Whether it is archived.
    pub fn archived(&self) -> bool {
        self.archived_at.is_some()
    }

    /// A notification can follow an acknowledgement of the latest output.
    pub fn revision(&self, output: u64) -> u64 {
        output + self.notified
    }

    fn notification_owner(self) -> Option<ConversationId> {
        if self.member { self.private_root } else { Some(self.id) }
    }

    /// What the user has not read yet.
    pub fn unread(&self) -> Option<UnreadEnd> {
        if self.member { return None }
        let end = if self.unread_failed { UnreadEnd::Failed } else { UnreadEnd::Answered };
        (self.unread_revision > self.read_revision).then_some(end)
    }

    /// How many of `waits`, when each was said, the user has not read.
    pub fn unread_waits(&self, waits: &[Timestamp]) -> u64 {
        let unread = waits.iter().filter(|said| self.waits_read_at.is_none_or(|read| **said > read)).count();
        u64::try_from(unread).unwrap_or(u64::MAX)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadStatus {
    Advanced,
    Unchanged,
    BeyondCurrent,
}

/// The project a conversation is in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationProject {
    pub id: ProjectId,
    /// The name git gave the linked worktree of the project's repository it
    /// works in; none in the project's own directory.
    pub worktree: Option<String>,
}

/// What a new row holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRow {
    pub workspace: WorkspaceId,
    /// The user's title; the placeholder when none.
    pub title: Option<String>,
    pub pinned: bool,
}

/// What asking for a row did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowMade {
    Made,
    /// The list has the conversation already, and keeps it as it is.
    Exists,
    /// The user has no workspace of the id.
    WorkspaceNotFound,
}

/// What a change of a row found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowOutcome {
    Applied,
    /// The conversation is archived, and nothing changed.
    Archived,
    /// The list has no conversation of the id.
    Missing,
}

/// The order within the active or the archived conversations: the last
/// archived first, which leaves the active ones, none archived, to the
/// sidebar's order, pinned first, then by the user's order. What was archived
/// at one moment, a project's conversations, keeps that order too.
const ORDER: &str = "archived_at DESC, pinned DESC, sort_order, id";

const COLUMNS: &str = "conversation.id AS id, conversation.workspace_id AS workspace_id, title,
     archived_at, pinned, sort_order, read_revision, unread_revision, unread_failed, notified, waits_read_at,
     is_member, listed, root_id, pool, coalesce(conversation.home, member.project_id) AS project_id,
     (SELECT worktree.name FROM directory_worktrees worktree JOIN projects project ON project.id = member.project_id
      WHERE worktree.device_id = member.device_id AND worktree.path = project.path
        AND worktree.worktree_path = member.path AND project.path <> member.path
      LIMIT 1) AS worktree,
     COALESCE((SELECT revision FROM conversation_drafts WHERE conversation_id = conversation.id), 0) AS draft_revision,
     COALESCE((SELECT saved_revision FROM conversation_drafts WHERE conversation_id = conversation.id), 0) AS saved_revision,
     (SELECT count(*) FROM saved_messages
      WHERE conversation_id = conversation.id
         OR project_id = (SELECT id FROM projects WHERE id = coalesce(conversation.home, member.project_id) AND saved_scope = 'project')) AS saved";

const FROM: &str = "entries conversation LEFT JOIN members member ON member.conversation_id = conversation.id";

impl ProductStore {
    /// The conversations: archived (`Some(true)`), active (`Some(false)`), or
    /// both in one snapshot (`None`), the active ones first, in their order:
    /// the sidebar's, or last archived first.
    pub async fn conversations(&self, archived: Option<bool>) -> Result<Vec<ListedRecord>, StorageError> {
        self.rows(archived, false).await
    }

    /// The roots and live pool workers, in the order of `conversation_order`.
    pub async fn sidebar(&self, archived: Option<bool>) -> Result<Vec<ListedRecord>, StorageError> {
        self.rows(archived, true).await
    }

    async fn rows(&self, archived: Option<bool>, workers: bool) -> Result<Vec<ListedRecord>, StorageError> {
        self.placed(None, move |connection, _| {
            connection
                .prepare_cached(&format!(
                    "SELECT * FROM (SELECT {COLUMNS} FROM {FROM})
                     WHERE listed AND (?2 OR NOT is_member) AND (?1 IS NULL OR (archived_at IS NOT NULL) = ?1)
                     ORDER BY archived_at IS NOT NULL, {ORDER}"
                ))?
                .query_map(params![archived, workers], |row| Ok(listed_row(row)))?
                .map(|row| row?)
                .collect()
        })
        .await
    }

    /// The conversation `id`; none when the list has none.
    pub async fn conversation(&self, id: ConversationId) -> Result<Option<ListedRecord>, StorageError> {
        self.placed(Some(&id.clone()), move |connection, _| conversation_by_id(connection, &id)).await
    }

    /// The ids of the conversations in the order the product state lists
    /// them: the active ones in the sidebar's order, then the archived ones,
    /// the last archived first.
    pub async fn conversation_order(&self) -> Result<Vec<ConversationId>, StorageError> {
        self.placed(None, |connection, _| {
            connection
                .prepare_cached(&format!("SELECT id FROM entries WHERE listed ORDER BY archived_at IS NOT NULL, {ORDER}"))?
                .query_map([], |row| row.get::<_, String>(0))?
                .map(|id| decode(TABLE, "id", ConversationId::try_from(id?)))
                .collect()
        })
        .await
    }

    /// Adds the row of the conversation `id`, first in the sidebar, before
    /// the core makes the conversation; one that is there stays as it is,
    /// whatever `row` says.
    pub async fn add_conversation(&self, id: ConversationId, row: NewRow) -> Result<RowMade, StorageError> {
        self.placed(Some(&id.clone()), move |connection, _| {
            let transaction = connection.transaction()?;
            if archived(&transaction, &id)?.is_some() {
                return Ok(RowMade::Exists);
            }
            if !crate::workspaces::owns(&transaction, &row.workspace)? {
                return Ok(RowMade::WorkspaceNotFound);
            }
            let made = insert(&transaction, &id, &row)?;
            transaction.commit()?;
            Ok(if made { RowMade::Made } else { RowMade::Exists })
        })
        .await
    }

    /// Adds the row of `fork`, a fork of `source`, before the core makes it:
    /// in the source's workspace, first in the sidebar, under the source's
    /// title with " (Fork)", or none where the source has none. Answers
    /// whether it did; a row that is there stays.
    pub async fn add_fork(&self, fork: ConversationId, source: ConversationId) -> Result<bool, StorageError> {
        self.placed(Some(&source.clone()), move |connection, _| {
            let transaction = connection.transaction()?;
            let of: Option<(String, String)> = transaction
                .query_row("SELECT workspace_id, title FROM entries WHERE id = ?1", [source.as_str()], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .optional()?;
            let Some((workspace, title)) = of else {
                return Ok(false);
            };
            let row = NewRow {
                workspace: decode(TABLE, "workspace_id", WorkspaceId::try_from(workspace))?,
                title: (!title.is_empty()).then(|| format!("{title} (Fork)")),
                pinned: false,
            };
            let made = insert(&transaction, &fork, &row)?;
            transaction.commit()?;
            Ok(made)
        })
        .await
    }

    /// Removes the row of the conversation `id`, with its draft, what it
    /// saved for later and its suggested replies.
    pub async fn remove_conversation(&self, id: ConversationId) -> Result<(), StorageError> {
        self.changing(move |connection, _| {
            connection.execute("DELETE FROM conversations WHERE id = ?1", [id.as_str()])?;
            Ok(())
        })
        .await
    }

    /// The core made the conversation `id`: the project of the directory it
    /// works in is in the sidebar, made or brought back when it was not.
    /// Answers whether it was.
    pub async fn conversation_made(&self, id: ConversationId) -> Result<bool, StorageError> {
        self.changing(move |connection, now| {
            let transaction = connection.transaction()?;
            let made = join(&transaction, &id, now)?;
            transaction.commit()?;
            Ok(made)
        })
        .await
    }

    /// The conversation `id` works in another directory now: it is in the
    /// project there, made or brought back when the sidebar had none, with
    /// what it saved for later where that project keeps such messages.
    pub async fn conversation_moved(&self, id: ConversationId) -> Result<ProjectsChanged, StorageError> {
        self.changing(move |connection, now| {
            let transaction = connection.transaction()?;
            let projects = archived(&transaction, &id)? == Some(false) && join(&transaction, &id, now)?;
            let mut changed = crate::saved::moved(&transaction, &id, now)?;
            changed.projects |= projects;
            transaction.commit()?;
            Ok(changed)
        })
        .await
    }

    /// Renames the conversation `id`; the title it has already changes
    /// nothing, so it keeps its origin.
    pub async fn rename_conversation(&self, id: ConversationId, title: String) -> Result<RowOutcome, StorageError> {
        self.change(id, move |connection, id| {
            connection.execute(
                "UPDATE conversations SET title = ?2, title_origin = 'user' WHERE id = ?1 AND title <> ?2",
                params![id.as_str(), title],
            )
        })
        .await
    }

    pub async fn pin_conversation(&self, id: ConversationId, pinned: bool) -> Result<RowOutcome, StorageError> {
        self.change(id, move |connection, id| {
            connection.execute("UPDATE conversations SET pinned = ?2 WHERE id = ?1", params![id.as_str(), pinned])
        })
        .await
    }

    /// Changes the row of `id` with `change`, unless it is archived.
    async fn change(
        &self,
        id: ConversationId,
        change: impl FnOnce(&Connection, &ConversationId) -> rusqlite::Result<usize> + Send + 'static,
    ) -> Result<RowOutcome, StorageError> {
        self.placed(Some(&id.clone()), move |connection, _| {
            let transaction = connection.transaction()?;
            Ok(match archived(&transaction, &id)? {
                None => RowOutcome::Missing,
                Some(true) => RowOutcome::Archived,
                Some(false) => {
                    change(&transaction, &id)?;
                    transaction.commit()?;
                    RowOutcome::Applied
                }
            })
        })
        .await
    }

    /// The conversations the core must hold before it archives these roots.
    /// Active pools are independent, including their past workers.
    pub async fn archive_group(&self, roots: Vec<ConversationId>) -> Result<Vec<ConversationId>, StorageError> {
        self.placed(None, move |db, _| archive_group(db, roots)).await
    }

    /// A new private member or a change in sharing invalidates the holds.
    /// Only the root records the archive.
    pub async fn archive_conversation(&self, id: ConversationId, held: Vec<ConversationId>) -> Result<bool, StorageError> {
        self.changing(move |connection, now| {
            let transaction = connection.transaction()?;
            if archive_group(&transaction, vec![id.clone()])? != held { return Ok(false) }
            if archive(&transaction, vec![id], now)?.is_empty() { return Ok(false) }
            transaction.commit()?;
            Ok(true)
        })
        .await
    }

    /// Restores the conversation `id`, with the project of its directory,
    /// which comes back when the user deleted it. Answers whether that made
    /// the project or brought it back; none when the list has no such
    /// conversation.
    pub async fn restore_conversation(&self, id: ConversationId) -> Result<Option<bool>, StorageError> {
        self.changing(move |connection, now| {
            let transaction = connection.transaction()?;
            let found = transaction.execute("UPDATE conversations SET archived_at = NULL WHERE id = ?1 AND id NOT IN (SELECT id FROM guests)", [id.as_str()])?;
            if found == 0 {
                return Ok(None);
            }
            let projects = join(&transaction, &id, now)?;
            transaction.commit()?;
            Ok(Some(projects))
        })
        .await
    }

    /// Whether the conversation `id` is archived; none when the list has no
    /// such conversation.
    pub async fn archived(&self, id: ConversationId) -> Result<Option<bool>, StorageError> {
        self.placed(Some(&id.clone()), move |connection, _| archived(connection, &id)).await
    }

    /// Makes `title`, from the first message, the conversation's while its
    /// title is still the placeholder; answers whether it did, which makes
    /// this message the one a generated title follows.
    pub async fn title_from_first_message(&self, id: ConversationId, title: String) -> Result<bool, StorageError> {
        self.call(move |connection, _| {
            Ok(connection.execute(
                "UPDATE conversations SET title = ?2, title_origin = 'message'
                 WHERE id = ?1 AND title_origin = 'placeholder'",
                params![id.as_str(), title],
            )? == 1)
        })
        .await
    }

    /// Writes the generated `title` while the title is still `from`, the one
    /// its request began from, in the statement that checks it, so a rename
    /// that landed meanwhile stays. Answers whether it was written.
    pub async fn generated_title(&self, id: ConversationId, title: String, from: String) -> Result<bool, StorageError> {
        self.call(move |connection, _| {
            Ok(connection.execute(
                "UPDATE conversations SET title = ?2, title_origin = 'generated' WHERE id = ?1 AND title = ?3",
                params![id.as_str(), title, from],
            )? == 1)
        })
        .await
    }

    /// A delayed acknowledgement must not clear a notification that
    /// arrived after the page read the output, or advance past both.
    pub async fn mark_conversation_read(
        &self,
        id: ConversationId,
        output: u64,
        revision: u64,
        waits: Option<Timestamp>,
    ) -> Result<ReadStatus, StorageError> {
        self.placed(Some(&id.clone()), move |connection, _| {
            let transaction = connection.transaction()?;
            if revision > output && conversation_by_id(&transaction, &id)?.is_none_or(|row| revision > row.revision(output)) {
                return Ok(ReadStatus::BeyondCurrent);
            }
            let read = transaction.execute(
                "UPDATE conversations SET read_revision = ?2 WHERE id = ?1 AND read_revision < ?2",
                params![id.as_str(), revision_column(revision)],
            )?;
            let waits = transaction.execute(
                "UPDATE conversations SET waits_read_at = ?2 WHERE id = ?1 AND ?2 > COALESCE(waits_read_at, -1)",
                params![id.as_str(), waits.map(|said| said.as_millisecond())],
            )?;
            transaction.commit()?;
            Ok(if read + waits > 0 { ReadStatus::Advanced } else { ReadStatus::Unchanged })
        })
        .await
    }

    /// Makes the conversation unread for the end of a turn its output revision
    /// `output` holds, unless something later did. Answers whether it changed.
    pub async fn mark_ended(&self, id: ConversationId, output: u64, failed: bool) -> Result<bool, StorageError> {
        self.placed(Some(&id.clone()), move |connection, _| {
            Ok(connection.execute(
                "UPDATE conversations SET unread_revision = ?2 + notified, unread_failed = ?3
                 WHERE id = ?1 AND id NOT IN (SELECT id FROM guests)
                   AND (unread_revision < ?2 + notified OR (unread_revision = ?2 + notified AND unread_failed <> ?3))",
                params![id.as_str(), revision_column(output), failed],
            )? > 0)
        })
        .await
    }

    /// A private member notifies from its own conversation but marks the
    /// one the user sees in the sidebar. Don't apply its output revision
    /// to another conversation if a pool switch changed that association.
    pub async fn mark_notified(&self, from: ConversationId) -> Result<Option<ConversationId>, StorageError> {
        let Some(shown) = self.conversation(from.clone()).await?.and_then(ListedRecord::notification_owner) else {
            return Ok(None);
        };
        let output = self.core().databases().read(&shown, jush_core_store::tree::output_revision).await?.unwrap_or_default();
        self.placed(Some(&from.clone()), move |connection, _| {
            if conversation_by_id(connection, &from)?.and_then(ListedRecord::notification_owner).as_ref() != Some(&shown) {
                return Ok(None);
            }
            let marked = connection.execute(
                "UPDATE conversations SET notified = notified + 1,
                   unread_revision = max(unread_revision, ?2 + notified) + 1,
                   unread_failed = unread_failed AND unread_revision > read_revision
                 WHERE id = ?1",
                params![shown.as_str(), revision_column(output)],
            )?;
            Ok((marked > 0).then_some(shown))
        })
        .await
    }

    /// The workspaces of those of the conversations `ids` that are not
    /// archived, each once.
    pub async fn workspaces_of(&self, ids: Vec<ConversationId>) -> Result<Vec<WorkspaceId>, StorageError> {
        self.placed(None, move |connection, _| {
            let mut statement =
                connection.prepare_cached("SELECT workspace_id FROM entries WHERE id = ?1 AND archived_at IS NULL")?;
            let mut workspaces = BTreeSet::new();
            for id in &ids {
                if let Some(workspace) = statement.query_row([id.as_str()], |row| row.get::<_, String>(0)).optional()? {
                    workspaces.insert(decode(TABLE, "workspace_id", WorkspaceId::try_from(workspace))?);
                }
            }
            Ok(workspaces.into_iter().collect())
        })
        .await
    }
}

/// A revision as its column holds it. It grows by one with each change, so it
/// stays far below the column's range.
fn revision_column(revision: u64) -> i64 {
    i64::try_from(revision).unwrap_or(i64::MAX)
}

pub(crate) fn archive_group(db: &Connection, mut roots: Vec<ConversationId>) -> Result<Vec<ConversationId>, StorageError> {
    let mut members = db.prepare_cached(
        "SELECT id FROM guests WHERE root_id COLLATE NOCASE IN (SELECT value FROM json_each(?1)) ORDER BY id")?;
    let ids = members.query_map([jush_core_store::columns::to_json(&roots)], |row| row.get::<_, String>(0))?;
    for id in ids { roots.push(decode("guests", "id", ConversationId::try_from(id?))?); }
    Ok(roots)
}

/// Archives those of `ids` that are not archived at `now`; answers them.
pub(crate) fn archive(connection: &Connection, ids: Vec<ConversationId>, now: Timestamp) -> Result<Vec<ConversationId>, StorageError> {
    let mut statement =
        connection.prepare_cached("UPDATE conversations SET archived_at = ?2 WHERE id = ?1 AND archived_at IS NULL AND id NOT IN (SELECT id FROM guests)")?;
    let mut archived = Vec::new();
    for id in ids {
        if statement.execute(params![id.as_str(), now.as_millisecond()])? > 0 {
            archived.push(id);
        }
    }
    Ok(archived)
}

/// The archived conversations.
pub(crate) fn archived_ones(connection: &Connection) -> Result<Vec<ConversationId>, StorageError> {
    connection
        .prepare("SELECT id FROM entries WHERE archived_at IS NOT NULL")?
        .query_map([], |row| row.get::<_, String>(0))?
        .map(|id| decode(TABLE, "id", ConversationId::try_from(id?)))
        .collect()
}

/// Whether the conversation is archived; none when the list has none.
pub(crate) fn archived(connection: &Connection, id: &ConversationId) -> Result<Option<bool>, StorageError> {
    Ok(connection
        .prepare_cached("SELECT archived_at IS NOT NULL FROM entries WHERE id = ?1")?
        .query_row([id.as_str()], |row| row.get(0))
        .optional()?)
}

pub(crate) fn conversation_by_id(connection: &Connection, id: &ConversationId) -> Result<Option<ListedRecord>, StorageError> {
    connection
        .prepare_cached(&format!("SELECT {COLUMNS} FROM {FROM} WHERE conversation.id = ?1"))?
        .query_row([id.as_str()], |row| Ok(listed_row(row)))
        .optional()?
        .transpose()
}

/// Inserts the row of `id` first in the sidebar, not archived, unless a
/// conversation has its id in any spelling; answers whether it did.
fn insert(connection: &Connection, id: &ConversationId, row: &NewRow) -> Result<bool, StorageError> {
    Ok(connection.execute(
        "INSERT INTO conversations (id, workspace_id, title, title_origin, pinned, sort_order)
         VALUES (?1, ?2, ?3, ?4, ?5, (SELECT COALESCE(MIN(sort_order), 0) - 1 FROM conversations))
         ON CONFLICT (id) DO NOTHING",
        params![
            id.as_str(),
            row.workspace.as_str(),
            row.title.as_deref().unwrap_or_default(),
            if row.title.is_some() { "user" } else { "placeholder" },
            row.pinned
        ],
    )? == 1)
}

/// Removes each row whose conversation is neither one of the core's,
/// `conversations`, nor `coming`, and gives each of the core's that has none
/// a row in the first workspace, without a title.
pub(crate) fn settle(
    connection: &Connection,
    conversations: &BTreeSet<ConversationId>,
    coming: &BTreeSet<ConversationId>,
    now: Timestamp,
) -> Result<Settled, StorageError> {
    let listed: BTreeSet<ConversationId> = connection
        .prepare("SELECT id FROM conversations")?
        .query_map([], |row| row.get::<_, String>(0))?
        .map(|id| decode(TABLE, "id", ConversationId::try_from(id?)))
        .collect::<Result<_, _>>()?;
    let mut settled = Settled::default();
    for id in &listed {
        if !conversations.contains(id) && !coming.contains(id) {
            connection.execute("DELETE FROM conversations WHERE id = ?1", [id.as_str()])?;
            settled.gone += 1;
        }
    }
    let row = NewRow { workspace: crate::workspaces::first(connection)?, title: None, pinned: false };
    for id in conversations.difference(&listed) {
        if insert(connection, id, &row)? {
            settled.added += 1;
        }
    }
    let active: Vec<ConversationId> = connection
        .prepare("SELECT id FROM roots WHERE archived_at IS NULL")?
        .query_map([], |row| row.get::<_, String>(0))?
        .map(|id| decode(TABLE, "id", ConversationId::try_from(id?)))
        .collect::<Result<_, _>>()?;
    for id in &active {
        join(connection, id, now)?;
    }
    Ok(settled)
}

fn listed_row(row: &Row<'_>) -> Result<ListedRecord, StorageError> {
    let count = |column: &'static str| -> Result<u64, StorageError> {
        decode(TABLE, column, u64::try_from(row.get::<_, i64>(column)?))
    };
    let moment = |column: &'static str| -> Result<Option<Timestamp>, StorageError> {
        row.get::<_, Option<i64>>(column)?
            .map(|millisecond| decode(TABLE, column, Timestamp::from_millisecond(millisecond)))
            .transpose()
    };
    let project = row
        .get::<_, Option<String>>("project_id")?
        .map(|id| decode(TABLE, "project_id", ProjectId::try_from(id)))
        .transpose()?;
    let worktree = row.get::<_, Option<String>>("worktree")?;
    let title: String = row.get("title")?;
    Ok(ListedRecord {
        member: row.get("is_member")?,
        listed: row.get("listed")?,
        private_root: row.get::<_, Option<String>>("root_id")?
            .map(|id| decode("guests", "root_id", ConversationId::try_from(id))).transpose()?,
        pool: row.get::<_, Option<String>>("pool")?
            .map(|text| decode("guests", "pool", serde_json::from_str(&text))).transpose()?,
        id: decode(TABLE, "id", ConversationId::try_from(row.get::<_, String>("id")?))?,
        workspace: decode(TABLE, "workspace_id", WorkspaceId::try_from(row.get::<_, String>("workspace_id")?))?,
        title: (!title.is_empty()).then_some(title),
        archived_at: moment("archived_at")?,
        pinned: row.get("pinned")?,
        project: project.map(|id| ConversationProject { id, worktree }),
        read_revision: count("read_revision")?,
        unread_revision: count("unread_revision")?,
        unread_failed: row.get("unread_failed")?,
        notified: count("notified")?,
        waits_read_at: moment("waits_read_at")?,
        draft_revision: count("draft_revision")?,
        saved: count("saved")?,
        saved_revision: count("saved_revision")?,
    })
}
