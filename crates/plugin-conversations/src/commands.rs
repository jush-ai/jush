//! The `jush conversation` group.
//!
//! An agent renames its conversation at once: the title is the
//! conversation's own, and the user renames it back as easily. The others reach
//! only the user's own conversations, all of which the user sees in the
//! sidebar, stops and archives. An archived conversation is read-only: `list`
//! and `cost` read it, while `send` refuses it, so an archive keeps it from
//! running again. Where the conversation runs decides its project, so an agent
//! moves it into or out of one with `jush device move`.
//!
//! A conversation an agent starts (`new`) is the user's own, as one they
//! started: it takes the starting conversation's place and settings, and its
//! first message is the brief, a message from the starting conversation as
//! `send` delivers one, so its agent can answer it.

use jush_device_interface::{GroupBuilder, LeafBuilder, RpcInvocation};
use jush_plugin_interface::{
    AgentFacts, CommandPlugin, Placement, PluginError, PluginPort, PortFailure, PortHandled, conversation_name,
};
use jush_shared_types::output::{self, Cell, Table, shell_word};
use jush_shared_types::{Attribution, NodeId};
use jush_web_api_protocol::conversations::ConversationStatus;
use jush_web_api_protocol::ids::{ConversationId, ProjectId};
use jush_web_api_protocol::search::SearchText;
use jush_web_api_protocol::text::Trimmed;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::message::Sender;
use crate::protocol::{ConversationCost, CostAnswer, Created, ListedConversation, ListedPage, ListedProject, ToServer};
use crate::{State, cost};

const SUMMARY: &str = "This conversation in the user's sidebar: rename it, and list the user's projects and conversations; send a message to another conversation, or start a new one; and what a conversation's calls to the model cost. `jush history --conversation <id>` reads another conversation's transcript.";

/// The group's entry in the model's capability index.
const ENTRY: &str = "Renames the conversation, lists projects and the user's conversations, sends messages to other conversations, starts new conversations, shows what a conversation cost.";

const COST_SUMMARY: &str = "Print what this conversation's calls to model vendors cost, or another conversation's with --conversation <id>: every agent's and the calls of none, such as a title's. Prices are in dollars at API prices, which a subscription's calls are priced at too, and are no bill. It prints the calls, the price and the share of the turn calls' prompt tokens the cache served, then tables: all, the last day and the last hour; by agent, 0 the main agent, with its profile; by model; by purpose (turn, compaction, title, suggested_replies, image, video, audio); the media made with the vendor's own cost in its currency; the subscription accounts that answered and how often an agent's calls moved to another; the cache misses by why; the calls not answered by how they ended. A table with nothing to show is left out. Each table counts the tokens sent uncached (input), written to the cache, read from it and the output. `jush history cost` breaks one agent's down by turn and call.";

const RENAME_SUMMARY: &str = "Rename this conversation, as its title in the user's sidebar.";

const PROJECTS_SUMMARY: &str = "List the user's projects of every workspace: id, workspace, device, directory and name.";

const LIST_SUMMARY: &str = "List the user's conversations of every workspace, active and archived, newest change first, twenty to a page: id, title, workspace, project, status as the sidebar shows it (running, compacting, resuming, awaiting_commands, interrupted, error, stopped, completed or idle), when it was archived and the time of the last change. --archived lists only archived conversations, last archived first. With words, only those the app's Search finds with them in the title or the messages, fifty at most, which stderr says when more match. A conversation's id goes to `jush history --conversation` and `cost --conversation` to read it, and to `send` for an unarchived one; stderr names the next page.";

const SEND_SUMMARY: &str = "Send a message to the main agent of another conversation of the user that is not archived, by its id from list, or with --agent to another of its agents. A busy recipient takes it into its running turn; an idle one wakes. Returns once it is accepted, without waiting for an answer: the recipient answers, if it does, by sending to this conversation; with --wake-when-done, you wake when the work it starts there ends, with how its main agent's last turn ended and its answer.";

