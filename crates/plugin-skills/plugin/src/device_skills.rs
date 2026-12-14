//! The user's switch of device skills: whether each conversation is also
//! offered the skills in `~/.agents/skills` of its primary device, read where
//! they are (`local.rs`). It is off until the user turns it on, since it makes
//! what a conversation is offered depend on the device it runs on.
//!
//! The switch is one of the plugin's values, beside the sources, under a key
//! no source's id can take: a source's id is hexadecimal. The manifest names
//! it, so the backend reads it before it searches a home or watches a device
//! for one.

use jush_plugin_interface::{PluginError, PluginPort};
use serde_json::Value;

use crate::sources;

pub(crate) const KEY: &str = "device_skills";

/// Whether the user has device skills on.
pub(crate) async fn read(port: &PluginPort) -> Result<bool, PluginError> {
    Ok(port.value(KEY).await?.is_some_and(|stored| stored.value == Value::Bool(true)))
}

/// Turns device skills on or off for the user.
pub(crate) async fn write(port: &PluginPort, on: bool) -> Result<(), PluginError> {
    loop {
        let revision = port.value(KEY).await?.map(|stored| stored.revision);
        match port.write_value(KEY, Value::Bool(on), revision).await {
            Ok(_) => return Ok(()),
            // Another write came first: the last one wins, as a switch does.
            Err(failure) if sources::conflict(&failure) => {}
            Err(failure) => return Err(failure.into()),
        }
    }
}
