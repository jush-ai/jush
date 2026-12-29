//! What the server answers its plugins of the user's list.
//!
//! Any of them asks how the list shows a conversation, or the workspaces
//! ([`ListAsk`]). The `conversations` plugin asks for the list and its
//! changes for the agents, and passes on what the core tells it of a
//! conversation ([`ToServer`]): the title, the unread mark, the suggested
//! replies and the conversation's project follow from that.

use std::collections::HashMap;

use jush_backend_product_store::conversations::NewRow;
use jush_backend_product_store::projects::ProjectsChanged;
use jush_backend_product_store::workspaces::WorkspaceRecord;
use jush_conversation_list_protocol::{ListAsk, ListedFacts, ListedProject, UserWorkspaces, WorkspaceName, encode};
use jush_core::Core;
use jush_core::conversation::creation::ToldPlugins;
use jush_core_device_access::root_of;
use jush_core_store::StorageError;
use jush_core_store::conversation_index::{ConversationStart, Creation};
use jush_core_sync::Part;
use jush_plugin_conversations::protocol::{ConversationRow, Created, INLINE_PEERS, ListedPage, ProjectPeers, ProjectRow, ToServer};
use jush_plugin_interface::EndedTurn;
use jush_web_api_protocol::conversations::TurnOutcome;
use jush_web_api_protocol::ids::{ConversationId, ProjectId, WorkspaceId};
use jush_web_api_protocol::listed::ListedTarget;
use jush_web_api_protocol::search::{RESULTS_MAX, SearchText};
use serde_json::Value;

use super::conversations::{rename, with_row};
use super::targets::core_target;
use super::lane::ARCHIVED;
use super::search::{ListScope, entries, found_entries};
use super::starting::remember_model_of;
use super::titles::title_first_message;
use super::{ConversationList, projects_changed};

/// How many conversations a page of the list has.
const LISTED_PER_PAGE: usize = 20;

/// Answers what any plugin asks of the list.
pub(crate) async fn asked(core: &Core, ask: ListAsk) -> Result<Value, String> {
    let store = ConversationList::of(core).store();
    match ask {
        ListAsk::Listed { conversation } => {
            let Some(row) = store.conversation(conversation).await.map_err(words)? else {
                return Ok(Value::Null);
            };
            let project = match &row.project {
                Some(project) => store.project(project.id.clone()).await.map_err(words)?.map(|record| ListedProject {
                    id: record.id,
                    directory: record.path,
                    worktree: project.worktree.is_some(),
                }),
                None => None,
            };
            Ok(encode(&ListedFacts {
                archived: row.archived(),
                id: row.id,
                title: row.title,
                project,
            }))
        }
        ListAsk::Workspaces { conversation } => {
            let current = match conversation {
                Some(id) => store.conversation(id).await.map_err(words)?.map(|row| row.workspace),
                None => None,
            };
            let workspaces = store
                .workspaces()
                .await
                .map_err(words)?
                .into_iter()
                .map(|workspace| WorkspaceName {
                    name: workspace.shown_name().to_owned(),
                    id: workspace.id,
                })
                .collect();
            Ok(encode(&UserWorkspaces { workspaces, current }))
        }
    }
}

