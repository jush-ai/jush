//! What the user set in Settings › Simulators, kept as the value every command
//! of theirs carries ([`COMMAND_SETTINGS`]): the device reads it itself, also a
//! restricted one, whose commands reach no backend. No command of the agent's
//! changes it.

use jush_command_package_mobile_protocol::mobile::CommandSettings;
use jush_plugin_interface::{COMMAND_SETTINGS, PluginPort, PortFailure, PortRefusal, StoredValue};

/// The user's settings; the defaults until they change one.
pub(crate) async fn read(port: &PluginPort) -> Result<CommandSettings, PortFailure> {
    Ok(settings(port.value(COMMAND_SETTINGS).await?.as_ref()))
}

fn settings(stored: Option<&StoredValue>) -> CommandSettings {
    stored.and_then(|stored| serde_json::from_value(stored.value.clone()).ok()).unwrap_or_default()
}

/// Changes the user's settings by `change`.
pub(crate) async fn write(port: &PluginPort, change: impl Fn(&mut CommandSettings)) -> Result<(), PortFailure> {
    loop {
        let stored = port.value(COMMAND_SETTINGS).await?;
        let mut settings = settings(stored.as_ref());
        change(&mut settings);
        let value = serde_json::to_value(settings).expect("the settings serialize");
        match port.write_value(COMMAND_SETTINGS, value, stored.map(|stored| stored.revision)).await {
            Ok(_) => return Ok(()),
            // Another write came first: the last one wins, as a switch does.
            Err(PortFailure::Refused(PortRefusal::Conflict)) => {}
            Err(failure) => return Err(failure),
        }
    }
}
