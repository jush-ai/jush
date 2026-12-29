//! What an invocation carries to a native command: its operation, command
//! context, arguments, working directory and environment, and how it
//! completes.
//!
//! The command context travels from the backend to the residents like this:
//!
//! ```text
//! Backend: builds it, keeps it in the job's or stream's record
//!    | job_start { context }, resident_open { context }
//!    v
//! Runner: keeps it in the job's live execution context
//!    |-- native invocation { context, edits, cwd, env, args } --> resident
//!    `-- rpc_call { jobId } --> backend, which reads its own record
//! ```

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_with::rust::unwrap_or_skip;

use super::edits::EditContext;

/// The most language tags a [`CommandLocale`] carries.
pub const COMMAND_LOCALE_LANGUAGES: usize = 16;

/// Who started the work: an agent, by its number in the conversation as the
/// model knows it, or the conversation's user through a user stream. `User`
/// is a struct variant so that unknown fields are refused: serde ignores
/// them for a unit variant of an internally tagged enum.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, garde::Validate, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum CommandCaller {
    Agent {
        #[garde(range(max = crate::package::MAX_SAFE_INTEGER))]
        number: u64,
    },
    User {},
}

impl CommandCaller {
    pub fn agent(number: u64) -> Self {
        Self::Agent { number }
    }

    /// The number of the agent that started the work; none when the user
    /// did.
    pub fn agent_number(&self) -> Option<u64> {
        match self {
            Self::Agent { number } => Some(*number),
            Self::User {} => None,
        }
    }

    /// The folder inside the conversation's scratch directory that is the
    /// caller's own, `agent-<number>` for a subagent; none for the root
    /// agent and the user, whose scratch directory is the conversation's
    /// (`crates/runner-jobs/src/scratch.rs`).
    pub fn scratch_folder(&self) -> Option<String> {
        self.agent_number()
            .filter(|number| *number != 0)
            .map(|number| format!("agent-{number}"))
    }
}

/// The variable in which the runner names its scratch root, the directory
/// that holds every conversation's scratch directory on its device, for the
/// programs it starts (`crates/runner-jobs/src/scratch.rs`).
pub const SCRATCH_ROOT_ENV: &str = "JUSH_SCRATCH_ROOT";

/// The informational variable that names the running agent's number (`0` for
/// the main agent, `<n>` for a subagent). Jush never reads it for caller
/// identity; commands identify callers via the opaque job handle.
pub const AGENT_ENV: &str = "JUSH_AGENT";

/// The scratch root the runner named for this program; none for a program
/// the runner did not start.
pub fn scratch_root() -> Option<std::path::PathBuf> {
    std::env::var_os(SCRATCH_ROOT_ENV)
        .filter(|root| !root.is_empty())
        .map(std::path::PathBuf::from)
}

/// `conversation`'s scratch directory under `scratch_root`, or under the
/// system's temporary directory for a program without one.
pub fn scratch_directory(scratch_root: Option<&std::path::Path>, conversation: &str) -> std::path::PathBuf {
    scratch_root
        .map_or_else(|| std::env::temp_dir().join("scratch"), std::path::Path::to_path_buf)
        .join(scratch_name(conversation))
}

/// The name of `conversation`'s scratch directory under the scratch root:
/// the first 12 characters of its id, hyphens not counted, which
/// are 12 hex digits for the UUID a conversation has
/// (`crates/runner-jobs/src/scratch.rs`). Every writer of a scratch directory,
/// the runner and the backend alike, names it with this.
pub fn scratch_name(conversation: &str) -> String {
    conversation
        .chars()
        .filter(|character| *character != '-')
        .take(SCRATCH_NAME_CHARS)
        .collect()
}

