//! The `schedules` plugin: what wakes an agent of a conversation on its own,
//! once, on a repeating cycle, every interval, by cron, when a command's
//! output changes, when a URL is called, or each time another conversation
//! finishes working. Jush's server registers it; a program's process does
//! not.
//!
//! A schedule belongs to one conversation and wakes only the agent of it
//! that created it; the conversation's deletion deletes it, and while the
//! conversation is archived it wakes nothing. A schedule may end: from its
//! end nothing fires it, and a run of its end tells the conversation so,
//! after the schedule's other runs, and deletes it.
//!
//! ```text
//!  Opened ──► scheduler (scheduler.rs) ──► fire ─► run (runs.rs) ─► Send
//!               │  sleeps until the next       │                     │
//!               │  time, end or change         │                     ▼
//!               ├─► watch (watch.rs): RunCommand, compare      the turn runs
//!               │                                                    │
//!  Starter ──► URL call (hooks.rs): secret, delivery, limit,   ConversationRunning
//!              burst ─► fire                                         │
//!                                                    settle: Turn ◄──┘
//! ```
//!
//! The plugin holds:
//!
//! - the `jush schedule` group (`commands.rs`);
//! - each schedule as a value of the plugin with its latest runs, a URL's
//!   waiting calls and a URL trigger's secret (`store.rs`);
//! - the scheduler, which runs in the request that says the core opened
//!   and stops as it closes; it reads the schedules, fires what is due and
//!   what a closed core missed, and sleeps until the nearest next time or
//!   end, or the next change; nothing polls (`scheduler.rs`);
//! - a run from its trigger to its turn's end (`runs.rs`), the change
//!   watches (`watch.rs`) and the calls of the URL triggers (`hooks.rs`);
//! - the web app's data and calls: the sidebar's and the Schedules menu's
//!   user state, and the menu's switch and Delete (`page.rs`).
//!
//! The server routes a call of `/hooks/<id>` to the plugin of the user whose
//! core holds the schedule, which the plugin tells it ([`ToServer`]), and
//! tells it the run an agent's `jush notify send` worked for
//! ([`FromServer`]). What a run sends is the plugin's message
//! (`PortMessage::Send`), which the transcript names the schedule above by
//! its `sentBy`.

mod commands;
mod holidays;
mod hooks;
mod message;
mod page;
mod plan;
pub mod protocol;
mod runs;
mod scheduler;
mod store;
mod watch;

pub use scheduler::new_secret;
pub use store::holds;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use futures_util::future::LocalBoxFuture;
use jush_conversation_list_protocol::FromList;
use jush_plugin_interface::{
    CommandPlugin, Manifest, Plugin, PluginError, PluginFactory, PluginId, PluginPort, Reply, Request, UserId,
};
use jush_shared_types::{B64Bytes, BlobRef, BlockId, Clock, ScheduleId, SystemClock, Timestamp, TurnId};
use jush_web_api_protocol::ids::ConversationId;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::sync::{Mutex, Notify, watch as signal};
use tokio_util::task::AbortOnDropHandle;

/// The plugin's id, which the server's messages name.
pub const PLUGIN: &str = "schedules";

/// What the plugin tells the server it runs in (`PortMessage::Starter`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ToServer {
    /// A value and the calls it keeps, claims or releases change together.
    Commit { changes: Vec<Change>, secret: Option<SecretChange> },
    Target { conversation: ConversationId },
    Receipt { conversation: ConversationId, id: TurnId, unread: bool, facts: Map<String, Value> },
    Result { conversation: ConversationId, id: TurnId },
    Finish { source: ConversationId, end: BlockId, to: ConversationId },
    /// The user's core holds the URL schedule `schedule`, to which the
    /// server hands its calls; told before the schedule is written, so its
    /// first call finds it. Answered with null.
    Owns { schedule: ScheduleId },
    /// The schedule `schedule` was deleted: its address reaches nothing now.
    /// Answered with null.
    Deleted { schedule: ScheduleId },
    /// The address of the schedule `schedule`'s URL, which `jush schedule
    /// show` prints: answered as a string, or null while no address serves
    /// the calls.
    Address { schedule: ScheduleId },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    Set { key: String, revision: Option<u64>, value: Value, blobs: Vec<BlobRef> },
    Remove { key: String, revision: u64 },
}

