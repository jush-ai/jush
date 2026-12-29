//! Which project each conversation is in, found from the directory it works
//! in.
//!
//! The core's store says the directory (`CoreStore::conversation_directories`)
//! of each conversation that works in one other than a device's home. Before
//! an operation that asks for projects, [`enter`] puts what it says into the
//! connection's own table `places`, and the view `members` names the project
//! of each conversation there:
//!
//! 1. its workspace's project of that directory;
//! 2. or else its workspace's project whose repository has the directory as a
//!    linked worktree (§ Worktrees).
//!
//! A conversation in a device's home or in a directory of the Cloud's own,
//! and one whose device is gone, is in no project. The view reads the
//! projects as they are, so an operation that changes them sees each
//! conversation's project change with it.
//!
//! # Worktrees
//!
//! A linked worktree of a project's repository is never a project of its own:
//! a conversation that works in one is in the project of the repository's main
//! worktree. For example, `~/app` is a project, and `git worktree add
//! ../app-2` made the worktree `app-2` of its repository; a conversation moved
//! to `~/app-2` is in `app`, with the worktree `app-2`.
//!
//! - The project's device reports the worktrees of each project's repository
//!   (`crates/runner-device/src/worktrees.rs`), and `directory_worktrees`
//!   keeps them as last reported, with the device away. One the device
//!   reports no longer stays there while a conversation works in it, so
//!   `git worktree remove` takes no conversation out of its project.
//! - A report that lists a worktree whose directory is a project of its own,
//!   made before the report, deletes that project, which puts its
//!   conversations into the repository's (`ProductStore::store_worktrees`).

use std::collections::BTreeMap;

use jush_core_store::StorageError;
use jush_core_store::columns::{decode, to_json};
use jush_core_store::WorkPlace;
use jush_shared_types::Timestamp;
use jush_web_api_protocol::ids::{ConversationId, DeviceId, ProjectId, WorkspaceId};
use jush_web_api_protocol::projects::PoolMemberSummary;
use rusqlite::{Connection, OptionalExtension, params};

use crate::projects::{insert_project, new_project_id, revive};

/// Where each conversation that works in a directory of a device other than
/// its home and a conversation's own on the Cloud does, by its id.
pub(crate) type Places = BTreeMap<ConversationId, WorkPlace>;

/// The directory of the conversation `id` on the user's Cloud, for one that
/// names no other, as it is named from the Cloud's home.
pub fn session_directory(id: &ConversationId) -> String {
    format!("~{SESSIONS}{id}")
}

/// The conversation whose own directory on the Cloud `path` is: a folder of a
/// conversation's id among the `sessions`, in whichever home the Cloud had.
pub fn session_of(path: &str) -> Option<ConversationId> {
    let (_, id) = path.rsplit_once(SESSIONS)?;
    ConversationId::try_from(id).ok()
}

/// Where the conversations' own directories are in a Cloud's home.
const SESSIONS: &str = "/sessions/";

/// A member keeps its own product data. A private one follows its root's
/// archive; a shared one follows its project independently. Only a live
/// worker has a place of its own in the sidebar.
pub struct MemberPlace {
    pub id: ConversationId,
    pub root: Option<ConversationId>,
    pub project: Option<ProjectId>,
    pub description: String,
    /// Also supplied for an ended worker when reading it by id.
    pub pool: Option<PoolMemberSummary>,
}

/// Only roots enter `places`: a member's directory never creates, revives
/// or moves a project. `entries` also serves individual reads of members
/// the sidebar omits, including those whose original root no longer exists.
const TEMPORARY: &str = "
CREATE TEMP TABLE guests (
  id          TEXT PRIMARY KEY COLLATE NOCASE,
  root_id     TEXT,
  project_id  TEXT,
  description TEXT NOT NULL,
  pool        TEXT
) STRICT;
CREATE TEMP VIEW roots AS SELECT * FROM conversations WHERE id NOT IN (SELECT id FROM guests);
CREATE TEMP VIEW entries AS
  SELECT c.id, coalesce(project.workspace_id, root.workspace_id, c.workspace_id) AS workspace_id,
         c.title, coalesce(c.archived_at, root.archived_at) AS archived_at,
         c.pinned, c.sort_order, c.read_revision, c.unread_revision, c.unread_failed, c.notified, c.waits_read_at,
         guest.id IS NOT NULL AS is_member, guest.root_id, project.id AS home, guest.pool,
         guest.id IS NULL OR (guest.pool IS NOT NULL AND (guest.pool ->> '$.endedAt') IS NULL) AS listed
    FROM conversations c LEFT JOIN guests guest ON guest.id = c.id
    LEFT JOIN conversations root ON root.id = guest.root_id
    LEFT JOIN projects project ON project.id = guest.project_id;
CREATE TEMP TABLE places (
  conversation_id TEXT PRIMARY KEY COLLATE NOCASE,
  device_id       TEXT NOT NULL,
  path            TEXT NOT NULL,
  updated_at      INTEGER NOT NULL
) STRICT;
CREATE TEMP VIEW members AS
SELECT * FROM (
  SELECT
    conversation.id AS conversation_id,
    place.device_id AS device_id,
    place.path AS path,
    place.updated_at AS updated_at,
    COALESCE(
      (SELECT project.id FROM projects project
       WHERE project.workspace_id = conversation.workspace_id
         AND project.device_id = place.device_id AND project.path = place.path),
      (SELECT MIN(project.id) FROM directory_worktrees worktree
         JOIN projects project ON project.device_id = worktree.device_id AND project.path = worktree.path
       WHERE project.workspace_id = conversation.workspace_id
         AND worktree.device_id = place.device_id AND worktree.worktree_path = place.path)
    ) AS project_id
  FROM places place JOIN conversations conversation ON conversation.id = place.conversation_id
) WHERE project_id IS NOT NULL;
-- Saved messages and whole-project moves follow a member's home, never
-- its working directory. Only a root can create or revive a project.
CREATE TEMP VIEW affiliates AS
  SELECT conversation_id, project_id, updated_at FROM members
  UNION ALL SELECT id, project_id, NULL FROM guests WHERE project_id IS NOT NULL;
