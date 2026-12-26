//! What the shard keeps of its conversations' project files
//! (`crates/backend-user-shard/src/conversation/workflows.rs`).
//!
//! The shard keeps four things, per device and directory:
//!
//! - the instruction files of each node's working directory;
//! - the workflows of each conversation's directory;
//! - each plugin's project search of it, and its home search of the
//!   device's home.
//!
//! The runner's file watch keeps them current through device access ([`Kept`]). An
//! agent's request takes what is held; only a directory's first search holds
//! it, for at most 5 seconds. The workflows a page shows are stored as each
//! search finds them (`device_workflows`), and the page reads what is stored at
//! once.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::{Rc, Weak};

use jush_agent_server::instructions::ProjectFile;
use jush_agent_store::Placement;
use jush_backend_database::Selection;
use jush_backend_database::conversation_index::ExecutionTarget;
use jush_backend_device_access::access::DeviceAccessError;
use jush_backend_device_access::conversation_of;
use jush_backend_device_access::kept::{Found, Kept, SearchError, Shown, Subscribe};
use jush_backend_page_sync::Part;
use jush_plugin_interface::{PluginId, WatchSubject};
use jush_runner_protocol::files::Subject;
use jush_shared_types::{NodeId, WorkflowChoice};
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use jush_web_api_protocol::workflows::{ConversationWorkflowList, ConversationWorkflows, KeptWorkflowList};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::instructions::search_instructions;
use super::workflows::{ProjectWorkflows, search_conversation_workflows};
use crate::shard::Shard;

pub(crate) struct ProjectFiles {
    /// The instruction files of each working directory.
    pub(crate) instructions: Kept<String, Rc<[ProjectFile]>>,
    /// The workflows of each conversation directory.
    pub(crate) workflows: Kept<String, Rc<ProjectWorkflows>>,
    /// What each plugin's searches found: of each conversation directory,
    /// and of each device's home, which the conversations on it share.
    pub(crate) plugins: Kept<(PluginId, Searched), Value>,
    /// The conversations about to open ([`Shard::keep_before_opening`]).
    opening: RefCell<HashSet<ConversationId>>,
}

/// A conversation about to open, which keeps what it reads as an open one does
/// while this lives; afterwards only if it opened.
pub(crate) struct KeptBeforeOpening<'a> {
    shard: &'a Shard,
    conversation: ConversationId,
}

impl Drop for KeptBeforeOpening<'_> {
    fn drop(&mut self) {
        let files = self.shard.project_files();
        files.opening.borrow_mut().remove(&self.conversation);
        if !self.shard.keeps_project_files(&self.conversation) {
            files.release(&self.conversation);
        }
    }
}

/// What a plugin's search reads on a conversation's primary device.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Searched {
    /// The conversation's project directory.
    Project(String),
    /// The device's home.
    Home,
}

