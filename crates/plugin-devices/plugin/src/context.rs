//! The plugin's context block: the devices the conversation has attached,
//! and after a move, how to reach the device it left.
//!
//! An agent reads a block before its first request, and again whenever the
//! line of attached devices changed since the latest it read, or a move left
//! a device it was not told of. The block says nothing of a device's
//! connection, which holds only while it is written: `jush device list` tells
//! it.

use std::collections::HashMap;

use jush_plugin_interface::{CoreDevice, PluginError, PluginPort};
use jush_web_api_protocol::ids::{ConversationId, DeviceId};

use crate::store::{Attached, Store};

/// What opens a block's line of attached devices.
const ATTACHED: &str = "Attached devices: ";

/// The line of a block after the attached devices changed.
const ATTACHED_CHANGED: &str = "[Attached devices changed]";

const LIST: &str = " `jush device list` shows all of the user's devices; a `shell` call with `device` runs on any of them, attaching it first.";

/// The block for an agent of `conversation` whose blocks since its last
/// compaction are `seen`, oldest first; none when it read what holds now.
pub(crate) async fn context(
    store: &Store,
    port: &PluginPort,
    conversation: &ConversationId,
    seen: &[String],
) -> Result<Option<String>, PluginError> {
    let attached = store.attached(port, conversation).await?;
    let devices = port.devices().await?;
    let primary = port.conversation(conversation.clone()).await?.and_then(|facts| facts.device);
    let names = attached.names(primary.as_ref(), &devices);
    Ok(block(&attached, &devices, &names, seen))
}

fn block(attached: &Attached, devices: &[CoreDevice], names: &HashMap<DeviceId, String>, seen: &[String]) -> Option<String> {
    let line = attached_line(attached, devices, names);
    let departed = departed_sentence(attached, names).filter(|sentence| !seen.iter().any(|text| text.contains(sentence)));
    let read = seen
        .iter()
        .rev()
        .find_map(|text| text.lines().find(|line| line.starts_with(ATTACHED)));
    if read == Some(line.as_str()) && departed.is_none() {
        return None;
    }
    let mut lines = Vec::new();
    match departed {
        Some(sentence) => lines.push(sentence),
        None if read.is_some() => lines.push(ATTACHED_CHANGED.to_owned()),
        None => {}
    }
    lines.push(line);
    Some(lines.join("\n"))
}

/// The attached devices as one line: each one's name, id and directory,
/// whether it is restricted, and how to reach the others.
fn attached_line(attached: &Attached, devices: &[CoreDevice], names: &HashMap<DeviceId, String>) -> String {
    let entries: Vec<String> = attached
        .devices
        .iter()
        .filter_map(|each| {
            let device = devices.iter().find(|device| device.id == each.device)?;
            let name = names.get(&each.device)?;
            let directory = each
                .directory
                .clone()
                .or_else(|| device.home.clone())
                .unwrap_or_else(|| "its home directory".to_owned());
            let restricted = if device.restricted { ", restricted" } else { "" };
            Some(format!("\"{name}\" (attached {}{restricted}, shells start in {directory})", device.id))
        })
        .collect();
    if entries.is_empty() {
        return format!("{ATTACHED}none.{LIST}");
    }
    format!("{ATTACHED}{}.{LIST}", entries.join(", "))
}

/// How to reach the device the latest move left, while it stays attached.
fn departed_sentence(attached: &Attached, names: &HashMap<DeviceId, String>) -> Option<String> {
    let departed = attached.departed.as_ref()?;
    let name = names.get(&departed.device)?;
    let from = &departed.directory;
    Some(format!(
        "The previous device stays attached as \"{name}\": a `shell` call with `device: {name}` runs there, starting in {from}, and `jush device shell --device {name}` streams bytes between it and here (e.g. `jush device shell --device {name} \"tar c -C {from} .\" | tar x` pulls its files into the current directory)."
    ))
}
