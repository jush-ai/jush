//! The server's implementation of sharing. A listed conversation follows
//! its directory. A worker keeps the project and workflow it started in,
//! even if its directory changes. A private member follows a workspace
//! move of its root; a shared worker stays in the project. Only the
//! project's active workflow makes its members peers.
//!
//! A read that grants authority and the write it permits run on the same
//! index writer. A switch changes only the index. A change of the list has
//! a restart record as well (`changes.rs`). Neither visits a live session.

mod changes;
mod project;
mod values;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use jush_backend_product_store::{Locations, MembershipChanges, ProductStore};
use jush_core_store::StorageError;
use jush_core_store::columns::{decode, to_json};
use jush_core_store::schema::Schema;
use jush_core_store::store::CORE_DATABASE;
use jush_plugin_subagents::index::{Access, Index, Membership, Sharing, member_in};
use jush_web_api_protocol::ids::{ConversationId, DeviceId, ProjectId};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::PLUGIN;
use crate::protocol::WorkflowChoice;
use values::choice;

pub use changes::Changed;
pub use project::{Overview, Switch, Worker};

pub const SCHEMA: Schema<()> = Schema {
    sql: include_str!("../membership.sql"),
    initial: "",
    history: &[],
    alternatives: &[],
};

pub use crate::binding::Pool;

impl Pool {
    pub fn membership(&self) -> Membership { Membership::Shared(to_json(self)) }

