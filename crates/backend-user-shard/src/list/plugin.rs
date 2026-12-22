//! What the server answers its plugins of the user's list.
//!
//! Any of them asks how the list shows a conversation, or the workspaces
//! ([`ListAsk`]). The `conversations` plugin asks for the list and its
//! changes for the agents, and passes on what the core tells it of a
//! conversation ([`ToServer`]): the title, the unread mark, the suggested
//! replies and the conversation's project follow from that.

use std::collections::HashMap;

use jush_backend_conversation_list::conversations::{AskedEnd, NewRow};
use jush_backend_conversation_list::projects::ProjectsChanged;
use jush_backend_conversation_list::workspaces::WorkspaceRecord;
use jush_conversation_list_protocol::{ListAsk, ListedFacts, ListedProject, UserWorkspaces, WorkspaceName, encode};
use jush_core::Core;
use jush_core::conversation::creation::ToldPlugins;
use jush_core_device_access::root_of;
use jush_core_store::Selection;
use jush_core_store::StorageError;
use jush_core_store::conversation_index::{ConversationRecord, ConversationStart, Creation};
use jush_core_sync::Part;
use jush_plugin_conversations::protocol::{ConversationRow, Created, ListedPage, ProjectRow, ToServer};
use jush_plugin_interface::EndedTurn;
use jush_web_api_protocol::conversations::{ConversationTarget, TurnOutcome};
use jush_web_api_protocol::devices::DeviceKind;
use jush_web_api_protocol::ids::{ConversationId, ProjectId, WorkspaceId};
use jush_web_api_protocol::listed::ListedTarget;
use jush_web_api_protocol::search::{RESULTS_MAX, SearchText};
use serde_json::Value;

use super::conversations::{core_target, rename, with_row};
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
        ToServer::List { query, archived, page } => Ok(encode(&list(core, query, archived, page).await?)),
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
        ToServer::Running { conversation, running, last_turn, asked_turn } => {
            super::suggested_replies::follow(core, &conversation, running, last_turn.as_ref(), asked_turn.is_some());
            if let Some(end) = asked_turn {
                keep_asked_end(core, &conversation, &end).await.map_err(words)?;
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
    if ConversationList::of(core).store().archived(conversation.clone()).await? == Some(true) {
        return Ok(Some(ARCHIVED.to_owned()));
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

/// Keeps `end`, the end of a turn the user asked for and has yet to see, at
/// the revision of the conversation's output now, which its row shows as
/// unread until the user reads that far.
async fn keep_asked_end(core: &Core, conversation: &ConversationId, end: &EndedTurn) -> Result<(), StorageError> {
    let end = AskedEnd {
        revision: core.summary_facts(conversation).await.revision,
        failed: end.outcome == TurnOutcome::Failed,
    };
    if ConversationList::of(core).store().keep_asked_end(conversation.clone(), end).await? {
        core.mark(Part::Conversation(conversation.clone()));
    }
    Ok(())
}

async fn list(core: &Core, query: Option<String>, archived: bool, page: u64) -> Result<ListedPage, String> {
    let scope = if archived { ListScope::Archived } else { ListScope::All };
    // Whether the app's Search stopped at its most: more may match.
    let mut capped = None;
    let mut found = entries(core, scope).await.map_err(words)?;
    if let Some(query) = query {
        let query = SearchText::try_from(query).map_err(words)?;
        let matching = found_entries(core, &query, scope).await.map_err(words)?;
        capped = (matching.len() >= RESULTS_MAX).then_some(RESULTS_MAX as u64);
        // They stay in the list's order, without the title matches first.
        found.retain(|entry| matching.iter().any(|kept| kept.row.id == entry.row.id));
    }
    let pages = found.len().div_ceil(LISTED_PER_PAGE).max(1);
    let skipped = usize::try_from(page).unwrap_or(usize::MAX).saturating_sub(1).saturating_mul(LISTED_PER_PAGE);
    let store = ConversationList::of(core).store();
    let mut names: HashMap<ProjectId, Option<String>> = HashMap::new();
    let workspaces = store.workspaces().await.map_err(words)?;
    let mut conversations = Vec::with_capacity(LISTED_PER_PAGE);
    for entry in found.into_iter().skip(skipped).take(LISTED_PER_PAGE) {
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
            let target = core_target(core, &project.workspace, ListedTarget::Project { project_id: id }).await.map_err(words)?;
            (project.workspace, target)
        }
        None => (row.workspace, place_of(core, &starting).await?),
    };
    let start = ConversationStart {
        target,
        model: starting.model,
        browser_profile: starting.browser_profile,
        system_prompt: starting.system_prompt,
        commands: starting.commands,
        plugin_versions: starting.plugin_versions,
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

/// Where `starting` works, as a new conversation is to start there: its
/// device and directory, and on the Cloud its own directory, as a Fork keeps
/// it.
async fn place_of(core: &Core, starting: &ConversationRecord) -> Result<ConversationTarget, String> {
    let resolved = core.device_core().resolve_target(starting).await.map_err(words)?;
    Ok(match &starting.target {
        Selection::Cloud { path: None } => ConversationTarget::Cloud {
            path: Some(resolved.path().to_owned()),
        },
        selection => match selection.shown(&resolved) {
            // A project on the Cloud is a directory of the Cloud's.
            ConversationTarget::Device { device_id, path }
                if core
                    .store()
                    .device(device_id.clone())
                    .await
                    .map_err(words)?
                    .is_some_and(|device| device.kind == DeviceKind::Managed) =>
            {
                ConversationTarget::Cloud { path: Some(path) }
            }
            target => target,
        },
    })
}