/// The server generates and seals a fresh value inside the commit. No
/// plaintext secret passes through a generic starter message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum SecretChange {
    Rotate { name: jush_plugin_interface::SecretName, revision: Option<u64> },
    Forget { name: jush_plugin_interface::SecretName, revision: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target { Active, Archived, Stopped, Gone }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Receipt { Saved, Missing, Conflict }

impl ToServer {
    async fn ask<T: serde::de::DeserializeOwned>(self, port: &PluginPort) -> Result<T, PluginError> {
        let message = serde_json::to_value(self).expect("a server message encodes");
        serde_json::from_value(port.starter(message).await?).map_err(|error| PluginError::failed(error.to_string()))
    }
}

/// What the server tells the plugin (`Request::Starter`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum FromServer {
    /// A change to an agent can stop or resume its schedules.
    TargetChanged { conversation: ConversationId },
    /// A call of the schedule `schedule`'s URL; answered with a
    /// [`CallAnswer`].
    Call { schedule: ScheduleId, call: HookCall },
    /// An agent ran `jush notify send` while it worked for the plugin's
    /// message whose facts are `facts`: that run ends Notified. Answered
    /// with null.
    Notified { facts: Map<String, Value> },
    /// What the user's list of conversations tells the plugins that follow
    /// it. Answered with null.
    #[serde(untagged)]
    List(FromList),
}

/// A call of a schedule's URL as the server received it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HookCall {
    pub method: String,
    /// Each header, its name in lowercase, in the order they came.
    pub headers: Vec<(String, String)>,
    pub body: B64Bytes,
}

/// What became of a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallAnswer {
    /// It was taken, whether or not it starts a run.
    Taken,
    /// No URL schedule has the id.
    Unknown,
    /// The call does not prove it holds the schedule's secret.
    Secret,
}

/// The plugin's factory.
pub struct Schedules {
    manifest: Manifest,
}

impl Schedules {
    pub fn new() -> Self {
        let mut manifest = Manifest::new(
            PluginId::try_from(PLUGIN).expect("a valid plugin id"),
            "Schedules",
            "What wakes an agent on its own: times, repeats, cron, a command's output changing, a URL's calls and another conversation's finish.",
        );
        manifest.commands = commands::commands().manifest_commands();
        manifest.page = Some(page::page());
        manifest.fixed = true;
        manifest.opened = true;
        manifest.conversations = true;
        manifest.running = true;
        Self { manifest }
    }
}

impl Default for Schedules {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginFactory for Schedules {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn instance(&self, _: &UserId) -> Rc<dyn Plugin> {
        Rc::new(Instance(Rc::new_cyclic(|this| State {
            commands: commands::commands(),
            this: this.clone(),
            opened: signal::Sender::new(None),
            wake: Notify::new(),
            pending: RefCell::default(),
            tried: RefCell::default(),
            carrying: RefCell::default(),
            changing: Mutex::new(()),
        })))
    }
}

/// One user's schedules plugin.
struct Instance(Rc<State>);

/// What the instance keeps in memory, for its user only.
pub(crate) struct State {
    commands: CommandPlugin,
    this: Weak<State>,
    /// The port of the request that says the core opened, while the core is
    /// open: the work that outlives the request that started it, a run's
    /// carry, a burst's wait and a watch's check, goes on through it.
    opened: signal::Sender<Option<PluginPort>>,
    /// Rearms the scheduler: a change leaves a permit, so a change made
    /// while it reads is not missed.
    wake: Notify,
    /// What each schedule has under way.
    pending: RefCell<HashMap<ScheduleId, Pending>>,
    /// When each change watch last tried its command, recorded or not, as
    /// for an offline device, from which its next check counts.
    tried: RefCell<HashMap<ScheduleId, Timestamp>>,
    /// One delivery loop per schedule. A new registration leaves a permit
    /// even when that loop is reading its last input.
    carrying: RefCell<HashMap<ScheduleId, bool>>,
    /// Held by each change of a schedule, so two never interleave.
    changing: Mutex<()>,
}

/// What a schedule has under way: a URL's burst waiting out its quiet, and
/// a change watch's check.
///
/// Pausing the schedule, editing its trigger or deleting it drops both,
/// which stops their tasks, a check's command on its device among them,
/// and moves its generation on, so what either finishes after is not
/// recorded. The core's close drops them all.
#[derive(Default)]
struct Pending {
    generation: u64,
    burst: Option<hooks::Burst>,
    check: Option<AbortOnDropHandle<()>>,
}

impl State {
    /// The state, for a task of its own.
    fn this(&self) -> Rc<State> {
        self.this.upgrade().expect("the state lives while it is used")
    }

    /// The port of the open core, once it opened.
    async fn port(&self) -> PluginPort {
        let mut opened = self.opened.subscribe();
        let port = opened.wait_for(Option::is_some).await.expect("the state holds the sender");
        port.clone().expect("the port is there")
    }

