//! Project records: a directory on one of the user's devices, which groups the
//! conversations that work in it, named by the directory's last component.
//!
//! - A project is a pointer: it owns no files and restricts no access to
//!   them, and a workspace has one per device and directory. Which
//!   conversations are in it follows from where each works (`places.rs`).
//! - A new project, and one that comes back, goes before the user's others.
//! - It keeps the model settings the project's next conversation starts with,
//!   and how its conversations keep their saved messages (`saved.rs`).
//! - A deleted project keeps its row and all it kept, out of every list, until
//!   a conversation the sidebar shows works in its directory again, by a move,
//!   a creation or a restore, which brings it back whole. A project that goes
//!   into another, as a second spelling of its directory or a worktree of its
//!   repository, is removed for good.
//!
//! A directory is known by its canonical path on its device, as the device
//! names it. One a conversation was created with is kept as typed until its
//! device names it at its first use ([`ProductStore::rename_directory`]).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use jush_core_store::StorageError;
use jush_core_store::columns::{decode, instant, json, to_json};
use jush_device_paths::DevicePaths;
use jush_shared_types::Timestamp;
use jush_web_api_protocol::conversations::ModelSettings;
use jush_web_api_protocol::ids::{ConversationId, DeviceId, ProjectId, WorkspaceId};
use jush_web_api_protocol::projects::{ProjectDto, SavedScope};
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::conversations::archive;
use crate::places::members;
use crate::store::ProductStore;

const PROJECT_COLUMNS: &str = "id, workspace_id, device_id, path, created_at, last_model, saved_scope, deleted_at,
    (SELECT count(*) FROM saved_messages WHERE saved_messages.project_id = projects.id) AS saved_count";

/// A new project's id, which the backend assigns.
pub(crate) fn new_project_id() -> ProjectId {
    ProjectId::try_from(uuid::Uuid::new_v4().to_string()).expect("a UUID is not empty")
}

/// A `projects` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRecord {
    pub id: ProjectId,
    /// The workspace it is in.
    pub workspace: WorkspaceId,
    pub device: DeviceId,
    pub path: String,
    /// The directory's last component, or the directory when it is a root.
    pub name: String,
    pub created_at: Timestamp,
    /// The model settings last chosen in the project; none before the first
    /// choice.
    pub last_model: Option<ModelSettings>,
    /// How its conversations keep their saved messages.
    pub saved_scope: SavedScope,
    /// How many messages its own list keeps, which only a project that keeps
    /// them per project has.
    pub saved_count: u64,
    /// Whether the user deleted it: it is in no list until it comes back.
    pub deleted: bool,
}

impl ProjectRecord {
    /// The project as the page lists it.
    pub fn dto(self) -> ProjectDto {
        ProjectDto {
            id: self.id,
            workspace_id: self.workspace,
            device_id: self.device,
            path: self.path,
            name: self.name,
            created_at: self.created_at,
            last_model: self.last_model,
            saved_scope: self.saved_scope,
            saved_count: self.saved_count,
            pool: None,
            running_subagents: Vec::new(),
        }
    }
}

/// How `path`, a whole directory, is written: a Windows one begins with a
/// drive or a server, any other with `/`.
pub(crate) fn paths_of(path: &str) -> DevicePaths {
    if path.starts_with('/') { DevicePaths::Posix } else { DevicePaths::Windows }
}

/// What a project of `path` is called: the directory's last component, or
/// the directory itself when it is a root, which has none.
fn project_name(path: &str) -> String {
    let paths = paths_of(path);
    match paths.parent(path) {
        // A root, `/`, `C:\` or `\\server\share\`, has no last component of
        // its own.
        None => path.to_owned(),
        Some(_) => paths.file_name(path).to_owned(),
    }
}

/// What a project's deletion did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectDeletion {
    /// The project is deleted, and the conversations in it that were not
    /// archived are.
    Deleted,
    /// The user has no project of the id.
    Missing,
    /// The conversations in it are not the ones the deletion named: one
    /// moved in or was created meanwhile. Nothing changed.
    Changed,
}

