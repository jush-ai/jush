//! A switch commits the project's choice, the initiating conversation's
//! private choice, the shared board, and revoked grants as one operation.
//! Session cleanup and page notifications follow the commit.

use std::collections::BTreeMap;

use jush_backend_product_store::projects::ProjectRecord;
use jush_core_store::StorageError;
use jush_core_store::columns::decode;
use jush_plugin_subagents::index::{Member, Outcome, ScopeChange, Sharing, displace_in, jobs_in, member_in};
use jush_shared_types::Timestamp;
use jush_web_api_protocol::ids::{ConversationId, ProjectId};
use jush_web_api_protocol::projects::{PoolAgentEntry, PoolHistory, PoolHistoryEntry, PoolMemberSummary, PoolOutcome,
    ProjectDto, ProjectPoolSummary, RunningWorkflowCount};
use rusqlite::{Connection, Transaction, params};

use super::{Pool, Pools, values};
use crate::board::BoardCellValue;
use crate::protocol::{SetProjectPool, WorkflowChoice};
use crate::store::{KeptList, list_key};

pub enum Switch {
    Missing,
    Invalid(String),
    Updated { project: ProjectRecord, change: ScopeChange },
}

pub struct Overview {
    pub project: ProjectDto,
    pub running: Vec<ConversationId>,
}

pub struct Worker {
    pub pool: Pool,
    pub member: Member,
}

fn outcome(value: Outcome) -> PoolOutcome {
    match value {
        Outcome::Completed => PoolOutcome::Completed,
        Outcome::Aborted => PoolOutcome::Aborted,
        Outcome::Error => PoolOutcome::Error,
    }
}

impl Worker {
    pub fn summary(&self) -> PoolMemberSummary {
        let member = &self.member;
        PoolMemberSummary {
            round: member.round, project_id: self.pool.project.clone(), workflow_id: self.pool.workflow.clone(),
            number: member.number, profile: member.profile.clone(), spawner_conversation_id: member.caller_id().cloned(),
            ended_at: member.ended_at, outcome: member.outcome.map(outcome), error: member.error.clone(),
        }
    }

    pub fn entry(self, working: bool) -> PoolAgentEntry {
        let member = self.member;
        PoolAgentEntry {
            round: member.round, number: member.number, running: member.is_running(), working,
            conversation_id: member.conversation_id, title: member.description, profile: member.profile,
            outcome: member.outcome.map(outcome), started_at: member.started_at, ended_at: member.ended_at,
        }
    }
}

impl Pool {
    fn ids_where(&self, db: &Connection, live: bool, mentioned: &[u64]) -> Result<Vec<ConversationId>, StorageError> {
        let mut query = db.prepare_cached(
            "SELECT conversation_id FROM workflow_members JOIN subagent_conversations USING (conversation_id)
              WHERE project_id = ?1 AND workflow_id = ?2
                AND (NOT ?3 OR ended_at IS NULL OR number IN (SELECT value FROM json_each(?4)))
              ORDER BY number, conversation_id")?;
        query.query_map(params![self.project.as_str(), self.workflow, live, jush_core_store::columns::to_json(&mentioned)],
            |row| row.get::<_, String>(0))?.map(|id| decode("workflow_members", "conversation_id", ConversationId::try_from(id?))).collect()
    }

    pub fn ids(&self, db: &Connection, live: bool) -> Result<Vec<ConversationId>, StorageError> {
        self.ids_where(db, live, &[])
    }

    pub fn worker(&self, db: &Connection, id: &ConversationId) -> Result<Option<Worker>, StorageError> {
        let found = db.query_row("SELECT EXISTS(SELECT 1 FROM workflow_members
            WHERE project_id = ?1 AND workflow_id = ?2 AND conversation_id = ?3)",
            params![self.project.as_str(), self.workflow, id.as_str()], |row| row.get::<_, bool>(0))?;
        if !found { return Ok(None) }
        Ok(member_in(db, id)?.map(|member| Worker { pool: self.clone(), member }))
    }