/// Where a conversation's recordings are on a device (`crates/shared-recording`):
/// beside its scratch files, as [`scratch_directory`] places them. Every
/// program that records for a conversation names it with this; the runner
/// removes it when the conversation is archived or deleted
/// (`crates/runner-jobs/src/scratch.rs`).
pub fn recordings_directory(scratch_root: Option<&std::path::Path>, conversation: &str) -> std::path::PathBuf {
    scratch_directory(scratch_root, conversation).join(".recordings")
}

/// Where a conversation's browser profile is on a device: beside its scratch
/// files, as [`scratch_directory`] places them. Every Chrome the conversation
/// starts on the device runs on it, so its sign-ins outlast each browser; the
/// runner removes it with the recordings, when the conversation is archived
/// or deleted (`crates/runner-jobs/src/scratch.rs`).
pub fn browser_profile_directory(scratch_root: Option<&std::path::Path>, conversation: &str) -> std::path::PathBuf {
    scratch_directory(scratch_root, conversation).join(".browser")
}

/// Where a conversation's browser downloads are on a device, by the names the
/// pages gave them: in its scratch files, which the agent reads, as
/// [`scratch_directory`] places them. They outlast every browser; the
/// scratch directory's cleanup removes them (`crates/runner-jobs/src/scratch.rs`).
pub fn browser_downloads_directory(scratch_root: Option<&std::path::Path>, conversation: &str) -> std::path::PathBuf {
    scratch_directory(scratch_root, conversation).join("downloads")
}

/// Where the record of a conversation's open browser tabs is on a device, in
/// its browser profile: the next browser resident opens them again
/// (`crates/plugin-browser/command/src/tab_record.rs`). A release ends them,
/// so the runner removes it once the residents released the conversation,
/// also when no browser resident ran to hear the release
/// (`crates/runner-jobs/src/scratch.rs`).
pub fn browser_tab_record(scratch_root: Option<&std::path::Path>, conversation: &str) -> std::path::PathBuf {
    browser_profile_directory(scratch_root, conversation).join("tabs.json")
}

/// Where the browser profile named `name` is on a device whose user's home
/// is `home`: a directory of the home, so it outlives every conversation
/// and a Cloud's stop and reset. Jush keeps no record of it; the directory
/// is the profile.
pub fn named_browser_profile(home: &std::path::Path, name: &str) -> std::path::PathBuf {
    home.join(".jush").join("browser-profiles").join(name)
}

/// Whether `name` can name a command or an input: an ASCII letter or digit,
/// then letters, digits, `_` and `-`.
pub fn is_command_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// Whether `name` can name a browser profile: a directory's name that every
/// system a device runs reads as itself alone. So 1 to 64 lowercase ASCII
/// letters, digits, `-` and `_`, none of the names Windows keeps for its
/// devices: macOS and Windows tell no case apart, and would take `Support`
/// and `support` for one directory under two names. The bound keeps the
/// profile's path, with Chrome's files below it, within the length Windows
/// allows a path.
pub fn is_browser_profile_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    let spelled = (1..=64).contains(&bytes.len())
        && bytes.iter().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-' || *byte == b'_');
    let device = matches!(name, "con" | "prn" | "aux" | "nul")
        || (bytes.len() == 4 && (name.starts_with("com") || name.starts_with("lpt")) && matches!(bytes[3], b'1'..=b'9'));
    spelled && !device
}

/// The browser profile a conversation names, as its job saw it at its
/// start (`named_browser_profile`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, garde::Validate, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BrowserProfile {
    /// Its name; none for a profile of the conversation's own.
    #[garde(inner(custom(browser_profile_name)))]
    pub name: Option<String>,
    /// How many times the conversation changed its profile before then: a
    /// command of a job that saw fewer changes than another, such as one a
    /// script left running, leaves the browser where the later one put it.
    #[garde(range(max = super::package::MAX_SAFE_INTEGER))]
    pub revision: u64,
}

/// How many characters of a conversation's id name its scratch directory.
const SCRATCH_NAME_CHARS: usize = 12;