/// Answers `message` of the `conversations` plugin; a refusal says why in
/// the words the agent reads.
pub(crate) async fn answer(core: &Core, message: ToServer) -> Result<Value, String> {
    match message {
        ToServer::Author { conversation } => {
            let member = super::pools::runtime(core).index.member(conversation).await.map_err(words)?;
            Ok(encode(&member.map(|m| (m.number, m.description))))
        }
        ToServer::Numbered { conversation, number } => {
            Ok(encode(&super::pools::runtime(core).index.numbered(conversation, number).await.map_err(words)?))
        }
        ToServer::Post { post } => Ok(encode(&super::mail::post(core, *post).await?)),
        ToServer::Register { job, wake } => Ok(encode(&super::mail::register(core, job, *wake).await.map_err(words)?)),
        ToServer::Waiting { sender, guard } => {
            let scope = super::pools::runtime(core).index.reply_scope(sender).await.map_err(words)?;
            let asked = guard.as_ref().map(jush_plugin_subagents::index::ReplyAddress::read).transpose()?;
            Ok(encode(&scope.accepts(asked)))
        }
        ToServer::Prepare { from, to, text } => Ok(encode(&super::mail::prepare(core, from, to, text).await)),
        ToServer::PreparedAt { to, id } => Ok(encode(&super::mail::prepared_at(core, to, id).await.map_err(words)?)),
        ToServer::Reply { sender, guard, message } => {
            Ok(encode(&super::pools::runtime(core).reply(&sender, guard, &message).await?))
        }
        ToServer::List { query, project, archived, page } => {
            let scope = ListScope { archived, project: project.as_ref() };
            Ok(encode(&list(core, query, scope, page).await?))
        }
        ToServer::Peers { conversation } => {
            let pools = super::pools::pools(core);
            let list = ConversationList::of(core).store().locations();
            let peers = core.store().call(move |db, _| {
                let Some(mut roots) = pools.peer_roots(db, &conversation)? else { return Ok(None) };
                let more = roots.len().saturating_sub(INLINE_PEERS);
                roots.truncate(INLINE_PEERS);
                let mut names = list.titles(&roots.iter().collect::<Vec<_>>())?;
                let titles = roots.into_iter().map(|id| { let title = names.remove(&id); (id, title) }).collect();
                Ok(Some(ProjectPeers { titles, more }))
            }).await.map_err(words)?;
            Ok(encode(&peers))
        }
        ToServer::Projects {} => Ok(encode(&projects(core).await?)),
        ToServer::Rename { conversation, title } => {
            rename(core, &conversation, title).await.map_err(words)?;
            Ok(Value::Null)
        }
        ToServer::New { from, project, title, brief } => Ok(encode(&new(core, from, project, title, brief).await?)),
        ToServer::Cost { conversation } => {
            Ok(encode(&crate::conversation_cost::cost(core, conversation).await.map_err(words)?))
        }
        ToServer::Made { conversation } => {
            let projects = ConversationList::of(core).store().conversation_made(conversation.clone()).await.map_err(words)?;
            projects_changed(core, ProjectsChanged { projects, ..ProjectsChanged::default() });
            core.mark(Part::Conversation(conversation));
            core.mark(Part::ConversationOrder);
            Ok(Value::Null)
        }
        ToServer::Starting { conversation, message } => {
            Ok(encode(&starting(core, &conversation, message).await.map_err(words)?))
        }
        ToServer::MessageResult { conversation, child, message, end } => {
            Ok(encode(&core.saved_message_result(&conversation, child, message, end).await.map_err(words)?))
        }
        ToServer::Running { conversation, running, last_turn, asked_turn } => {
            super::pools::status(core, &conversation).await.map_err(words)?;
            super::suggested_replies::follow(core, &conversation, running, last_turn.as_ref(), asked_turn.is_some());
            if let Some((end, revision)) = asked_turn {
                mark_ended(core, &conversation, &end, revision).await.map_err(words)?;
            }
            if ConversationList::of(core).first_messages.borrow_mut().remove(&conversation) {
                remember_first_model(core, &conversation).await;
            }
            Ok(Value::Null)
        }
        ToServer::Moved { conversation, .. } => {
            let changed =
                ConversationList::of(core).store().conversation_moved(conversation.clone()).await.map_err(words)?;
            projects_changed(core, changed);
            core.mark(Part::Conversation(conversation));
            Ok(Value::Null)
        }
    }
}

fn words(error: impl ToString) -> String {
    error.to_string()
}

/// Work is about to start in `conversation`, by the user's message that says
/// `message` when one starts it: why it may not, none when it may. An
/// untitled conversation takes its title from the message. A conversation's
/// first message says what its user chose to start with, as a change of its
/// model does, once the conversation took it and runs.
async fn starting(core: &Core, conversation: &ConversationId, message: Option<String>) -> Result<Option<String>, StorageError> {
    if let Some(row) = ConversationList::of(core).store().conversation(conversation.clone()).await? {
        if row.archived() { return Ok(Some(ARCHIVED.to_owned())) }
        if row.member { return Ok(None) }
    }
    let Some(message) = message else {
        return Ok(None);
    };
    title_first_message(core, conversation, &message).await?;
    let first = core
        .agent()
        .tree(&root_of(conversation))
        .is_some_and(|tree| !tree.root().session().has_messages());
    if first {
        ConversationList::of(core).first_messages.borrow_mut().insert(conversation.clone());
    }
    Ok(None)
}

/// Remembers the model the first message of `conversation` was sent with. A
/// failure leaves the choice remembered before.
async fn remember_first_model(core: &Core, conversation: &ConversationId) {
    let remembered = match core.store().conversation(conversation.clone()).await {
        Ok(Some(record)) => remember_model_of(core, &record).await,
        Ok(None) => Ok(()),
        Err(error) => Err(error),
    };
    if let Err(error) = remembered {
        tracing::warn!(
            event = "starting_model.unremembered",
            %conversation,
            error = &error as &dyn std::error::Error,
            "a first message's model was not remembered"
        );
    }
}

/// A later output can already be on screen by the time this arrives.
/// Only mark the revision that proved the end.
async fn mark_ended(core: &Core, conversation: &ConversationId, end: &EndedTurn, revision: u64) -> Result<(), StorageError> {
    let failed = end.outcome == TurnOutcome::Failed;
    if ConversationList::of(core).store().mark_ended(conversation.clone(), revision, failed).await? {
        core.mark(Part::Conversation(conversation.clone()));
    }
    Ok(())
}

