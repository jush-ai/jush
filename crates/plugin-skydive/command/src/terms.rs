//! What a session with OpenAI's service is asked for: the agent's own terms,
//! laid over the few that the service requires.
//!
//! Jush says nothing to Skydive in words of its own, chooses nothing in the
//! service's place, and the task's log shows the whole session. A field nobody
//! gave is left out, so what the service does without it holds, also once that
//! changes.

use jush_live_view_protocol::Platform;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::error::SkydiveError;

/// The terms of a task's sessions, as its agent gave them.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Terms {
    /// The part of the session that the agent names.
    pub session: Map<String, Value>,
    /// The seconds without an action or a word that end the task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle: Option<u32>,
}

impl Terms {
    /// The terms of `run`'s options.
    pub fn new(
        session: Option<String>,
        context: Option<String>,
        effort: Option<String>,
        idle: Option<u32>,
    ) -> Result<Self, SkydiveError> {
        let mut session: Map<String, Value> = match session {
            Some(text) => serde_json::from_str(&text)
                .map_err(|error| SkydiveError::Usage(format!("--session is no JSON object: {error}")))?,
            None => Map::new(),
        };
        // What Skydive remembers goes on with each connection, so a copy of it
        // would only disagree with what Jush answers the service later.
        if let Some(field) = ["history", "state_snapshot"].into_iter().find(|field| session.contains_key(*field)) {
            return Err(SkydiveError::Usage(format!("{field} in --session is the task's memory, which Jush keeps")));
        }
        let twice = |option: &str, field: &str| {
            SkydiveError::Usage(format!("{option} and --session both give {field}: give it once"))
        };
        if let Some(context) = context
            && session.insert("context".to_owned(), context.into()).is_some()
        {
            return Err(twice("--context", "context"));
        }
        if let Some(effort) = effort {
            let computer = session.entry("computer").or_insert_with(|| json!({}));
            let Some(computer) = computer.as_object_mut() else {
                return Err(SkydiveError::Usage("computer in --session is no JSON object".to_owned()));
            };
            if computer.insert("reasoning_effort".to_owned(), effort.into()).is_some() {
                return Err(twice("--effort", "computer.reasoning_effort"));
            }
        }
        Ok(Self { session, idle })
    }

    /// The platform whose keys Skydive presses: the service knows two.
    pub fn platform(&self) -> Platform {
        match self.session.get("computer").and_then(|computer| computer["platform"].as_str()) {
            Some("windows") => Platform::Windows,
            _ => Platform::Mac,
        }
    }

    /// The session, whose `memory` Jush keeps for the service.
    pub fn session(&self, memory: Value) -> Value {
        let mut session = json!({
            "type": "skydive",
            "computer": {
                // Required; the service knows `macos` and `windows` alone.
                "platform": "macos",
                // Required: the service refuses a client that does not say when
                // its actions were done, and Jush's results do.
                "timing": {"sleep_mode": "relative", "client_monotonic": true, "client_action_freshness": true},
            },
        });
        lay(&mut session, Value::Object(self.session.clone()));
        lay(&mut session, memory);
        session
    }
}

/// Lays `over` on `under` as a JSON Merge Patch (RFC 7396): an object field by
/// field, a null as the field's absence.
fn lay(under: &mut Value, over: Value) {
    let Value::Object(over) = over else {
        *under = over;
        return;
    };
    if !under.is_object() {
        *under = json!({});
    }
    let fields = under.as_object_mut().expect("it is an object");
    for (name, value) in over {
        if value.is_null() {
            fields.remove(&name);
        } else {
            lay(fields.entry(name).or_insert(Value::Null), value);
        }
    }
}