/// An IANA time zone and BCP 47 language tags in preference order. The
/// web app reports it as a user preference (web-api), so its schema is part
/// of the web app's contract too.
#[derive(
    Debug, Clone, PartialEq, Eq, Serialize, Deserialize, garde::Validate, schemars::JsonSchema,
)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CommandLocale {
    #[garde(length(chars, min = 1, max = 64))]
    pub time_zone: String,
    #[garde(
        length(min = 1, max = COMMAND_LOCALE_LANGUAGES),
        inner(length(chars, min = 1, max = 64))
    )]
    pub languages: Vec<String>,
    /// Whether the user shares their local time (Settings › Agent): while
    /// not, the conversation's browser keeps `time_zone` from its pages. What
    /// a command shows or reads in the user's own time uses it either way.
    /// A browser's record from before the setting reads as shared.
    #[serde(default = "shared")]
    #[garde(skip)]
    pub share_local_time: bool,
}

fn shared() -> bool {
    true
}

/// The light or dark color scheme the user's page shows. The web app reports
/// it as a user preference (web-api), so its schema is part of the web app's
/// contract too.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum ColorScheme {
    Light,
    Dark,
}

/// The start of the scope name of work for a provider entry that belongs to no
/// conversation, followed by the entry's id.
pub const PROVIDER_SCOPE_PREFIX: &str = "provider-";

/// The start of the scope name of work the user asks of one of their devices
/// outside any conversation, such as connecting a phone to it in Settings,
/// followed by the device's id.
pub const DEVICE_SCOPE_PREFIX: &str = "device-";

/// Whether the scope `name` of a context is a conversation's, not the one of
/// work that belongs to none: a resident names a conversation in its log only
/// when the work serves one.
pub fn is_conversation_scope(name: &str) -> bool {
    !name.starts_with(PROVIDER_SCOPE_PREFIX) && !name.starts_with(DEVICE_SCOPE_PREFIX)
}

/// What a declared command knows beyond its arguments: which conversation it
/// serves, who started it, the locale and color scheme its results are
/// presented in, and the user's settings of the plugins. Work that belongs to
/// no conversation names the provider entry or the device it serves instead.
///
/// The backend is its only source, and nothing reads it from the environment:
/// a script can change variables, and every program a job runs inherits them.
/// So only declared commands receive it; the job's environment carries just
/// an opaque handle that leads the runner to the job's execution context. A
/// job another device starts for `jush device shell` carries its invoking job's
/// context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, garde::Validate, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CommandContext {
    #[garde(custom(conversation_name))]
    pub conversation: String,
    #[garde(dive)]
    pub caller: CommandCaller,
    #[garde(dive)]
    pub locale: CommandLocale,
    /// The color scheme of the user's page, as it last reported it.
    #[garde(skip)]
    pub color_scheme: ColorScheme,
    /// The browser profile the conversation names, which its browser runs
    /// on with every conversation naming it on the device; none for work
    /// that is no conversation's, and for a stream that reaches the runner
    /// directly, which takes the browser as the conversation's commands
    /// left it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(dive)]
    pub browser_profile: Option<BrowserProfile>,
    /// What the user set of each plugin's commands, by the plugin's id, as the
    /// plugin keeps it: so a command knows it on a device that cannot ask the
    /// backend, such as a restricted one.
    #[garde(skip)]
    pub settings: BTreeMap<String, serde_json::Value>,
}