async fn list(core: &Core, query: Option<String>, scope: ListScope<'_>, page: u64) -> Result<ListedPage, String> {
    let mut capped = None;
    let found = if let Some(query) = query {
        let query = SearchText::try_from(query).map_err(words)?;
        let matching = found_entries(core, &query, scope).await.map_err(words)?;
        capped = (matching.len() >= RESULTS_MAX).then_some(RESULTS_MAX as u64);
        matching
    } else {
        entries(core, scope).await.map_err(words)?
    };
    let size = if scope.project.is_some() { found.len().max(1) } else { LISTED_PER_PAGE };
    let pages = found.len().div_ceil(size).max(1);
    let skipped = usize::try_from(page).unwrap_or(usize::MAX).saturating_sub(1).saturating_mul(size);
    let store = ConversationList::of(core).store();
    let mut names: HashMap<ProjectId, Option<String>> = HashMap::new();
    let workspaces = store.workspaces().await.map_err(words)?;
    let mut conversations = Vec::with_capacity(size);
    for entry in found.into_iter().skip(skipped).take(size) {
        let row = entry.row;
        let project = match row.project {
            Some(project) => match names.get(&project.id) {
                Some(name) => name.clone(),
                None => {
                    // An archived conversation's project may be deleted from
                    // the sidebar, and keeps its name.
                    let name = store.project(project.id.clone()).await.map_err(words)?.map(|project| project.name);
                    names.insert(project.id, name.clone());
                    name
                }
            },
            None => None,
        };
        conversations.push(ConversationRow {
            workspace: workspace_name(&workspaces, &row.workspace),
            project,
            status: core.conversation_status(&row.id).await,
            archived_at: row.archived_at,
            changed_at: entry.updated_at,
            title: row.title,
            id: row.id,
        });
    }
    Ok(ListedPage { conversations, pages: pages as u64, capped })
}

async fn projects(core: &Core) -> Result<Vec<ProjectRow>, String> {
    let store = ConversationList::of(core).store();
    let kept = store.projects().await.map_err(words)?;
    let workspaces = store.workspaces().await.map_err(words)?;
    let mut projects = Vec::with_capacity(kept.len());
    for project in kept {
        projects.push(ProjectRow {
            workspace: workspace_name(&workspaces, &project.workspace),
            device: core.device_name(&project.device).await,
            id: project.id.to_string(),
            name: project.name,
            directory: project.path,
        });
    }
    Ok(projects)
}

/// The name of the workspace `id` of `workspaces`, as Jush's commands say it.
fn workspace_name(workspaces: &[WorkspaceRecord], id: &WorkspaceId) -> String {
    workspaces
        .iter()
        .find(|workspace| workspace.id == *id)
        .map_or_else(|| id.to_string(), |workspace| workspace.shown_name().to_owned())
}

/// Creates a conversation of the user where `from` works, or in `project`,
/// titled `title`, or from `brief`, its first message to come.
async fn new(
    core: &Core,
    from: ConversationId,
    project: Option<ProjectId>,
    title: Option<String>,
    brief: String,
) -> Result<Created, String> {
    let list = ConversationList::of(core);
    let gone = "the starting conversation is gone";
    let row = list.store().conversation(from.clone()).await.map_err(words)?.ok_or(gone)?;
    let starting = core.store().conversation(from.clone()).await.map_err(words)?.ok_or(gone)?;
    let (workspace, target) = match project {
        Some(id) => {
            let project = list
                .store()
                .project(id.clone())
                .await
                .map_err(words)?
                .filter(|project| !project.deleted)
                .ok_or_else(|| format!("no project {id} (see `jush conversation projects`)"))?;
            let place = ListedTarget::Project { project_id: project.id };
            let target = core_target(core, &from, &project.workspace, Some(place)).await.map_err(words)?;
            (project.workspace, target)
        }
        // On the Cloud it shares the directory of the conversation that starts
        // it, as a Fork does.
        None => (row.workspace, starting.target.clone()),
    };
    let settings = core.store().agent_settings(from.clone()).await.map_err(words)?;
    let start = ConversationStart {
        target,
        model: starting.model,
        browser_profile: starting.browser_profile,
        system_prompt: settings.system_prompt,
        commands: settings.commands,
        plugin_versions: settings.plugin_versions,
        context_limit: starting.context_limit,
    };
    let id = ConversationId::try_from(uuid::Uuid::new_v4().to_string()).expect("a UUID is a conversation's id");
    let row = NewRow { workspace, title: title.clone(), pinned: false };
    let told = ToldPlugins { started_by: Some(from), ..ToldPlugins::default() };
    let created = with_row(core, &id, row, core.create_started(id.clone(), start, told)).await.map_err(words)?;
    match created.map_err(words)? {
        Creation::Created(_) => {}
        created => return Err(format!("the conversation was not created: {created:?}")),
    }
    if title.is_some() {
        return Ok(Created { conversation: id, title });
    }
    // The title is the brief's start until one is generated; a failed write
    // of it leaves the placeholder, as for any first message.
    if let Err(error) = title_first_message(core, &id, &brief).await {
        tracing::warn!(event = "conversation.title_failed", conversation = %id, %error, "a started conversation was not titled");
    }
    let title = list.store().conversation(id.clone()).await.ok().flatten().and_then(|row| row.title);
    Ok(Created { conversation: id, title })
}
