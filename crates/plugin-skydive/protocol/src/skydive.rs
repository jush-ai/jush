//! The `skydive.*` operations: a task as every side reads it, each
//! operation's input and result, and their failures.
//!
//! Inputs are the flat argument objects a command's flags and positionals
//! make; results are what `--json` prints. `tidy`, `offer`, `answer`,
//! `notices` and `notified` are the plugin's own: no command names them.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::rust::unwrap_or_skip;

/// The prefix of every operation's name, such as `skydive.run`.
pub const PREFIX: &str = "skydive.";

numbered!(
    /// A task's id in the conversation, which `run` prints: `sd` and the
    /// task's number, given once across the conversation's devices.
    TaskId,
    "sd",
    "a task id, such as sd1"
);

closed_set! {
    /// Where a task is.
    pub enum TaskState {
        /// Connected to Skydive, or connecting.
        Working = "working",
        /// Skydive gave control back, or someone stopped it.
        Stopped = "stopped",
        /// Its connection failed; `failure` says why.
        Failed = "failed",
    }
}

closed_set! {
    /// Who wrote a line of a task, or stopped it.
    pub enum Speaker {
        Agent = "agent",
        /// The user, in the task's window.
        User = "user",
        Skydive = "skydive",
    }
}

/// One text of a task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
pub struct TaskLine {
    #[garde(skip)]
    pub by: Speaker,
    #[garde(skip)]
    pub text: String,
}

/// A task as it is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Task {
    #[garde(skip)]
    pub id: TaskId,
    /// What its screen is called, such as `Browser t1` or `iPhone 17 m1`.
    #[garde(skip)]
    pub surface: String,
    #[garde(skip)]
    pub state: TaskState,
    /// When its last connection started, in milliseconds since the Unix
    /// epoch.
    #[garde(skip)]
    #[schemars(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
    pub started_at: u64,
    /// When that connection ended; none while the task works.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "u64", range(max = jush_shared_types::MAX_SAFE_INTEGER))]
    #[garde(skip)]
    pub ended_at: Option<u64>,
    /// Everything written in it, in order: the task first.
    #[garde(skip)]
    pub lines: Vec<TaskLine>,
    /// Who stopped it: Skydive once it was done or had a question; none while
    /// the task works or when it failed.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "Speaker")]
    #[garde(skip)]
    pub stopped_by: Option<Speaker>,
    /// Why it failed.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "String")]
    #[garde(skip)]
    pub failure: Option<String>,
    /// The file of its last picture on the device, once it had one.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "String")]
    #[garde(skip)]
    pub picture: Option<String>,
    /// The file of every message Jush and the service sent each other, one
    /// JSON object a line; none for a task from before there was one.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "String")]
    #[garde(skip)]
    pub log: Option<String>,
    /// The number of its window, counted from 1 each time one opens; none
    /// once it closed.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "u32")]
    #[garde(skip)]
    pub window: Option<u32>,
}

/// Declares the operations: each name, its input and its result, the
/// [`SkydiveOperation`] that decodes them, and [`OPERATIONS`].
macro_rules! operations {
    ($($name:literal => $variant:ident($input:ident) -> $result:ident;)*) => {
        /// A decoded `skydive.*` operation and its checked input.
        #[derive(Debug, Clone, PartialEq)]
        pub enum SkydiveOperation {
            $($variant($input),)*
        }

        /// Every operation's full name, as the descriptor lists them.
        pub const OPERATIONS: &[&str] = &[$(concat!("skydive.", $name),)*];

        impl SkydiveOperation {
            /// Decodes the operation `name`, without its prefix.
            pub fn parse(name: &str, args: serde_json::Value) -> Result<Self, crate::OperationError> {
                match name {
                    $($name => Ok(Self::$variant(jush_shared_types::decode_value(args)?)),)*
                    _ => Err(crate::OperationError::Unknown(format!("{PREFIX}{name}"))),
                }
            }

            /// Its name, without the prefix.
            pub fn name(&self) -> &'static str {
                match self {
                    $(Self::$variant(_) => $name,)*
                }
            }
        }
    };
}

operations! {
    "run" => Run(RunInput) -> Task;
    "send" => Send(SendInput) -> Task;
    "surface" => Surface(SurfaceInput) -> SurfaceResult;
    "list" => List(ListInput) -> ListResult;
    "show" => Show(ShowInput) -> Task;
    "stop" => Stop(StopInput) -> Task;
    "close" => Close(CloseInput) -> Task;
    "tidy" => Tidy(TidyInput) -> TidyResult;
    "offer" => Offer(OfferInput) -> OfferResult;
    "answer" => Answer(AnswerInput) -> AnswerResult;
    "notices" => Notices(NoticesInput) -> NoticesResult;
    "notified" => Notified(NotifiedInput) -> NotifiedResult;
}

/// `run`: hands a task to Skydive.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct RunInput {
    /// What to do on the screen, in words, and what to report back
    #[garde(length(chars, min = 1))]
    pub task: String,
    /// The address of a screen: what jush browser surface t1 or jush mobile surface m1 prints, or the socket of a program of yours
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "String")]
    #[garde(inner(length(chars, min = 1)))]
    pub surface: Option<String>,
    /// In place of --surface, the command of a program of yours that is a screen over its stdin and stdout, such as "python3 screen.py"; jush skydive surface shows how to write one
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "String")]
    #[garde(inner(length(chars, min = 1)))]
    pub via: Option<String>,
    /// What Skydive reads beside the task, word for word, all the while: what the screen is, what its keys and gestures do, how to report, when to stop. Jush adds nothing to it, and without it Skydive has the task alone
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "String")]
    #[garde(inner(length(chars, min = 1)))]
    pub context: Option<String>,
    /// How much Skydive thinks: none, xlow, low, medium, high, xhigh, 2xhigh, 3xhigh or max; without it the service's own choice, xhigh. Less is quicker, and gives up sooner
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "String")]
    #[garde(inner(length(chars, min = 1)))]
    pub effort: Option<String>,
    /// Anything else of the session OpenAI's service takes: a JSON object laid over what Jush sends, whose null leaves a field out, such as '{"computer":{"platform":"windows"}}'
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "String")]
    #[garde(inner(length(chars, min = 1)))]
    pub session: Option<String>,
    /// End the task as failed once Skydive neither acted nor wrote for this many seconds; without it nothing ends it but Skydive, you or the user
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "u32")]
    #[garde(inner(range(min = 1)))]
    pub idle: Option<u32>,
}