const NEW_SUMMARY: &str = "Start a new conversation of the user for a separate piece of work, which runs on its own in the user's sidebar: the brief on stdin is its first message, a message from this conversation, so its agent can answer with send. It starts in this conversation's device and directory, or in --project's, with this conversation's model and subagents, and is titled from the brief unless --title names it. Returns once the brief is taken, with the new conversation's id; with --wake-when-done, you wake when its first turn ends, with how it ended and its last answer.";

/// The input of `jush conversation rename`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RenameArgs {
    /// The new title
    #[schemars(length(min = 1))]
    title: String,
}

/// The input of `jush conversation send`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SendArgs {
    /// The conversation, by its id
    #[schemars(extend("patternDescription" = "a conversation's id, as jush conversation list shows it"))]
    conversation: ConversationId,
    /// The message
    message: String,
    /// Send to that agent of the conversation, by the number its message to you gives, instead of its main agent; one that has ended goes on with your message
    agent: Option<u64>,
    /// Wake this agent when the work the message starts ends, with how the main agent's last turn there ended and its answer; to wake each time the conversation finishes, `jush schedule create --when-done`
    #[serde(rename = "wake-when-done")]
    wake_when_done: Option<bool>,
}

/// The input of `jush conversation new`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NewArgs {
    /// The brief, the new conversation's first message
    message: String,
    /// Its title; generated from the brief when absent
    #[schemars(length(min = 1))]
    title: Option<String>,
    /// The project it starts in, by its id from `jush conversation projects`; this conversation's device and directory when absent
    project: Option<ProjectId>,
    /// Wake this agent when the conversation's first turn ends, with how it ended and its last answer; to wake each time it finishes, `jush schedule create --when-done`
    #[serde(rename = "wake-when-done")]
    wake_when_done: Option<bool>,
}

/// The input of `jush conversation list`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    /// Words the title or the messages hold, as the app's Search finds them
    words: Option<Vec<String>>,
    /// List only archived conversations, last archived first
    archived: Option<bool>,
    /// The page, from 1; twenty conversations to a page
    #[schemars(range(min = 1))]
    page: Option<u64>,
}

/// The input of `jush conversation cost`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CostArgs {
    /// Another conversation of the user, by its id; this conversation when absent
    #[schemars(extend("patternDescription" = "a conversation's id, as jush conversation list shows it"))]
    conversation: Option<ConversationId>,
}

/// The input of a leaf that takes none.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

/// The plugin's commands: the `jush conversation` group.
pub(crate) fn commands() -> CommandPlugin {
    let group = GroupBuilder::new("conversation", SUMMARY)
        .index_entry(ENTRY)
        .leaf(LeafBuilder::rpc("rename", RENAME_SUMMARY).input::<RenameArgs>().positionals(["title"]).bind(PortHandled))
        .leaf(
            LeafBuilder::rpc("projects", PROJECTS_SUMMARY)
                .input::<NoArgs>()
                .json_output::<Vec<ListedProject>>()
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("list", LIST_SUMMARY)
                .input::<ListArgs>()
                .positionals(["words"])
                .output("a table of the page's conversations; on stderr, the page and the list of the next page")
                .json_output::<Vec<ListedConversation>>()
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("send", SEND_SUMMARY)
                .input::<SendArgs>()
                .positionals(["conversation"])
                .stdin_field("message")
                .output("the conversation the message reached")
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("new", NEW_SUMMARY)
                .input::<NewArgs>()
                .stdin_field("message")
                .output("the conversation started, its title and id")
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("cost", COST_SUMMARY)
                .input::<CostArgs>()
                .output("the conversation's totals as labelled lines, with a table for each way they are broken down")
                .json_output::<ConversationCost>()
                .bind(PortHandled),
        );
    CommandPlugin::new(Placement::Jush, vec![group]).expect("the group is a valid declaration")
}

