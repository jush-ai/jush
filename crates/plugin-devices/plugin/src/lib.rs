//! The `devices` plugin: the devices a conversation of Jush's server has
//! beside its own, and the `jush device` group. Jush's server registers it;
//! a program's process does not, so its agents reach no other device.
//!
//! ```text
//!  jush device shell --device build "make"   shell { device: "build" }
//!        |                                          |
//!        v                                          v
//!  plugin `devices`  -- attached devices, in the plugin's values
//!        |           -- pair, revoke, forward: the server, through the starter
//!        |
//!        |  run_on, move, leave_device         shell_device
//!        v                                          |
//!  the core  <--------------------------------------+
//! ```
//!
//! - A `shell` call that names a device runs where the plugin says
//!   ([`Request::ShellDevice`]): a device of the user, by name or id, which
//!   it attaches first.
//! - The device a move left stays attached, where the conversation worked
//!   ([`Request::ConversationMoved`]).
//! - Its context block tells the agent of the attached devices
//!   (`context.rs`).
//!
//! The plugin is fixed: every user has it on.

mod commands;
mod context;
mod machine;
pub mod protocol;
pub mod server;
pub mod store;

use std::rc::Rc;

use futures_util::future::LocalBoxFuture;
use jush_plugin_interface::{
    CommandPlugin, ContextBlockKind, ContextPlace, ContextRole, Manifest, Method, Page, Plugin, PluginError, PluginFactory,
    PluginId, PluginPort, Reply, Request, Scope, ShellDevice, State as PageState, UserId,
};
use jush_web_api_protocol::ids::ConversationId;
use serde_json::Value;

use commands::View;
use protocol::{AttachedDevice, Detach, DevicesState};
use store::{Departed, Store};

/// The plugin's id, which its blocks name as their source.
pub const PLUGIN: &str = "devices";

/// The plugin's factory.
pub struct Devices {
    manifest: Manifest,
}

impl Devices {
    pub fn new() -> Self {
        let mut manifest = Manifest::new(
            PluginId::try_from(PLUGIN).expect("a valid plugin id"),
            "Devices",
            "Lets agents use the user's other devices: attach them, run commands there, pair, revoke and forward ports.",
        );
        manifest.commands = commands::commands().manifest_commands();
        // The agent's own: it comes right after the core's block about its
        // device, which every agent shares.
        manifest.context = Some(ContextBlockKind { role: ContextRole::Product, whole: true, place: ContextPlace::Agent });
        manifest.shell_device = true;
        manifest.page = Some(
            Page::new("@jush-agent/plugin-devices")
                // Held: the device menu shows them as soon as the
                // conversation does.
                .conversation_state(PageState::new::<DevicesState>().held())
                .method(Method::new::<Detach, ()>("detach", Scope::Conversation)),
        );
        manifest.fixed = true;
        manifest.conversations = true;
        Self { manifest }
    }
}

impl Default for Devices {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginFactory for Devices {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn instance(&self, _: &UserId) -> Rc<dyn Plugin> {
        Rc::new(Instance { commands: commands::commands(), store: Store::default() })
    }
}

/// One user's devices plugin.
struct Instance {
    commands: CommandPlugin,
    store: Store,
}

impl Instance {
    /// Where a `shell` call that names `name` runs: the user's device of
    /// that name or id, attached first when the conversation has it not and
    /// it can run the call now.
    async fn shell_device(&self, port: &PluginPort, conversation: &ConversationId, name: &str) -> Result<ShellDevice, PluginError> {
        let mut view = View::of(&self.store, port, conversation).await?;
        let Some(device) = view.resolve(port, name).await? else {
            return Ok(ShellDevice::Refuse { refuse: format!("{name}: no device of this name or id (see `jush device list`)") });
        };
        if view.role(&device).is_none() && view.can_run(&device) {
            self.store.attach(port, conversation, device.clone(), None).await?;
        }
        // Where the agent works, on the conversation's own device too, is
        // the core's.
        let directory = view.attached.devices.into_iter().find(|each| each.device == device).and_then(|each| each.directory);
        Ok(ShellDevice::Device { device, directory })
    }

    /// The page's `method` on `conversation`.
    async fn page_call(&self, port: &PluginPort, conversation: &ConversationId, method: &str, params: Value) -> Result<(), PluginError> {
        if method != "detach" {
            return Err(PluginError::failed(format!("the plugin has no method \"{method}\"")));
        }
        let Detach { device } = serde_json::from_value(params)
            .map_err(|error| PluginError::failed(format!("the parameters do not read: {error}")))?;
        if self.store.attached(port, conversation).await?.devices.iter().any(|each| each.device == device) {
            // First, so a leave that fails keeps the device in the menu.
            port.leave_device(device.clone()).await?;
            self.store.detach(port, conversation, &device).await?;
        }
        Ok(())
    }
}

impl Plugin for Instance {
    fn call(&self, request: Request, port: PluginPort) -> LocalBoxFuture<'_, Result<Reply, PluginError>> {
        Box::pin(async move {
            match request {
                Request::Command { invocation, .. } => {
                    self.commands.check(&invocation)?;
                    Ok(Reply::Exit { code: commands::run(&self.store, *invocation, &port).await? })
                }
                Request::ShellDevice { conversation, name, .. } => Ok(Reply::ShellDevice {
                    answer: Some(self.shell_device(&port, &conversation, &name).await?),
                }),
                // A side question reads what its main agent's transcript
                // already holds.
                Request::Context { conversation, side, seen, .. } => Ok(Reply::Context {
                    text: match side {
                        true => None,
                        false => context::context(&self.store, &port, &conversation, &seen).await?,
                    },
                    facts: None,
                }),
                Request::ConversationMoved { conversation, device, from_device, from_directory, .. } => {
                    let from = from_device.zip(from_directory).map(|(device, directory)| Departed { device, directory });
                    self.store.moved(&port, &conversation, from, device.as_ref()).await?;
                    Ok(Reply::Done)
                }
                Request::ConversationDeleted { conversation, .. } => {
                    self.store.forget(&port, &conversation).await?;
                    Ok(Reply::Done)
                }
                // A fork's work left nothing on the devices of its source.
                Request::ConversationCreated { .. } | Request::ConversationForked { .. } => Ok(Reply::Done),
                Request::PageState { conversation: Some(conversation), .. } => {
                    let attached = self
                        .store
                        .attached(&port, &conversation)
                        .await?
                        .devices
                        .into_iter()
                        .map(|each| AttachedDevice { device_id: each.device, directory: each.directory })
                        .collect();
                    Ok(Reply::State { state: serde_json::to_value(DevicesState { attached }).expect("the state encodes as JSON") })
                }
                Request::PageState { conversation: None, .. } => Err(PluginError::undeclared("user state")),
                Request::PageCall { method, params, conversation: Some(conversation), .. } => {
                    self.page_call(&port, &conversation, &method, Value::Object(params)).await?;
                    Ok(Reply::Result { result: Value::Null })
                }
                Request::PageCall { method, .. } => Err(PluginError::failed(format!("the plugin has no method \"{method}\" here"))),
                Request::BeforeCommand { .. } => Err(PluginError::undeclared("before command")),
                Request::BeforeRun { .. } => Err(PluginError::undeclared("before run")),
                Request::Subagents { .. } => Err(PluginError::undeclared("subagents")),
                Request::ReadableHistory { .. } => Err(PluginError::undeclared("readable history")),
                Request::ProjectSearch { .. } => Err(PluginError::undeclared("project search")),
                Request::WorkingDirectorySearch { .. } => Err(PluginError::undeclared("working directory search")),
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
