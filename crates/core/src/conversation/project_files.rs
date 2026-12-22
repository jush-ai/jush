//! What the core keeps of its conversations' project files: what each plugin's
//! searches found, per device and directory, of each conversation's project, of
//! the directories its agents work in, and of the device's home.
//!
//! The runner's file watch keeps them current through device access ([`Kept`]). An
//! agent's request takes what is held; only a directory's first search holds
//! it, for at most 5 seconds. A page never waits for a search: it shows what
//! the plugin has of the last one, and a search that finds something else
//! marks the plugin's state of each conversation that uses it changed.

use std::rc::{Rc, Weak};

use jush_agent_store::Placement;
use jush_core_store::Selection;
use jush_core_store::conversation_index::ExecutionTarget;
use jush_core_device_access::access::DeviceAccessError;
use jush_core_device_access::conversation_of;
use jush_core_device_access::kept::{Found, Kept, SearchError, Subscribe};
use jush_plugin_host::{Found as PluginFound, Searches};
use jush_plugin_interface::{PluginId, WatchSubject};
use jush_runner_protocol::files::Subject;
use jush_shared_types::NodeId;
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::Core;

pub(crate) struct ProjectFiles {
    /// What each plugin's searches found: of each conversation directory, of
    /// each directory an agent works in, and of each device's home, which
    /// the conversations on it share.
    pub(crate) plugins: Kept<(PluginId, Searched), Value>,
}

/// What a plugin's search reads on a device: a conversation's primary one,
/// or for a working directory the one its agent works on.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Searched {
    /// The conversation's project directory.
    Project(String),
    /// A directory an agent works in, with the project's own directory when
    /// it is the linked worktree the conversation works in.
    WorkingDirectory { directory: String, project: Option<String> },
    /// The device's home.
    Home,
}