/// Runs the leaf `invocation` names, which the plugin checked.
pub(crate) async fn run(state: &State, invocation: RpcInvocation, port: &PluginPort) -> Result<u8, PluginError> {
    let here = ConversationId::try_from(invocation.context.conversation.as_str())
        .map_err(|_| PluginError::failed("the call names no conversation"))?;
    let leaf = invocation.path.last().map(String::as_str).unwrap_or_default();
    match leaf {
        "rename" => rename(here, args(&invocation)?, port).await,
        "projects" => {
            let NoArgs {} = args(&invocation)?;
            projects(&invocation, port).await
        }
        "list" => list(&invocation, args(&invocation)?, port).await,
        "send" => send(state, &invocation, here, args(&invocation)?, port).await,
        "new" => new(state, &invocation, here, args(&invocation)?, port).await,
        "cost" => print_cost(&invocation, here, args(&invocation)?, port).await,
        leaf => Err(PluginError::failed(format!("the plugin has no command \"{leaf}\""))),
    }
}

/// The arguments of `invocation`, as its leaf declares them.
fn args<A: DeserializeOwned>(invocation: &RpcInvocation) -> Result<A, PluginError> {
    serde_json::from_value(Value::Object(invocation.args.clone()))
        .map_err(|error| PluginError::failed(format!("the arguments do not decode as declared: {error}")))
}

/// Arguments a command refuses, such as a blank title.
fn refused(message: impl ToString) -> PluginError {
    PluginError::Usage { message: message.to_string() }
}

/// What the server answers to `message`.
async fn ask<T: DeserializeOwned>(port: &PluginPort, message: ToServer) -> Result<T, PortFailure> {
    let message = serde_json::to_value(message).expect("a message encodes as JSON");
    let answer = port.starter(message).await?;
    Ok(serde_json::from_value(answer).expect("the server answers what the message asks"))
}

async fn out(port: &PluginPort, text: String) -> Result<u8, PluginError> {
    port.rpc().stdout(text).await?;
    Ok(0)
}

async fn json(port: &PluginPort, answer: &impl Serialize) -> Result<u8, PluginError> {
    let answer = serde_json::to_string(answer).expect("the answer encodes as JSON");
    out(port, answer + "\n").await
}

async fn rename(here: ConversationId, RenameArgs { title }: RenameArgs, port: &PluginPort) -> Result<u8, PluginError> {
    let title = Trimmed::from(title).into_string();
    if title.is_empty() {
        return Err(refused("the title is blank"));
    }
    let () = ask(port, ToServer::Rename { conversation: here, title: title.clone() }).await?;
    out(port, format!("Renamed this conversation to \u{201c}{title}\u{201d}.\n")).await
}

async fn projects(invocation: &RpcInvocation, port: &PluginPort) -> Result<u8, PluginError> {
    let projects: Vec<ListedProject> = ask(port, ToServer::Projects {}).await?;
    if invocation.json {
        return json(port, &projects).await;
    }
    let mut table = Table::new(["id", "workspace", "device", "directory", "name"]);
    for project in &projects {
        table.row([
            project.id.as_str(),
            project.workspace.as_str(),
            project.device.as_str(),
            project.directory.as_str(),
            project.name.as_str(),
        ]);
    }
    out(port, table.render()).await
}