/// What a project's creation did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectCreation {
    /// Made, or brought back: the user had deleted the directory's project.
    Created(ProjectRecord),
    /// The user has a project of the device and directory already.
    Exists(ProjectRecord),
    /// The workspace is not the user's.
    WorkspaceNotFound,
}

/// What a change of the projects did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectsChanged {
    /// Whether a project was made, renamed, brought back or removed, or
    /// keeps more messages saved for later.
    pub projects: bool,
    /// The conversations whose project is another now, or whose list of
    /// messages saved for later changed, whose pages read them again.
    pub conversations: BTreeSet<ConversationId>,
}

impl ProductStore {
    /// The project `id`, deleted or not.
    pub async fn project(&self, id: ProjectId) -> Result<Option<ProjectRecord>, StorageError> {
        self.call(move |connection, _| project_by_id(connection, &id)).await
    }

    /// The user's projects, in their order, but the deleted ones.
    pub async fn projects(&self) -> Result<Vec<ProjectRecord>, StorageError> {
        self.call(|connection, _| {
            connection
                .prepare_cached(&format!(
                    "SELECT {PROJECT_COLUMNS} FROM projects WHERE deleted_at IS NULL ORDER BY sort_order, id"
                ))?
                .query_map([], |row| Ok(project_row(row)))?
                .map(|row| row?)
                .collect()
        })
        .await
    }

    /// The directories of the projects on each device, but the deleted ones',
    /// which its runner reports the worktrees of.
    pub async fn project_directories(&self) -> Result<BTreeMap<DeviceId, BTreeSet<String>>, StorageError> {
        self.call(|connection, _| {
            let mut statement = connection.prepare_cached("SELECT device_id, path FROM projects WHERE deleted_at IS NULL")?;
            let mut rows = statement.query([])?;
            let mut directories: BTreeMap<DeviceId, BTreeSet<String>> = BTreeMap::new();
            while let Some(row) = rows.next()? {
                let device = decode("projects", "device_id", DeviceId::try_from(row.get::<_, String>(0)?))?;
                directories.entry(device).or_default().insert(row.get(1)?);
            }
            Ok(directories)
        })
        .await
    }

    /// Every directory the list keeps of `device`: its projects', deleted
    /// ones included.
    pub async fn directories_on(&self, device: DeviceId) -> Result<Vec<String>, StorageError> {
        self.call(move |connection, _| directories(connection, &device)).await
    }

    /// The project of the directory `path` on `device` in the user's
    /// `workspace`, deleted or not.
    pub async fn workspace_project(
        &self,
        workspace: WorkspaceId,
        device: DeviceId,
        path: String,
    ) -> Result<Option<ProjectRecord>, StorageError> {
        self.call(move |connection, _| project_at(connection, &workspace, &device, paths_of(&path).trimmed(&path))).await
    }

    /// The project of `path` on `device`, a directory that is not its home,
    /// in the first of the user's workspaces that has one: that of the
    /// directory, or the one that lists it as a worktree, deleted or not.
    pub async fn directory_project(&self, device: DeviceId, path: String) -> Result<Option<ProjectRecord>, StorageError> {
        self.call(move |connection, _| {
            let path = paths_of(&path).trimmed(&path).to_owned();
            for workspace in crate::workspaces::workspaces_of(connection)? {
                if let Some(project) = project_at(connection, &workspace.id, &device, &path)? {
                    return Ok(Some(project));
                }
                if let Some(project) = worktree_project(connection, &workspace.id, &device, &path)? {
                    return Ok(Some(project));
                }
            }
            Ok(None)
        })
        .await
    }