impl ProjectFiles {
    pub(crate) fn new(shard: &Weak<Shard>) -> Self {
        let instructions = {
            let searcher = shard.clone();
            Kept::new(
                "instruction files",
                Box::new(move |conversation: ConversationId, device: DeviceId, cwd: String| {
                    let shard = searcher.clone();
                    Box::pin(async move {
                        let shard = shard.upgrade().ok_or_else(closing)?;
                        let found = search_instructions(&shard, &conversation, &device, &cwd, &CancellationToken::new()).await?;
                        Ok(found)
                    })
                }),
                subscribe(shard.clone()),
                None,
            )
        };
        let workflows = {
            let searcher = shard.clone();
            Kept::new(
                "workflows",
                Box::new(move |conversation: ConversationId, device: DeviceId, directory: String| {
                    let shard = searcher.clone();
                    Box::pin(async move {
                        let shard = shard.upgrade().ok_or_else(closing)?;
                        let found = search_conversation_workflows(&shard, &conversation, &device, &directory).await?;
                        Ok(Found {
                            watch: subjects(&found.watch),
                            value: Rc::new(found),
                        })
                    })
                }),
                subscribe(shard.clone()),
                Some(shown_workflows(shard.clone())),
            )
        };
        let plugins = {
            let searcher = shard.clone();
            Kept::new(
                "a plugin's search",
                Box::new(move |conversation, device: DeviceId, (plugin, searched): (PluginId, Searched)| {
                    let shard = searcher.clone();
                    Box::pin(async move {
                        let shard = shard.upgrade().ok_or_else(closing)?;
                        let paths = shard
                            .primary_device_paths(&conversation)
                            .await
                            .map_err(|error| SearchError::Failed(error.to_string()))?;
                        let plugins = shard.plugins();
                        let cancel = CancellationToken::new();
                        let found = match searched {
                            Searched::Project(directory) => {
                                plugins.project_search(&plugin, &conversation, &device, directory, paths, cancel).await
                            }
                            Searched::Home => {
                                // Known while the device's runner is connected;
                                // its coming online searches again.
                                let home = shard.devices().home(&device).ok_or(SearchError::NotRunning)?;
                                plugins.home_search(&plugin, &conversation, &device, home, paths, cancel).await
                            }
                        }
                        .map_err(|error| match error {
                            jush_plugin_interface::PluginError::Port {
                                refusal: jush_plugin_interface::PortRefusal::NotRunning,
                            } => SearchError::NotRunning,
                            error => SearchError::Failed(format!("{plugin}: {error}")),
                        })?;
                        // Turned off meanwhile: its switch forgets the entry.
                        let Some((found, watch)) = found else {
                            return Err(SearchError::Failed(format!("{plugin} is off")));
                        };
                        Ok(Found {
                            value: found,
                            watch: subjects(&watch),
                        })
                    })
                }),
                subscribe(shard.clone()),
                None,
            )
        };
        Self {
            instructions,
            workflows,
            plugins,
            opening: RefCell::default(),
        }
    }

    /// The device of `device` came online again.
    pub(crate) fn online(&self, device: &DeviceId) {
        self.instructions.online(device);
        self.workflows.online(device);
        self.plugins.online(device);
    }

    /// Drops every cached instruction, workflow, and plugin project search for
    /// `device` (such as when a device becomes restricted).
    pub(crate) fn clear_device(&self, device: &DeviceId) {
        self.instructions.clear_device(device);
        self.workflows.clear_device(device);
        self.plugins.clear_device(device);
    }

    /// The conversation's tree closed: it no longer keeps anything.
    pub(crate) fn release(&self, conversation: &ConversationId) {
        self.instructions.release(conversation);
        self.workflows.release(conversation);
        self.plugins.release(conversation);
    }
}

/// Where a conversation's project files are kept.
pub(crate) struct KeptAt {
    /// Its primary device's device; none for a Cloud not made yet.
    device: Option<DeviceId>,
    /// The directory it works in there.
    directory: String,
    /// Its project's directory, while it works in a linked worktree of the
    /// project's repository in place of it.
    project_directory: Option<String>,
    /// Whether it is in a project.
    in_project: bool,
    /// Whether its tree is loaded, or about to be.
    loaded: bool,
}

impl KeptAt {
    /// The directory whose workflows the conversation reads: its project's,
    /// or with `worktree` the worktree's it works in.
    fn workflows_directory(&self, worktree: bool) -> &str {
        match &self.project_directory {
            Some(project) if !worktree => project,
            _ => &self.directory,
        }
    }

    /// Whether it works in a linked worktree of its project.
    pub(crate) fn in_worktree(&self) -> bool {
        self.project_directory.is_some()
    }
}