    /// Runs `work` in a task of its own, through the port of the open
    /// core.
    fn spawn(&self, work: impl AsyncFnOnce(Rc<State>, PluginPort) + 'static) -> tokio::task::JoinHandle<()> {
        let state = self.this();
        tokio::task::spawn_local(async move {
            let port = state.port().await;
            work(state, port).await;
        })
    }

    /// Whether work the schedule started at `generation` may still record
    /// what it found: nothing paused it, edited its trigger or deleted it
    /// since.
    fn current(&self, id: &ScheduleId, generation: u64) -> bool {
        self.pending
            .borrow()
            .get(id)
            .is_some_and(|pending| pending.generation == generation)
    }

    /// Drops what the schedule has under way, its burst's wait and its
    /// watch's check, and moves its generation on.
    fn drop_pending(&self, id: &ScheduleId) {
        let (burst, check) = {
            let mut pending = self.pending.borrow_mut();
            let entry = pending.entry(id.clone()).or_default();
            entry.generation += 1;
            (entry.burst.take(), entry.check.take())
        };
        // Dropped outside the borrow: each stops its task.
        drop((burst, check));
    }

    /// The scheduler's wake-up.
    fn rearm(&self) {
        self.wake.notify_one();
    }
}

/// The time now.
pub(crate) fn now() -> Timestamp {
    SystemClock.now()
}

fn encode(value: impl Serialize) -> Value {
    serde_json::to_value(value).expect("an answer encodes as JSON")
}

impl Plugin for Instance {
    fn call(&self, request: Request, port: PluginPort) -> LocalBoxFuture<'_, Result<Reply, PluginError>> {
        Box::pin(async move {
            let state = &*self.0;
            match request {
                Request::Opened { .. } => {
                    state.follow(port).await;
                    Ok(Reply::Done)
                }
                Request::BeforeCommand { .. } => Err(PluginError::undeclared("before command")),
                Request::BeforeRun { .. } => Err(PluginError::undeclared("before run")),
                Request::Subagents { .. } => Err(PluginError::undeclared("subagents")),
                Request::ReadableHistory { .. } => Err(PluginError::undeclared("readable history")),
                Request::ShellDevice { .. } => Err(PluginError::undeclared("shell device")),
                Request::PageState { conversation: None, .. } => Ok(Reply::State {
                    state: encode(page::user_state(state, &port).await?),
                }),
                Request::PageState { conversation: Some(_), .. } => Err(PluginError::undeclared("conversation state")),
                Request::PageCall {
                    method,
                    params,
                    conversation,
                    ..
                } => Ok(Reply::Result {
                    result: page::call(state, &method, params, conversation.as_ref(), &port).await?,
                }),
                Request::Command { invocation, .. } => {
                    state.commands.check(&invocation)?;
                    let code = commands::run(state, *invocation, &port).await?;
                    Ok(Reply::Exit { code })
                }
                Request::ConversationRunning { conversation, saved, .. } => {
                    state.conversation_running(&conversation, saved, &port).await;
                    Ok(Reply::Done)
                }
                Request::ConversationDeleted { conversation, .. } => {
                    state.conversation_deleted(&conversation, &port).await?;
                    Ok(Reply::Done)
                }
                // A fork starts with no schedules: each wakes the
                // conversation it was made in.
                Request::ConversationCreated { .. }
                | Request::ConversationForked { .. }
                | Request::ConversationMoved { .. } => Ok(Reply::Done),
                Request::Starter { message, .. } => {
                    let message: FromServer = serde_json::from_value(message)
                        .map_err(|error| PluginError::failed(format!("the server's message does not read: {error}")))?;
                    let result = match message {
                        FromServer::Call { schedule, call } => encode(state.hook_call(&schedule, call, &port).await?),
                        FromServer::Notified { facts } => {
                            state.notified(&facts, &port).await?;
                            Value::Null
                        }
                        // The scheduler looks again, and follows the archive
                        // or the restore it finds (`State::fire_due`).
                        FromServer::TargetChanged { conversation } | FromServer::List(FromList::Archived { conversation, .. }) => {
                            state.target_changed(&port, &conversation).await?;
                            state.changed(&port).await;
                            Value::Null
                        }
                    };
                    Ok(Reply::Result { result })
                }
                Request::Context { .. } => Err(PluginError::undeclared("context source")),
                Request::ProjectSearch { .. } => Err(PluginError::undeclared("project search")),
                Request::WorkingDirectorySearch { .. } => Err(PluginError::undeclared("working directory search")),
                Request::HomeSearch { .. } => Err(PluginError::undeclared("home search")),
                Request::TabClosed { .. } => Err(PluginError::undeclared("tab kind")),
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