    /// Makes the project of `path` on `device`, a directory of a device of
    /// the user's that is not its home, in the user's `workspace`, before the
    /// user's others. One there is already is answered; a deleted one comes
    /// back.
    pub async fn create_project(
        &self,
        workspace: WorkspaceId,
        device: DeviceId,
        path: String,
    ) -> Result<ProjectCreation, StorageError> {
        self.changing(move |connection, now| {
            let transaction = connection.transaction()?;
            if !crate::workspaces::owns(&transaction, &workspace)? {
                return Ok(ProjectCreation::WorkspaceNotFound);
            }
            let path = paths_of(&path).trimmed(&path).to_owned();
            let project = match project_at(&transaction, &workspace, &device, &path)? {
                Some(existing) if !existing.deleted => return Ok(ProjectCreation::Exists(existing)),
                Some(existing) => {
                    revive(&transaction, &existing.id)?;
                    project_by_id(&transaction, &existing.id)?.expect("the project was just read")
                }
                None => insert_project(&transaction, new_project_id(), &workspace, &device, &path, now)?,
            };
            transaction.commit()?;
            Ok(ProjectCreation::Created(project))
        })
        .await
    }

    /// Remembers `model` as the user's last choice in the project `id`;
    /// answers the project as it is now, none when the user has no project of
    /// the id in the sidebar.
    pub async fn remember_project_model(&self, id: ProjectId, model: ModelSettings) -> Result<Option<ProjectRecord>, StorageError> {
        self.call(move |connection, _| {
            let changed = connection.execute(
                "UPDATE projects SET last_model = ?1 WHERE id = ?2 AND deleted_at IS NULL",
                params![to_json(&model), id.as_str()],
            )?;
            if changed == 0 {
                return Ok(None);
            }
            project_by_id(connection, &id)
        })
        .await
    }

    /// The conversations in the project `id`, those the sidebar shows alone
    /// unless `archived` are asked for too.
    pub async fn project_conversations(&self, id: ProjectId, archived: bool) -> Result<Vec<ConversationId>, StorageError> {
        self.placed(None, move |connection, _| {
            if archived { members(connection, &id) } else { shown_in(connection, &id) }
        })
        .await
    }

    /// Deletes the user's project `id` and archives `conversations`, the
    /// ones in it, as one transaction; when they are no longer all the
    /// unarchived ones in it, nothing changes. The project keeps its row,
    /// marked deleted, so the restore of one of its conversations brings it
    /// back.
    pub async fn delete_project(
        &self,
        id: ProjectId,
        mut conversations: Vec<ConversationId>,
        held: Vec<ConversationId>,
    ) -> Result<ProjectDeletion, StorageError> {
        self.changing(move |connection, now| {
            let transaction = connection.transaction()?;
            if project_by_id(&transaction, &id)?.is_none_or(|project| project.deleted) {
                return Ok(ProjectDeletion::Missing);
            }
            let mut inside = shown_in(&transaction, &id)?;
            inside.sort();
            conversations.sort();
            if inside != conversations || crate::conversations::archive_group(&transaction, inside)? != held {
                return Ok(ProjectDeletion::Changed);
            }
            archive(&transaction, conversations, now)?;
            transaction.execute(
                "UPDATE projects SET deleted_at = ?2 WHERE id = ?1",
                params![id.as_str(), now.as_millisecond()],
            )?;
            transaction.commit()?;
            Ok(ProjectDeletion::Deleted)
        })
        .await
    }

    /// The device names the directory `from` as `to`, which is not its home:
    /// a project there takes that spelling, and one whose workspace has a
    /// project of `to` already goes into it, since one directory is one
    /// project. Called before the core spells its conversations' directory
    /// so.
    pub async fn rename_directory(&self, device: DeviceId, from: String, to: String) -> Result<ProjectsChanged, StorageError> {
        self.changing(move |connection, now| {
            let transaction = connection.transaction()?;
            let changed = respell(&transaction, &device, &from, Some(&to), now)?;
            transaction.commit()?;
            Ok(changed)
        })
        .await
    }

