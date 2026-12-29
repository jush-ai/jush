//! The `workflows` plugin: a project's workflows, and the task board one can
//! have. Jush's server registers it; a program's process does not.
//!
//! A workflow is a file of the project, `.jush/workflows/<id>.yaml`, that says
//! which subagents a conversation has and how its main agent splits the work
//! between them (`format.rs`). The user picks one in the composer's Workflow
//! menu; nothing applies until then.
//!
//! ```text
//!  a device's files --search.rs--> what a directory has
//!                                      |        \
//!  the user's pick --page.rs--+        |         `--> its list, stored,
//!  jush workflows use --------+        |              which the menu shows
//!                             v        v
//!                       the choice + the file
//!                             |
//!          +------------------+-------------------+
//!          v                  v                   v
//!   the subagents       the main agent's     the board's columns,
//!   (offer.rs)          block (offer.rs)     which jush board fills
//! ```
//!
//! The plugin is fixed: every user has it on.

pub mod binding;
pub mod board;
mod board_commands;
pub mod format;
mod offer;
mod page;
#[cfg(feature = "server")]
pub mod pools;
pub mod protocol;
mod search;
pub mod store;
mod workflow_commands;

use std::rc::Rc;

use futures_util::future::LocalBoxFuture;
use jush_device_interface::RpcInvocation;
use jush_plugin_interface::{
    CommandPlugin, ContextBlockKind, ContextPlace, ContextRole, Manifest, Method, Page, Placement, Plugin, PluginError,
    PluginFactory, PluginId, PluginPort, Reply, Request, Scope, State as PageState, UserId,
};
use jush_web_api_protocol::ids::ConversationId;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use page::Lists;
use protocol::{ChooseWorkflow, ListWorkflows, ListedWorkflows, RememberWorkflow, SortBoard, StartingWorkflows, WorkflowsState};
use store::Store;

/// The plugin's id, which its blocks name as their source.
pub const PLUGIN: &str = "workflows";

/// The plugin's factory.
pub struct Workflows {
    manifest: Manifest,
}

impl Workflows {
    pub fn new() -> Self {
        let mut manifest = Manifest::new(
            PluginId::try_from(PLUGIN).expect("a valid plugin id"),
            "Workflows",
            "Gives a conversation the subagents and the task board of the workflow the user picks for it.",
        );
        manifest.commands = commands().manifest_commands();
        // Whole, since a workflow without its end is another workflow.
        manifest.context = Some(ContextBlockKind { role: ContextRole::User, whole: true, place: ContextPlace::Agent });
        manifest.working_directory_search = true;
        manifest.subagents = true;
        manifest.page = Some(
            Page::new("@jush-agent/plugin-workflows")
                .user_state(PageState::new::<StartingWorkflows>())
                // Held: the menu and the board show as soon as the
                // conversation does.
                .conversation_state(PageState::new::<WorkflowsState>().held())
                .method(Method::new::<ChooseWorkflow, ()>("choose", Scope::Conversation))
                .method(Method::new::<SortBoard, ()>("sort", Scope::Conversation))
                .method(Method::new::<RememberWorkflow, ()>("remember", Scope::User))
                .method(Method::new::<ListWorkflows, ListedWorkflows>("list", Scope::User)),
        );
        manifest.fixed = true;
        manifest.conversations = true;
        Self { manifest }
    }
}

