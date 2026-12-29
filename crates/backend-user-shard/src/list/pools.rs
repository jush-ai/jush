//! The server supplies projects and live sessions to the workflows plugin.
//! Its switches and the subagents plugin's assignments share an index
//! transaction. Everything that waits on a conversation runs after commit.

use std::rc::Rc;
use std::sync::Arc;

use jush_backend_product_store::projects::ProjectRecord;
use jush_core::Core;
use jush_core::starter::HostMetadata;
use jush_core_device_access::root_of;
use jush_core_store::StorageError;
use jush_core_sync::Part;
use jush_plugin_host::PageCall;
use jush_plugin_interface::PluginId;
use jush_plugin_subagents::Runtime;
use jush_plugin_subagents::index::{Member, RoundId};
use jush_plugin_workflows::PLUGIN;
use jush_plugin_workflows::binding::{Owner, ToServer};
use jush_plugin_workflows::pools::{Pool, Pools, Switch};
use jush_plugin_workflows::protocol::{KeptWorkflowList, ListedWorkflows, SetProjectPool, WorkflowChoice};
use jush_web_api_protocol::conversations::{ConversationExtensions, SubagentCostEntry};
use jush_web_api_protocol::ids::{ConversationId, DeviceId, ProjectId};
use jush_web_api_protocol::projects::{PoolHistory, ProjectDto};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::ConversationList;
use crate::server_starter::ServerCore;

pub(super) fn pools(core: &Core) -> Arc<Pools> { core.server_services().product_stores.pools(core.user()) }
pub(crate) fn runtime(core: &Core) -> &Runtime { Runtime::of(core).expect("the server installs subagents") }
fn plugin() -> PluginId { PluginId::try_from(PLUGIN).expect("a valid plugin id") }
fn working(core: &Core, id: &ConversationId) -> bool {
    core.agent().tree(&root_of(id)).is_some_and(|tree| tree.is_running())
}

pub async fn projects(core: &Core, rows: Vec<ProjectRecord>) -> Result<Vec<ProjectDto>, StorageError> {
    let pools = pools(core);
    let overview = core.store().call(move |db, _| {
        rows.into_iter().map(|row| pools.overview(db, row)).collect::<Result<Vec<_>, _>>()
    }).await?;
    Ok(overview.into_iter().map(|mut entry| {
        if let Some(pool) = &mut entry.project.pool {
            pool.working = entry.running.iter().any(|id| working(core, id));
        }
        entry.project
    }).collect())
}

pub async fn project(core: &Core, row: ProjectRecord) -> Result<ProjectDto, StorageError> {
    Ok(projects(core, vec![row]).await?.pop().expect("one project"))
}