impl Shard {
    /// Has the conversation `id` keep what it reads from now on, so that what
    /// it waited for before it opens is there when it does.
    pub(crate) fn keep_before_opening(&self, id: &ConversationId) -> KeptBeforeOpening<'_> {
        self.project_files().opening.borrow_mut().insert(id.clone());
        KeptBeforeOpening { shard: self, conversation: id.clone() }
    }

    /// Whether the conversation `id` keeps the project files it reads: its
    /// tree is loaded, or about to be.
    pub(crate) fn keeps_project_files(&self, id: &ConversationId) -> bool {
        self.agent().tree(&jush_backend_device_access::root_of(id)).is_some()
            || self.project_files().opening.borrow().contains(id)
    }

    /// Where the conversation `id`'s project files are kept, read without
    /// reaching its device.
    async fn kept_at(&self, id: &ConversationId) -> Result<KeptAt, DeviceAccessError> {
        let access = self.device_shard();
        let record = access.owned_conversation(id).await?;
        let target = access.resolve_target(&record).await?;
        let project_directory = match &record.target {
            Selection::Project { path, worktree: Some(_), .. } => Some(path.clone()),
            _ => None,
        };
        Ok(KeptAt {
            device: target.device().cloned(),
            directory: target.path().to_owned(),
            project_directory,
            in_project: matches!(target, ExecutionTarget::Project { .. }),
            loaded: self.keeps_project_files(id),
        })
    }

    /// The instruction files of the directory `placement` names, on its device
    /// or else the conversation `id`'s.
    pub(crate) async fn kept_instructions(&self, id: &ConversationId, placement: &Placement) -> Rc<[ProjectFile]> {
        let at = match self.kept_at(id).await {
            Ok(at) => at,
            Err(error) => {
                tracing::warn!(event = "project_instructions.read_failed", conversation = %id, %error, "the project's instruction files were not taken");
                return Rc::from([]);
            }
        };
        // A subagent's own device, or the conversation's.
        let device = match placement.device.as_deref().map(|device| DeviceId::try_from(device.to_owned())) {
            Some(Ok(device)) => device,
            Some(Err(_)) => return Rc::from([]),
            None => match at.device {
                Some(device) => device,
                None => return Rc::from([]),
            },
        };
        self.project_files()
            .instructions
            .get(id, &device, placement.directory.clone(), at.loaded)
            .await
            // A refusal is logged where the search met it.
            .ok()
            .flatten()
            .unwrap_or_else(|| Rc::from([]))
    }

    /// Whether the conversation `id` works in a linked worktree of its
    /// project's repository; not when it cannot be read.
    pub(crate) async fn works_in_worktree(&self, id: &ConversationId) -> bool {
        self.kept_at(id).await.is_ok_and(|at| at.in_worktree())
    }

    /// The workflows of the conversation `id`'s project's directory, or with
    /// `worktree` of the linked worktree it works in, or that no search of it
    /// is held, such as on a device that never ran; the refusal when the last
    /// search was refused or failed and nothing is held. A conversation in no
    /// worktree has its own directory's either way.
    pub(crate) async fn kept_workflows(&self, id: &ConversationId, worktree: bool) -> Result<KeptWorkflows, Rc<DeviceAccessError>> {
        let at = self.kept_at(id).await.map_err(Rc::new)?;
        let Some(device) = at.device.clone() else {
            return Ok(KeptWorkflows::None);
        };
        let found = self
            .project_files()
            .workflows
            .get(id, &device, at.workflows_directory(worktree).to_owned(), at.loaded)
            .await?;
        Ok(match found {
            Some(found) => KeptWorkflows::Found(found),
            None => KeptWorkflows::None,
        })
    }

    /// What `plugin`'s searches hold for the conversation of `root`, the
    /// project search's when `project` and the home search's when `home`,
    /// waited for together.
    ///
    /// The project search's is none outside a project, whatever its
    /// directory, which is then neither searched nor watched: a conversation
    /// working in the home folder would otherwise take another agent's own
    /// skills for a project's. A move into or out of a project releases what
    /// was kept, so the next request starts or skips the search. The home
    /// search's is of the home of its primary device, wherever on it the
    /// conversation works.
    pub(crate) async fn kept_plugin_searches(
        &self,
        plugin: &PluginId,
        root: &NodeId,
        project: bool,
        home: bool,
    ) -> (Option<Value>, Option<Value>) {
        let id = conversation_of(root);
        let at = match self.kept_at(&id).await {
            Ok(at) => at,
            Err(error) => {
                tracing::warn!(event = "project_search.read_failed", conversation = %id, %plugin, %error, "a plugin's searches were not taken");
                return (None, None);
            }
        };
        let Some(device) = at.device.clone() else {
            return (None, None);
        };
        let kept = &self.project_files().plugins;
        let held = |searched: Searched| {
            let key = (plugin.clone(), searched);
            let (id, device) = (&id, &device);
            async move {
                // A refusal is logged where the search met it.
                kept.get(id, device, key, at.loaded).await.ok().flatten()
            }
        };
        let project = async {
            match (project && at.in_project).then(|| at.directory.clone()) {
                Some(directory) => held(Searched::Project(directory)).await,
                None => None,
            }
        };
        let home = async {
            match home {
                true => held(Searched::Home).await,
                false => None,
            }
        };
        futures_util::join!(project, home)
    }
}

