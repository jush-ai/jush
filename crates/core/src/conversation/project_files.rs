//! What the core keeps of its conversations' project files: what each plugin's
//! searches found, per device and directory, of the directory each
//! conversation works in, unless it is the device's home, of the directories
//! its agents work in, and of the device's home.
//!
//! The runner's file watch keeps them current through device access ([`Kept`]). An
//! agent's request takes what is held; only a directory's first search holds
//! it, for at most 5 seconds. A page never waits for a search: it shows what
//! the plugin has of the last one, and a search that finds something else
//! marks the plugin's state of each conversation that uses it changed.

use std::rc::{Rc, Weak};

use jush_agent_store::Placement;
use jush_core_device_access::access::DeviceAccessError;
use jush_core_device_access::conversation_of;
use jush_core_device_access::kept::{Found, Kept, SearchError, Subscribe};
use jush_plugin_host::{Found as PluginFound, Searches};
use jush_device_interface::DeviceFs as _;
use jush_device_paths::DevicePaths;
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
    /// The conversation's project directory: the one it works in, of its own
    /// on the device.
    Project(String),
    /// A directory an agent works in.
    WorkingDirectory(String),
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
                            Searched::WorkingDirectory(_) => core.device_paths(&device).await,
                        }
                        .map_err(|error| SearchError::Failed(error.to_string()))?;
                        let plugins = core.plugins();
                        let cancel = CancellationToken::new();
                        let found = match searched {
                            Searched::Project(directory) => {
                                plugins.project_search(&plugin, &conversation, &device, directory, paths, cancel).await
                            }
                            Searched::WorkingDirectory(directory) => {
                                let project = core.main_worktree(&device, &directory, paths).await;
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
                Box::new(move |(plugin, _), conversations, found| {
                    let Some(core) = announcer.upgrade() else { return };
                    core.plugins().search_changed(plugin, conversations);
                    if found.is_some() && core.plugins().contributes_offers(plugin.as_str()) {
                        // An offer may read the search that just announced it.
                        // Finish the search and release its borrowers first.
                        let roots: Vec<_> = conversations.iter().cloned().collect();
                        let host = core.this();
                        core.tasks().spawn_local(async move { host.refresh_offers(&roots).await });
                    }
                }),
            ),
        }
    }

    /// The device of `device` came online again.
    pub(crate) fn online(&self, device: &DeviceId) {
        self.plugins.online(device);
    }

    /// Lets go of everything found on `device`, as when it is restricted.
    pub(crate) fn clear_device(&self, device: &DeviceId) {
        self.plugins.clear_device(device);
    }

    /// The conversation's tree closed: it no longer keeps anything.
    pub(crate) fn release(&self, conversation: &ConversationId) {
        self.plugins.release(conversation);
    }
}

/// Where a conversation's project files are kept.
struct KeptAt {
    /// Its primary device; none for one the core has no record of yet.
    device: Option<DeviceId>,
    /// The directory it works in there.
    directory: String,
    /// Whether that is a project's: a directory of the device other than its
    /// home and the directories the starter makes for conversations.
    in_project: bool,
    /// Whether its tree is loaded.
    loaded: bool,
}

impl Core {
    /// The main directory of the repository whose linked worktree `directory`
    /// on `device` is, as git names it in the worktree's `.git` file, `gitdir:
    /// <main>/.git/worktrees/<name>`; none for any other directory, and for
    /// one whose device does not answer, which the search itself then meets.
    async fn main_worktree(&self, device: &DeviceId, directory: &str, paths: DevicePaths) -> Option<String> {
        let remote = self.devices().device_access(device).await?;
        let file = remote.read_file(&paths.join(directory, ".git")).await.ok()?;
        let named = std::str::from_utf8(&file).ok()?.strip_prefix("gitdir:")?.trim();
        let worktrees = paths.parent(&paths.resolve(directory, named))?;
        let git = paths.parent(&worktrees)?;
        let main = paths.parent(&git)?;
        (worktrees == paths.join(&git, "worktrees") && git == paths.join(&main, ".git")).then_some(main)
    }

    /// Where the conversation `id`'s project files are kept, read without
    /// reaching its device.
    async fn kept_at(&self, id: &ConversationId) -> Result<KeptAt, DeviceAccessError> {
        let access = self.device_core();
        let record = access.owned_conversation(id).await?;
        let target = access.resolve_target(&record).await?;
        Ok(KeptAt {
            in_project: record.target.path.is_some(),
            device: Some(target.device),
            directory: target.path,
            loaded: self.agent().tree(&jush_core_device_access::root_of(id)).is_some(),
        })
    }

    /// What `plugin`'s search of the directory the main agent of `id` works in
    /// last found, waited for as an agent's request waits; none while its
    /// device does not run and nothing is held.
    pub async fn kept_working_directory(
        &self,
        plugin: &PluginId,
        id: &ConversationId,
    ) -> Result<Option<Value>, Rc<DeviceAccessError>> {
        let at = self.kept_at(id).await.map_err(Rc::new)?;
        let Some(device) = at.device.clone() else {
            return Ok(None);
        };
        let key = (plugin.clone(), Searched::WorkingDirectory(at.directory.clone()));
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
                let key = (plugin, Searched::WorkingDirectory(at.directory.clone()));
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
                Some(device) => held(device, Searched::WorkingDirectory(placement.directory.clone())).await,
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
