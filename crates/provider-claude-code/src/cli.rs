//! How a CLI process starts (`crates/provider-claude-code/src/run.rs`,
//! `crates/provider-claude-code/src/account.rs`).
//!
//! The process starts with:
//!
//! - no tools, slash commands or permission prompts of its own, and nothing the
//!   machine or the account adds to them;
//! - the session the provider wrote, resumed and mirrored, with the system
//!   prompt and tools of the request rather than those the session recorded;
//! - the request's model, system prompt and effort, the prompt in place of the
//!   CLI's own or after it ([`Prompt`]);
//! - the thinking display;
//! - stream-json in and out with partial messages, each user message printed
//!   back as the CLI takes it;
//! - the account's directory as its configuration directory, where the CLI
//!   reads and renews the sign-in itself, and a directory of its own there for
//!   its session;
//! - the CLI's updater and automatic compaction off;
//! - the CLI's nonessential traffic off, so its start waits on no request of
//!   its own, and its feature flags read from the account's disk cache;
//! - the `initialize` request read before anything else, with the handshake of
//!   Jush's MCP server already made, so the first turn has its tools;
//! - the input a session ends with answered at once.
//!
//! A sign-in runs the CLI's own login in a new directory, and a usage probe a
//! process that sends no message.

use std::collections::BTreeMap;

use jush_device_interface::{SpawnEnv, SpawnRequest};
use jush_provider_common::{InferenceRequest, Searches};
use jush_provider_common::openai_request::reasoning_effort;
use jush_shared_types::ThinkingConfig;

use jush_provider_subscription_cli::{CliSite, CliStart};
use crate::session::SessionFile;
use crate::WEB_SEARCH;

/// The shell a process is told of. The CLI's own Bash tool is off, so only its
/// description of the machine reads it, which
/// `crates/provider-claude-code/src/session.rs` has to match to keep it out of
/// the request.
pub(crate) const SHELL: &str = "/bin/bash";

/// What a request's prompt is to the CLI's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Prompt {
    /// The model reads the request's alone.
    Replace(String),
    /// The model reads Claude Code's, then this: [`NOTE`] and the request's.
    Append(String),
}

/// What the model reads between Claude Code's system prompt and Jush's, which
/// disagree on who the model is, how a reply shows, how a file is linked and
/// which tools and machine it has.
const NOTE: &str = "You run in Jush, through Claude Code. Keep the rules of conduct above; for your identity, interface, tools and environment, follow only what Jush says below.";

impl Prompt {
    /// The prompt of `request`, whose entry keeps Claude Code's own when
    /// `keeps` is on.
    ///
    /// Only a session's requests read Claude Code's: its turns, and its
    /// compactions, which read the prompt cache the turns wrote. A title or
    /// suggested replies are one small answer, whose prompt says all of it.
    pub(crate) fn of(request: &InferenceRequest, keeps: bool) -> Self {
        if keeps && request.purpose.belongs_to_turn() {
            Self::Append(format!("{NOTE}\n\n{}", request.system_prompt))
        } else {
            Self::Replace(request.system_prompt.clone())
        }
    }

    /// How the log names it.
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Self::Replace(_) => "replace",
            Self::Append(_) => "append",
        }
    }
}

/// What starts a CLI process at `site` with `args`, a request's.
///
/// The session `session` is in the process's own directory, and the process
/// runs in the account's directory. It is retained: the process is kept between
/// turns and is not activity of its machine.
pub(crate) fn start(
    site: &CliSite,
    args: Vec<String>,
    session: &SessionFile,
    entrypoint: Option<&str>,
) -> CliStart {
    let spawn = SpawnRequest {
        command: site.executable.clone(),
        args,
        cwd: Some(site.run_dir.clone()),
        env: SpawnEnv::Overlay(environment(site, entrypoint)),
        descriptors: Vec::new(),
        retained: true,
        process_group: false,
    };
    CliStart {
        spawn,
        companion: None,
        files: vec![(session.path(), session.bytes(&site.system))],
        links: Vec::new(),
        kept: Vec::new(),
    }
}