impl Shard {
    /// The Workflow menu's list for the conversation `id` as its metadata
    /// carries it, as the backend stored it, at once, under its revision:
    /// unknown before its first read; the refusal when the last search was
    /// refused or failed and nothing was ever stored. A loaded conversation
    /// keeps it current, which announces each change in its metadata.
    pub async fn conversation_workflows(&self, id: &ConversationId) -> ConversationWorkflowList {
        let refused = |error: &DeviceAccessError| {
            let (code, status) = error.code();
            ConversationWorkflowList {
                revision: 0,
                list: KeptWorkflowList::Refused {
                    code,
                    status,
                    message: error.to_string(),
                },
                worktree: None,
            }
        };
        let at = match self.kept_at(id).await {
            Ok(at) => at,
            Err(error) => return refused(&error),
        };
        let unknown = ConversationWorkflowList {
            revision: 0,
            list: KeptWorkflowList::Unknown,
            worktree: None,
        };
        let Some(device) = at.device.clone() else {
            return unknown;
        };
        let project = self.stored_workflows(id, &device, at.workflows_directory(false), at.loaded).await;
        if !at.in_worktree() {
            return project;
        }
        // The worktree's, beside the project's while the two differ by what
        // their files say, which the menu's list does not hold whole. Never
        // waiting for the device: by the searches held now, or until both are,
        // by the stored menus, and a first search that finds something is
        // announced.
        let worktree = self.stored_workflows(id, &device, at.workflows_directory(true), at.loaded).await;
        let kept = &self.project_files().workflows;
        let differs = match (&project.list, &worktree.list) {
            (KeptWorkflowList::Read { list: project_menu, .. }, KeptWorkflowList::Read { list: own_menu, .. }) => {
                match (
                    kept.held(&device, at.workflows_directory(false).to_owned()),
                    kept.held(&device, at.workflows_directory(true).to_owned()),
                ) {
                    (Some(project), Some(own)) => !project.offers_same(&own),
                    _ => !menus_offer_same(project_menu, own_menu),
                }
            }
            _ => false,
        };
        ConversationWorkflowList {
            revision: project.revision + worktree.revision,
            list: project.list,
            worktree: differs.then_some(worktree.list),
        }
    }

