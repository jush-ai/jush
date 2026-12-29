//! What the Workflow menu and the task board show, and the user's picks.
//!
//! The page never waits for a device: it shows the workflows a directory last
//! had, which each search stores, and hears of a search that found something
//! else. Only a new conversation's directory that no search has read yet is
//! read as the page asks.

use std::cell::RefCell;
use std::collections::HashMap;

use garde::Validate as _;
use jush_conversation_list_protocol::{ListedProject, listed};
use jush_plugin_interface::{PluginError, PluginPort, PortFailure, PortRefusal, Reply, Scope, WatchSubject};
use jush_device_paths::DevicePaths;
use jush_shared_types::{Clock as _, SystemClock, Timestamp};
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::ids::{ConversationId, DeviceId, ProjectId};
use serde_json::Value;

use crate::board::{BoardSchema, ConversationBoard};
use crate::protocol::{KeptWorkflowList, ListWorkflows, ListedWorkflows, SortBoard, WorkflowChoice, WorkflowsState};
use crate::search::{Found, NoDirectory, Workflows, coming_back, search, starting};
use crate::store::{KeptBoard, KeptList, Store};

pub(crate) fn now() -> Timestamp {
    SystemClock.now()
}

/// Refuses a choice that names no workflow file.
pub(crate) fn checked(choice: WorkflowChoice) -> Result<WorkflowChoice, PluginError> {
    choice.validate().map_err(|report| PluginError::Usage { message: format!("the workflow {}", report.to_string().trim()) })?;
    Ok(choice)
}

/// Where a conversation works.
pub(crate) struct Place {
    /// Its main agent's directory.
    directory: String,
    /// The project it is in; none outside projects.
    project: Option<ListedProject>,
}

impl Place {
    /// The project's own directory, when the conversation works in a linked
    /// worktree of it.
    pub(crate) fn worktree_of(&self) -> Option<&str> {
        self.project.as_ref().filter(|project| project.worktree).map(|project| project.directory.as_str())
    }

    fn project_id(&self) -> Option<&ProjectId> {
        self.project.as_ref().map(|project| &project.id)
    }
}

pub(crate) async fn place(port: &PluginPort, conversation: &ConversationId) -> Result<Place, PluginError> {
    let gone = || PluginError::failed("the conversation is gone");
    let facts = port.conversation(conversation.clone()).await?.ok_or_else(gone)?;
    let project = listed(port, conversation).await?.ok_or_else(gone)?.project;
    Ok(Place { directory: facts.directory, project })
}

/// The directories' lists of one user, as the searches store them.
#[derive(Default)]
pub(crate) struct Lists {
    /// Why the last search of a directory failed, on each device, until one
    /// answers: a page shows it while no list is stored.
    refused: RefCell<HashMap<(DeviceId, String), KeptWorkflowList>>,
}

impl Lists {
    /// Searches `directory` on the port's device and stores its list, read as
    /// the search began.
    async fn read(
        &self,
        store: &Store,
        port: &PluginPort,
        device: &DeviceId,
        paths: DevicePaths,
        directory: &str,
    ) -> Result<Result<(Workflows, KeptList, Vec<WatchSubject>), NoDirectory>, PluginError> {
        let place = (device.clone(), directory.to_owned());
        let read_at = now();
        let (found, watch) = match search(port, paths, directory).await {
            Ok(Ok(found)) => found,
            Ok(Err(NoDirectory)) => {
                self.refused.borrow_mut().remove(&place);
                return Ok(Err(NoDirectory));
            }
            Err(failure) => {
                if let Some(refused) = refusal(&failure) {
                    self.refused.borrow_mut().insert(place, refused);
                }
                return Err(failure.into());
            }
        };
        self.refused.borrow_mut().remove(&place);
        let kept = KeptList { list: found.menu(), read_at, digest: found.digest() };
        store.keep_list(port, device, directory, &kept).await?;
        Ok(Ok((found, kept, watch)))
    }