/// What starts the usage probe's process at `site`: stream-json in and out,
/// with no message.
///
/// The CLI renews the sign-in when it is due and answers control requests
/// without inferring (`crates/provider-claude-code/src/account.rs`). Its
/// environment never turns the CLI's nonessential traffic off, which turns its
/// quota reading off with it. So it is the one process of the account that
/// fetches the CLI's feature flags, and refreshes the account's disk cache of
/// them when that is older than the CLI's six hours. It is work of the machine
/// while it runs.
pub(crate) fn probe(site: &CliSite, entrypoint: Option<&str>) -> CliStart {
    let mut env = environment(site, entrypoint);
    env.remove("CLAUDE_CODE_RESUME_INTERRUPTED_TURN");
    env.remove("CLAUDE_CODE_GB_DISK_CACHE_WHEN_TELEMETRY_OFF");
    env.insert("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".to_owned(), None);
    let spawn = SpawnRequest {
        command: site.executable.clone(),
        args: [
            "--print",
            "--output-format",
            "stream-json",
            "--verbose",
            "--input-format",
            "stream-json",
        ]
        .map(String::from)
        .to_vec(),
        cwd: Some(site.run_dir.clone()),
        env: SpawnEnv::Overlay(env),
        descriptors: Vec::new(),
        retained: false,
        process_group: false,
    };
    CliStart {
        spawn,
        companion: None,
        files: Vec::new(),
        links: Vec::new(),
        kept: Vec::new(),
    }
}

/// The request that starts the CLI's own sign-in at `site`.
///
/// It prints the link to sign in at, reads the code the page shows from its
/// input, and writes the sign-in into its configuration directory, a new one.
/// No web browser opens on the machine. It is work of the machine while it
/// runs.
pub(crate) fn login_request(site: &CliSite) -> CliStart {
    let set = |value: &str| Some(value.to_owned());
    let spawn = SpawnRequest {
        command: site.executable.clone(),
        args: ["auth", "login", "--claudeai"].map(String::from).to_vec(),
        cwd: Some(site.run_dir.clone()),
        env: SpawnEnv::Overlay(
            account_environment(site)
                .chain([
                    ("BROWSER".to_owned(), set("true")),
                    ("DISABLE_AUTOUPDATER".to_owned(), set("1")),
                    ("CLAUDE_CODE_ENTRYPOINT".to_owned(), None),
                    ("CLAUDECODE".to_owned(), None),
                ])
                .collect(),
        ),
        descriptors: Vec::new(),
        retained: false,
        process_group: false,
    };
    CliStart {
        spawn,
        companion: None,
        files: Vec::new(),
        links: Vec::new(),
        kept: Vec::new(),
    }
}