impl Default for Workflows {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginFactory for Workflows {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn instance(&self, _: &UserId) -> Rc<dyn Plugin> {
        Rc::new(Instance { commands: commands(), store: Store::default(), lists: Lists::default() })
    }
}

/// The plugin's commands: the `jush workflows` and `jush board` groups.
fn commands() -> CommandPlugin {
    CommandPlugin::new(Placement::Jush, vec![workflow_commands::group(), board_commands::group()])
        .expect("the groups are valid declarations")
}

/// One user's workflows plugin.
struct Instance {
    commands: CommandPlugin,
    store: Store,
    lists: Lists,
}

fn encode(value: impl Serialize) -> Value {
    serde_json::to_value(value).expect("the plugin's data encodes as JSON")
}

fn params<P: DeserializeOwned>(params: Map<String, Value>) -> Result<P, PluginError> {
    serde_json::from_value(Value::Object(params))
        .map_err(|error| PluginError::failed(format!("the parameters do not read: {error}")))
}

/// The arguments of `invocation`, as its leaf declares them.
fn refused(message: impl Into<String>) -> PluginError {
    PluginError::Usage { message: message.into() }
}

impl Instance {
    async fn command(&self, invocation: RpcInvocation, port: &PluginPort) -> Result<u8, PluginError> {
        self.commands.check(&invocation)?;
        let conversation = ConversationId::try_from(invocation.context.conversation.as_str())
            .map_err(|_| PluginError::failed("the call names no conversation"))?;
        match invocation.path.first().map(String::as_str) {
            Some("board") => board_commands::run(&self.store, &self.lists, &invocation, &conversation, port).await,
            _ => workflow_commands::run(&self.store, &invocation, &conversation, port).await,
        }
    }
}

impl Plugin for Instance {
    fn call(&self, request: Request, port: PluginPort) -> LocalBoxFuture<'_, Result<Reply, PluginError>> {
        Box::pin(async move {
            let Self { store, lists, .. } = self;
            match request {
                Request::Command { invocation, .. } => {
                    Ok(Reply::Exit { code: self.command(*invocation, &port).await? })
                }
                Request::Subagents { conversation, .. } => {
                    let choice = store.conversation(&port, &conversation).await?.choice;
                    Ok(Reply::Subagents { offer: offer::offer(&port, &conversation, choice).await? })
                }
                Request::Context { side: true, seen, .. } => Ok(offer::aside(seen.last())),
                // A subagent reads what is for it with its profile's
                // instructions.
                Request::Context { agent, .. } if agent.number != 0 => Ok(Reply::Context { text: None, facts: None }),
                Request::Context { conversation, seen, facts, working_directory, .. } => {
                    let choice = store.conversation(&port, &conversation).await?.choice;
                    Ok(offer::block(&choice, working_directory, seen.last(), facts))
                }
                Request::WorkingDirectorySearch { directory, project_directory, paths, .. } => {
                    lists.search(store, &port, paths, directory, project_directory).await
                }
                Request::PageState { conversation: Some(conversation), .. } => {
                    Ok(Reply::State { state: encode(lists.state(store, &port, &conversation).await?) })
                }
                Request::PageState { conversation: None, .. } => {
                    Ok(Reply::State { state: encode(store.last_choices(&port).await?.starting()) })
                }
                Request::PageCall { method, params: given, conversation, device, .. } => {
                    let result = match (method.as_str(), conversation, device) {
                        ("choose", Some(conversation), _) => {
                            let ChooseWorkflow { choice } = params(given)?;
                            page::user_chooses(store, &port, &conversation, choice).await?;
                            Value::Null
                        }
                        ("sort", Some(conversation), _) => {
                            page::sort_board(store, &port, &conversation, params(given)?).await?;
                            Value::Null
                        }
                        ("remember", None, _) => {
                            let RememberWorkflow { project, choice } = params(given)?;
                            page::remember(store, &port, project, choice).await?;
                            Value::Null
                        }
                        ("list", None, Some(device)) => {
                            encode(lists.new_conversation(store, &port, &device, params(given)?).await?)
                        }
                        ("list", None, None) => return Err(refused("name the device whose directory is listed")),
                        (method, ..) => {
                            return Err(PluginError::failed(format!("the plugin has no method \"{method}\" here")));
                        }
                    };
                    Ok(Reply::Result { result })
                }
                Request::ConversationCreated { conversation, options, started_by, .. } => {
                    lists.created(store, &port, &conversation, options, started_by).await?;
                    Ok(Reply::Done)
                }
                // A fork keeps the workflow and starts with an empty board.
                Request::ConversationForked { conversation, from, .. } => {
                    store.fork(&port, &from, &conversation).await?;
                    Ok(Reply::Done)
                }
                Request::ConversationDeleted { conversation, .. } => {
                    store.forget(&port, &conversation).await?;
                    Ok(Reply::Done)
                }
                Request::ConversationMoved { .. } => Ok(Reply::Done),
                Request::BeforeCommand { .. } => Err(PluginError::undeclared("before command")),
                Request::BeforeRun { .. } => Err(PluginError::undeclared("before run")),
                Request::ReadableHistory { .. } => Err(PluginError::undeclared("readable history")),
                Request::ShellDevice { .. } => Err(PluginError::undeclared("shell device")),
                Request::ProjectSearch { .. } => Err(PluginError::undeclared("project search")),
                Request::HomeSearch { .. } => Err(PluginError::undeclared("home search")),
                Request::TabClosed { .. } => Err(PluginError::undeclared("tab kind")),
                Request::ConversationRunning { .. } => Err(PluginError::undeclared("running")),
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
