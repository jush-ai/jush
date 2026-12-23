//! The `credentials` plugin: the user's credentials, named secrets such as
//! API keys, tokens and passwords, each with fields, which Jush's server
//! registers and a program's process does not.
//!
//! The plugin holds:
//!
//! - the `jush credentials` group (`commands.rs`);
//! - each credential, as a value of the plugin and its values as the
//!   plugin's secret, which the plugin host seals (`store.rs`);
//! - the requests that wait for the user's answer, in memory while their
//!   commands wait (`requests.rs`);
//! - the web app's data and calls: Settings › Credentials, the card above the
//!   composer and a reply's `<credential>` block (`page.rs`);
//! - the expiry of the ones kept for a while: one timer for the user's
//!   nearest expiry, which each change rearms, run by the request that says
//!   the core opened. A removal past due, such as one that came while the
//!   server was down, happens as the timer starts.
//!
//! The server is told of each request (`Asked`), which reaches the user's
//! browsers as a notification. The plugin is fixed: every user has it on.
//! No state, log or output carries a secret value but `read`'s output and
//! `reveal`'s answer.

mod commands;
pub mod protocol;
mod requests;
mod store;
mod page;

use std::rc::Rc;
use std::time::Duration;

use futures_util::future::LocalBoxFuture;
use jush_plugin_interface::{
    CommandPlugin, Manifest, Plugin, PluginError, PluginFactory, PluginId, PluginPort, Reply, Request, Scope, UserId,
};
use jush_shared_types::{Clock, SystemClock, Timestamp};
use jush_web_api_protocol::ids::{ConversationId, CredentialRequestId};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, Notify};

use requests::Requests;

/// The plugin's id, which the server's notification of a request names.
pub const PLUGIN: &str = "credentials";

/// What the plugin tells whoever runs the core of each request: an agent of
/// `conversation` asks the user to save the credential `name` by the
/// request `request`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Asked {
    pub conversation: ConversationId,
    pub request: CredentialRequestId,
    pub name: String,
}

/// The plugin's factory.
pub struct Credentials {
    manifest: Manifest,
}

impl Credentials {
    pub fn new() -> Self {
        let mut manifest = Manifest::new(
            PluginId::try_from(PLUGIN).expect("a valid plugin id"),
            "Credentials",
            "The user's named secrets, which agents ask for on a card and pass on with jush credentials.",
        );
        manifest.commands = commands::commands().manifest_commands();
        manifest.page = Some(page::page());
        manifest.fixed = true;
        manifest.opened = true;
        Self { manifest }
    }
}

impl Default for Credentials {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginFactory for Credentials {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn instance(&self, _: &UserId) -> Rc<dyn Plugin> {
        Rc::new(Instance(Rc::new(State {
            commands: commands::commands(),
            changing: Mutex::new(()),
            requests: Requests::default(),
            expiry: Notify::new(),
        })))
    }
}

/// One user's credentials plugin.
struct Instance(Rc<State>);

/// What the instance keeps in memory, for its user only: never a value.
pub(crate) struct State {
    commands: CommandPlugin,
    /// Held by each change of the credentials and each answer, so two never
    /// interleave: a name is never taken twice, nor a request answered
    /// twice.
    changing: Mutex<()>,
    requests: Requests,
    /// Wakes the expiry, which looks at the credentials' times again: a
    /// change made while it reads leaves a permit, so none is missed.
    expiry: Notify,
}

impl State {
    /// The credentials changed, those named `names` among them: every page
    /// reads them again, so do the conversations with a request of one of
    /// those names, whose renewal follows it, and the expiry looks again.
    async fn changed(&self, port: &PluginPort, names: &[&str]) -> Result<(), PluginError> {
        port.changed(Scope::User).await?;
        self.requests.mark_named(names).await;
        self.expiry.notify_one();
        Ok(())
    }