/// The CLI's arguments for `request`'s model, system prompt, effort and
/// thinking display, to resume the session `session`, with the CLI's own
/// WebSearch when `searches` turns Anthropic's search on.
pub(crate) fn args(
    request: &InferenceRequest,
    prompt: &Prompt,
    session: &str,
    searches: Searches,
) -> Vec<String> {
    let mut args: Vec<String> = [
        "--print",
        "--output-format",
        "stream-json",
        "--verbose",
        "--input-format",
        "stream-json",
        "--include-partial-messages",
        "--resume",
        session,
        "--session-mirror",
        "--system-prompt-snapshot",
        "off",
        // Safe mode loads none of the machine's CLAUDE.md, skills, plugins,
        // agents or LSP servers, and none of the claude.ai account's
        // connectors.
        //
        // Without it, a token with the `user:mcp_servers` scope gives the model
        // the account's connector tools beside `main`'s and an "MCP Server
        // Instructions" message (Claude Code 2.1.296, its safe-mode table's
        // `mcpClaudeAi: false`, logged as `[claudeai-mcp] Disabled in safe
        // mode`).
        "--safe-mode",
        "--disable-slash-commands",
        // The CLI's own tools are off, but for WebSearch, Anthropic's search,
        // which it runs itself when the entry turns it on
        // (`crates/provider-claude-code/src/run.rs`).
        "--tools",
        if searches.web { WEB_SEARCH } else { "" },
        "--permission-mode",
        "bypassPermissions",
        "--allow-dangerously-skip-permissions",
        "--model",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    args.push(request.model_id.clone());
    let (flag, text) = match prompt {
        Prompt::Replace(text) => ("--system-prompt", text),
        Prompt::Append(text) => ("--append-system-prompt", text),
    };
    args.push(flag.into());
    args.push(text.clone());
    // The CLI levels thinking by effort only; a token budget, thinking turned
    // off, or none leaves its default.
    if let Some(effort) = reasoning_effort(request.thinking.as_ref()) {
        args.push("--effort".into());
        args.push(effort.to_owned());
    }
    // The vendor's summary of the thinking, the most it gives, whatever the
    // selection's summary says, unless the selection turns thinking off.
    //
    // Without the flag the CLI leaves the display to the vendor, which sends
    // every thinking block empty (Claude Code 2.1.296). A summarized block's
    // text arrives in its `thinking_delta`s, and the block's start ends the
    // page's Requesting at once.
    if !matches!(request.thinking, Some(ThinkingConfig::Disabled {})) {
        args.extend(["--thinking-display".into(), "summarized".into()]);
    }
    // The CLI reads `initialize` before it resumes the session's input, and
    // the request declares Jush's MCP server with its handshake made
    // (`crates/provider-claude-code/src/live.rs`). Without the flag the CLI
    // answers that input meanwhile, and its first request offers no tools
    // (Claude Code 2.1.296).
    args.push("--await-initialize".into());
    args
}

/// The variables that have the CLI use another account, or another address,
/// than the sign-in in its configuration directory (Claude Code 2.1.357). The
/// device can be a person's own computer, which has them for their own use of
/// Claude Code.
const OTHER_ACCOUNTS: [&str; 14] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_CUSTOM_HEADERS",
    "ANTHROPIC_UNIX_SOCKET",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
    "CLAUDE_CODE_SIMPLE",
    "CLAUDE_CODE_USE_ANTHROPIC_AWS",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_USE_GATEWAY",
    "CLAUDE_CODE_USE_MANTLE",
    "CLAUDE_CODE_USE_VERTEX",
];

/// The changes to the device's environment that have a process use the
/// sign-in in `site`'s configuration directory and no other.
///
/// On a Mac the CLI keeps the sign-in in the user's login keychain, in an item
/// it names after the configuration directory's path. That path changes as a
/// sign-in's directory becomes the account's, and the CLI would find no
/// sign-in under the new one: the variable, which is in no document of the
/// vendor's, has it name the item after the first path. On other systems the
/// variable would move the sign-in's file, so none is set.
fn account_environment(site: &CliSite) -> impl Iterator<Item = (String, Option<String>)> {
    let item = (site.system.kernel == "Darwin").then(|| site.signed_in_at.clone());
    OTHER_ACCOUNTS.into_iter().map(|name| (name.to_owned(), None)).chain([
        ("CLAUDE_CONFIG_DIR".to_owned(), Some(site.config_dir.clone())),
        ("CLAUDE_SECURESTORAGE_CONFIG_DIR".to_owned(), item),
    ])
}

