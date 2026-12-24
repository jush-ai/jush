//! The form of a job's start record on disk
//! ([`START_RECORD`](crate::tasks::START_RECORD)), which a runner of an
//! earlier release reads too.
//!
//! A runner that replaces itself leaves its jobs running, and the next one
//! takes each over by its record. The next one is of a later release after an
//! upgrade, and of an earlier one after a rollback, and either refuses a
//! member it does not know: the job would be told as lost while its shell runs
//! on, with nobody to stop it. The record therefore keeps the names of
//! protocol 71, and what that protocol did not know lies where its runner
//! looks past it:
//!
//! ```text
//! in the runner                   in the record
//! a command's failure             failureOutput
//! a command's output.description  successOutput
//! context.command.browserProfile  context.browserProfile
//! ```
//!
//! A record that has the runner's own names, as the releases between wrote
//! it, is read as well.
//!
//! It goes with the other migrations when the history starts again at the
//! first formal release.

use serde_json::{Map, Value, json};

/// The member of a context that holds its command context's browser profile.
const BROWSER_PROFILE: &str = "browserProfile";

/// Gives the record `record` the names it has on disk.
pub fn write(record: &mut Value) {
    if let Some(context) = record.get_mut("context").and_then(Value::as_object_mut) {
        let profile = context
            .get_mut("command")
            .and_then(Value::as_object_mut)
            .and_then(|command| command.remove(BROWSER_PROFILE));
        if let Some(profile) = profile {
            context.insert(BROWSER_PROFILE.into(), profile);
        }
    }
    each_command(record, &mut |command| {
        if let Some(failure) = command.remove("failure") {
            command.insert("failureOutput".into(), failure);
        }
        let description = command
            .get_mut("output")
            .and_then(Value::as_object_mut)
            .and_then(|output| output.remove("description"));
        if let Some(description) = description {
            command.insert("successOutput".into(), description);
        }
    });
}

/// Gives the record `record` the names the runner knows.
pub fn read(record: &mut Value) {
    if let Some(context) = record.get_mut("context").and_then(Value::as_object_mut)
        && let Some(profile) = context.remove(BROWSER_PROFILE)
        && let Some(command) = context.get_mut("command").and_then(Value::as_object_mut)
    {
        command.insert(BROWSER_PROFILE.into(), profile);
    }
    each_command(record, &mut |command| {
        if let Some(failure) = command.remove("failureOutput") {
            command.insert("failure".into(), failure);
        }
        if let Some(description) = command.remove("successOutput")
            && let Some(output) = command.entry("output").or_insert_with(|| json!({})).as_object_mut()
        {
            output.insert("description".into(), description);
        }
    });
}

/// Hands `change` each command of the record's manifest.
fn each_command(record: &mut Value, change: &mut impl FnMut(&mut Map<String, Value>)) {
    let Some(roots) = record.pointer_mut("/context/manifest/roots").and_then(Value::as_object_mut) else {
        return;
    };
    for tree in roots.values_mut().filter_map(|root| root.get_mut("tree")) {
        each_below(tree, change);
    }
}

/// Hands `change` the command `node`, or each one below the group `node`.
fn each_below(node: &mut Value, change: &mut impl FnMut(&mut Map<String, Value>)) {
    let Some(node) = node.as_object_mut() else {
        return;
    };
    match node.get_mut("subcommands").and_then(Value::as_array_mut) {
        Some(subcommands) => {
            for subcommand in subcommands {
                each_below(subcommand, change);
            }
        }
        None => change(node),
    }
}