async fn list(invocation: &RpcInvocation, given: ListArgs, port: &PluginPort) -> Result<u8, PluginError> {
    const COMMAND: &str = "jush conversation list";
    let archived = given.archived == Some(true);
    let words = given.words.unwrap_or_default();
    let query = words.join(" ");
    let query = match query.trim() {
        "" => None,
        _ => Some(SearchText::try_from(query).map(|_| words.join(" ")).map_err(refused)?),
    };
    let page = given.page.unwrap_or(1);
    let ListedPage { conversations, pages, capped } = ask(port, ToServer::List { query, archived, page }).await?;
    if page > pages {
        return Err(PluginError::failed(format!("the list has {pages} pages")));
    }
    if page < pages {
        let archived = if archived { " --archived" } else { "" };
        let quoted: Vec<String> = words.iter().map(|word| shell_word(word)).collect();
        let words = if quoted.is_empty() { String::new() } else { format!(" -- {}", quoted.join(" ")) };
        let next = format!("page {page} of {pages}; next: {COMMAND}{archived} --page {}{words}", page + 1);
        port.rpc().stderr(output::note(COMMAND, &next)).await?;
    }
    if let Some(most) = capped {
        let more = format!("the search found its most, {most} conversations; more may match, so add words to narrow it");
        port.rpc().stderr(output::note(COMMAND, &more)).await?;
    }
    if invocation.json {
        return json(port, &conversations).await;
    }
    let mut table = Table::new(["id", "title", "workspace", "project", "status", "archived", "changed"]);
    for conversation in &conversations {
        table.row::<Cell>([
            conversation.id.as_str().into(),
            conversation.title.as_deref().into(),
            conversation.workspace.as_str().into(),
            conversation.project.as_deref().into(),
            status_name(conversation.status).into(),
            conversation.archived_at.into(),
            conversation.changed_at.into(),
        ]);
    }
    out(port, table.render()).await
}

/// A status as `list` prints it, the name its JSON gives it.
fn status_name(status: ConversationStatus) -> String {
    match serde_json::to_value(status) {
        Ok(Value::String(name)) => name,
        _ => format!("{status:?}"),
    }
}

async fn print_cost(
    invocation: &RpcInvocation,
    here: ConversationId,
    CostArgs { conversation }: CostArgs,
    port: &PluginPort,
) -> Result<u8, PluginError> {
    let conversation = conversation.unwrap_or(here);
    let answer: Option<CostAnswer> = ask(port, ToServer::Cost { conversation: conversation.clone() }).await?;
    let Some(CostAnswer { cost, unpriced }) = answer else {
        return Err(PluginError::failed(format!("no conversation {conversation}")));
    };
    if invocation.json {
        return json(port, &cost).await;
    }
    if cost.sum.tokens.price.is_some() && unpriced {
        let note = "the price leaves out calls with no recorded price";
        port.rpc().stderr(output::note("jush conversation cost", note)).await?;
    }
    out(port, cost::render(&cost)).await
}

/// Sends the message to the agent of the conversation `given` names, its main
/// agent unless `--agent` names another, and answers once the conversation
/// holds it.
async fn send(
    state: &State,
    invocation: &RpcInvocation,
    here: ConversationId,
    given: SendArgs,
    port: &PluginPort,
) -> Result<u8, PluginError> {
    let text = given.message.trim();
    if text.is_empty() {
        return Err(refused("the message is empty"));
    }
    let target = given.conversation;
    let recipient = port
        .conversation(target.clone())
        .await?
        .ok_or_else(|| PluginError::failed(format!("no conversation {target} (see `jush conversation list`)")))?;
    if recipient.id == here {
        return Err(PluginError::failed("this is the sending conversation; `jush agent send` reaches its agents"));
    }
    if recipient.archived {
        return Err(PluginError::failed(format!("conversation {target} is archived, and only the user restores it")));
    }
    let sender = sender_of(invocation, here, port).await?;
    let name = conversation_name(&recipient.id, recipient.title.as_deref());
    let agents = port.agents(recipient.id.clone()).await?;
    // The main agent is agent 0.
    let asked = given.agent.filter(|number| *number != 0);
    let to = match asked {
        None => None,
        Some(number) => Some(
            agents
                .iter()
                .find(|agent| agent.number == number)
                .map(|agent| agent.id.clone())
                .ok_or_else(|| PluginError::failed(format!("{name} has no agent {number}")))?,
        ),
    };
    let wakes = given.wake_when_done == Some(true);
    let took = state
        .send(port, &sender, attribution(invocation), &recipient.id, recipient.title.as_deref(), to.clone(), text, wakes)
        .await
        .map_err(PluginError::failed)?;
    let shown = match asked {
        None => name,
        Some(number) if to.as_ref() == Some(&took) => format!("agent {number} of {name}"),
        // The agent asked for could not go on, so the agent above it took
        // the message.
        Some(number) => {
            let above = agent_name(&agents, &took);
            format!("{above} of {name}: agent {number} cannot go on, so the agent above it took the message")
        }
    };
    out(port, format!("Sent to {shown}.{}\n", woken(wakes))).await
}

