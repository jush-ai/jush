//! What Skydive's service says and is told over a session's channel, as far as
//! a task needs it. The service has no public interface: an event or a command
//! this does not know is passed over, never refused, and stands in the task's
//! log.

use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

/// An event of the service.
#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
pub enum ServiceEvent {
    #[serde(rename = "session.created")]
    Created {},
    #[serde(rename = "session.closed")]
    Closed {
        #[serde(default)]
        reason: String,
    },
    #[serde(rename = "error")]
    Error { error: ServiceError },
    #[serde(rename = "computer.commands")]
    Commands {
        #[serde(default)]
        updates: Vec<CommandUpdate>,
    },
    /// Its safety check looks at what it is about to do; nothing runs until it
    /// ends.
    #[serde(rename = "computer.safety.started")]
    SafetyStarted {},
    #[serde(rename = "computer.safety.finished")]
    SafetyFinished {
        #[serde(default)]
        outcome: String,
        #[serde(default)]
        explanation: Option<String>,
    },
    #[serde(rename = "memory.update")]
    MemoryUpdate { update: Value },
    #[serde(rename = "memory.history.request")]
    MemoryPage(PageRequest),
    #[serde(rename = "memory.attachment.request")]
    MemoryAttachment { attachment_id: Value, transfer_id: Value },
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
pub struct ServiceError {
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub message: String,
}

/// A page of the task's memory it asks for.
#[derive(Debug, Clone, Deserialize)]
pub struct PageRequest {
    pub origin_revision: u64,
    pub page_index: u64,
}

/// A step of a command on its way: only one that is `ready` runs.
#[derive(Debug, Deserialize)]
pub struct CommandUpdate {
    pub op: String,
    pub command_id: String,
    #[serde(default)]
    pub command: Option<Value>,
    /// When the picture it was planned on was captured, in milliseconds of
    /// NTP time; none for one planned on no picture, such as a stop.
    #[serde(default)]
    pub input_video_capture_ntp_ms: Option<u64>,
}

/// A place along one side of the picture.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
pub struct Axis {
    #[serde(default)]
    pub absolute: Option<f64>,
    #[serde(default)]
    pub relative: Option<f64>,
}

impl Axis {
    /// The place it names, from `now`.
    pub fn from(self, now: f64) -> f64 {
        self.absolute.or(self.relative.map(|by| now + by)).unwrap_or(now)
    }
}

/// A key, by its name or by the character it types.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct KeyName {
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub character: Option<String>,
}

/// What Skydive does.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type")]
pub enum Command {
    #[serde(rename = "computer.move")]
    Move { x: Axis, y: Axis },
    #[serde(rename = "computer.click")]
    Click {
        #[serde(default)]
        button: Option<String>,
        #[serde(default)]
        count: Option<u8>,
        #[serde(default)]
        x: Option<Axis>,
        #[serde(default)]
        y: Option<Axis>,
    },
    /// Presses a button and holds it: the moves that follow drag, until its
    /// release.
    #[serde(rename = "computer.drag")]
    Drag {
        #[serde(default)]
        button: Option<String>,
    },
    #[serde(rename = "computer.scroll")]
    Scroll {
        #[serde(default)]
        dx: f64,
        #[serde(default)]
        dy: f64,
    },
    #[serde(rename = "computer.press")]
    Press(KeyName),
    #[serde(rename = "computer.hold")]
    Hold {
        #[serde(default)]
        button: Option<String>,
        #[serde(flatten)]
        key: KeyName,
    },
    /// Lets go a button or a key, or everything held when it names none.
    #[serde(rename = "computer.release")]
    Release {
        #[serde(default)]
        button: Option<String>,
        #[serde(flatten)]
        key: KeyName,
    },
    #[serde(rename = "computer.text")]
    Text { text: String },
    #[serde(rename = "computer.sleep", alias = "computer.wait")]
    Sleep {
        #[serde(default)]
        ms: Option<u64>,
    },
    /// Writes with the tool `text1`, or draws, where the session names drawing.
    #[serde(rename = "computer.ink")]
    Ink {
        #[serde(default)]
        tool: String,
        #[serde(default)]
        text: String,
    },
    /// Writes on the picture, as it does where the session names no drawing.
    #[serde(rename = "computer.label")]
    Label {
        #[serde(default)]
        text: String,
    },
    /// It gives control back.
    #[serde(rename = "computer.stop", alias = "computer.hangup")]
    Stop {},
    #[serde(other)]
    Unknown,
}

/// What became of a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Done, at this time of the peer's clock.
    Done(u64),
    /// Not done: the screen has moved on from the picture it was planned on,
    /// or something came first.
    Stale,
    /// Not done: this side has no such command.
    Unsupported,
    /// Not done: the screen refused it.
    Refused,
}

/// The most results the service takes in one event: it refuses an event with
/// more, and Skydive then doesn't know what it did.
pub const MOST_RESULTS: usize = 32;

/// The results of several commands, in one event.
pub fn results(results: &[(String, Outcome)], held_modifiers: &[&str]) -> Value {
    let results: Vec<Value> = results
        .iter()
        .map(|(id, outcome)| match outcome {
            Outcome::Done(at) => json!({"command_id": id, "status": "succeeded", "timestamp": at}),
            Outcome::Stale => json!({"command_id": id, "status": "skipped", "code": "stale_context"}),
            Outcome::Unsupported => json!({"command_id": id, "status": "failed", "code": "invalid_command"}),
            Outcome::Refused => json!({"command_id": id, "status": "failed", "code": "execution_failed"}),
        })
        .collect();
    json!({
        "type": "computer.command.results",
        "event_id": event_id(),
        "held_modifiers": held_modifiers,
        "results": results,
    })
}

/// Tells Skydive `text`, which its memory then names by `submission`.
pub fn say(text: &str, submission: &str) -> Value {
    json!({
        "type": "input.text.append",
        "event_id": event_id(),
        "submission_id": submission,
        "source": "typed",
        "text": text,
    })
}

pub fn close() -> Value {
    json!({"type": "session.close", "event_id": event_id()})
}

/// The answer to a request for a file of the memory, which holds none.
pub fn no_attachment(attachment_id: &Value, transfer_id: &Value) -> Value {
    json!({
        "type": "memory.attachment.unavailable",
        "event_id": event_id(),
        "attachment_id": attachment_id,
        "transfer_id": transfer_id,
    })
}

pub fn event_id() -> String {
    Uuid::new_v4().to_string()
}
