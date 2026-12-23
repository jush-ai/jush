//! The `instructions` plugin: what the user and their projects ask of every
//! agent. Jush's server registers it; a program's process does not, and a
//! program writes instructions of its own as a context source.
//!
//! ```text
//!  Settings › Instructions ── save ──► the value `personal` ──┐
//!                                                             ├─► one block,
//!  AGENTS.md or CLAUDE.md, .jush/instructions.md ─────────────┘   each agent
//!  of the directory an agent works in (`files.rs`)
//! ```
//!
//! Before each request of an agent, the plugin compares the block it would
//! write with the newest the agent has, and gives it only when it differs:
//! the user saved others, a file changed, or the agent works elsewhere. A
//! block's facts list what it holds, which the context card shows.
//!
//! The plugin is fixed: every user has it on.

mod files;
pub mod protocol;

use std::rc::Rc;

use futures_util::future::LocalBoxFuture;
use jush_plugin_interface::{
    ContextBlockKind, ContextPlace, ContextRole, Manifest, Method, Page, Plugin, PluginError, PluginFactory, PluginId, PluginPort, Reply,
    Request, Scope, State as PageState, SubscriptionKind, UserId, WatchSubject,
};
use jush_shared_types::{SourceFacts, is_blank};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::Mutex;

use files::{NONE_LEFT, ProjectFile, render, search};
use protocol::{InstructionsFacts, InstructionsState, SaveInstructions};

/// The plugin's id, which its blocks name as their source.
pub const PLUGIN: &str = "instructions";

/// The key of the value that holds the user's personal instructions; absent
/// when they have none.
pub const PERSONAL: &str = "personal";

/// The plugin's factory.
pub struct Instructions {
    manifest: Manifest,
}

impl Instructions {
    pub fn new() -> Self {
        let mut manifest = Manifest::new(
            PluginId::try_from(PLUGIN).expect("a valid plugin id"),
            "Instructions",
            "Gives every agent the user's personal instructions and the instruction files of the directory it works in.",
        );
        // Whole, since a project's rules without their end are worse than a
        // large request, and shared, since agents that work in one directory
        // read the same.
        manifest.context = Some(ContextBlockKind { role: ContextRole::User, whole: true, place: ContextPlace::Shared });
        manifest.working_directory_search = true;
        manifest.page = Some(
            Page::new("@jush-agent/plugin-instructions")
                .user_state(PageState::new::<InstructionsState>())
                .method(Method::new::<SaveInstructions, ()>("save", Scope::User))
                .facts::<InstructionsFacts>(),
        );
        manifest.fixed = true;
        Self { manifest }
    }
}