/// The agent `id` of `agents` as `send` names it.
fn agent_name(agents: &[AgentFacts], id: &NodeId) -> String {
    match agents.iter().find(|agent| agent.id == *id).map(|agent| agent.number) {
        Some(0) => "the main agent".to_owned(),
        Some(number) => format!("agent {number}"),
        None => "another agent".to_owned(),
    }
}

/// The labels and the assignment of the work of the call that ran the
/// command, which the recipient's work then carries.
fn attribution(invocation: &RpcInvocation) -> Attribution {
    invocation.caller.as_ref().map(|caller| caller.attribution()).unwrap_or_default()
}

/// The calling agent of the conversation `here`, checked before anything is
/// sent: a side question's agent, for one, sends no message.
async fn sender_of(invocation: &RpcInvocation, here: ConversationId, port: &PluginPort) -> Result<Sender, PluginError> {
    let caller = invocation
        .caller
        .as_ref()
        .ok_or_else(|| PluginError::failed("only an agent's command sends a message"))?;
    let title = port
        .conversation(here.clone())
        .await?
        .ok_or_else(|| PluginError::failed("the sending conversation is gone"))?
        .title;
    let agent = port
        .agents(here.clone())
        .await?
        .into_iter()
        .find(|agent| agent.id == caller.node)
        .ok_or_else(|| PluginError::failed("a side question cannot send messages to agents"))?;
    Ok(Sender {
        conversation: here,
        title,
        agent: agent.id,
        number: agent.number,
        description: agent.description,
        call: invocation.call_block.clone(),
    })
}

/// Starts a conversation of the user with the brief, where the calling
/// conversation works or in the project `--project` names, and answers once
/// the brief is taken. Once the conversation exists, a step that fails after
/// it names it, so the agent sends the brief again with `send` rather than
/// starting another.
async fn new(
    state: &State,
    invocation: &RpcInvocation,
    here: ConversationId,
    given: NewArgs,
    port: &PluginPort,
) -> Result<u8, PluginError> {
    let brief = given.message.trim();
    if brief.is_empty() {
        return Err(refused("the brief is empty"));
    }
    let title = given.title.as_deref().map(str::trim).filter(|title| !title.is_empty());
    let sender = sender_of(invocation, here.clone(), port).await?;
    let created: Created = ask(
        port,
        ToServer::New {
            from: here,
            project: given.project,
            title: title.map(str::to_owned),
            brief: brief.to_owned(),
        },
    )
    .await?;
    let Created { conversation, title } = created;
    let wakes = given.wake_when_done == Some(true);
    state
        .send(port, &sender, attribution(invocation), &conversation, title.as_deref(), None, brief, wakes)
        .await
        .map_err(|reason| {
            PluginError::failed(format!(
                "started conversation {conversation}, but the brief was not delivered: {reason}; send it the brief with `jush conversation send {conversation}`"
            ))
        })?;
    let name = conversation_name(&conversation, title.as_deref());
    out(port, format!("Started {name}.{}\n", woken(wakes))).await
}

/// What `send` and `new` add when the message wakes its sender.
fn woken(wakes: bool) -> &'static str {
    if wakes { " This agent wakes when the work the message starts there ends." } else { "" }
}