/// The changes to the device's environment:
///
/// - The process uses the sign-in in the account's directory, which is the
///   configuration directory ([`account_environment`]), and its own directory
///   of sessions is there.
/// - The CLI's updater is off, since Jush alone changes its version.
/// - The CLI is told it runs in a sandbox, which it does: otherwise it
///   refuses to bypass its permissions as root, and under Simple Isolation
///   every process of a machine runs as a faked root.
/// - Its automatic compaction is off, since Jush compacts the conversation
///   itself.
/// - An MCP tool-output limit of one million tokens means the CLI never cuts a
///   result Jush sends.
/// - The CLI's reminder after several turns without text to the user is off:
///   the user of Jush watches every command as it runs, and the reminder,
///   whose wording the vendor sets remotely, has the model stop its work to
///   report.
/// - What the CLI adds of its own to what Jush sends is off where it can be:
///   the file an `@path` in a message names, which any file the CLI can read
///   on a machine every account shares would be; its reminder to sign commits
///   as Claude Code; the count of tokens left it appends to results; another
///   model answering in the place of one that refused; and the `advisor` and
///   tool-search tools it would offer beside Jush's.
/// - Thinking written under another system prompt is left out rather than
///   refused. Claude 5.1 and later bind it to the prompt before it, which
///   changes under an open conversation with the entry's switch, a CLI release
///   that words its own prompt anew, and a Jush release. The variable is in no
///   document of the vendor's.
/// - `SHELL` is one name everywhere, so the session's `environment` entry can
///   name it without asking the machine ([`SHELL`]).
/// - `CLAUDECODE` is removed, so the CLI never takes itself for a session
///   inside another Claude Code.
/// - The input the session ends with is answered at once.
/// - The CLI retries no request: it would send up to 11 in 3 minutes for each
///   attempt of the session's own retries
///   (`crates/agent-session/src/retry.rs`).
/// - The CLI's nonessential traffic is off: its telemetry, error reporting,
///   update and announcement checks, and the fetch of its feature flags, each
///   a request across the network that its start or its first turn waited for,
///   5 s of a Cloud's start in all.
/// - Its feature flags are read from the account's disk cache, which the usage
///   probe refreshes (`crates/provider-claude-code/src/quota.rs`); without the
///   cache the CLI would run on its built-in defaults, which may behave
///   differently.
fn environment(site: &CliSite, entrypoint: Option<&str>) -> BTreeMap<String, Option<String>> {
    let set = |value: &str| Some(value.to_owned());
    let own = [
        ("CLAUDE_CODE_PROJECT_DIR_NAME".to_owned(), set(&site.process_dir)),
        ("CLAUDE_CODE_RESUME_INTERRUPTED_TURN".to_owned(), set("1")),
        ("DISABLE_AUTOUPDATER".to_owned(), set("1")),
        ("IS_SANDBOX".to_owned(), set("1")),
        ("SHELL".to_owned(), set(SHELL)),
        ("DISABLE_AUTO_COMPACT".to_owned(), set("1")),
        ("MAX_MCP_OUTPUT_TOKENS".to_owned(), set("1000000")),
        ("CLAUDE_CODE_SILENT_TURN_REMINDER".to_owned(), set("0")),
        ("CLAUDE_CODE_DISABLE_FILE_MENTIONS".to_owned(), set("1")),
        ("CLAUDE_CODE_ATTRIBUTION_ANNOUNCEMENT".to_owned(), set("0")),
        ("CLAUDE_CODE_TOTAL_TOKENS_REMINDER".to_owned(), set("off")),
        ("CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK".to_owned(), set("1")),
        ("CLAUDE_CODE_MAX_RETRIES".to_owned(), set("0")),
        ("CLAUDE_CODE_DISABLE_ADVISOR_TOOL".to_owned(), set("1")),
        ("CLAUDE_CODE_POLISHED_DEWDROP".to_owned(), set("drop")),
        ("ENABLE_TOOL_SEARCH".to_owned(), set("false")),
        ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".to_owned(), set("1")),
        ("CLAUDE_CODE_GB_DISK_CACHE_WHEN_TELEMETRY_OFF".to_owned(), set("1")),
        ("CLAUDE_CODE_ENTRYPOINT".to_owned(), entrypoint.map(str::to_owned)),
        ("CLAUDECODE".to_owned(), None),
    ];
    account_environment(site).chain(own).collect()
}