impl Default for Instructions {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginFactory for Instructions {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn instance(&self, _: &UserId) -> Rc<dyn Plugin> {
        Rc::new(Instance { saving: Mutex::new(()) })
    }
}

/// One user's instructions plugin.
struct Instance {
    /// Held by each save, so two never interleave.
    saving: Mutex<()>,
}

fn encode(value: impl Serialize) -> Value {
    serde_json::to_value(value).expect("the plugin's data encodes as JSON")
}

/// The user's personal instructions; empty when they have none.
async fn personal(port: &PluginPort) -> Result<String, PluginError> {
    match port.value(PERSONAL).await? {
        Some(stored) => serde_json::from_value(stored.value)
            .map_err(|error| PluginError::failed(format!("the personal instructions do not read: {error}"))),
        None => Ok(String::new()),
    }
}

impl Instance {
    /// Makes `text` the personal instructions; a blank one removes them.
    async fn save(&self, port: &PluginPort, text: String) -> Result<(), PluginError> {
        let _saving = self.saving.lock().await;
        let revision = port.value(PERSONAL).await?.map(|stored| stored.revision);
        match (is_blank(&text), revision) {
            (true, None) => return Ok(()),
            (true, Some(revision)) => port.remove_value(PERSONAL, revision).await?,
            (false, revision) => {
                port.write_value(PERSONAL, Value::String(text), revision).await?;
            }
        }
        port.changed(Scope::User).await?;
        Ok(())
    }
}

/// The block an agent in `cwd` reads now, with its facts: the personal
/// instructions and `found`, what the search of `cwd` last found; none when
/// its newest block, `seen` with `facts`, says the same.
async fn context(
    port: &PluginPort,
    found: Option<Value>,
    cwd: &str,
    seen: Option<&String>,
    facts: Option<SourceFacts>,
) -> Result<Reply, PluginError> {
    let personal = personal(port).await?;
    let files: Vec<ProjectFile> = match found {
        Some(found) => serde_json::from_value(found)
            .map_err(|error| PluginError::failed(format!("the found instruction files do not read: {error}")))?,
        None => Vec::new(),
    };
    let none = Reply::Context { text: None, facts: None };
    let Some((text, entries)) = render(&personal, &files, cwd) else {
        return Ok(match seen {
            Some(newest) if newest != NONE_LEFT => Reply::Context { text: Some(NONE_LEFT.to_owned()), facts: None },
            _ => none,
        });
    };
    let Value::Object(told) = encode(InstructionsFacts { entries }) else {
        unreachable!("a struct encodes as an object");
    };
    if seen == Some(&text) && facts.as_ref() == Some(&told) {
        return Ok(none);
    }
    Ok(Reply::Context { text: Some(text), facts: Some(told) })
}

impl Plugin for Instance {
    fn call(&self, request: Request, port: PluginPort) -> LocalBoxFuture<'_, Result<Reply, PluginError>> {
        Box::pin(async move {
            match request {
                Request::Context { cwd, seen, facts, working_directory, .. } => {
                    context(&port, working_directory, &cwd, seen.last(), facts).await
                }
                Request::WorkingDirectorySearch { conversation, directory, paths, .. } => {
                    let found = search(paths, &directory, |reads| port.read_device_files(reads)).await?;
                    for (path, reason) in &found.unreadable {
                        tracing::info!(event = "instruction_file.unreadable", %conversation, %path, %reason, "a project instruction file cannot be read");
                    }
                    for path in &found.growing {
                        tracing::info!(event = "instruction_file.left_out", %conversation, %path, reason = "growing", "a project instruction file kept growing while it was read; it is left out until it next changes");
                    }
                    Ok(Reply::Search {
                        found: encode(found.files),
                        watch: found
                            .watch
                            .into_iter()
                            .map(|path| WatchSubject { kind: SubscriptionKind::File, path, suffix: None })
                            .collect(),
                    })
                }
                Request::PageState { conversation: None, .. } => Ok(Reply::State {
                    state: encode(InstructionsState { text: personal(&port).await? }),
                }),
                Request::PageState { conversation: Some(_), .. } => Err(PluginError::undeclared("conversation state")),
                Request::PageCall { method, params, .. } => match method.as_str() {
                    "save" => {
                        let SaveInstructions { text } = serde_json::from_value(Value::Object(params))
                            .map_err(|error| PluginError::failed(format!("the parameters do not read: {error}")))?;
                        self.save(&port, text).await?;
                        Ok(Reply::Result { result: Value::Null })
                    }
                    method => Err(PluginError::failed(format!("the plugin has no method \"{method}\""))),
                },
                Request::Command { .. } => Err(PluginError::undeclared("commands")),
                Request::BeforeCommand { .. } => Err(PluginError::undeclared("before command")),
                Request::BeforeRun { .. } => Err(PluginError::undeclared("before run")),
                Request::Subagents { .. } => Err(PluginError::undeclared("subagents")),
                Request::ReadableHistory { .. } => Err(PluginError::undeclared("readable history")),
                Request::ShellDevice { .. } => Err(PluginError::undeclared("shell device")),
                Request::ProjectSearch { .. } => Err(PluginError::undeclared("project search")),
                Request::HomeSearch { .. } => Err(PluginError::undeclared("home search")),
                Request::TabClosed { .. } => Err(PluginError::undeclared("tab kind")),
                Request::ConversationRunning { .. } => Err(PluginError::undeclared("running")),
                Request::ConversationCreated { .. }
                | Request::ConversationDeleted { .. }
                | Request::ConversationForked { .. }
                | Request::ConversationMoved { .. } => {
                    Err(PluginError::undeclared("conversations"))
                }
                Request::Starter { .. } => Err(PluginError::undeclared("starter messages")),
                Request::Opened { .. } => Err(PluginError::undeclared("opened")),
                Request::ReplyBlocks { .. } | Request::ReplyBlockDocument { .. } | Request::SourceBlock { .. } => {
                    Err(PluginError::undeclared("reply blocks"))
                }
                Request::PackageMessage { .. } | Request::PackageLost { .. } => {
                    Err(PluginError::undeclared("package messages"))
                }
            }
        })
    }
}
