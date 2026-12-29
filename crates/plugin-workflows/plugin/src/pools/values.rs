//! The same plugin values as a page or command reads, here in the
//! transaction that checks ownership or switches the whole project.

use std::collections::{BTreeMap, HashSet};

use jush_core_store::StorageError;
use jush_core_store::columns::decode;
use jush_core_store::plugin_values::{value_in, write_in};
use jush_plugin_host::store::{ValueWrite, Written};
use jush_plugin_subagents::index::{Sharing, member_in, private_in};
use jush_web_api_protocol::ids::{ConversationId, ProjectId};
use rusqlite::{Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use super::{Pool, Pools};
use crate::PLUGIN;
use crate::binding::{Owner, View};
use crate::protocol::WorkflowChoice;
use crate::store::{KeptBoard, KeptConversation, KeptList, LastChoices, STARTING, conversation_key, list_key};

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Project {
    #[serde(default)]
    boards: BTreeMap<String, KeptBoard>,
}

fn key(project: &ProjectId) -> String { format!("project.{project}") }

pub(super) fn read<T: DeserializeOwned>(db: &Connection, key: &str) -> Result<Option<(T, u64)>, StorageError> {
    value_in(db, PLUGIN, key)?.map(|stored| {
        let value = decode("plugin_values", "document", serde_json::from_value(stored.document))?;
        Ok((value, stored.revision))
    }).transpose()
}

fn current<T: DeserializeOwned + Default>(db: &Connection, key: &str) -> Result<(T, Option<u64>), StorageError> {
    Ok(read(db, key)?.map(|(value, rev)| (value, Some(rev))).unwrap_or_default())
}

fn write<T: Serialize>(tx: &Transaction<'_>, key: String, value: T, revision: Option<u64>) -> Result<(), StorageError> {
    let write = ValueWrite {
        plugin: PLUGIN.to_owned(), key, document: serde_json::to_value(value).expect("a workflow value encodes"),
        revision, blobs: Vec::new(),
    };
    match write_in(tx, write)? {
        Written::Revision(_) => Ok(()),
        Written::Conflict => Err(StorageError::Io(std::io::Error::other("the workflow changed during its transaction"))),
    }
}

pub(super) fn choice(db: &Connection, id: &ConversationId) -> Result<WorkflowChoice, StorageError> {
    // Dispatch and admission need the choice, never the boards.
    let choice: Option<String> = db.prepare_cached(
        "SELECT document -> 'choice' FROM plugin_values WHERE plugin = ?1 AND key = ?2")?
        .query_row([PLUGIN, &conversation_key(id.as_str())], |row| row.get(0)).optional()?;
    Ok(choice.map(|value| decode("plugin_values", "document", serde_json::from_str(&value))).transpose()?.unwrap_or_default())
}

pub(super) fn choose(tx: &Transaction<'_>, id: &ConversationId, choice: WorkflowChoice) -> Result<(), StorageError> {
    let key = conversation_key(id.as_str());
    let (mut conversation, revision) = current::<KeptConversation>(tx, &key)?;
    conversation.choice = choice;
    write(tx, key, conversation, revision)
}

impl Pools {
    /// A pool is never a private choice. Check the file of the directory
    /// this conversation uses now, not the directory a menu once read.
    pub(super) fn needs_pool(
        &self, db: &Connection, id: &ConversationId, choice: &WorkflowChoice,
    ) -> Result<bool, StorageError> {
        let WorkflowChoice::Workflow { id: workflow, worktree } = choice else { return Ok(false) };
        let Some(record) = jush_core_store::conversation_index::conversation_by_id(db, id)? else { return Ok(false) };
        let mut target = jush_core_store::execution_target(db, &record.target)?;
        if !worktree && let Some(project) = self.list.root(db, id)?.and_then(|r| r.project)
            && let Some(project) = self.list.project(&project.id)?
        { target.path = project.path; }
        let list = read::<KeptList>(db, &list_key(target.device.as_str(), &target.path))?;
        Ok(list.is_some_and(|(kept, _)| kept.list.workflows.iter().any(|file| file.id == *workflow && file.pool)))
    }

    /// The project's current choice masks, but never replaces, a root's
    /// private one. Forks and remembered defaults can name a file that
    /// has since become a pool.
    pub fn initial(
        &self, db: &mut Connection, id: &ConversationId, mut choice: WorkflowChoice, inherited: bool,
    ) -> Result<bool, StorageError> {
        let tx = db.transaction()?;
        self.ready(&tx)?;
        let key = conversation_key(id.as_str());
        if value_in(&tx, PLUGIN, &key)?.is_some() { return Ok(true) }
        let Some(place) = self.place(&tx, id)?.filter(|p| !p.member) else { return Ok(false) };
        let active = place.pool.is_some_and(|pool| pool.choice() == choice);
        if active || self.needs_pool(&tx, id, &choice)? {
            let last = current::<LastChoices>(&tx, STARTING)?.0;
            let remembered = place.home.project.and_then(|id| last.projects.get(&id)).or(last.outside.as_ref());
            if !inherited && !active && remembered != Some(&choice) { return Ok(false) }
            choice = WorkflowChoice::Default;
        }
        write(&tx, key, KeptConversation { choice, ..Default::default() }, None)?;
        tx.commit()?;
        Ok(true)
    }

    pub fn view(&self, db: &Connection, id: &ConversationId) -> Result<View, StorageError> {
        self.ready(db)?;
        let member = member_in(db, id)?;
        let number = member.as_ref().map(|m| m.number);
        if let Some(pool) = self.place(db, id)?.and_then(|p| p.pool) {
            let (project, revision) = current::<Project>(db, &key(&pool.project))?;
            let kept = KeptConversation { choice: pool.choice(), boards: project.boards };
            return Ok(View { owner: Owner::Project(pool), member: number, revision, kept });
        }
        let owner = member.and_then(|m| m.root_conversation_id).unwrap_or_else(|| id.clone());
        let (kept, revision) = current(db, &conversation_key(owner.as_str()))?;
        Ok(View { owner: Owner::Conversation(owner), member: number, revision, kept })
    }

    /// None when the operation must be refused. Otherwise the conversations
    /// that share this board need its new revision, not just the writer.
    pub fn commit(
        &self, db: &mut Connection, id: &ConversationId, view: View, job: Option<&str>,
    ) -> Result<Option<Vec<ConversationId>>, StorageError> {
        let tx = db.transaction()?;
        let before = self.view(&tx, id)?;
        if view.owner != before.owner || view.revision != before.revision || view.member != before.member
            || self.access(&tx, id)?.is_none()
        { return Ok(None) }
        if let Some(job) = job && !jush_plugin_subagents::index::current_in(&tx, self, id, job)? {
            return Ok(None);
        }
        let changed = match view.owner {
            Owner::Conversation(owner) => {
                if self.access(&tx, &owner)?.is_none() || (view.kept.choice != before.kept.choice
                    && (&owner != id || self.needs_pool(&tx, id, &view.kept.choice)?)) {
                    return Ok(None);
                }
                write(&tx, conversation_key(owner.as_str()), view.kept, view.revision)?;
                let mut changed = vec![owner.clone()];
                changed.extend(private_in(&tx, self, &owner)?.into_iter().map(|member| member.conversation_id));
                changed
            }
            Owner::Project(pool) => {
                if view.kept.choice != pool.choice() { return Ok(None) }
                write(&tx, key(&pool.project), Project { boards: view.kept.boards }, view.revision)?;
                let mut changed = self.roots(&tx, &pool.project)?;
                changed.extend(pool.ids(&tx, false)?);
                changed
            }
        };
        tx.commit()?;
        Ok(Some(changed))
    }
}

impl Pool {
    pub(super) fn board(&self, db: &Connection) -> Result<Option<KeptBoard>, StorageError> {
        Ok(current::<Project>(db, &key(&self.project))?.0.boards.remove(&self.workflow))
    }

    /// Only the first shared board adopts private rows. The private boards
    /// stay intact for the day the project stops sharing.
    pub(super) fn carry(&self, tx: &Transaction<'_>, roots: &[ConversationId]) -> Result<(), StorageError> {
        let key = key(&self.project);
        let (mut project, revision) = current::<Project>(tx, &key)?;
        if project.boards.contains_key(&self.workflow) { return Ok(()) }
        let mut sources = Vec::new();
        for id in roots {
            let (mut conversation, _) = current::<KeptConversation>(tx, &conversation_key(id.as_str()))?;
            if let Some(board) = conversation.boards.remove(&self.workflow)
                && let Some(at) = board.rows.iter().map(|row| row.updated_at).max()
            { sources.push((at, id, board)); }
        }
        sources.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
        let Some((_, _, newest)) = sources.first() else { return Ok(()) };
        let mut board = KeptBoard { schema: newest.schema.clone(), sort: newest.sort.clone(), rows: Vec::new() };
        for (_, id, source) in sources { append(&mut board, source, id.as_str()); }
        project.boards.insert(self.workflow.clone(), board);
        write(tx, key, project, revision)
    }
}

fn append(board: &mut KeptBoard, source: KeptBoard, owner: &str) {
    let mut used: HashSet<_> = board.rows.iter().map(|row| row.key.clone()).collect();
    let short: String = owner.chars().take(8).collect();
    for mut row in source.rows {
        if !used.insert(row.key.clone()) {
            let mut n = 1;
            loop {
                let suffix = if n == 1 { format!("-{short}") } else { format!("-{short}-{n}") };
                // A row key is at most 64 characters on the wire.
                let prefix: String = row.key.chars().take(64 - suffix.chars().count()).collect();
                let next = format!("{prefix}{suffix}");
                if used.insert(next.clone()) { row.key = next; break }
                n += 1;
            }
        }
        board.rows.push(row);
    }
}

pub(super) fn merge(tx: &Transaction<'_>, from: &ProjectId, into: &ProjectId) -> Result<(), StorageError> {
    let Some((old, _)) = read::<Project>(tx, &key(from))? else { return Ok(()) };
    let (mut project, revision) = current::<Project>(tx, &key(into))?;
    for (id, board) in old.boards {
        if let Some(dest) = project.boards.get_mut(&id) { append(dest, board, from.as_str()); }
        else { project.boards.insert(id, board); }
    }
    write(tx, key(into), project, revision)?;
    tx.execute("DELETE FROM plugin_values WHERE plugin = ?1 AND key = ?2", [PLUGIN, &key(from)])?;
    Ok(())
}