    /// `device`, whose directories an earlier release kept as they were typed,
    /// reported its first home, and names each of them in `resolved`: a
    /// project takes that spelling, two of one directory become one, and one
    /// of the home goes, since the home is no project's. Called before the
    /// core puts its conversations where the directories are.
    pub async fn settle_first_home(
        &self,
        device: DeviceId,
        home: String,
        resolved: HashMap<String, String>,
    ) -> Result<ProjectsChanged, StorageError> {
        self.changing(move |connection, now| {
            let transaction = connection.transaction()?;
            let trimmed = |path: &str| paths_of(path).trimmed(path).to_owned();
            let named = |path: &str| resolved.get(path).map_or_else(|| trimmed(path), |path| trimmed(path));
            let home = named(&home);
            let mut changed = ProjectsChanged::default();
            for path in directories(&transaction, &device)? {
                let to = named(&path);
                let to = (to != home).then_some(to.as_str());
                changed.merge(respell(&transaction, &device, &path, to, now)?);
            }
            transaction.commit()?;
            Ok(changed)
        })
        .await
    }

    /// The directories on `device` whose repository lists a linked worktree
    /// at one of `spellings`, the directory as stored and as named now, as
    /// the device last reported them, each once.
    pub async fn repositories_of_worktree(&self, device: DeviceId, spellings: Vec<String>) -> Result<Vec<String>, StorageError> {
        self.call(move |connection, _| {
            let mut statement = connection.prepare_cached(
                "SELECT path FROM directory_worktrees WHERE device_id = ?1 AND worktree_path = ?2 ORDER BY rowid",
            )?;
            let mut directories = Vec::new();
            for spelling in &spellings {
                for directory in statement.query_map(params![device.as_str(), spelling], |row| row.get::<_, String>(0))? {
                    let directory = directory?;
                    if !directories.contains(&directory) {
                        directories.push(directory);
                    }
                }
            }
            Ok(directories)
        })
        .await
    }

    /// Keeps `worktrees`, each by its name and its directory, as the linked
    /// worktrees of the repository at `directory` on `device`, as its runner
    /// reported them for a project there, in place of what it kept; a
    /// directory that is no project's in the sidebar keeps nothing. In each
    /// workspace, a worktree whose directory is a project of its own goes
    /// into the workspace's project of `directory` (`places.rs` § Worktrees).
    pub async fn store_worktrees(
        &self,
        device: DeviceId,
        directory: String,
        worktrees: Vec<(String, String)>,
    ) -> Result<ProjectsChanged, StorageError> {
        self.changing(move |connection, now| {
            let transaction = connection.transaction()?;
            let mut changed = ProjectsChanged::default();
            let projects = projects_at(&transaction, &device, &directory)?;
            if projects.iter().all(|project| project.deleted) {
                return Ok(changed);
            }
            forget_unused_worktrees(&transaction, &device, Some(&directory))?;
            for (name, path) in &worktrees {
                transaction.execute(
                    "INSERT INTO directory_worktrees (device_id, path, name, worktree_path) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT (device_id, path, worktree_path) DO UPDATE SET name = excluded.name",
                    params![device.as_str(), directory, name, path],
                )?;
            }
            for project in projects.iter().filter(|project| !project.deleted) {
                for (_, path) in &worktrees {
                    if let Some(own) = project_at(&transaction, &project.workspace, &device, path)?
                        && own.id != project.id
                    {
                        changed.conversations.extend(merge(&transaction, &own, project, now)?);
                        changed.projects = true;
                    }
                }
            }
            transaction.commit()?;
            Ok(changed)
        })
        .await
    }

    /// `device` is removed: its row, its port forwards and its projects go,
    /// with what it reported of their worktrees. Called before the core lets the device go, after
    /// which its conversations are in no project.
    pub async fn remove_device(&self, device: DeviceId) -> Result<ProjectsChanged, StorageError> {
        self.changing(move |connection, now| {
            let transaction = connection.transaction()?;
            let changed = remove_device(&transaction, &device, now)?;
            crate::port_forwards::remove_device(&transaction, device.as_str())?;
            transaction.execute("DELETE FROM devices WHERE id = ?1", [device.as_str()])?;
            transaction.commit()?;
            Ok(changed)
        })
        .await
    }