    /// Answers the core's search of the directory a conversation works in,
    /// `project` its project's when it is a linked worktree of it. A
    /// directory that is gone has no workflows, and is watched for coming
    /// back.
    pub(crate) async fn search(
        &self,
        store: &Store,
        port: &PluginPort,
        paths: DevicePaths,
        directory: String,
        project: Option<String>,
    ) -> Result<Reply, PluginError> {
        let device = port.device().await?.ok_or_else(|| PluginError::failed("the search has no device"))?;
        let device = &device;
        let read = async |directory: String| -> Result<_, PluginError> {
            let read_at = now();
            Ok(match self.read(store, port, device, paths, &directory).await? {
                Ok((found, _, watch)) => (found, watch),
                Err(NoDirectory) => {
                    let none = Workflows::default();
                    let kept = KeptList { list: none.menu(), read_at, digest: none.digest() };
                    store.keep_list(port, device, &directory, &kept).await?;
                    (none, coming_back(directory))
                }
            })
        };
        let (own, mut watch) = read(directory).await?;
        let found = match project {
            None => Found { project: own, worktree: None },
            Some(project) => {
                let (project, watched) = read(project).await?;
                watch.extend(watched);
                let differs = project.digest() != own.digest();
                Found { project, worktree: differs.then_some(own) }
            }
        };
        Ok(Reply::Search { found: serde_json::to_value(found).expect("what a search found encodes as JSON"), watch })
    }

    /// What is stored of `directory` on `device`, or why its last search
    /// failed.
    async fn kept(
        &self,
        store: &Store,
        port: &PluginPort,
        device: &DeviceId,
        directory: &str,
    ) -> Result<(KeptWorkflowList, Option<KeptList>), PluginError> {
        if let Some(kept) = store.list(port, device, directory).await? {
            return Ok((KeptWorkflowList::Read { list: kept.list.clone(), read_at: kept.read_at }, Some(kept)));
        }
        let refused = self.refused.borrow().get(&(device.clone(), directory.to_owned())).cloned();
        Ok((refused.unwrap_or(KeptWorkflowList::Unknown), None))
    }

    /// The page's state of `conversation`.
    pub(crate) async fn state(
        &self,
        store: &Store,
        port: &PluginPort,
        conversation: &ConversationId,
    ) -> Result<WorkflowsState, PluginError> {
        let mut kept = store.conversation(port, conversation).await?;
        let place = place(port, conversation).await?;
        let Some(device) = port.device().await? else {
            let board = board(None, kept.take_board());
            return Ok(WorkflowsState { choice: kept.choice, list: KeptWorkflowList::Unknown, worktree: None, board });
        };
        let project = place.worktree_of().unwrap_or(&place.directory);
        let (list, project_list) = self.kept(store, port, &device, project).await?;
        let mut worktree = None;
        let mut own_list = None;
        if place.worktree_of().is_some() {
            let (list, own) = self.kept(store, port, &device, &place.directory).await?;
            let same = match (&project_list, &own) {
                (Some(project), Some(own)) => project.offers_same(own),
                _ => false,
            };
            if !same {
                worktree = Some(list);
                own_list = own;
            }
        }
        let schema = match &kept.choice {
            WorkflowChoice::Workflow { id, worktree: true } if worktree.is_some() => schema_in(own_list.as_ref(), id),
            WorkflowChoice::Workflow { id, .. } => schema_in(project_list.as_ref(), id),
            WorkflowChoice::Default | WorkflowChoice::None => None,
        };
        let rows = store.board(port, conversation, &mut kept, schema.is_some()).await?;
        let board = board(schema, rows);
        Ok(WorkflowsState { choice: kept.choice, list, worktree, board })
    }

    /// `list`: the workflows of a new conversation's directory on `device`,
    /// what is stored of them at once, else read now, which wakes nothing.
    pub(crate) async fn new_conversation(
        &self,
        store: &Store,
        port: &PluginPort,
        device: &DeviceId,
        ListWorkflows { directory, chosen, refresh }: ListWorkflows,
    ) -> Result<ListedWorkflows, PluginError> {
        let directory = directory.as_str();
        let list = match if refresh { None } else { store.list(port, device, directory).await? } {
            Some(kept) => Ok(kept),
            None => self.first(store, port, device, directory).await?,
        };
        Ok(match list {
            Ok(KeptList { list, read_at, .. }) => ListedWorkflows {
                starting: chosen.map(|id| starting(WorkflowChoice::Workflow { id, worktree: false }, &list)),
                list: KeptWorkflowList::Read { list, read_at },
            },
            // Nothing says that the directory does not have it.
            Err(refused) => ListedWorkflows {
                list: refused,
                starting: chosen.map(|id| WorkflowChoice::Workflow { id, worktree: false }),
            },
        })
    }

