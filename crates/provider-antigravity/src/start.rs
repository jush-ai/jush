//! How an `agy` process starts on the account's device.
//!
//! - A sign-in runs `agy acp --login` with its new directory as its `HOME`,
//!   where `agy` writes the sign-in (`login.rs`).
//! - A sign-in with a refresh token runs `sh` there, which reads the token
//!   from its input, writes it as `agy`'s sign-in, expired, and runs a usage
//!   read, whose `agy` renews the sign-in and writes it back whole, with the
//!   account's email (measured).
//! - Every other process runs `agy` with its own directory as its `HOME`
//!   and its working directory, so everything `agy` keeps of the process goes
//!   with the directory. The directory's sign-in is a link to the account's,
//!   which `agy` renews through the link, writing the account's file: every
//!   process of the account shares one sign-in.
//! - A session's processes run Jush's agent, a custom agent whose prompt is
//!   the request's system prompt, whose one MCP server is Jush's
//!   (`tools.rs`) and which exposes only `search_web` when web search is
//!   enabled for the request (and none of `agy`'s other built-in tools);
//!   the process that makes a session for its history to be written into
//!   has the same agent definition and no server (`history.rs`).
//! - `agy` asks before every call it does not allow by itself, and Jush
//!   allows only its own MCP tools and, when enabled, `search_web`
//!   (`live.rs`): the account's device holds its sign-in, which no model
//!   may read.
//! - Where `agy` keeps the sessions (`kept.rs`), the agent's prompt follows
//!   `agy`'s own parts instead of replacing them, and the sessions'
//!   directories are the account's, linked into each process's.
//! - A usage read runs `agy --print /usage`, which prints the account's usage
//!   and ends (`quota.rs`).
//! - No API key in the machine's environment reaches `agy`, so the account
//!   pays, never a key, and no `agy` updates itself: print mode replaces its
//!   own executable with Google's newest release otherwise (measured), and
//!   that executable is the copy Jush installed and verified
//!   (`releases.rs`). `AGY_CLI_DISABLE_AUTO_UPDATE` is the switch Google's
//!   troubleshooting guide documents.
//! - `agy` retries no request: it would send 9 in two minutes for each attempt
//!   of the session's own retries (`crates/agent-session/src/retry.rs`). The
//!   variable is in no document of Google's.
//! - `agy` leads a process group of its own, so that what it starts ends with
//!   it.
//!
//! Every flag is one `agy acp --help` or `agy --help` lists.

use std::collections::BTreeMap;

use bytes::Bytes;
use jush_device_interface::{SpawnEnv, SpawnRequest};
use jush_provider_subscription_cli::{CliSite, CliStart, SESSIONS_OF};
use jush_shared_types::BlobRef;

use crate::account::SIGN_IN;
use crate::tools;
use crate::{CLI, WEB_SEARCH};

/// The name of Jush's agent, and of its file in the process's directory, its
/// working directory, where `agy` finds the agent it starts with.
const AGENT: &str = "jush";
const AGENT_FILE: &str = ".agents/agents/jush.md";

/// Where `agy` keeps its sessions' databases in its `HOME`.
pub(crate) const CONVERSATIONS: &str = ".gemini/antigravity-cli/conversations";

/// Where `agy` keeps each session's artifacts and transcript in its `HOME`.
pub(crate) const BRAIN: &str = ".gemini/antigravity-cli/brain";

/// The link, in a process's directory, to the ids of the sessions its
/// conversation made.
pub(crate) const MADE: &str = "made-sessions";