    /// Removes the credentials as their times come, until the core closes,
    /// which stops `port`'s request.
    ///
    /// It removes what is past due, sleeps until the nearest time left, and
    /// looks again when that time comes or a change rearms it. A removal
    /// that fails waits for the next change or the next start.
    async fn expire(&self, port: &PluginPort) {
        loop {
            let expired = {
                let _changing = self.changing.lock().await;
                store::expire(port, now()).await
            };
            let next = match expired {
                Ok((removed, next)) => {
                    if !removed.is_empty() {
                        let names: Vec<&str> = removed.iter().map(|stored| stored.record.name.as_str()).collect();
                        if let Err(error) = port.changed(Scope::User).await {
                            tracing::warn!(event = "credentials.mark_failed", %error, "the credentials were not marked as changed");
                        }
                        self.requests.mark_named(&names).await;
                    }
                    next
                }
                Err(error) => {
                    tracing::warn!(event = "credentials.expiry_failed", %error, "the expired credentials were not removed");
                    None
                }
            };
            let wait = next.map(|next| {
                let left = next.to_jiff().duration_since(now().to_jiff());
                // A time already past is due at once.
                Duration::try_from(left).unwrap_or(Duration::ZERO)
            });
            tokio::select! {
                () = async {
                    match wait {
                        Some(wait) => tokio::time::sleep(wait).await,
                        None => std::future::pending().await,
                    }
                } => {}
                () = self.expiry.notified() => {}
                () = port.cancelled() => return,
            }
        }
    }
}

/// The time now.
pub(crate) fn now() -> Timestamp {
    SystemClock.now()
}

impl Plugin for Instance {
    fn call(&self, request: Request, port: PluginPort) -> LocalBoxFuture<'_, Result<Reply, PluginError>> {
        Box::pin(async move {
            let state = &*self.0;
            match request {
                Request::Opened { .. } => {
                    state.expire(&port).await;
                    Ok(Reply::Done)
                }
                Request::BeforeCommand { .. } => Err(PluginError::undeclared("before command")),
                Request::BeforeRun { .. } => Err(PluginError::undeclared("before run")),
                Request::Subagents { .. } => Err(PluginError::undeclared("subagents")),
                Request::ReadableHistory { .. } => Err(PluginError::undeclared("readable history")),
                Request::ShellDevice { .. } => Err(PluginError::undeclared("shell device")),
                Request::PageState { conversation: None, .. } => Ok(Reply::State {
                    state: serde_json::to_value(page::user_state(&port).await?).expect("the state encodes as JSON"),
                }),
                Request::PageState {
                    conversation: Some(conversation),
                    ..
                } => Ok(Reply::State {
                    state: serde_json::to_value(page::conversation_state(state, &conversation, &port).await?)
                        .expect("the state encodes as JSON"),
                }),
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
                Request::Context { .. } => Err(PluginError::undeclared("context source")),
                Request::ProjectSearch { .. } => Err(PluginError::undeclared("project search")),
                Request::WorkingDirectorySearch { .. } => Err(PluginError::undeclared("working directory search")),
                Request::HomeSearch { .. } => Err(PluginError::undeclared("home search")),
                Request::TabClosed { .. } => Err(PluginError::undeclared("tab kind")),
                Request::ReplyBlocks { .. } | Request::ReplyBlockDocument { .. } | Request::SourceBlock { .. } => {
                    Err(PluginError::undeclared("reply blocks"))
                }
                Request::ConversationRunning { .. } => Err(PluginError::undeclared("running")),
                Request::Starter { .. } => Err(PluginError::undeclared("starter messages")),
                Request::ConversationCreated { .. }
                | Request::ConversationDeleted { .. }
                | Request::ConversationForked { .. }
                | Request::ConversationMoved { .. } => {
                    Err(PluginError::undeclared("conversations"))
                }
                Request::PackageMessage { .. } | Request::PackageLost { .. } => {
                    Err(PluginError::undeclared("package messages"))
                }
            }
        })
    }
}
