//! `edit`'s patch: what of the entry `show --json` prints, edited, changes.

use jush_plugin_interface::PluginError;
use jush_web_api_protocol::providers::ProviderPatch;
use serde_json::{Map, Value};

use crate::shown::ShownEntry;

/// The patch that `text`, a JSON merge patch of the entry `shown` prints,
/// asks for (RFC 7396), none when it changes nothing, and the fields it
/// gave other values of what `show` prints beside the entry.
///
/// - A field that holds the value shown changes nothing and is dropped, in
///   an object as at the top, so the printed entry, edited, goes back as it
///   is.
/// - What is printed beside the entry, such as its status, is left out
///   whatever it holds, as Kubernetes leaves a resource's status out of an
///   update: it changes by itself between a `show` and an `edit`, and its
///   commands, not `edit`, change what of it is the user's.
/// - A field of the entry that no patch changes, such as its id, is
///   refused by its name when it holds another value, as one the patch
///   does not know is.
/// - The key is refused, which a transcript would keep; `null`, which
///   removes it as Settings does, is not.
pub(crate) fn entry_patch(shown: &ShownEntry, text: &str) -> Result<(Option<Map<String, Value>>, Vec<String>), PluginError> {
    let patch: Value = serde_json::from_str(text)
        .map_err(|error| PluginError::failed(format!("stdin: give the changes as a JSON object, such as {{\"label\": \"Team gateway\"}}: {error}")))?;
    let Value::Object(mut patch) = patch else {
        return Err(PluginError::failed("stdin: give the changes as a JSON object, such as {\"label\": \"Team gateway\"}"));
    };
    if patch.get("apiKey").is_some_and(|key| !key.is_null()) {
        return Err(PluginError::failed("apiKey: pipe the key in with --api-key-stdin, which keeps it out of the patch; null removes it"));
    }
    let entry = serde_json::to_value(&shown.entry).expect("an entry serializes");
    let shown = serde_json::to_value(shown).expect("a shown entry serializes");
    let mut left = Vec::new();
    patch.retain(|field, value| {
        let beside = entry.get(field).is_none() && shown.get(field).is_some();
        if beside && shown.get(field) != Some(value) {
            left.push(field.clone());
        }
        !beside
    });
    let changes = changed_fields(patch, &entry);
    if changes.is_empty() {
        return Ok((None, left));
    }
    let settings = schemars::schema_for!(ProviderPatch);
    let settings = settings.get("properties").and_then(|properties| properties.as_object());
    if let Some(field) = changes.keys().find(|field| !settings.is_some_and(|settings| settings.contains_key(*field))) {
        return Err(PluginError::failed(if entry.get(field).is_some() {
            format!("{field}: the entry's own, which no edit changes")
        } else {
            format!("{field}: no such setting; `jush providers show --json` prints each")
        }));
    }
    // A value the setting does not take is refused here, as what stdin gave.
    serde_json::from_value::<ProviderPatch>(Value::Object(changes.clone()))
        .map_err(|error| PluginError::failed(format!("stdin: {error}")))?;
    Ok((Some(changes), left))
}

/// The fields of `patch` whose values differ from `shown`'s, an object's
/// own fields compared one by one.
fn changed_fields(
    patch: Map<String, Value>,
    shown: &Value,
) -> Map<String, Value> {
    patch
        .into_iter()
        .filter_map(|(field, value)| {
            let was = shown.get(&field);
            match (value, was) {
                (value, Some(was)) if value == *was => None,
                (Value::Object(fields), Some(was @ Value::Object(_))) => {
                    let fields = changed_fields(fields, was);
                    (!fields.is_empty()).then_some((field, Value::Object(fields)))
                }
                (value, _) => Some((field, value)),
            }
        })
        .collect()
}