/// `surface`: how to make a surface.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
pub struct SurfaceInput {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SurfaceResult {
    pub guide: String,
}

/// `send`: tells a task something.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct SendInput {
    /// Task id, such as sd1
    #[garde(skip)]
    pub id: TaskId,
    /// What to tell Skydive
    #[garde(length(chars, min = 1))]
    pub text: String,
}

/// `list`: the conversation's tasks on this device.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
pub struct ListInput {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListResult {
    pub tasks: Vec<Task>,
}

/// `show`: one task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
pub struct ShowInput {
    /// Task id, such as sd1
    #[garde(skip)]
    pub id: TaskId,
}

/// `stop`: ends a task's connection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
pub struct StopInput {
    /// Task id, such as sd1
    #[garde(skip)]
    pub id: TaskId,
}

/// `close`: the user closed a task's window, which stops the task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
pub struct CloseInput {
    #[garde(skip)]
    pub id: TaskId,
    /// The window's number: a window that opened since stays.
    #[garde(skip)]
    pub window: u32,
}

/// `tidy`: closes the window of each task that does not work and that nobody
/// looks at.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
pub struct TidyInput {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TidyResult {
    /// The tasks whose window stays.
    pub left: Vec<TaskId>,
}

/// `offer`: what a connecting task offers OpenAI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
pub struct OfferInput {
    #[garde(skip)]
    pub id: TaskId,
}

/// A connection's offer, which the backend sends with the subscription's
/// sign-in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Offer {
    /// The connection it is of; its answer names it.
    pub attempt: String,
    /// The session, in the service's terms.
    pub session: serde_json::Value,
    pub sdp: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OfferResult {
    /// None once it was answered, or when the task ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offer: Option<Offer>,
}

/// `answer`: what became of an offer, a [`Answer`] on standard input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
pub struct AnswerInput {
    #[garde(skip)]
    pub id: TaskId,
    #[garde(length(min = 1))]
    pub attempt: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Answer {
    /// The service took it; `sdp` is its answer.
    Opened {
        #[garde(skip)]
        sdp: String,
    },
    /// No session was opened, for this reason, a sentence the agent and the
    /// user read.
    Refused {
        #[garde(length(min = 1))]
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AnswerResult {}

/// `notices`: what the agent was not told yet of a task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
pub struct NoticesInput {
    #[garde(skip)]
    pub id: TaskId,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoticesResult {
    pub notices: Vec<Notice>,
}

/// How a connection ended that the user began in the task's window: no
/// command of the agent follows it, so its end is told on its own.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Notice {
    /// Its id, the same each time it is told.
    pub id: String,
    /// When the connection ended, in milliseconds since the Unix epoch.
    #[schemars(range(max = jush_shared_types::MAX_SAFE_INTEGER))]
    pub at: u64,
    /// The name of the task's surface.
    pub surface: String,
    /// What the agent reads.
    pub text: String,
}

/// `notified`: the agent was told a [`Notice`], which goes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
pub struct NotifiedInput {
    #[garde(skip)]
    pub id: TaskId,
    /// The notice's id.
    #[garde(length(min = 1))]
    pub notice: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NotifiedResult {}

closed_set! {
    /// Why an operation failed.
    pub enum SkydiveErrorCode {
        InvalidInput = "invalid_input",
        /// The conversation has no such task on this device, or its files are
        /// gone.
        TaskNotFound = "task_not_found",
        /// Nothing offers a screen at the address any more.
        SurfaceGone = "surface_gone",
        /// The task's connection failed.
        TaskFailed = "task_failed",
        IoError = "io_error",
        Cancelled = "cancelled",
    }
}

/// A failed operation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SkydiveFailure {
    pub code: SkydiveErrorCode,
    pub message: String,
}

/// What a failed operation writes to stderr under `--json`, and what a
/// package call's failure carries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FailureDocument {
    pub error: SkydiveFailure,
}

/// The message the package sends its plugin when a conversation's tasks
/// change: one that started, a window that opened or closed, an offer that
/// waits, or a notice for the agent. It names the tasks alone, since a
/// message is bounded and the runner sends the last one again when it
/// connects: the plugin asks for the rest. It says nothing of what a running
/// task does, which its window follows on a stream of its own.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, garde::Validate)]
#[serde(deny_unknown_fields)]
pub struct SkydiveMessage {
    /// The tasks whose offer waits for its answer.
    #[garde(skip)]
    pub offering: Vec<TaskId>,
    /// The tasks that have a [`Notice`] the agent was not told yet.
    #[garde(skip)]
    pub notifying: Vec<TaskId>,
}

/// The operands a command line gives in order, before its flags.
pub fn positionals(name: &str) -> &'static [&'static str] {
    match name {
        "run" => &["task"],
        "send" => &["id", "text"],
        "show" | "stop" => &["id"],
        _ => &[],
    }
}
