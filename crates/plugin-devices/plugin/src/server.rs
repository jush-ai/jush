//! What the plugin asks Jush's server through the starter
//! ([`jush_plugin_interface::PluginPort::starter`]), and what the server
//! answers. A refusal comes back as the port's failure, in the words the
//! agent reads.

use std::collections::BTreeSet;

use jush_plugin_interface::PluginPort;
use jush_web_api_protocol::devices::InstallCommands;
use jush_web_api_protocol::ids::{ConversationId, DeviceId, PortForwardId};
use jush_web_api_protocol::port_forwards::{PortForwardDto, PortForwardPatch};
use jush_plugin_interface::PortFailure;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// A message to the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum ToServer {
    /// What the server keeps of the user's devices: [`ServerFacts`].
    Facts,
    /// The user's Cloud, made on its first use: its [`DeviceId`].
    Cloud,
    /// Has `conversation` reach `device`, so its page reads the files of a
    /// device no command ran on yet: `()`.
    Reach { conversation: ConversationId, device: DeviceId },
    /// The commands that install a runner that connects to the server:
    /// `Option<InstallCommands>`, none while nothing serves the installers.
    InstallCommands,
    /// Pairs the runner waiting under `code`, on a new device or in the
    /// place of `replace`, which keeps its id, name, projects and
    /// conversations: the [`PairedDevice`].
    Pair {
        code: String,
        replace: Option<DeviceId>,
        ephemeral: bool,
        restricted: bool,
    },
    /// Revokes `device`: the [`Revoked`] projects.
    Revoke { device: DeviceId },
    /// The user's port forwards, oldest first, each with what it does now:
    /// `Vec<PortForwardDto>`.
    Forwards,
    /// Adds a port forward: the new `PortForwardDto`.
    AddForward { patch: PortForwardPatch },
    /// Removes a port forward: `()`.
    RemoveForward { id: PortForwardId },
}

/// What the server keeps of the user's devices that `jush device` tells
/// the agent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServerFacts {
    /// The user's Cloud, once it is made.
    pub cloud: Option<DeviceId>,
    /// The devices revoked by themselves once they are offline.
    pub ephemeral: BTreeSet<DeviceId>,
    /// The devices whose runners replace themselves now.
    pub updating: BTreeSet<DeviceId>,
}

/// A device [`ToServer::Pair`] paired.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PairedDevice {
    pub id: DeviceId,
    pub name: String,
    /// Whether it is restricted, as one that took the place of a restricted
    /// device is without being asked.
    pub restricted: bool,
}

/// What [`ToServer::Revoke`] removed with the device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Revoked {
    /// The names of the projects that went with it.
    pub projects: Vec<String>,
}

/// The installers' commands, as [`ToServer::InstallCommands`] answers.
pub type Installers = Option<InstallCommands>;

/// What the server answers to `message`.
pub(crate) async fn ask<T: DeserializeOwned>(port: &PluginPort, message: ToServer) -> Result<T, PortFailure> {
    let message = serde_json::to_value(message).expect("a message encodes as JSON");
    let answer = port.starter(message).await?;
    Ok(serde_json::from_value(answer).expect("the server answers what the message asks"))
}

/// Forwards as the server lists them.
pub type Forwards = Vec<PortForwardDto>;