    /// The workflows the backend stored of `directory` on `device` for the
    /// conversation `id`, kept current while its tree is `loaded`.
    async fn stored_workflows(&self, id: &ConversationId, device: &DeviceId, directory: &str, loaded: bool) -> ConversationWorkflowList {
        let refused = |error: &DeviceAccessError| {
            let (code, status) = error.code();
            ConversationWorkflowList {
                revision: 0,
                list: KeptWorkflowList::Refused {
                    code,
                    status,
                    message: error.to_string(),
                },
                worktree: None,
            }
        };
        if self
            .services()
            .control
            .device(device.clone())
            .await
            .ok()
            .flatten()
            .is_some_and(|record| record.restricted)
        {
            return ConversationWorkflowList {
                revision: 0,
                list: KeptWorkflowList::Read {
                    list: ConversationWorkflows {
                        directory: None,
                        unavailable: None,
                        workflows: Vec::new(),
                    },
                    read_at: self.services().clock.now(),
                },
                worktree: None,
            };
        }
        let kept = &self.project_files().workflows;
        if loaded {
            kept.keep(id, device, directory.to_owned());
        }
        match self.services().control.device_workflows(device.clone(), directory.to_owned()).await {
            Ok(Some(stored)) => ConversationWorkflowList {
                revision: stored.revision,
                list: KeptWorkflowList::Read {
                    list: stored.list,
                    read_at: stored.read_at,
                },
                worktree: None,
            },
            Ok(None) => match kept.refused(device, directory.to_owned()) {
                Some(error) => refused(&*error),
                None => ConversationWorkflowList {
                    revision: 0,
                    list: KeptWorkflowList::Unknown,
                    worktree: None,
                },
            },
            Err(error) => refused(&DeviceAccessError::from(error)),
        }
    }

    /// The board schema of `choice` as already held in memory or stored in
    /// `device_workflows`, never waiting on or waking a device. When the
    /// conversation's tree is loaded, keeps its workflows watched so live
    /// edits announce `Part::Metadata`.
    pub(crate) async fn cached_workflow_board(
        &self,
        id: &ConversationId,
        choice: &WorkflowChoice,
    ) -> WorkflowBoardLookup {
        let WorkflowChoice::Workflow { id: wf_id, worktree } = choice else {
            return WorkflowBoardLookup::Disabled;
        };
        let Ok(at) = self.kept_at(id).await else {
            return WorkflowBoardLookup::Unavailable(
                "conversation device information is unavailable".to_owned(),
            );
        };
        let Some(device) = at.device.clone() else {
            return WorkflowBoardLookup::Unavailable(
                "this conversation has no device".to_owned(),
            );
        };
        if self
            .services()
            .control
            .device(device.clone())
            .await
            .ok()
            .flatten()
            .is_some_and(|record| record.restricted)
        {
            return WorkflowBoardLookup::Disabled;
        }
        let directory = at.workflows_directory(*worktree).to_owned();
        let kept = &self.project_files().workflows;
        if at.loaded {
            kept.keep(id, &device, directory.clone());
        }
        if let Some(found) = kept.held(&device, directory.clone()) {
            return match found.board_schema(wf_id) {
                Ok(Some(schema)) => WorkflowBoardLookup::Enabled(schema),
                Ok(None) => WorkflowBoardLookup::Disabled,
                Err(reason) => WorkflowBoardLookup::Unavailable(reason),
            };
        }
        let stored = match self
            .services()
            .control
            .device_workflows(device, directory)
            .await
        {
            Ok(Some(stored)) => stored,
            Ok(None) => {
                return WorkflowBoardLookup::Unavailable(
                    "workflow list has not been read from the device yet".to_owned(),
                );
            }
            Err(error) => return WorkflowBoardLookup::Unavailable(error.to_string()),
        };
        if let Some(reason) = stored.list.unavailable {
            return WorkflowBoardLookup::Unavailable(reason);
        }
        let Some(workflow) = stored
            .list
            .workflows
            .into_iter()
            .find(|workflow| workflow.id == *wf_id)
        else {
            return WorkflowBoardLookup::Unavailable(
                "it is no longer in the project's .jush/workflows/".to_owned(),
            );
        };
        if let Some(reason) = workflow.unavailable {
            return WorkflowBoardLookup::Unavailable(reason);
        }
        match workflow.board {
            Some(schema) => WorkflowBoardLookup::Enabled(schema),
            None => WorkflowBoardLookup::Disabled,
        }
    }
}

