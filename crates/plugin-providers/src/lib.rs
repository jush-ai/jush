//! The `providers` plugin: the user's provider entries and their models, as
//! the user's agents see and change them. Jush's server registers it; a
//! program's process does not.
//!
//! In Jush, the user who talks to an agent is the one who opens Settings ›
//! Providers, and may ask for a change in the conversation instead. Where an
//! instance shares its owner's entries, the others only infer with them, there
//! as here.
//!
//! ```text
//!  jush providers edit "Team Gateway"
//!        |
//!        v
//!  the arguments read, the answer printed (commands.rs, shown.rs)
//!        |  ToServer (protocol.rs)
//!        v
//!  the server --> the core's provider operations <-- Settings › Providers
//! ```
//!
//! The server finds the entry a command names and makes each change through
//! the operations of the settings page, so both have one set of checks and
//! words.
//!
//! No command takes a key as an argument or prints one. `add` and `edit` read a
//! key from stdin with `--api-key-stdin` alone, from a credential the agent
//! piped there, since a key typed into a conversation would sit in its
//! transcript and reach the model's vendor.
//!
//! The plugin is fixed: every user has it on.

mod commands;
mod patch;
pub mod protocol;
mod shown;

use std::rc::Rc;

use futures_util::future::LocalBoxFuture;
use jush_plugin_interface::{
    CommandPlugin, Manifest, Plugin, PluginError, PluginFactory, PluginId, PluginPort, Reply, Request, UserId,
};

/// The plugin's id, which the server's messages name.
pub const PLUGIN: &str = "providers";

/// The plugin's factory.
pub struct Providers {
    manifest: Manifest,
}

impl Providers {
    pub fn new() -> Self {
        let mut manifest = Manifest::new(
            PluginId::try_from(PLUGIN).expect("a valid plugin id"),
            "Jush Provider Commands",
            "Lets an agent see and change your model providers with jush providers.",
        );
        manifest.commands = commands::commands().manifest_commands();
        manifest.fixed = true;
        Self { manifest }
    }
}

impl Default for Providers {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginFactory for Providers {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn instance(&self, _: &UserId) -> Rc<dyn Plugin> {
        Rc::new(Instance(commands::commands()))
    }
}

/// One user's plugin, which answers its commands with the request's whole
/// port and is asked nothing else.
struct Instance(CommandPlugin);

impl Plugin for Instance {
    fn call(&self, request: Request, port: PluginPort) -> LocalBoxFuture<'_, Result<Reply, PluginError>> {
        match request {
            Request::Command { invocation, .. } => Box::pin(async move {
                self.0.check(&invocation)?;
                Ok(Reply::Exit { code: commands::run(*invocation, &port).await? })
            }),
            request => self.0.call(request, port),
        }
    }
}