#[derive(Debug, thiserror::Error)]
pub enum PoolSwitchError {
    #[error("No such project")]
    ProjectNotFound,
    #[error("{0}")]
    InvalidWorkflow(String),
    #[error("{0}")]
    DeviceUnavailable(String),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

async fn existing(core: &Core, id: &ProjectId) -> Result<ProjectRecord, PoolSwitchError> {
    ConversationList::of(core).store().project(id.clone()).await?
        .filter(|p| !p.deleted).ok_or(PoolSwitchError::ProjectNotFound)
}

async fn read_workflows(
    core: &Core, device: &DeviceId, directory: &str,
) -> Result<jush_plugin_workflows::protocol::DirectoryWorkflows, PoolSwitchError> {
    let call = PageCall {
        plugin: PLUGIN.to_owned(), method: "list".to_owned(), conversation: None,
        params: json!({ "directory": directory, "refresh": true }), device: Some(device.clone()), proved_lately: false,
    };
    let answer = core.plugins().page_call(call, CancellationToken::new()).await
        .map_err(|error| PoolSwitchError::DeviceUnavailable(error.to_string()))?;
    let answer: ListedWorkflows = serde_json::from_value(answer)
        .map_err(|error| PoolSwitchError::InvalidWorkflow(error.to_string()))?;
    match answer.list {
        KeptWorkflowList::Read { list, .. } => Ok(list),
        KeptWorkflowList::Refused { message, .. } => Err(PoolSwitchError::DeviceUnavailable(message)),
        KeptWorkflowList::Unknown => Err(PoolSwitchError::DeviceUnavailable("The device is offline".to_owned())),
    }
}

pub async fn set_project_pool(core: &Core, id: ProjectId, request: SetProjectPool) -> Result<ProjectDto, PoolSwitchError> {
    let list = ConversationList::of(core);
    let _turn = list.pool_switches.acquire(id.clone()).await;
    let expected = existing(core, &id).await?;
    if let Some(workflow) = &request.workflow_id {
        let list = read_workflows(core, &expected.device, &expected.path).await?;
        let file = list.workflows.iter().find(|file| file.id == *workflow).ok_or_else(|| {
            PoolSwitchError::InvalidWorkflow(list.unavailable.unwrap_or_else(|| format!("Workflow \"{workflow}\" was not found in this project")))
        })?;
        if let Some(reason) = &file.unavailable { return Err(PoolSwitchError::InvalidWorkflow(reason.clone())) }
        if !file.pool {
            return Err(PoolSwitchError::InvalidWorkflow(format!("Workflow \"{workflow}\" does not declare `pool: true`")));
        }
    } else if let Some(init) = &request.initiating
        && let WorkflowChoice::Workflow { id: workflow, worktree } = &init.choice
    {
        let directory = if *worktree {
            core.store().conversation(init.conversation_id.clone()).await?.and_then(|r| r.target.path)
                .ok_or(PoolSwitchError::ProjectNotFound)?
        } else { expected.path.clone() };
        if let Ok(list) = read_workflows(core, &expected.device, &directory).await
            && list.workflows.iter().any(|file| file.id == *workflow && file.pool)
        {
            return Err(PoolSwitchError::InvalidWorkflow(format!("Workflow \"{workflow}\" enables a worker pool")));
        }
    }
    let pools = pools(core);
    let result = {
        let _archive = list.archives.acquire().await;
        core.store().call(move |db, now| pools.switch(db, &expected, request, now)).await?
    };
    let (row, change) = match result {
        Switch::Missing => return Err(PoolSwitchError::ProjectNotFound),
        Switch::Invalid(message) => return Err(PoolSwitchError::InvalidWorkflow(message)),
        Switch::Updated { project, change } => (project, change),
    };
    apply(core, change, [id]).await;
    Ok(project(core, row).await?)
}

pub async fn pool_history(core: &Core, id: ProjectId, workflow: Option<String>) -> Result<PoolHistory, PoolSwitchError> {
    existing(core, &id).await?;
    let pools = pools(core);
    Ok(core.store().call(move |db, _| {
        let pool = match workflow {
            Some(workflow) => Some(Pool { project: id, workflow }),
            None => pools.active(db, &id)?,
        };
        match pool {
            Some(pool) => pool.history(db, &*pools),
            None => Ok(PoolHistory { workflow_id: String::new(), entries: Vec::new() }),
        }
    }).await?)
}

pub async fn stop(
    core: &Core, id: ProjectId, worker: Option<(ConversationId, Option<u64>)>,
) -> Result<u32, PoolSwitchError> {
    existing(core, &id).await?;
    let single = worker.is_some();
    let pools = pools(core);
    let batch = core.store().call(move |db, _| {
        let Some(pool) = pools.active(db, &id)? else { return Ok(None) };
        let mut targets = Vec::<RoundId>::new();
        if let Some((id, round)) = worker {
            let Some(worker) = pool.worker(db, &id)? else { return Ok(None) };
            if worker.member.is_running() && round.is_none_or(|r| r == worker.member.round) {
                targets.push(worker.member.id());
            }
        } else {
            for id in pool.ids(db, true)? {
                if let Some(worker) = pool.worker(db, &id)? { targets.push(worker.member.id()); }
            }
        }
        Ok(Some((pool, targets)))
    }).await?;
    let Some((pool, targets)) = batch else {
        return if single { Err(PoolSwitchError::ProjectNotFound) } else { Ok(0) };
    };
    let stopped = runtime(core).stop(targets, pool.membership()).await?;
    refresh(core, &pool.project, false).await?;
    Ok(u32::try_from(stopped).unwrap_or(u32::MAX))
}

pub(crate) fn follow(core: &Rc<Core>) {
    let mut events = pools(core).follow();
    let serving = core.clone();
    core.tasks().spawn_local(async move {
        loop {
            let change = tokio::select! {
                _ = serving.closed() => return,
                Some(change) = events.recv() => change,
            };
            apply(&serving, change.scope, change.projects).await;
        }
    });
}

async fn apply(
    core: &Core, change: jush_plugin_subagents::index::ScopeChange, projects: impl IntoIterator<Item = ProjectId>,
) {
    let runtime = runtime(core);
    if let Err(error) = runtime.apply(change).await {
        tracing::error!(event = "workflows.retire_failed", %error);
    }
    if let Err(error) = runtime.sharing_changed().await {
        tracing::error!(event = "workflows.reconcile_failed", %error);
    }
    for project in projects {
        if let Err(error) = refresh(core, &project, true).await {
            tracing::error!(event = "workflows.refresh_failed", %project, %error);
        }
    }
}

pub(crate) fn member_changed(core: &Rc<Core>, member: &Member) {
    let id = member.conversation_id.clone();
    let serving = core.clone();
    core.tasks().spawn_local(async move {
        let told = jush_plugin_schedules::FromServer::TargetChanged { conversation: id.clone() };
        let told = serde_json::to_value(told).expect("a target change encodes");
        if let Err(error) = serving.plugins().starter_message(jush_plugin_schedules::PLUGIN, told).await {
            tracing::warn!(event = "schedules.target_failed", %id, %error);
        }
        if let Err(error) = status(&serving, &id).await {
            tracing::warn!(event = "workflows.status_failed", %id, %error);
        }
    });
}

pub(super) async fn title_changed(core: &Core, id: &ConversationId) {
    core.mark(Part::Conversation(id.clone()));
    // The title is committed. A failed refresh doesn't undo a rename.
    if let Err(error) = refresh_title(core, id).await {
        tracing::warn!(event = "workflows.title_refresh_failed", %id, %error);
    }
}

async fn refresh_title(core: &Core, id: &ConversationId) -> Result<(), StorageError> {
    let pools = pools(core);
    let changed = id.clone();
    let (pool, parents) = core.store().call(move |db, _| {
        let pool = pools.member_place(db, &changed)?.and_then(|place| place.pool);
        let mut parents = std::collections::BTreeSet::new();
        if pool.is_none() {
            let mut child = changed;
            while let Some(parent) = jush_plugin_subagents::index::member_in(db, &child)?.and_then(|m| m.private_parent_id) {
                if !parents.insert(parent.clone()) { break }
                child = parent;
            }
        }
        Ok((pool, parents))
    }).await?;
    if let Some(pool) = pool { refresh(core, &pool.project, false).await?; }
    for id in parents { core.mark(Part::Metadata(id)); }
    Ok(())
}

pub(super) async fn status(core: &Core, id: &ConversationId) -> Result<(), StorageError> {
    let pools = pools(core);
    let id = id.clone();
    if let Some(place) = core.store().call(move |db, _| pools.member_place(db, &id)).await? {
        if let Some(pool) = place.pool { refresh(core, &pool.project, false).await?; }
        else if place.home.project.is_some() { core.mark(Part::Projects); }
    }
    Ok(())
}

async fn refresh(core: &Core, id: &ProjectId, switched: bool) -> Result<(), StorageError> {
    core.mark(Part::Projects);
    core.mark(Part::ConversationOrder);
    let pools = pools(core);
    let mut affected = ConversationList::of(core).store().project_conversations(id.clone(), false).await?;
    let open = core.settings_readers();
    let id = id.clone();
    let (pool, readers) = core.store().call(move |db, _| {
        let pool = match pools.active(db, &id)? {
            Some(pool) if switched => pool.ids(db, true)?,
            _ => Vec::new(),
        };
        let mut members = Vec::new();
        for member in open {
            if pools.member_place(db, &member)?.is_some_and(|p| p.home.project.as_ref() == Some(&id)) {
                members.push(member);
            }
        }
        Ok((pool, members))
    }).await?;
    if switched {
        // A pool switch can change whose prompt a member reads. The
        // offer refresh below also reloads its commands.
        for member in &readers {
            if let Err(error) = core.agent().adopt_settings(&root_of(member), false).await {
                tracing::warn!(event = "subagent.prompt_refresh_failed", %member, %error);
            }
        }
    }
    affected.extend(pool);
    affected.extend(readers);
    affected.sort();
    affected.dedup();
    if switched {
        core.plugins().search_changed(&plugin(), &affected);
        core.refresh_offers(&affected).await;
    }
    for id in affected {
        core.mark(Part::Metadata(id.clone()));
        if switched {
            core.mark(Part::Conversation(id.clone()));
        }
    }
    Ok(())
}

pub(crate) async fn metadata(core: &Core, id: &ConversationId) -> Result<HostMetadata, StorageError> {
    let pools = pools(core);
    let here = id.clone();
    let lookup = pools.clone();
    let (place, workers) = core.store().call(move |db, _| {
        let place = pools.place(db, &here)?;
        let workers = match place.as_ref().and_then(|p| p.pool.as_ref()) {
            Some(pool) => pool.shown(db, &*pools)?, None => Vec::new(),
        };
        Ok((place, workers))
    }).await?;
    let runtime = runtime(core);
    let mut host = if place.as_ref().is_some_and(|p| p.pool.is_some()) {
        let mut result = ConversationExtensions { pool_mode: true, ..Default::default() };
        for worker in workers {
            let at_work = working(core, &worker.member.conversation_id);
            result.pool_agents.push(worker.entry(at_work));
        }
        if let Some(member) = runtime.index.member(id.clone()).await? {
            result.subagent = Some(member.identity(member.caller_id()));
            if let Some(pool) = place.as_ref().and_then(|p| p.pool.clone()) {
                result.pool_member = Some(jush_plugin_workflows::pools::Worker { pool, member }.summary());
            }
        }
        let members = runtime.index.rooted(id.clone()).await?;
        let costs = core.store().conversation_root_costs(members.iter().map(|m| m.conversation_id.clone()).collect()).await?;
        result.subagent_costs = members.into_iter().map(|m| SubagentCostEntry {
            number: m.number, profile: m.profile, cost: costs.get(&m.conversation_id).copied().unwrap_or_default(),
        }).collect();
        HostMetadata { extensions: result, ledgers: costs.into_keys().collect() }
    } else {
        let mut host = runtime.metadata(id).await?;
        if !host.extensions.subagents.is_empty() {
            let ids: Vec<_> = host.extensions.subagents.iter().map(|m| m.id.clone()).collect();
            let mut workflows = core.store().call(move |db, _| lookup.member_workflows(db, &ids)).await?;
            for member in &mut host.extensions.subagents {
                member.workflow_id = workflows.remove(&member.id);
            }
        }
        host
    };
    if let Some(place) = place && let Some(identity) = &mut host.extensions.subagent {
        identity.project_id = place.home.project;
        identity.workflow_id = place.home.workflow;
    }
    Ok(host)
}

pub(crate) async fn answer(core: &Core, request: ToServer) -> Result<Value, String> {
    let pools = pools(core);
    let text = |error: StorageError| error.to_string();
    match request {
        ToServer::Initial { conversation, choice, inherited } => {
            let ok = core.store().call(move |db, _| pools.initial(db, &conversation, choice, inherited)).await.map_err(text)?;
            Ok(json!(ok))
        }
        ToServer::Read { conversation } => {
            let view = core.store().call(move |db, _| pools.view(db, &conversation)).await.map_err(text)?;
            Ok(json!(view))
        }
        ToServer::Write { conversation, view, job } => {
            let changed = core.store().call(move |db, _| pools.commit(db, &conversation, view, job.as_deref())).await.map_err(text)?;
            if let Some(ids) = &changed {
                core.plugins().search_changed(&plugin(), ids);
            }
            Ok(json!(changed.is_some()))
        }
        ToServer::Knows { conversation, number } => {
            let members = runtime(core).index.visible(conversation).await.map_err(text)?;
            Ok(json!(members.iter().any(|member| member.number == number)))
        }
        ToServer::Files { conversation } => {
            let caller = conversation.clone();
            let owner = core.store().call(move |db, _| Ok(pools.view(db, &caller)?.owner)).await.map_err(text)?;
            let files = match owner {
                Owner::Conversation(owner) => core.kept_working_directory(&plugin(), &owner).await.map_err(|e| e.to_string())?,
                Owner::Project(pool) => {
                    let project = existing(core, &pool.project).await.map_err(|e| e.to_string())?;
                    let device = core.store().device(project.device.clone()).await.map_err(text)?.ok_or("the project's device is gone")?;
                    core.plugins().working_directory_search(&plugin(), &conversation, &project.device, project.path, None,
                        device.platform.paths(), CancellationToken::new()).await.map_err(|e| e.to_string())?.map(|(files, _)| files)
                }
            };
            Ok(files.unwrap_or_default())
        }
    }
}