    /// A new runner took the place of `device`'s: the worktrees the one
    /// before it reported go, but those a conversation works in, until it
    /// reports its own.
    pub async fn forget_worktrees(&self, device: DeviceId) -> Result<(), StorageError> {
        self.changing(move |connection, _| forget_unused_worktrees(connection, &device, None)).await
    }
}

impl ProjectsChanged {
    pub(crate) fn merge(&mut self, other: Self) {
        self.projects |= other.projects;
        self.conversations.extend(other.conversations);
    }
}

/// Spells the directory `from` on `device` as `to`, or as its home without
/// one, in every workspace's project there, in what the device reported of
/// worktrees, and in `places`, as the core will spell it for its
/// conversations.
fn respell(
    connection: &Connection,
    device: &DeviceId,
    from: &str,
    to: Option<&str>,
    now: Timestamp,
) -> Result<ProjectsChanged, StorageError> {
    let mut changed = ProjectsChanged::default();
    if to == Some(from) {
        return Ok(changed);
    }
    if let Some(to) = to {
        // A worktree stays listed as its repository names it too.
        connection.execute(
            "INSERT INTO directory_worktrees (device_id, path, name, worktree_path)
             SELECT device_id, path, name, ?3 FROM directory_worktrees WHERE device_id = ?1 AND worktree_path = ?2
             ON CONFLICT DO NOTHING",
            params![device.as_str(), from, to],
        )?;
        connection.execute(
            "UPDATE OR REPLACE directory_worktrees SET path = ?3 WHERE device_id = ?1 AND path = ?2",
            params![device.as_str(), from, to],
        )?;
    }
    for project in projects_at(connection, device, from)? {
        changed.projects = true;
        let Some(to) = to else {
            changed.conversations.extend(crate::saved::project_ends(connection, &project.id, None, now)?);
            remove(connection, &project.id)?;
            continue;
        };
        let other = match project_at(connection, &project.workspace, device, to)? {
            Some(other) => {
                // A project in use brings back the one the user deleted of
                // its directory.
                if !project.deleted {
                    revive(connection, &other.id)?;
                }
                Some(other)
            }
            // A directory that is a project's worktree is no project of its
            // own (`places.rs` § Worktrees).
            None => worktree_project(connection, &project.workspace, device, to)?.filter(|main| main.id != project.id),
        };
        match other {
            Some(other) => changed.conversations.extend(merge(connection, &project, &other, now)?),
            None => {
                changed.conversations.extend(members(connection, &project.id)?);
                connection.execute("UPDATE projects SET path = ?2 WHERE id = ?1", params![project.id.as_str(), to])?;
            }
        }
    }
    match to {
        Some(to) => connection.execute(
            "UPDATE places SET path = ?3 WHERE device_id = ?1 AND path = ?2",
            params![device.as_str(), from, to],
        )?,
        None => connection.execute("DELETE FROM places WHERE device_id = ?1 AND path = ?2", params![device.as_str(), from])?,
    };
    Ok(changed)
}

/// Puts the project `from` into `into`, with its conversations and what it
/// keeps saved for later, and removes it. Answers the conversations whose
/// project or saved messages changed.
pub(crate) fn merge(
    connection: &Connection,
    from: &ProjectRecord,
    into: &ProjectRecord,
    now: Timestamp,
) -> Result<BTreeSet<ConversationId>, StorageError> {
    let changed = crate::saved::project_ends(connection, &from.id, Some(&into.id), now)?;
    connection.execute("INSERT INTO project_merges (source, destination) VALUES (?1, ?2)",
        params![from.id.as_str(), into.id.as_str()])?;
    connection.execute("UPDATE guests SET project_id = ?2 WHERE project_id = ?1",
        params![from.id.as_str(), into.id.as_str()])?;
    remove(connection, &from.id)?;
    Ok(changed)
}

