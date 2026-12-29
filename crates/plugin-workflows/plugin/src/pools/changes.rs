//! A list change is a transaction of product.sqlite. Remember the grants
//! that could cross it before it runs. On either side of a crash the list
//! tells us which grants actually changed. The index revokes them, follows
//! project redirects, and removes the restart record in one commit.

use std::collections::{BTreeSet, HashMap};
use std::sync::PoisonError;

use jush_backend_product_store::{MemberPlace, MembershipChanges};
use jush_core_store::StorageError;
use jush_core_store::columns::{decode, to_json};
use jush_plugin_subagents::index::{ScopeChange, Sharing, displace_in, jobs_in};
use jush_shared_types::Timestamp;
use jush_web_api_protocol::ids::{ConversationId, ProjectId};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use super::{Pools, Worker, values};

#[derive(Default)]
pub struct Changed {
    pub scope: ScopeChange,
    pub projects: BTreeSet<ProjectId>,
}

impl Changed {
    fn include(&mut self, change: ScopeChange) {
        self.scope.stopped.extend(change.stopped);
        self.scope.withdrawn.extend(change.withdrawn);
    }
}

#[derive(Serialize, Deserialize)]
struct Before {
    jobs: Vec<(String, ConversationId, Option<Grant>)>,
    projects: Vec<ProjectId>,
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
struct Grant {
    project: Option<ProjectId>,
    pool: Option<String>,
}

impl Pools {
    /// When no core is open, recovery already reads the committed state.
    /// Only a live runtime needs to stop sessions and release waits.
    pub fn follow(&self) -> mpsc::UnboundedReceiver<Changed> {
        let (send, receive) = mpsc::unbounded_channel();
        *self.changes.lock().unwrap_or_else(PoisonError::into_inner) = Some(send);
        receive
    }

    fn grant(&self, db: &Connection, id: &ConversationId) -> Result<Option<Grant>, StorageError> {
        Ok(self.place(db, id)?.filter(|p| p.available).map(|p| Grant {
            project: p.home.project, pool: p.pool.map(|pool| pool.workflow),
        }))
    }

    fn merge(
        &self, tx: &Transaction<'_>, from: &ProjectId, into: &ProjectId, now: Timestamp, changed: &mut Changed,
    ) -> Result<(), StorageError> {
        let (next, previous) = tx.query_row(
            "SELECT next_agent_number, pool_workflow_id FROM workflow_projects WHERE project_id = ?1",
            [from.as_str()], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?)),
        ).optional()?.unwrap_or((1, None));
        let active = self.active(tx, into)?.map(|pool| pool.workflow);
        let selected = active.as_ref().or(previous.as_ref());
        if let Some(workflow) = selected {
            for project in [from, into] {
                changed.include(self.displace(tx, project, Some(workflow), now)?);
            }
        }
        tx.execute("UPDATE workflow_members SET project_id = ?2 WHERE project_id = ?1", params![from.as_str(), into.as_str()])?;
        tx.execute(
            "INSERT INTO workflow_projects (project_id, next_agent_number, pool_workflow_id) VALUES (?1, ?2, ?3)
             ON CONFLICT (project_id) DO UPDATE SET next_agent_number = max(next_agent_number, excluded.next_agent_number),
                                                    pool_workflow_id = excluded.pool_workflow_id",
            params![into.as_str(), next, selected],
        )?;
        tx.execute("DELETE FROM workflow_projects WHERE project_id = ?1", [from.as_str()])?;
        values::merge(tx, from, into)?;
        changed.projects.extend([from.clone(), into.clone()]);
        Ok(())
    }
}

impl MembershipChanges for Pools {
    fn members(&self, db: &Connection, of: Option<&ConversationId>) -> Result<Vec<MemberPlace>, StorageError> {
        let query = "SELECT s.conversation_id, s.root_conversation_id, s.description, s.ended_at IS NULL,
                            w.project_id, w.workflow_id
                     FROM subagent_conversations s LEFT JOIN workflow_members w USING (conversation_id)";
        let mut statement = db.prepare_cached(&if of.is_some() {
            format!("{query} WHERE s.conversation_id = ?1")
        } else { query.to_owned() })?;
        let mut rows = statement.query(rusqlite::params_from_iter(of.map(ConversationId::as_str)))?;
        let mut active = HashMap::new();
        let mut members = Vec::new();
        while let Some(row) = rows.next()? {
            let id = decode("subagent_conversations", "conversation_id", ConversationId::try_from(row.get::<_, String>(0)?))?;
            let project = row.get::<_, Option<String>>(4)?
                .map(|id| decode("workflow_members", "project_id", ProjectId::try_from(id))).transpose()?;
            let workflow: Option<String> = row.get(5)?;
            let pool = match &project {
                Some(project) => {
                    if !active.contains_key(project) { active.insert(project.clone(), self.active(db, project)?); }
                    active[project].as_ref().filter(|pool| Some(&pool.workflow) == workflow.as_ref())
                }
                None => None,
            };
            let root = if pool.is_some() { None } else {
                row.get::<_, Option<String>>(1)?.map(|id|
                    decode("subagent_conversations", "root_conversation_id", ConversationId::try_from(id))).transpose()?
            };
            // A sidebar snapshot does not load the rounds of past workers.
            let summary = match pool {
                Some(pool) if of.is_some() || row.get::<_, bool>(3)? => super::member_in(db, &id)?
                    .map(|member| Worker { pool: pool.clone(), member }.summary()),
                _ => None,
            };
            members.push(MemberPlace { id, root, project, description: row.get(2)?, pool: summary });
        }
        Ok(members)
    }

