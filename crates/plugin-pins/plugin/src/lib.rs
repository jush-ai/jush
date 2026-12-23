//! The `pins` plugin: documents whose rules hold for a whole conversation.
//! Jush's server registers it; a program's process does not.
//!
//! The main agent pins a text file of a device with `jush pin`
//! (`commands.rs`). Its text comes to the agent before the next request and
//! again, as it is then, after each compaction (`context.rs`). The user sees
//! the pinned documents over the composer and can unpin each, which the agent
//! learns before its next request.
//!
//! The plugin is fixed: every user has it on.

mod commands;
mod context;
pub mod protocol;
pub mod store;

use std::rc::Rc;

use futures_util::future::LocalBoxFuture;
use jush_plugin_interface::{
    CommandPlugin, ContextBlockKind, ContextPlace, ContextRole, Manifest, Method, Page, Plugin, PluginError, PluginFactory, PluginId,
    PluginPort, Reply, Request, Scope, State as PageState, UserId,
};
use serde::Serialize;
use serde_json::Value;

use protocol::{PinnedDocument, PinsState, UnpinDocument};
use store::Store;

/// The plugin's id, which its blocks name as their source.
pub const PLUGIN: &str = "pins";

/// The plugin's factory.
pub struct Pins {
    manifest: Manifest,
}

impl Pins {
    pub fn new() -> Self {
        let mut manifest = Manifest::new(
            PluginId::try_from(PLUGIN).expect("a valid plugin id"),
            "Pinned Documents",
            "Keeps the documents an agent pins with jush pin in its context for the whole conversation.",
        );
        manifest.commands = commands::commands().manifest_commands();
        // Whole: the documents have a limit of their own together.
        manifest.context = Some(ContextBlockKind { role: ContextRole::User, whole: true, place: ContextPlace::Agent });
        manifest.page = Some(
            Page::new("@jush-agent/plugin-pins")
                // Held: the documents show as soon as the conversation does.
                .conversation_state(PageState::new::<PinsState>().held())
                .method(Method::new::<UnpinDocument, ()>("unpin", Scope::Conversation)),
        );
        manifest.fixed = true;
        manifest.conversations = true;
        Self { manifest }
    }
}

impl Default for Pins {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginFactory for Pins {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn instance(&self, _: &UserId) -> Rc<dyn Plugin> {
        Rc::new(Instance { commands: commands::commands(), store: Store::default() })
    }
}

/// One user's pins plugin.
struct Instance {
    commands: CommandPlugin,
    store: Store,
}

fn encode(value: impl Serialize) -> Value {
    serde_json::to_value(value).expect("the plugin's data encodes as JSON")
}

impl Plugin for Instance {
    fn call(&self, request: Request, port: PluginPort) -> LocalBoxFuture<'_, Result<Reply, PluginError>> {
        Box::pin(async move {
            match request {
                Request::Command { invocation, .. } => {
                    self.commands.check(&invocation)?;
                    Ok(Reply::Exit { code: commands::run(&self.store, *invocation, &port).await? })
                }
                // A side question reads what its main agent's transcript
                // already holds, and pins nothing.
                Request::Context { conversation, agent, side, seen, .. } => Ok(Reply::Context {
                    text: match agent.number == 0 && !side {
                        true => context::context(&self.store, &port, &conversation, &seen).await?,
                        false => None,
                    },
                    facts: None,
                }),
                Request::PageState { conversation: Some(conversation), .. } => {
                    let mut pins = Vec::new();
                    for pin in self.store.pins(&port, &conversation).await?.pinned {
                        pins.push(PinnedDocument {
                            id: pin.id,
                            device: port.describe_device(pin.device.clone()).await?.name,
                            device_id: pin.device,
                            path: pin.path,
                        });
                    }
                    Ok(Reply::State { state: encode(PinsState { pins }) })
                }
                Request::PageState { conversation: None, .. } => Err(PluginError::undeclared("user state")),
                Request::PageCall { method, params, conversation, .. } => match (method.as_str(), conversation) {
                    ("unpin", Some(conversation)) => {
                        let UnpinDocument { id } = serde_json::from_value(Value::Object(params))
                            .map_err(|error| PluginError::failed(format!("the parameters do not read: {error}")))?;
                        self.store.unpin(&port, &conversation, id).await?;
                        Ok(Reply::Result { result: Value::Null })
                    }
                    (method, _) => Err(PluginError::failed(format!("the plugin has no method \"{method}\" here"))),
                },
                Request::ConversationDeleted { conversation, .. } => {
                    self.store.forget(&port, &conversation).await?;
                    Ok(Reply::Done)
                }
                Request::ConversationForked { conversation, from, .. } => {
                    self.store.copy(&port, &from, &conversation).await?;
                    Ok(Reply::Done)
                }
                Request::ConversationCreated { .. } | Request::ConversationMoved { .. } => Ok(Reply::Done),
                Request::BeforeCommand { .. } => Err(PluginError::undeclared("before command")),
                Request::BeforeRun { .. } => Err(PluginError::undeclared("before run")),
                Request::Subagents { .. } => Err(PluginError::undeclared("subagents")),
                Request::ReadableHistory { .. } => Err(PluginError::undeclared("readable history")),
                Request::ShellDevice { .. } => Err(PluginError::undeclared("shell device")),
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