fn remove(connection: &Connection, id: &ProjectId) -> Result<(), StorageError> {
    connection.execute("DELETE FROM projects WHERE id = ?1", [id.as_str()])?;
    Ok(())
}

/// Forgets the worktrees `device` reported, of the repository at `directory`
/// alone when it is named, but those a conversation works in: a worktree git
/// removed keeps its conversations in the project.
fn forget_unused_worktrees(connection: &Connection, device: &DeviceId, directory: Option<&str>) -> Result<(), StorageError> {
    connection.execute(
        "DELETE FROM directory_worktrees
         WHERE device_id = ?1 AND (?2 IS NULL OR path = ?2)
           AND worktree_path NOT IN (SELECT path FROM places WHERE device_id = ?1)",
        params![device.as_str(), directory],
    )?;
    Ok(())
}

fn remove_device(connection: &Connection, device: &DeviceId, now: Timestamp) -> Result<ProjectsChanged, StorageError> {
    let mut changed = ProjectsChanged::default();
    for path in directories(connection, device)? {
        for project in projects_at(connection, device, &path)? {
            changed.projects = true;
            changed.conversations.extend(crate::saved::project_ends(connection, &project.id, None, now)?);
            remove(connection, &project.id)?;
        }
    }
    connection.execute("DELETE FROM directory_worktrees WHERE device_id = ?1", [device.as_str()])?;
    Ok(changed)
}

/// Removes the projects of each device that is not one of `devices`, the
/// user's.
pub(crate) fn settle(connection: &Connection, devices: &BTreeSet<DeviceId>, now: Timestamp) -> Result<(), StorageError> {
    let held: Vec<DeviceId> = connection
        .prepare("SELECT DISTINCT device_id FROM projects")?
        .query_map([], |row| row.get::<_, String>(0))?
        .map(|id| decode("projects", "device_id", DeviceId::try_from(id?)))
        .collect::<Result<_, _>>()?;
    for device in held.iter().filter(|device| !devices.contains(*device)) {
        remove_device(connection, device, now)?;
    }
    Ok(())
}