    fn named(&self, db: &Connection, sharing: &dyn Sharing, ids: Vec<ConversationId>) -> Result<Vec<Member>, StorageError> {
        let mut members = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(member) = member_in(db, &id)? { members.push(member); }
        }
        Member::apply_titles(&mut members, sharing)?;
        Ok(members)
    }

    /// The page needs live workers and the ended workers its board links,
    /// not the history of every assignment the project ever made.
    pub fn shown(&self, db: &Connection, sharing: &dyn Sharing) -> Result<Vec<Worker>, StorageError> {
        let mut referenced = Vec::new();
        if let Some(board) = self.board(db)? {
            for row in board.rows {
                for cell in row.cells.values() {
                    if let BoardCellValue::Subagent { number } = cell { referenced.push(*number); }
                }
            }
        }
        let ids = self.ids_where(db, true, &referenced)?;
        Ok(self.named(db, sharing, ids)?.into_iter().map(|member| Worker { pool: self.clone(), member }).collect())
    }

    pub fn history(&self, db: &Connection, sharing: &dyn Sharing) -> Result<PoolHistory, StorageError> {
        let mut entries = Vec::new();
        for member in self.named(db, sharing, self.ids(db, false)?)? {
            let (Some(ended_at), Some(end)) = (member.ended_at, member.outcome) else { continue };
            entries.push(PoolHistoryEntry {
                conversation_id: member.conversation_id, number: member.number, title: member.description, profile: member.profile,
                started_at: member.started_at, ended_at, outcome: outcome(end), error: member.error,
            });
        }
        entries.sort_by_key(|entry| std::cmp::Reverse((entry.ended_at, entry.number)));
        Ok(PoolHistory { workflow_id: self.workflow.clone(), entries })
    }

    fn information(&self, db: &Connection, project: &ProjectRecord) -> Result<(Option<String>, Option<String>), StorageError> {
        let Some((kept, _)) = values::read::<KeptList>(db, &list_key(project.device.as_str(), &project.path))? else {
            return Ok((None, None));
        };
        if let Some(reason) = kept.list.unavailable { return Ok((None, Some(reason))) }
        let Some(file) = kept.list.workflows.into_iter().find(|w| w.id == self.workflow) else {
            return Ok((None, Some("it is no longer in the project's .jush/workflows/".to_owned())));
        };
        Ok((file.name, file.unavailable.or_else(|| (!file.pool).then(||
            format!("workflow \"{}\" no longer enables a worker pool", self.workflow)))))
    }
}

impl Pools {
    /// Peers and board recipients need no worker's profile or history.
    /// Filter on the index before projecting the list, even for a worker
    /// that works in the same directory as its caller.
    pub(super) fn roots(&self, db: &Connection, id: &ProjectId) -> Result<Vec<ConversationId>, StorageError> {
        let Some(project) = self.list.project(id)? else { return Ok(Vec::new()) };
        let roots = db.prepare_cached(
            "SELECT id FROM conversations WHERE target_device_id = ?1 AND target_path IS NOT NULL
             AND id NOT IN (SELECT conversation_id FROM subagent_conversations)",
        )?.query_map([project.device.as_str()], |row| row.get::<_, String>(0))?
            .map(|id| decode("conversations", "id", ConversationId::try_from(id?)))
            .collect::<Result<Vec<_>, _>>()?;
        self.list.roots(db, id, &roots)
    }

    /// Only active pools announce their peer conversations. Order by
    /// creation so that a turn in one peer cannot displace another.
    pub fn peer_roots(&self, db: &Connection, here: &ConversationId) -> Result<Option<Vec<ConversationId>>, StorageError> {
        self.ready(db)?;
        if !db.prepare_cached("SELECT EXISTS(SELECT 1 FROM workflow_projects WHERE pool_workflow_id IS NOT NULL)")?
            .query_row([], |row| row.get::<_, bool>(0))? { return Ok(None) }
        let Some(pool) = self.place(db, here)?.and_then(|place| place.pool) else { return Ok(None) };
        let roots = self.roots(db, &pool.project)?;
        let mut query = db.prepare_cached(
            "SELECT id FROM conversations WHERE id <> ?1 AND id IN (SELECT value FROM json_each(?2))
             ORDER BY created_at DESC, id",
        )?;
        let rows = query.query_map(params![here.as_str(), jush_core_store::columns::to_json(&roots)], |row| row.get::<_, String>(0))?;
        Ok(Some(rows.map(|id| decode("conversations", "id", ConversationId::try_from(id?))).collect::<Result<_, _>>()?))
    }