    /// The list of `directory`, which nothing is stored of, read now; or why
    /// it cannot be.
    async fn first(
        &self,
        store: &Store,
        port: &PluginPort,
        device: &DeviceId,
        directory: &str,
    ) -> Result<Result<KeptList, KeptWorkflowList>, PluginError> {
        let Some(paths) = port.describe_device(device.clone()).await?.paths else {
            return Ok(Err(offline()));
        };
        match self.read(store, port, device, paths, directory).await {
            Ok(Ok((_, kept, _))) => Ok(Ok(kept)),
            Ok(Err(NoDirectory)) => Ok(Err(KeptWorkflowList::Refused {
                code: ErrorCode::FsNotFound,
                status: 404,
                message: "No such directory on the device".to_owned(),
            })),
            Err(PluginError::Port { refusal: PortRefusal::NotRunning }) => Ok(Err(offline())),
            Err(error) => match self.refused.borrow().get(&(device.clone(), directory.to_owned())) {
                Some(refused) => Ok(Err(refused.clone())),
                None => Err(error),
            },
        }
    }

    /// What `conversation`, just created with `choice`, starts with: a
    /// workflow its directory does not have is No Subagents. The choice
    /// stays while nothing says so.
    async fn starting_in(
        &self,
        store: &Store,
        port: &PluginPort,
        directory: &str,
        choice: WorkflowChoice,
    ) -> Result<WorkflowChoice, PluginError> {
        let Some(device) = port.device().await? else {
            return Ok(choice);
        };
        let kept = match store.list(port, &device, directory).await? {
            Some(kept) => Some(kept),
            None => self.first(store, port, &device, directory).await?.ok(),
        };
        Ok(kept.map_or(choice.clone(), |kept| starting(choice, &kept.list)))
    }

    /// Gives `conversation`, just created, its choice: the one its creation
    /// names in `options`, else that of `started_by`, whose agent created it,
    /// else the user's last in its place.
    pub(crate) async fn created(
        &self,
        store: &Store,
        port: &PluginPort,
        conversation: &ConversationId,
        options: Option<Value>,
        started_by: Option<ConversationId>,
    ) -> Result<(), PluginError> {
        let place = place(port, conversation).await?;
        // Before it exists, a conversation's menu lists its directory's
        // workflows, so in a linked worktree its choice is the worktree's
        // file.
        let of_directory = |choice| match choice {
            WorkflowChoice::Workflow { id, .. } => {
                WorkflowChoice::Workflow { id, worktree: place.worktree_of().is_some() }
            }
            choice => choice,
        };
        let inherited = options.is_none();
        let choice = if let Some(options) = options {
            let crate::protocol::WorkflowOptions { choice } = serde_json::from_value(options)
                .map_err(|error| PluginError::Usage { message: format!("the options do not read: {error}") })?;
            of_directory(checked(choice)?)
        } else if let Some(from) = started_by {
            let choice = store.conversation(port, &from).await?.choice;
            let from = listed(port, &from).await?.and_then(|facts| facts.project).map(|project| project.id);
            match choice {
                // A workflow is a file of its project: another project's
                // conversation takes the user's settings instead, unless
                // subagents were off.
                WorkflowChoice::Workflow { .. } if place.project.is_some() && place.project_id() != from.as_ref() => {
                    WorkflowChoice::Default
                }
                choice => choice,
            }
        } else {
            let last = store.last_choices(port).await?;
            let project = place.project_id().and_then(|project| last.projects.get(project).cloned());
            let choice = project.or(last.outside).unwrap_or(WorkflowChoice::None);
            match choice {
                WorkflowChoice::Workflow { .. } => {
                    of_directory(self.starting_in(store, port, &place.directory, choice).await?)
                }
                choice => choice,
            }
        };
        store.initial(port, conversation, choice, inherited).await?;
        Ok(())
    }
}

/// Who picks a conversation's workflow.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Picker {
    User,
    /// The main agent, which leaves No Subagents, the user's choice, alone.
    Agent(String),
}