    fn begin(&self, db: &mut Connection, now: Timestamp) -> Result<(), StorageError> {
        self.finish(db, now)?;
        self.ready(db)?;
        let mut jobs = Vec::new();
        for (job, id) in jobs_in(db)? {
            let grant = self.grant(db, &id)?;
            jobs.push((job, id, grant));
        }
        let mut projects = Vec::new();
        let mut query = db.prepare_cached(
            "SELECT project_id FROM workflow_projects WHERE pool_workflow_id IS NOT NULL
             UNION SELECT project_id FROM workflow_members WHERE project_id IS NOT NULL")?;
        for id in query.query_map([], |row| row.get::<_, String>(0))? {
            let id = decode("workflow_projects", "project_id", ProjectId::try_from(id?))?;
            if self.list.project(&id)?.is_some_and(|project| !project.deleted) { projects.push(id); }
        }
        db.execute("INSERT INTO workflow_changes (operation, change) VALUES ('list', ?1)",
            [to_json(&Before { jobs, projects })])?;
        Ok(())
    }

    fn finish(&self, db: &mut Connection, now: Timestamp) -> Result<(), StorageError> {
        let pending = db.query_row("SELECT change FROM workflow_changes WHERE operation = 'list'", [],
            |row| row.get::<_, String>(0)).optional()?;
        let Some(pending) = pending else { return self.list.acknowledge_moves() };
        let before: Before = decode("workflow_changes", "change", serde_json::from_str(&pending))?;
        let mut changed = Changed::default();
        let tx = db.transaction()?;
        let merges = self.list.merges()?;
        for (from, into) in &merges { self.merge(&tx, from, into, now, &mut changed)?; }
        // A single-root move is not a project merge. Follow just the
        // dependents the product moved, even on the first open after a crash.
        let mut displaced = Vec::new();
        for (id, destination) in self.list.member_moves()? {
            let Some(previous) = self.member_place(&tx, &id)? else { continue };
            changed.projects.extend(previous.home.project);
            if let Some(project) = &destination {
                let number = tx.prepare_cached("SELECT number FROM subagent_conversations WHERE conversation_id = ?1")?
                    .query_row([id.as_str()], |row| row.get(0))?;
                super::advance_number(&tx, project, number)?;
                if self.active(&tx, project)?.is_some_and(|pool| Some(pool.workflow) != previous.home.workflow) {
                    displaced.push(id.clone());
                }
                changed.projects.insert(project.clone());
            }
            tx.prepare_cached("UPDATE workflow_members SET project_id = ?2 WHERE conversation_id = ?1")?
                .execute(params![id.as_str(), destination.as_ref().map(ProjectId::as_str)])?;
        }
        for project in before.projects {
            if merges.iter().any(|(from, _)| *from == project) { continue }
            let current = self.list.project(&project)?;
            if current.as_ref().is_some_and(|p| !p.deleted) { continue }
            changed.include(self.displace(&tx, &project, None, now)?);
            if current.is_some() {
                tx.execute("UPDATE workflow_projects SET pool_workflow_id = NULL WHERE project_id = ?1", [project.as_str()])?;
            } else {
                tx.execute("UPDATE workflow_members SET project_id = NULL WHERE project_id = ?1", [project.as_str()])?;
                tx.execute("DELETE FROM workflow_projects WHERE project_id = ?1", [project.as_str()])?;
            }
            changed.projects.insert(project);
        }
        let mut expired = Vec::new();
        for (job, id, previous) in before.jobs {
            let current = self.grant(&tx, &id)?;
            if current != previous {
                expired.push(job);
                changed.projects.extend(previous.and_then(|p| p.project));
                changed.projects.extend(current.and_then(|p| p.project));
            }
        }
        changed.include(displace_in(&tx, self, &expired, &displaced, now)?);
        (self.availability)(&tx, self, None, now)?;
        tx.execute("DELETE FROM workflow_changes WHERE operation = 'list'", [])?;
        tx.commit()?;
        if !changed.projects.is_empty() && let Some(events) = self.changes.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            let _ = events.send(changed);
        }
        self.list.acknowledge_moves()
    }
}