/// The directories of the projects on `device`, deleted ones included, that
/// of the oldest first.
fn directories(connection: &Connection, device: &DeviceId) -> Result<Vec<String>, StorageError> {
    Ok(connection
        .prepare_cached("SELECT path FROM projects WHERE device_id = ?1 GROUP BY path ORDER BY MIN(created_at), path")?
        .query_map([device.as_str()], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// The conversations in the project `id` that the sidebar shows.
pub(crate) fn shown_in(connection: &Connection, id: &ProjectId) -> Result<Vec<ConversationId>, StorageError> {
    connection
        .prepare_cached(
            "SELECT conversation.id FROM members member JOIN conversations conversation ON conversation.id = member.conversation_id
             WHERE member.project_id = ?1 AND conversation.archived_at IS NULL",
        )?
        .query_map([id.as_str()], |row| row.get::<_, String>(0))?
        .map(|id| decode("conversations", "id", ConversationId::try_from(id?)))
        .collect()
}

/// Each workspace's project of `path` on `device`, deleted or not.
fn projects_at(connection: &Connection, device: &DeviceId, path: &str) -> Result<Vec<ProjectRecord>, StorageError> {
    connection
        .prepare_cached(&format!("SELECT {PROJECT_COLUMNS} FROM projects WHERE device_id = ?1 AND path = ?2 ORDER BY id"))?
        .query_map(params![device.as_str(), path], |row| Ok(project_row(row)))?
        .map(|row| row?)
        .collect()
}

/// The workspace's project of `path` on `device`, deleted or not, of which
/// there is one at most.
pub(crate) fn project_at(
    connection: &Connection,
    workspace: &WorkspaceId,
    device: &DeviceId,
    path: &str,
) -> Result<Option<ProjectRecord>, StorageError> {
    connection
        .prepare_cached(&format!(
            "SELECT {PROJECT_COLUMNS} FROM projects WHERE workspace_id = ?1 AND device_id = ?2 AND path = ?3"
        ))?
        .query_row(params![workspace.as_str(), device.as_str(), path], |row| Ok(project_row(row)))
        .optional()?
        .transpose()
}

/// The workspace's project whose repository has the linked worktree at `path`
/// on `device`, as the view `members` finds it.
fn worktree_project(
    connection: &Connection,
    workspace: &WorkspaceId,
    device: &DeviceId,
    path: &str,
) -> Result<Option<ProjectRecord>, StorageError> {
    connection
        .prepare_cached(&format!(
            "SELECT {PROJECT_COLUMNS} FROM projects
             WHERE workspace_id = ?1 AND device_id = ?2
               AND path IN (SELECT path FROM directory_worktrees WHERE device_id = ?2 AND worktree_path = ?3)
             ORDER BY id LIMIT 1"
        ))?
        .query_row(params![workspace.as_str(), device.as_str(), path], |row| Ok(project_row(row)))
        .optional()?
        .transpose()
}

/// Inserts the project `id` at `path` on `device` in `workspace`, before
/// the user's others: a new project is listed first.
pub(crate) fn insert_project(
    connection: &Connection,
    id: ProjectId,
    workspace: &WorkspaceId,
    device: &DeviceId,
    path: &str,
    now: Timestamp,
) -> Result<ProjectRecord, StorageError> {
    connection.execute(
        "INSERT INTO projects (id, workspace_id, device_id, path, sort_order, created_at)
         VALUES (?1, ?2, ?3, ?4,
           (SELECT COALESCE(MIN(sort_order), 1) - 1 FROM projects), ?5)",
        params![id.as_str(), workspace.as_str(), device.as_str(), path, now.as_millisecond()],
    )?;
    Ok(project_by_id(connection, &id)?.expect("the project was just inserted"))
}

/// Brings the deleted project `id` back, before the user's others, as a
/// new one goes; one not deleted stays as it is. True when it came back.
pub(crate) fn revive(connection: &Connection, id: &ProjectId) -> Result<bool, StorageError> {
    Ok(connection.execute(
        "UPDATE projects SET deleted_at = NULL,
           sort_order = (SELECT COALESCE(MIN(sort_order), 1) - 1 FROM projects)
         WHERE id = ?1 AND deleted_at IS NOT NULL",
        [id.as_str()],
    )? > 0)
}

/// The project of `id`, deleted or not.
pub(crate) fn project_by_id(connection: &Connection, id: &ProjectId) -> Result<Option<ProjectRecord>, StorageError> {
    connection
        .prepare_cached(&format!("SELECT {PROJECT_COLUMNS} FROM projects WHERE id = ?1"))?
        .query_row([id.as_str()], |row| Ok(project_row(row)))
        .optional()?
        .transpose()
}

fn project_row(row: &Row<'_>) -> Result<ProjectRecord, StorageError> {
    const TABLE: &str = "projects";
    let path: String = row.get("path")?;
    Ok(ProjectRecord {
        id: decode(TABLE, "id", ProjectId::try_from(row.get::<_, String>("id")?))?,
        workspace: decode(TABLE, "workspace_id", WorkspaceId::try_from(row.get::<_, String>("workspace_id")?))?,
        device: decode(TABLE, "device_id", DeviceId::try_from(row.get::<_, String>("device_id")?))?,
        name: project_name(&path),
        path,
        created_at: instant(row, TABLE, "created_at")?,
        last_model: row
            .get::<_, Option<String>>("last_model")?
            .map(|text| json(TABLE, "last_model", &text))
            .transpose()?,
        saved_scope: match row.get::<_, String>("saved_scope")?.as_str() {
            "project" => SavedScope::Project,
            _ => SavedScope::Conversation,
        },
        saved_count: decode(TABLE, "saved_count", u64::try_from(row.get::<_, i64>("saved_count")?))?,
        deleted: row.get::<_, Option<i64>>("deleted_at")?.is_some(),
    })
}