/// Resolution of a conversation workflow's task board configuration.
pub(crate) enum WorkflowBoardLookup {
    Enabled(jush_shared_types::BoardSchema),
    Disabled,
    Unavailable(String),
}

/// Whether two stored menus offer the same workflows by what a menu holds:
/// the same ids, names, profiles and board schemas, each usable or not,
/// wherever their files are. What the files say beyond it is compared once both
/// searches are held.
fn menus_offer_same(project: &ConversationWorkflows, own: &ConversationWorkflows) -> bool {
    let offered = |menu: &ConversationWorkflows| {
        menu.workflows
            .iter()
            .map(|workflow| {
                (
                    workflow.id.clone(),
                    workflow.name.clone(),
                    workflow.profiles.clone(),
                    workflow.pool,
                    workflow.board.clone(),
                    workflow.unavailable.is_some(),
                )
            })
            .collect::<Vec<_>>()
    };
    project.unavailable.is_some() == own.unavailable.is_some() && offered(project) == offered(own)
}

/// Stores each search of a directory's workflows in the menu's form, and
/// announces a changed one in the metadata of the conversations that use it.
fn shown_workflows(shard: Weak<Shard>) -> Shown<String, Rc<ProjectWorkflows>> {
    let announcer = shard.clone();
    Shown {
        store: Box::new(move |device: DeviceId, directory: String, found: &Rc<ProjectWorkflows>| {
            let shard = shard.clone();
            let list = found.menu();
            Box::pin(async move {
                let shard = shard.upgrade().ok_or("the backend is shutting down")?;
                shard
                    .services()
                    .control
                    .keep_device_workflows(device, directory, list)
                    .await
                    .map_err(|error| error.to_string())
            })
        }),
        announce: Box::new(move |conversations| {
            if let Some(shard) = announcer.upgrade() {
                shard.mark(Part::Projects);
                for conversation in conversations {
                    shard.mark(Part::Metadata(conversation.clone()));
                    let shard_ref = shard.this();
                    let agent = shard.agent().clone();
                    let conv_id = conversation.clone();
                    let root = jush_backend_device_access::root_of(&conv_id);
                    shard.tasks().spawn_local(async move {
                        if let Err(error) = agent.adopt_tree_commands(&root).await {
                            tracing::error!(
                                event = "subagent_commands.workflows_watch_refresh_failed",
                                conversation = %root,
                                %error,
                                "the open conversation could not refresh its commands after a workflow change"
                            );
                        }
                        shard_ref.refresh_live_subagent_profiles(&conv_id).await;
                    });
                }
            }
        }),
    }
}

/// What the shard holds of a conversation's workflows.
pub(crate) enum KeptWorkflows {
    /// What the last search found.
    Found(Rc<ProjectWorkflows>),
    /// No search of the conversation's working directory is held: its device
    /// is not running, or the first search has not finished.
    None,
}

/// What a search names to watch, as the runner subscribes to it.
fn subjects(watch: &[WatchSubject]) -> Vec<Subject> {
    watch
        .iter()
        .map(|subject| Subject {
            kind: subject.kind,
            path: subject.path.clone(),
            suffix: subject.suffix.clone(),
        })
        .collect()
}

/// Subscriptions on a device the conversation works on, its primary one or a
/// live subagent's, through its device access.
fn subscribe(shard: Weak<Shard>) -> Subscribe {
    Box::new(move |conversation, device| {
        let shard = shard.clone();
        Box::pin(async move {
            let shard = shard.upgrade().ok_or_else(closing)?;
            let watching = shard
                .device_shard()
                .watch_files(&conversation, &device, &CancellationToken::new())
                .await?;
            Ok(watching)
        })
    })
}

fn closing() -> SearchError {
    SearchError::Failed("the backend is shutting down".to_owned())
}