impl ProjectFiles {
    pub(crate) fn new(core: &Weak<Core>) -> Self {
        let searcher = core.clone();
        let announcer = core.clone();
        Self {
            plugins: Kept::new(
                "a plugin's search",
                Box::new(move |conversation, device: DeviceId, (plugin, searched): (PluginId, Searched)| {
                    let core = searcher.clone();
                    Box::pin(async move {
                        let core = core.upgrade().ok_or_else(closing)?;
                        let paths = match &searched {
                            Searched::Project(_) | Searched::Home => core.primary_device_paths(&conversation).await,
                            Searched::WorkingDirectory { .. } => core.device_paths(&device).await,
                        }
                        .map_err(|error| SearchError::Failed(error.to_string()))?;
                        let plugins = core.plugins();
                        let cancel = CancellationToken::new();
                        let found = match searched {
                            Searched::Project(directory) => {
                                plugins.project_search(&plugin, &conversation, &device, directory, paths, cancel).await
                            }
                            Searched::WorkingDirectory { directory, project } => {
                                plugins
                                    .working_directory_search(&plugin, &conversation, &device, directory, project, paths, cancel)
                                    .await
                            }
                            Searched::Home => {
                                // Known while the device's runner is connected;
                                // its coming online searches again.
                                let home = core.devices().home(&device).ok_or(SearchError::NotRunning)?;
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
                subscribe(core.clone()),
                Box::new(move |(plugin, _), conversations| {
                    if let Some(core) = announcer.upgrade() {
                        core.plugins().search_changed(plugin, conversations);
                    }
                }),
            ),
        }
    }

    /// The device of `device` came online again.
    pub(crate) fn online(&self, device: &DeviceId) {
        self.plugins.online(device);
    }

    /// The conversation's tree closed: it no longer keeps anything.
    pub(crate) fn release(&self, conversation: &ConversationId) {
        self.plugins.release(conversation);
    }
}

/// Where a conversation's project files are kept.
struct KeptAt {
    /// Its primary device's device; none for a Cloud not made yet.
    device: Option<DeviceId>,
    /// The directory it works in there.
    directory: String,
    /// Its project's directory, while it works in a linked worktree of the
    /// project's repository in place of it.
    project_directory: Option<String>,
    /// Whether it is in a project.
    in_project: bool,
    /// Whether its tree is loaded.
    loaded: bool,
}

impl KeptAt {
    /// The search of the working directory `directory` on `device`, the
    /// conversation's own or another one of its agents works in.
    fn working_directory(&self, device: &DeviceId, directory: String) -> Searched {
        let own = self.device.as_ref() == Some(device) && directory == self.directory;
        let project = self.project_directory.clone().filter(|_| own);
        Searched::WorkingDirectory { directory, project }
    }
}

impl Core {
    /// Where the conversation `id`'s project files are kept, read without
    /// reaching its device.
    async fn kept_at(&self, id: &ConversationId) -> Result<KeptAt, DeviceAccessError> {
        let access = self.device_core();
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
            loaded: self.agent().tree(&jush_core_device_access::root_of(id)).is_some(),
        })
    }

    /// What `plugin`'s search of the directory the main agent of `id` works in
    /// last found, waited for as an agent's request waits; none while its
    /// device does not run and nothing is held.
    pub(crate) async fn kept_working_directory(
        &self,
        plugin: &PluginId,
        id: &ConversationId,
    ) -> Result<Option<Value>, Rc<DeviceAccessError>> {
        let at = self.kept_at(id).await.map_err(Rc::new)?;
        let Some(device) = at.device.clone() else {
            return Ok(None);
        };
        let key = (plugin.clone(), at.working_directory(&device, at.directory.clone()));
        self.project_files().plugins.get(id, &device, key, at.loaded).await
    }

    /// The conversation `id` works in another directory: what the plugins that
    /// search it show of the conversation changed, also when another
    /// conversation had the directory searched already, whose answer is then
    /// announced to no one.
    pub(crate) async fn shown_searches_moved(&self, id: &ConversationId) {
        let plugins = self.plugins();
        for plugin in plugins.shown_searches().await {
            plugins.search_changed(&plugin, [id]);
        }
    }

    /// Keeps the directory the loaded conversation `id` works in searched for
    /// each plugin whose state of a conversation may show what it finds, so
    /// its page is current before an agent asks.
    pub(crate) async fn keep_shown_searches(&self, id: &ConversationId) {
        let shown = self.plugins().shown_searches().await;
        if shown.is_empty() {
            return;
        }
        let Ok(at) = self.kept_at(id).await else {
            return;
        };
        if let Some(device) = at.device.as_ref().filter(|_| at.loaded) {
            for plugin in shown {
                let key = (plugin, at.working_directory(device, at.directory.clone()));
                self.project_files().plugins.keep(id, device, key);
            }
        }
    }

    /// What `plugin`'s `searches` hold for an agent of the conversation of
    /// `root` that works at `placement`, waited for together.
    ///
    /// The project search's is none outside a project, whatever its
    /// directory, which is then neither searched nor watched: a conversation
    /// working in the home folder would otherwise take another agent's own
    /// skills for a project's. A move into or out of a project releases what
    /// was kept, so the next request starts or skips the search. The home
    /// search's is of the home of its primary device, wherever on it the
    /// conversation works. The working directory's is on the agent's own
    /// device, or the conversation's.
    pub(crate) async fn kept_plugin_searches(
        &self,
        plugin: &PluginId,
        root: &NodeId,
        placement: &Placement,
        searches: Searches,
    ) -> PluginFound {
        if searches == Searches::default() {
            return PluginFound::default();
        }
        let id = conversation_of(root);
        let at = match self.kept_at(&id).await {
            Ok(at) => at,
            Err(error) => {
                tracing::warn!(event = "project_search.read_failed", conversation = %id, %plugin, %error, "a plugin's searches were not taken");
                return PluginFound::default();
            }
        };
        let Some(primary) = at.device.clone() else {
            return PluginFound::default();
        };
        let own = placement.device.as_deref().map(|device| DeviceId::try_from(device.to_owned()));
        let own = match own {
            Some(own) => own.ok(),
            None => Some(primary.clone()),
        };
        let kept = &self.project_files().plugins;
        let held = |device: DeviceId, searched: Searched| {
            let key = (plugin.clone(), searched);
            let id = &id;
            async move {
                // A refusal is logged where the search met it.
                kept.get(id, &device, key, at.loaded).await.ok().flatten()
            }
        };
        let project = async {
            match (searches.project && at.in_project).then(|| at.directory.clone()) {
                Some(directory) => held(primary.clone(), Searched::Project(directory)).await,
                None => None,
            }
        };
        let home = async {
            match searches.home {
                true => held(primary.clone(), Searched::Home).await,
                false => None,
            }
        };
        let working_directory = async {
            match own.filter(|_| searches.working_directory) {
                Some(device) => {
                    let searched = at.working_directory(&device, placement.directory.clone());
                    held(device, searched).await
                }
                None => None,
            }
        };
        let (project, working_directory, home) = futures_util::join!(project, working_directory, home);
        PluginFound { project, working_directory, home }
    }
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
fn subscribe(core: Weak<Core>) -> Subscribe {
    Box::new(move |conversation, device| {
        let core = core.clone();
        Box::pin(async move {
            let core = core.upgrade().ok_or_else(closing)?;
            let watching = core
                .device_core()
                .watch_files(&conversation, &device, &CancellationToken::new())
                .await?;
            Ok(watching)
        })
    })
}

fn closing() -> SearchError {
    SearchError::Failed("the backend is shutting down".to_owned())
}
