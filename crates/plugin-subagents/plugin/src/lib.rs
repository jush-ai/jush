//! Optional, in-process delegation. The plugin owns the commands, the
//! profile checks and the evidence tying work to its caller. A remote
//! plugin can offer profiles but never receives the session's permits.
//!
//! The manifest registers the identity. Native commands are installed
//! separately: they use the live job and the local index transaction, not
//! claims made by the command's arguments or an RPC client.

mod commands;
pub mod index;
mod profile_commands;
mod profiles;
mod settings;
mod activity;
mod actions;
mod inspect;
mod delegation;
mod host;
mod program;
mod runtime;
mod choices;
mod offers;
mod messages;
mod metadata;
pub use messages::SubagentMessageRefusal;
mod preferences;
mod source;
mod runs_on;

pub use preferences::{ProfileRefusal, Settings};

pub use program::Program;
pub use runtime::Runtime;

use std::rc::Rc;

use jush_plugin_interface::{Manifest, NoRequests, Plugin, PluginFactory, PluginId, UserId};

pub use commands::{AgentCall, AgentCommands, AgentListRow, AgentSent, AgentShown, AgentStarted, AgentToolSnapshot};
pub use profiles::{Limits, NodeSetup, Setup, SetupFor, resolve_setup};
pub use settings::*;

pub const PLUGIN: &str = "subagents";

pub struct Subagents(Manifest);

impl Subagents {
    /// The server's No Subagents preference changes offers, not ownership.
    pub fn fixed() -> Self {
        let mut plugin = Self::new();
        plugin.0.fixed = true;
        plugin
    }

    pub fn new() -> Self {
        Self(Manifest::new(
            PluginId::try_from(PLUGIN).expect("a valid plugin id"),
            "Subagents",
            "Lets an agent delegate work and receive reports in its conversation.",
        ))
    }
}

impl Default for Subagents {
    fn default() -> Self { Self::new() }
}

impl PluginFactory for Subagents {
    fn manifest(&self) -> &Manifest { &self.0 }

    fn instance(&self, _: &UserId) -> Rc<dyn Plugin> { Rc::new(NoRequests) }
}