/// The session a turn's process opens, as far as its start goes.
pub(crate) enum Session<'a> {
    /// One of the process's own.
    New,
    /// The database of the session of this id, with its history, which the
    /// process loads.
    Written(&'a str, Bytes),
    /// One `agy` keeps, among the account's; of this conversation, and none
    /// for a session no later process opens.
    Kept(Option<&'a str>),
}

/// The request that starts `agy`'s own sign-in at `site`, in its new
/// directory. It prints the link to sign in at and reads the code Google's
/// page gives from its input.
pub(crate) fn login(site: &CliSite) -> CliStart {
    let spawn = SpawnRequest {
        command: site.executable.clone(),
        args: ["acp", "--login", "--disable-telemetry"].map(String::from).to_vec(),
        cwd: Some(site.config_dir.clone()),
        env: SpawnEnv::Overlay(environment(&site.config_dir)),
        descriptors: Vec::new(),
        retained: false,
        process_group: true,
    };
    CliStart {
        spawn,
        companion: None,
        files: Vec::new(),
        links: Vec::new(),
        kept: Vec::new(),
    }
}

/// The script of a sign-in with a refresh token, in the sign-in's directory,
/// with `agy`'s usage read as its arguments. It takes one line, refuses
/// anything but a token's characters, so the sign-in it writes is JSON, and
/// gives `agy` no input: print mode would read it as its prompt.
///
/// The sign-in has the token alone, with no access token and an expiry long
/// past, which `agy` renews before anything else. `agy` prints its own
/// sign-in link instead when Google refuses the token.
const REFRESH_TOKEN_SIGN_IN: &str = r#"umask 077
IFS= read -r token || exit 1
case $token in
  '' | *[!A-Za-z0-9/_.-]*) echo "This is not a refresh token."; exit 1 ;;
esac
mkdir -p "$(dirname "$SIGN_IN")"
printf '{"token":{"access_token":"","token_type":"Bearer","refresh_token":"%s","expiry":"2000-01-01T00:00:00Z"},"auth_method":"consumer"}' "$token" > "$SIGN_IN"
exec "$@" < /dev/null
"#;

/// The request that starts a sign-in with a refresh token at `site`, in its
/// new directory: [`REFRESH_TOKEN_SIGN_IN`].
pub(crate) fn refresh_token_login(site: &CliSite) -> CliStart {
    let mut env = environment(&site.config_dir);
    env.insert("SIGN_IN".to_owned(), Some(SIGN_IN.to_owned()));
    let args = ["-c", REFRESH_TOKEN_SIGN_IN, "sh", &site.executable, "--print", "/usage", "--output-format", "json"]
        .map(String::from)
        .to_vec();
    let spawn = SpawnRequest {
        command: "sh".to_owned(),
        args,
        cwd: Some(site.config_dir.clone()),
        env: SpawnEnv::Overlay(env),
        descriptors: Vec::new(),
        retained: false,
        process_group: true,
    };
    CliStart {
        spawn,
        companion: None,
        files: Vec::new(),
        links: Vec::new(),
        kept: Vec::new(),
    }
}

/// The request that starts a probe's `agy acp` at `site`, which is work of
/// the machine while it runs.
pub(crate) fn probe(site: &CliSite) -> CliStart {
    acp(site, Vec::new(), false)
}

/// The request that starts `agy --print /usage` at `site`, which prints the
/// account's usage as JSON and ends; it makes no model request. It has no
/// `--disable-telemetry`, which print mode rejects as an unknown flag.
pub(crate) fn usage(site: &CliSite) -> CliStart {
    let args = ["--print", "/usage", "--output-format", "json"].map(String::from).to_vec();
    process(site, args, false)
}

/// The request that starts a process at `site` that makes a session of Jush's
/// agent, with `system_prompt` as its prompt and `web_search` matching the
/// process that will load it, for its history to be written into: it has no
/// MCP server, since it makes no model request.
pub(crate) fn maker(site: &CliSite, system_prompt: &str, web_search: bool) -> CliStart {
    let mut start = acp(site, agent_args(), false);
    start
        .files
        .push((AGENT_FILE.to_owned(), agent(system_prompt, web_search, false)));
    start
}

/// The request that starts a session's process at `site`, kept between its
/// turns, with Jush's agent and its tools, for `session`.
pub(crate) fn turn(
    site: &CliSite,
    system_prompt: &str,
    web_search: bool,
    session: Session<'_>,
) -> CliStart {
    let home = home(site);
    let mut start = acp(site, agent_args(), true);
    let own_parts = matches!(session, Session::Kept(_));
    start
        .files
        .push((AGENT_FILE.to_owned(), agent(system_prompt, web_search, own_parts)));
    start.files.push((tools::CONFIG.to_owned(), tools::config(&home)));
    match session {
        Session::Written(id, database) => start.files.push((format!("{CONVERSATIONS}/{id}.db"), database)),
        Session::Kept(Some(conversation)) => {
            start.kept = vec![
                (CONVERSATIONS.to_owned(), "conversations".to_owned()),
                (BRAIN.to_owned(), "brain".to_owned()),
                (MADE.to_owned(), format!("{SESSIONS_OF}/{conversation}")),
            ];
        }
        Session::New | Session::Kept(None) => {}
    }
    start.companion = Some(tools::companion(&home));
    start
}