    pub fn choice(&self) -> WorkflowChoice {
        WorkflowChoice::Workflow { id: self.workflow.clone(), worktree: false }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Home {
    pub project: Option<ProjectId>,
    pub workflow: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Place {
    pub member: bool,
    pub home: Home,
    pub pool: Option<Pool>,
    pub available: bool,
}

/// A program can follow one member's stop or reopening, or the new list
/// after a move, archive or switch, before the same transaction commits.
pub type AvailabilityChanged = fn(
    &Transaction<'_>, &dyn Sharing, Option<&ConversationId>, jush_shared_types::Timestamp,
) -> Result<(), StorageError>;

pub struct Pools {
    availability: AvailabilityChanged,
    list: Locations,
    changes: Mutex<Option<mpsc::UnboundedSender<Changed>>>,
}

impl Pools {
    pub async fn install(
        store: &ProductStore, availability: AvailabilityChanged,
    ) -> Result<(Arc<Self>, Index), StorageError> {
        let pools = Arc::new(Self { availability, list: store.locations(), changes: Mutex::default() });
        let path = store.core().directory().join(CORE_DATABASE);
        store.core().call(move |db, _| {
            let tx = db.transaction()?;
            SCHEMA.install(&tx, &path, PLUGIN, &())?;
            tx.commit()?;
            Ok(())
        }).await?;
        let index = Index::with_sharing(store.core(), true, pools.clone()).await?.expect("the server installs subagents");
        let opening = pools.clone();
        store.core().call(move |db, now| {
            opening.finish(db, now)?;
            // A command in a listed conversation cannot follow it through a
            // move and back. A worker changing directories keeps its home.
            db.execute_batch("
                CREATE TEMP TRIGGER IF NOT EXISTS expire_moved_jobs
                AFTER UPDATE OF target_device_id, target_path ON main.conversations
                WHEN (OLD.target_device_id IS NOT NEW.target_device_id OR OLD.target_path IS NOT NEW.target_path)
                 AND NOT EXISTS (SELECT 1 FROM workflow_members WHERE conversation_id = NEW.id) BEGIN
                  UPDATE subagent_jobs SET delegation = 'expired' WHERE delegation = 'current' AND job_id IN
                     (SELECT job_id FROM running_jobs WHERE conversation_id = NEW.id);
                END;
            ")?;
            Ok(())
        }).await?;
        store.watch_membership(pools.clone());
        Ok((pools, index))
    }

    pub fn active(&self, db: &Connection, project: &ProjectId) -> Result<Option<Pool>, StorageError> {
        let workflow: Option<String> = db.prepare_cached(
            "SELECT pool_workflow_id FROM workflow_projects WHERE project_id = ?1")?
            .query_row([project.as_str()], |row| row.get(0)).optional()?.flatten();
        let Some(workflow) = workflow else { return Ok(None) };
        Ok(self.list.project(project)?.is_some_and(|p| !p.deleted)
            .then(|| Pool { project: project.clone(), workflow }))
    }

    /// Original workflow IDs for the private tree, not the workflow
    /// currently selected on its root.
    pub fn member_workflows(&self, db: &Connection, ids: &[ConversationId]) -> Result<HashMap<ConversationId, String>, StorageError> {
        db.prepare_cached(
            "SELECT conversation_id, workflow_id FROM workflow_members
             WHERE conversation_id IN (SELECT value FROM json_each(?1)) AND workflow_id IS NOT NULL",
        )?.query_map([to_json(&ids)], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
            .map(|row| {
                let (id, workflow) = row?;
                Ok((decode("workflow_members", "conversation_id", ConversationId::try_from(id))?, workflow))
            }).collect()
    }

    pub fn member_place(&self, db: &Connection, id: &ConversationId) -> Result<Option<Place>, StorageError> {
        let kept = db.prepare_cached("SELECT project_id, workflow_id FROM workflow_members WHERE conversation_id = ?1")?
            .query_row([id.as_str()], |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<String>>(1)?))).optional()?;
        if let Some((project, workflow)) = kept {
            let project = project.map(|id| decode("workflow_members", "project_id", ProjectId::try_from(id))).transpose()?;
            let active = match &project { Some(project) => self.active(db, project)?, None => None };
            let available = active.as_ref().is_none_or(|pool| Some(&pool.workflow) == workflow.as_ref());
            return Ok(Some(Place {
                member: true, home: Home { project, workflow }, pool: active.filter(|_| available), available,
            }));
        }
        Ok(None)
    }

    pub fn place(&self, db: &Connection, id: &ConversationId) -> Result<Option<Place>, StorageError> {
        if let Some(place) = self.member_place(db, id)? { return Ok(Some(place)) }
        let Some(row) = self.list.root(db, id)? else { return Ok(None) };
        let available = !row.archived();
        let project = row.project.map(|p| p.id);
        let pool = match &project { Some(project) => self.active(db, project)?, None => None };
        let workflow = match &pool {
            Some(pool) => Some(pool.workflow.clone()),
            None => workflow_of(choice(db, id)?),
        };
        Ok(Some(Place { member: false, home: Home { project, workflow }, pool, available }))
    }

    fn inherit_at(
        &self, tx: &Transaction<'_>, caller: &ConversationId, id: &ConversationId, first: i64, importing: bool,
    ) -> Result<i64, StorageError> {
        let place = self.place(tx, caller)?;
        let private = place.as_ref().is_some_and(|p| p.member && p.pool.is_none());
        let mut home = place.map(|p| p.home).unwrap_or(Home { project: None, workflow: None });
        // A private member spawns with the root's current profiles, not
        // the workflow it used when it was created.
        if private && let Some(root) = member_in(tx, caller)?.and_then(|m| m.root_conversation_id) {
            home.workflow = workflow_of(choice(tx, &root)?);
        }
        let mut number = first;
        if let Some(project) = &home.project {
            if !importing {
                number = tx.query_row(
                    "SELECT max(?2, coalesce((SELECT next_agent_number FROM workflow_projects WHERE project_id = ?1), 1),
                        coalesce((SELECT max(number) + 1 FROM workflow_members JOIN subagent_conversations USING (conversation_id)
                                   WHERE project_id = ?1), 1))",
                    params![project.as_str(), first], |row| row.get(0),
                )?;
            }
            advance_number(tx, project, number)?;
        }
        tx.execute("INSERT INTO workflow_members (conversation_id, project_id, workflow_id) VALUES (?1, ?2, ?3)",
            params![id.as_str(), home.project.as_ref().map(ProjectId::as_str), home.workflow])?;
        Ok(number)
    }
}

fn advance_number(tx: &Transaction<'_>, project: &ProjectId, number: i64) -> Result<(), StorageError> {
    tx.execute(
        "INSERT INTO workflow_projects (project_id, next_agent_number) VALUES (?1, ?2)
         ON CONFLICT (project_id) DO UPDATE SET next_agent_number = max(next_agent_number, excluded.next_agent_number)",
        params![project.as_str(), number.saturating_add(1)],
    )?;
    Ok(())
}

fn workflow_of(choice: WorkflowChoice) -> Option<String> {
    match choice { WorkflowChoice::Workflow { id, .. } => Some(id), _ => None }
}

impl Sharing for Pools {
    fn availability_changed(
        &self, tx: &Transaction<'_>, id: &ConversationId, at: jush_shared_types::Timestamp,
    ) -> Result<(), StorageError> {
        (self.availability)(tx, self, Some(id), at)
    }

    fn ready(&self, db: &Connection) -> Result<(), StorageError> {
        if db.query_row("SELECT EXISTS(SELECT 1 FROM workflow_changes)", [], |row| row.get::<_, bool>(0))? {
            return Err(StorageError::Io(std::io::Error::other("the project change has not finished")));
        }
        Ok(())
    }

    fn titles(&self, ids: &[&ConversationId]) -> Result<HashMap<ConversationId, String>, StorageError> {
        self.list.titles(ids)
    }

    fn access(&self, db: &Connection, id: &ConversationId) -> Result<Option<Access>, StorageError> {
        let Some(place) = self.place(db, id)?.filter(|p| p.available) else { return Ok(None) };
        let (membership, offered) = if let Some(pool) = place.pool {
            (pool.membership(), pool.choice())
        } else {
            let root = if place.member { member_in(db, id)?.and_then(|m| m.root_conversation_id) } else { None };
            (Membership::Private, choice(db, root.as_ref().unwrap_or(id))?)
        };
        Ok(Some(Access { membership, offer: Some(to_json(&(place.home.project, offered))) }))
    }

    fn shared(&self, db: &Connection, id: &ConversationId) -> Result<bool, StorageError> {
        Ok(self.place(db, id)?.is_some_and(|p| p.pool.is_some()))
    }

    fn inherit(
        &self, tx: &Transaction<'_>, caller: &ConversationId, member: &ConversationId, first: i64,
    ) -> Result<i64, StorageError> {
        self.inherit_at(tx, caller, member, first, false)
    }

    fn imported(
        &self, tx: &Transaction<'_>, root: &ConversationId, member: &ConversationId, number: i64,
    ) -> Result<(), StorageError> {
        self.inherit_at(tx, root, member, number, true).map(drop)
    }

    fn legacy_device(&self, _: &Connection) -> Result<Option<DeviceId>, StorageError> { Ok(self.list.cloud()) }

    fn peers(&self, db: &Connection, id: &ConversationId) -> Result<Vec<ConversationId>, StorageError> {
        let Some(pool) = self.place(db, id)?.and_then(|place| place.pool) else { return Ok(Vec::new()) };
        pool.ids(db, false)
    }
}