/// Makes `choice` the conversation's, and once its agents' commands follow,
/// answers whether `picker` could. An agent's own pick is not the user's last.
pub(crate) async fn choose(
    store: &Store,
    port: &PluginPort,
    conversation: &ConversationId,
    choice: WorkflowChoice,
    picker: Picker,
) -> Result<bool, PluginError> {
    let view = crate::binding::view(port, conversation).await?;
    if view.member.is_some() || matches!(view.owner, crate::binding::Owner::Project(_)) {
        return Err(PluginError::failed("only the user can change a project's worker pool in the Workflow menu"));
    }
    let job = match picker { Picker::Agent(job) => Some(job), Picker::User => None };
    let user = job.is_none();
    let (chosen, changed) = store
        .change_bound(port, conversation, Some(&view.owner), job, |kept| {
            let may = user || kept.choice != WorkflowChoice::None || choice == WorkflowChoice::None;
            if may {
                kept.choice = choice;
            }
            may
        })
        .await?;
    if changed {
        port.subagents_changed().await?;
    }
    Ok(chosen)
}

/// `choose`: the user picks `choice` in the conversation's menu.
pub(crate) async fn user_chooses(
    store: &Store,
    port: &PluginPort,
    conversation: &ConversationId,
    choice: WorkflowChoice,
) -> Result<(), PluginError> {
    let choice = checked(choice)?;
    let facts = listed(port, conversation).await?.ok_or_else(|| PluginError::failed("the conversation is gone"))?;
    if facts.archived {
        return Err(PluginError::Refused {
            reason: "conversation_archived".to_owned(),
            message: "The conversation is archived".to_owned(),
        });
    }
    choose(store, port, conversation, choice.clone(), Picker::User).await?;
    remember(store, port, facts.project.map(|project| project.id), choice).await?;
    Ok(())
}

/// A board gets a record with its first row. Sorting and clearing rows
/// leave that record and its schema in place, even while the workflow is away.
pub(crate) async fn sort_board(
    store: &Store, port: &PluginPort, conversation: &ConversationId, change: SortBoard,
) -> Result<(), PluginError> {
    change.validate().map_err(|report| crate::refused(report.to_string()))?;
    let view = crate::binding::view(port, conversation).await?;
    store.update_board(port, conversation, &view.owner, &change.choice, None, |board| {
        if let Some(board) = board { board.sort = change.sort }
    }).await
}

/// `remember`: the choice the next conversation in `project` starts with.
pub(crate) async fn remember(
    store: &Store,
    port: &PluginPort,
    project: Option<ProjectId>,
    choice: WorkflowChoice,
) -> Result<(), PluginError> {
    if store.remember(port, project, checked(choice)?).await? {
        port.changed(Scope::User).await?;
    }
    Ok(())
}

/// The board of a conversation whose workflow has `schema`, or none: its
/// rows under the workflow's columns, or its own earlier rows under
/// the columns they were written with.
pub(crate) fn board(schema: Option<BoardSchema>, kept: Option<KeptBoard>) -> Option<ConversationBoard> {
    let enabled = schema.is_some();
    let (schema, rows, sort) = match (schema, kept) {
        (Some(schema), Some(kept)) => (schema, kept.rows, kept.sort),
        (Some(schema), None) => (schema, Vec::new(), None),
        (None, Some(kept)) if !kept.rows.is_empty() => (kept.schema, kept.rows, kept.sort),
        (None, _) => return None,
    };
    let BoardSchema { title, built_in, columns } = schema;
    Some(ConversationBoard { enabled, built_in, title, columns, rows, sort })
}

fn schema_in(kept: Option<&KeptList>, id: &str) -> Option<BoardSchema> {
    kept?.list.workflows.iter().find(|workflow| workflow.id == id)?.board.clone()
}

fn offline() -> KeptWorkflowList {
    KeptWorkflowList::Refused {
        code: ErrorCode::DeviceOffline,
        status: 409,
        message: "The device is offline".to_owned(),
    }
}

/// What a page is told of a search that failed; none for a device that does
/// not run, whose coming online searches again.
fn refusal(failure: &PortFailure) -> Option<KeptWorkflowList> {
    match failure {
        PortFailure::Refused(PortRefusal::Device { code, status, message }) => {
            Some(KeptWorkflowList::Refused { code: *code, status: *status, message: message.clone() })
        }
        _ => None,
    }
}