/// The directory of the process `site` starts: its `HOME`.
fn home(site: &CliSite) -> String {
    format!("{}/{}/{}", site.config_dir, CLI.process_parent, site.process_dir)
}

/// The workspace of the session the process `site` starts opens.
pub(crate) fn workspace(site: &CliSite) -> String {
    format!("{}/workspace", home(site))
}

/// `agy acp` at `site` with `args`, and the account's sign-in linked into its
/// directory; `retained` keeps it between pieces of work.
fn acp(site: &CliSite, args: Vec<String>, retained: bool) -> CliStart {
    let args = ["acp", "--disable-telemetry"].map(String::from).into_iter().chain(args).collect();
    process(site, args, retained)
}

/// `agy` at `site` with `args`, and the account's sign-in linked into its
/// directory; `retained` keeps it between pieces of work.
fn process(site: &CliSite, args: Vec<String>, retained: bool) -> CliStart {
    let home = home(site);
    let spawn = SpawnRequest {
        command: site.executable.clone(),
        args,
        cwd: Some(home.clone()),
        env: SpawnEnv::Overlay(environment(&home)),
        descriptors: Vec::new(),
        retained,
        process_group: true,
    };
    CliStart {
        spawn,
        companion: None,
        files: Vec::new(),
        links: vec![(SIGN_IN.to_owned(), format!("{}/{SIGN_IN}", site.config_dir))],
        kept: Vec::new(),
    }
}

/// The arguments that run Jush's agent.
fn agent_args() -> Vec<String> {
    ["--agent", AGENT].map(String::from).to_vec()
}

/// The hash of the agent a session `agy` keeps is made with.
pub(crate) fn kept_agent_hash(system_prompt: &str, web_search: bool) -> String {
    BlobRef::of(&agent(system_prompt, web_search, true)).as_str().to_owned()
}

/// Jush's agent: Jush's MCP server and only `search_web` when `web_search` is
/// enabled, never a subagent of another, and `system_prompt` as its prompt.
///
/// `agy`'s `read_file` would read only the device `agy` runs on, which need
/// not be one the conversation works on, yet the model takes it for a reader
/// of the conversation's files.
/// The one thing only it reads is what `agy` saves of a tool result over
/// 10,240 bytes: an image of a result reaches the model in a prompt instead
/// (`live.rs`).
///
/// `excludeDefaultComponents` leaves out the parts `agy` adds to every
/// agent's prompt, about 2,100 tokens a request (measured): its workspace,
/// artifact, messaging and link-style instructions, which name `agy`'s own
/// directories and ways and contradict Jush's prompt. A session `agy` keeps
/// has them (`own_parts`): it runs Google's harness as it is.
fn agent(system_prompt: &str, web_search: bool, own_parts: bool) -> Bytes {
    let tools = if web_search {
        format!("[{WEB_SEARCH}]")
    } else {
        "[]".to_owned()
    };
    let header = format!(
        "---\nname: {AGENT}\ndescription: Jush's agent.\ntools: {tools}\nmcpServers:\n  - name: {}\nmainAgent: true\nsubagent: false\nexcludeDefaultComponents: {}\n---\n",
        tools::SERVER,
        !own_parts,
    );
    Bytes::from(format!("{header}{system_prompt}\n"))
}

/// The environment of a process whose `HOME` is `home`.
///
/// `agy` keeps its sign-in in the file there, not in a keyring of the
/// system's, such as a Mac's keychain, where every `HOME` has the one item
/// that a person's own `agy` uses too.
fn environment(home: &str) -> BTreeMap<String, Option<String>> {
    BTreeMap::from([
        ("HOME".to_owned(), Some(home.to_owned())),
        ("AGY_CLI_FORCE_FILE_TOKEN_STORAGE".to_owned(), Some("true".to_owned())),
        ("GEMINI_API_KEY".to_owned(), None),
        ("GOOGLE_API_KEY".to_owned(), None),
        ("AGY_CLI_DISABLE_AUTO_UPDATE".to_owned(), Some("true".to_owned())),
        ("AGY_CLI_MODEL_API_MAX_RETRIES".to_owned(), Some("0".to_owned())),
    ])
}