/// The metadata that opens a native command invocation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Invocation {
    #[garde(length(min = 1))]
    pub operation: String,
    #[garde(length(min = 1))]
    pub invocation_id: String,
    /// The command's path, such as `jush file edit`, which a handler that
    /// takes several values puts before each failure it reports
    /// (`crates/device-interface/src/rpc.rs`).
    #[garde(length(min = 1))]
    pub command: String,
    #[garde(dive)]
    pub context: CommandContext,
    /// The operation's arguments, a JSON object.
    #[garde(custom(json_object))]
    pub args: serde_json::Value,
    #[garde(length(min = 1), custom(without_nul))]
    pub cwd: String,
    #[garde(custom(environment))]
    pub env: BTreeMap<String, String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[garde(dive)]
    pub edits: Option<EditContext>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[garde(skip)]
    pub json: Option<bool>,
    /// The media types the job may show the model, for an invocation a
    /// job's command makes; none for a user stream or a package call, which
    /// cannot return media (`crates/runner-jobs/src/commands/command_output.rs`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    #[garde(dive)]
    pub viewable: Option<Viewable>,
}

/// The media types a job may show the model
/// (`crates/plugin-file/command/src/files.rs`): those the node's model reads
/// in a tool result, as the backend gave them when the job started, or null
/// when which types the model reads is unknown; with the model's id, which a
/// refusal names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Viewable {
    #[garde(length(min = 1))]
    pub model: String,
    #[garde(skip)]
    pub media_types: Option<Vec<String>>,
}

/// Raw CLI metadata from the local command client (`crates/runner-process/src/command_client.rs`). The client names only its opaque execution context, in
/// `args`; the runner finds the command context through it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LocalInvocation {
    #[garde(length(min = 1))]
    pub operation: String,
    #[garde(length(min = 1))]
    pub invocation_id: String,
    #[garde(custom(json_object))]
    pub args: serde_json::Value,
    #[garde(length(min = 1), custom(without_nul))]
    pub cwd: String,
    #[garde(custom(environment))]
    pub env: BTreeMap<String, String>,
}

/// Why a command failed, in the command's own words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandError {
    pub code: String,
    pub message: String,
}

/// How an invocation ended: its exit code, and the error when it failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Completion {
    pub exit_code: u8,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "unwrap_or_skip"
    )]
    pub error: Option<CommandError>,
}

/// The longest conversation name.
pub const CONVERSATION_NAME_CHARS: usize = 64;

/// A garde rule: the value names a conversation, or for work outside any
/// conversation the provider entry it serves or the device's own scope
/// ([`DEVICE_SCOPE_PREFIX`]), as 1 to 64 ASCII letters, digits, `-` and `_`. The
/// runner names a job's directory after it
/// (`crates/runner-jobs/src/tasks.rs`), so it can never name another path.
pub fn conversation_name(value: &str, _: &()) -> garde::Result {
    let valid = !value.is_empty()
        && value.len() <= CONVERSATION_NAME_CHARS
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
    if !valid {
        return Err(garde::Error::new(
            "is not a conversation name: 1 to 64 ASCII letters, digits, '-' and '_'",
        ));
    }
    Ok(())
}

/// A garde rule: the value can name a browser profile.
fn browser_profile_name(value: &str, _: &()) -> garde::Result {
    if is_browser_profile_name(value) {
        Ok(())
    } else {
        Err(garde::Error::new("must be one directory's name"))
    }
}

/// A garde rule: the value holds no NUL character, as paths and environment
/// values must not.
pub fn without_nul(value: &str, _: &()) -> garde::Result {
    if value.contains('\0') {
        return Err(garde::Error::new("contains a NUL character"));
    }
    Ok(())
}

fn json_object(value: &serde_json::Value, _: &()) -> garde::Result {
    if !value.is_object() {
        return Err(garde::Error::new("is not a JSON object"));
    }
    Ok(())
}

/// Variable names are non-empty and hold neither NUL nor `=`; values hold no
/// NUL.
pub fn environment(variables: &BTreeMap<String, String>, _: &()) -> garde::Result {
    for (name, value) in variables {
        if name.is_empty() || name.contains(['\0', '=']) {
            return Err(garde::Error::new(format!(
                "invalid environment variable name {name:?}"
            )));
        }
        if value.contains('\0') {
            return Err(garde::Error::new(format!(
                "environment variable {name} contains a NUL character"
            )));
        }
    }
    Ok(())
}