";

pub(crate) fn prepare(connection: &Connection) -> Result<(), StorageError> {
    // The table holds a row for each conversation at most, written anew
    // before each operation that reads it.
    connection.pragma_update(None, "temp_store", "MEMORY")?;
    connection.execute_batch(TEMPORARY)?;
    Ok(())
}

/// Makes `places` what the view `members` finds the projects by.
pub(crate) fn enter(connection: &mut Connection, places: &Places, guests: &[MemberPlace]) -> Result<(), StorageError> {
    let transaction = connection.transaction()?;
    transaction.execute("DELETE FROM guests", [])?;
    if !guests.is_empty() {
        let mut insert = transaction.prepare_cached(
            "INSERT INTO guests (id, root_id, project_id, description, pool) VALUES (?1, ?2, ?3, ?4, ?5)")?;
        for guest in guests {
            insert.execute(params![guest.id.as_str(), guest.root.as_ref().map(ConversationId::as_str),
                guest.project.as_ref().map(ProjectId::as_str), guest.description, guest.pool.as_ref().map(to_json)])?;
        }
    }
    transaction.execute("DELETE FROM places", [])?;
    {
        let mut insert = transaction
            .prepare_cached("INSERT INTO places (conversation_id, device_id, path, updated_at) VALUES (?1, ?2, ?3, ?4)")?;
        for (conversation, place) in places {
            insert.execute(params![
                conversation.as_str(),
                place.device.as_str(),
                place.path,
                place.updated_at.as_millisecond()
            ])?;
        }
    }
    transaction.commit()?;
    Ok(())
}

/// Only a committed member may acquire a product row. The reads of
/// `Locations` inside a plugin transaction use `enter` alone: a rollback
/// must never leave behind a member that looks like a new root.
pub(crate) fn supply(db: &Connection) -> Result<(), StorageError> {
    if db.query_row("SELECT EXISTS(SELECT 1 FROM guests g WHERE NOT EXISTS
        (SELECT 1 FROM conversations WHERE id = g.id))", [], |row| row.get::<_, bool>(0))? {
        db.execute(
            "INSERT INTO conversations (id, workspace_id, title, title_origin, pinned, sort_order)
             SELECT g.id, coalesce(p.workspace_id, r.workspace_id, ?1), g.description,
                    CASE WHEN g.description = '' THEN 'placeholder' ELSE 'message' END, 0, 0
             FROM guests g LEFT JOIN conversations r ON r.id = g.root_id LEFT JOIN projects p ON p.id = g.project_id
             WHERE NOT EXISTS (SELECT 1 FROM conversations WHERE id = g.id)",
             [crate::workspaces::first(db)?.as_str()])?;
    }
    Ok(())
}

/// The project `conversation` is in, deleted or not.
pub(crate) fn project_of(connection: &Connection, conversation: &ConversationId) -> Result<Option<ProjectId>, StorageError> {
    connection
        .prepare_cached("SELECT project_id FROM members WHERE conversation_id = ?1")?
        .query_row([conversation.as_str()], |row| row.get::<_, String>(0))
        .optional()?
        .map(|id| decode("projects", "id", ProjectId::try_from(id)))
        .transpose()
}

/// Top-level conversations only, including archived ones.
pub(crate) fn members(connection: &Connection, project: &ProjectId) -> Result<Vec<ConversationId>, StorageError> {
    in_project(connection, project, "SELECT conversation_id FROM members WHERE project_id = ?1 ORDER BY conversation_id")
}

/// Also includes members whose home is the project.
pub(crate) fn affiliates(connection: &Connection, project: &ProjectId) -> Result<Vec<ConversationId>, StorageError> {
    in_project(connection, project, "SELECT conversation_id FROM affiliates WHERE project_id = ?1 ORDER BY conversation_id")
}

fn in_project(connection: &Connection, project: &ProjectId, query: &str) -> Result<Vec<ConversationId>, StorageError> {
    connection
        .prepare_cached(query)?
        .query_map([project.as_str()], |row| row.get::<_, String>(0))?
        .map(|id| decode("conversations", "id", ConversationId::try_from(id?)))
        .collect()
}

/// Gives `conversation`, which the sidebar shows, the project of the
/// directory it works in: made when there is none, and brought back when the
/// user deleted it. Answers whether it was made or brought back.
pub(crate) fn join(connection: &Connection, conversation: &ConversationId, now: Timestamp) -> Result<bool, StorageError> {
    if let Some(project) = project_of(connection, conversation)? {
        return revive(connection, &project);
    }
    let place = connection
        .prepare_cached(
            "SELECT conversation.workspace_id, place.device_id, place.path
             FROM places place JOIN conversations conversation ON conversation.id = place.conversation_id
             WHERE conversation.id = ?1",
        )?
        .query_row([conversation.as_str()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?))
        })
        .optional()?;
    let Some((workspace, device, path)) = place else {
        return Ok(false);
    };
    let workspace = decode("conversations", "workspace_id", WorkspaceId::try_from(workspace))?;
    let device = decode("conversations", "target_device_id", DeviceId::try_from(device))?;
    insert_project(connection, new_project_id(), &workspace, &device, &path, now)?;
    Ok(true)
}
