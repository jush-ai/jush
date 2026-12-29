//! The plugin host: the registry of a program's plugins with the checks of
//! their manifests, and each user's plugins. Jush's backend runs one; any
//! program that runs Jush's plugins can.
//!
//! A user's plugins provide:
//!
//! - The command set every node of the user's conversations starts from.
//! - The instances that serve the user's requests.
//! - The port operations the host answers.
//!
//! The program registers the plugins linked into it, or offers them for its
//! callers to add, and a user turns each on or off while it runs. What the
//! host keeps, and the changes it tells the user's pages of, go through the
//! traits of `store` ([`store::PluginStore`], [`store::PluginChanges`]), which
//! the program implements; the rest of what a plugin's port asks, such as a
//! device's files or a generated image, through [`ProductPort`].
//!
//! A plugin lives while the user has it on:
//!
//! ```text
//!              on                          off
//! instance     made at its first request   dropped with its tasks
//! commands     in every open tree          refused directly as disabled,
//!                                          omitted from `--help`
//! devices      opened again on demand      its packages' residents stop
//! work tabs    opened again on demand      closed
//! data         kept either way
//! ```
//!
//! Both an open tree's commands and the model's context follow a switch at
//! once: plugin commands reach the model through appended `capabilities`
//! context blocks rather than the static system prompt, so switching a plugin
//! or feature takes effect on the next request without invalidating the prompt
//! cache.
//!
//! Plugins are trusted with every user's data: a plugin serves every user of
//! the program, and choosing the plugins is the deployment's decision, made
//! when it is built. The host must not:
//!
//! - See the program's state but through its store and its `ProductPort`.
//! - Reach a device.
//! - Know an agent's session.
//! - Hold the logic of one plugin.

mod commands;
mod features;
mod oauth;
mod registry;
mod secrets;
pub mod store;
mod user;
mod web;

pub use oauth::{Callback, CallbackError};
pub use web::client as web_client;
pub use features::FeatureError;
pub use registry::{Plugins, Registry, RegistryError};
pub use commands::PluginCapability;
pub use user::{
    Adopted, AgentNotice, CommandAsk, CommandToRun, Place, PluginMessage, ReadOn, RunAsk,
    ContextAsk, Found, Lost, MediaCall, PluginBlock, Searches, PageCall, PageCallError, WorkError, PluginToolset, ProductPort,
    ScriptOn, SwitchError, Switched, UserPlugins, VideoJob,
};