    pub fn overview(&self, db: &Connection, project: ProjectRecord) -> Result<Overview, StorageError> {
        let pool = self.active(db, &project.id)?;
        let mut running = Vec::new();
        let mut groups = BTreeMap::<Option<String>, u32>::new();
        let mut query = db.prepare_cached(
            "SELECT conversation_id, workflow_id FROM subagent_conversations JOIN workflow_members USING (conversation_id)
             WHERE project_id = ?1 AND ended_at IS NULL ORDER BY number")?;
        let mut rows = query.query([project.id.as_str()])?;
        while let Some(row) = rows.next()? {
            let workflow = row.get::<_, Option<String>>(1)?;
            if pool.as_ref().is_some_and(|p| Some(&p.workflow) == workflow.as_ref()) {
                running.push(decode("workflow_members", "conversation_id", ConversationId::try_from(row.get::<_, String>(0)?))?);
            }
            *groups.entry(workflow).or_default() += 1;
        }
        let mut dto = project.clone().dto();
        dto.running_subagents = groups.into_iter().map(|(workflow_id, count)| RunningWorkflowCount { workflow_id, count }).collect();
        if let Some(pool) = pool {
            let (workflow_name, unavailable) = pool.information(db, &project)?;
            let history_count = db.query_row(
                "SELECT count(*) FROM workflow_members JOIN subagent_conversations USING (conversation_id)
                 WHERE project_id = ?1 AND workflow_id = ?2 AND ended_at IS NOT NULL",
                params![pool.project.as_str(), pool.workflow], |row| row.get(0))?;
            dto.pool = Some(ProjectPoolSummary {
                workflow_id: pool.workflow, workflow_name, unavailable,
                running_count: u32::try_from(running.len()).unwrap_or(u32::MAX), working: false, history_count,
            });
        }
        Ok(Overview { project: dto, running })
    }

    pub(super) fn displace(
        &self, tx: &Transaction<'_>, project: &ProjectId, destination: Option<&str>, now: Timestamp,
    ) -> Result<ScopeChange, StorageError> {
        let mut expired = Vec::new();
        for (job, id) in jobs_in(tx)? {
            if let Some(place) = self.place(tx, &id)? && place.home.project.as_ref() == Some(project)
                && (destination.is_none() || destination != place.home.workflow.as_deref())
            { expired.push(job); }
        }
        let displaced = tx.prepare_cached(
            "SELECT conversation_id FROM workflow_members JOIN subagent_conversations USING (conversation_id)
              WHERE project_id = ?1 AND (?2 IS NULL OR workflow_id IS NOT ?2)
                AND (ended_at IS NULL OR EXISTS (SELECT 1 FROM subagent_reports WHERE child_id = conversation_id))")?
            .query_map(params![project.as_str(), destination], |row| row.get::<_, String>(0))?
            .map(|id| decode("workflow_members", "conversation_id", ConversationId::try_from(id?)))
            .collect::<Result<Vec<_>, _>>()?;
        displace_in(tx, self, &expired, &displaced, now)
    }

    pub fn switch(
        &self, db: &mut Connection, expected: &ProjectRecord, request: SetProjectPool, now: Timestamp,
    ) -> Result<Switch, StorageError> {
        self.ready(db)?;
        let tx = db.transaction()?;
        let id = &expected.id;
        let Some(project) = self.list.project(id)?.filter(|p| !p.deleted) else { return Ok(Switch::Missing) };
        if project.device != expected.device || project.path != expected.path || project.workspace != expected.workspace {
            return Ok(Switch::Invalid("The project moved while its workflows were being read".to_owned()));
        }
        let previous = self.active(&tx, id)?.map(|p| p.workflow);
        let target = request.workflow_id;
        let roots = self.roots(&tx, id)?;
        if let Some(workflow) = &target {
            let pool = Pool { project: id.clone(), workflow: workflow.clone() };
            let (name, unavailable) = pool.information(&tx, &project)?;
            if let Some(reason) = unavailable { return Ok(Switch::Invalid(reason)) }
            if name.is_none() { return Ok(Switch::Invalid("The project's workflows have not been read".to_owned())) }
            pool.carry(&tx, &roots)?;
        } else if let Some(init) = request.initiating {
            if !roots.contains(&init.conversation_id) {
                return Ok(Switch::Invalid("The conversation is no longer in this project".to_owned()));
            }
            if let WorkflowChoice::Workflow { id, worktree } = &init.choice
                && ((!worktree && previous.as_ref() == Some(id)) || self.needs_pool(&tx, &init.conversation_id, &init.choice)?)
            { return Ok(Switch::Invalid("Choose a workflow without a worker pool".to_owned())) }
            values::choose(&tx, &init.conversation_id, init.choice)?;
        }
        let change = if previous == target { ScopeChange::default() } else {
            self.displace(&tx, id, target.as_deref(), now)?
        };
        tx.execute("INSERT INTO workflow_projects (project_id, pool_workflow_id) VALUES (?1, ?2)
            ON CONFLICT (project_id) DO UPDATE SET pool_workflow_id = excluded.pool_workflow_id",
            params![id.as_str(), target])?;
        (self.availability)(&tx, self, None, now)?;
        tx.commit()?;
        Ok(Switch::Updated { project, change })
    }
}
