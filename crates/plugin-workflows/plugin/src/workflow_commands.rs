//! The `jush workflows` group.
//!
//! It lists the project's workflows as the conversation's Workflow menu lists
//! them, with those of the linked worktree the conversation works in while
//! they differ, checks a file with the parser that reads them, and picks one
//! for the conversation as the menu does. Its help is where the file format is
//! written.

use jush_device_interface::{DeviceRead, GroupBuilder, LeafBuilder, RpcInvocation};
use jush_plugin_interface::{PluginError, PluginPort, PortHandled, decode_args};
use jush_shared_types::output::{Cell, Fields, Table, warning};
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::format::{WORKFLOW_FILE_MAX_BYTES, WORKFLOWS_HELP, parse_workflow};
use crate::protocol::WorkflowChoice;
use crate::search::{Workflows, workflow_text};
use crate::store::Store;
use crate::{offer, page, refused};

/// The `use` values of the menu's two items that are no project workflow.
const GLOBAL: &str = "global";
const NONE: &str = "none";

const SUMMARY: &str = "The project's workflows, groups of subagent profiles in .jush/workflows/*.yaml picked for a conversation in the composer's Workflow menu: list them, check a file, and pick one for this conversation. Its --help gives the file format and an example.";

/// The group's entry in the model's capability index.
const ENTRY: &str = "The project's workflows, groups of subagent profiles in .jush/workflows/*.yaml: list, check a file, pick one; --help gives the format.";

const LIST_SUMMARY: &str = "List the workflows of this conversation's project as the composer's Workflow menu does, and in a git worktree whose own workflows differ the worktree's too, WORKTREE true for those; POOL marks a project-wide worker pool, CURRENT names the one this conversation uses, and a warning on stderr says why a file cannot be used. A read.";

const CHECK_SUMMARY: &str = "Check a workflow file with the parser that reads it: prints its name and profiles, with a warning on stderr when the name does not read as a menu item, or fails naming the line and the field that are wrong. Run it on every workflow file you write or change before you report it.";

const USE_SUMMARY: &str = "Pick this conversation's workflow as the composer's Workflow menu does, which shows it at once: a workflow by its id, the project's or with --worktree the git worktree's this conversation works in (the worktree's when only it has the id), global for Global Workflow (the user's own profiles) or none for No Subagents. Spawns take its profiles from then on, with the user's unless it keeps them out, and its instructions reach the leading agent from its next request. A workflow that cannot be used fails with why and the choice stays. Only the main agent picks, and not while the user has subagents turned off for the conversation.";

const NO_WORKFLOWS: &str = "this project has no workflows: no directory from the project's directory up to the repository's root has .jush/workflows/";

/// The input of `jush workflows use`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UseArgs {
    workflow: String,
    /// The workflow of the git worktree this conversation works in, in place
    /// of the project's of that id.
    worktree: Option<bool>,
}

/// The input of `jush workflows list`, which takes none.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListArgs {}

/// The input of `jush workflows check`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CheckArgs {
    file: String,
}

pub(crate) fn group() -> GroupBuilder {
    GroupBuilder::new("workflows", SUMMARY)
        .index_entry(ENTRY)
        .details(WORKFLOWS_HELP)
        .leaf(LeafBuilder::rpc("list", LIST_SUMMARY).input::<ListArgs>().json_output::<Vec<ListedEntry>>().bind(PortHandled))
        .leaf(
            LeafBuilder::rpc("check", CHECK_SUMMARY)
                .input::<CheckArgs>()
                .describe("file", "The workflow file, such as .jush/workflows/review.yaml, absolute or relative to the shell's current directory.")
                .positionals(["file"])
                .json_output::<Checked>()
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("use", USE_SUMMARY)
                .input::<UseArgs>()
                .describe("workflow", "A workflow's id, as jush workflows list lists it; global for Global Workflow; none for No Subagents.")
                .positionals(["workflow"])
                .json_output::<Used>()
                .bind(PortHandled),
        )
}

/// `jush workflows use --json`: the conversation's choice now.
#[derive(Serialize, JsonSchema)]
struct Used {
    /// The workflow's id, global or none.
    workflow: String,
    /// Whether it is the worktree's file.
    worktree: bool,
    /// What the Workflow menu shows.
    name: String,
}

/// One workflow of `jush workflows list --json`.
#[derive(Serialize, JsonSchema)]
struct ListedEntry {
    id: String,
    /// Whether it is the file of the worktree the conversation works in.
    worktree: bool,
    /// What the menu shows; null for a file that cannot be used.
    name: Option<String>,
    /// The file on the device.
    path: String,
    /// Whether this conversation uses it.
    current: bool,
    /// Whether this workflow enables a project-wide worker pool.
    pool: bool,
    /// Why it cannot be used; null while it can.
    unavailable: Option<String>,
}

/// `jush workflows check --json`: what the file reads as.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct Checked {
    file: String,
    name: String,
    profiles: Vec<CheckedProfile>,
    /// Whether its conversations spawn the user's profiles too.
    user_profiles: bool,
    /// Whether this workflow enables a project-wide worker pool.
    pool: bool,
    /// The enabled task board's column ids, or empty when disabled.
    board_columns: Vec<String>,
    /// Why the name does not read as a menu item; null when it does.
    warning: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct CheckedProfile {
    id: String,
    description: String,
}

/// Runs the leaf `invocation` names, which the plugin checked.
pub(crate) async fn run(
    store: &Store,
    invocation: &RpcInvocation,
    conversation: &ConversationId,
    port: &PluginPort,
) -> Result<u8, PluginError> {
    match invocation.path.last().map(String::as_str).unwrap_or_default() {
        "list" => {
            let ListArgs {} = decode_args(invocation)?;
            list(store, invocation, conversation, port).await
        }
        "check" => check(invocation, decode_args(invocation)?, port).await,
        "use" => use_workflow(store, invocation, conversation, decode_args(invocation)?, port).await,
        leaf => Err(PluginError::failed(format!("the plugin has no command \"{leaf}\""))),
    }
}

async fn out(port: &PluginPort, text: String) -> Result<u8, PluginError> {
    port.rpc().stdout(text).await?;
    Ok(0)
}

async fn json(port: &PluginPort, answer: &impl Serialize) -> Result<u8, PluginError> {
    let answer = serde_json::to_string(answer).expect("the answer encodes as JSON");
    out(port, format!("{answer}\n")).await
}

async fn list(
    store: &Store,
    invocation: &RpcInvocation,
    conversation: &ConversationId,
    port: &PluginPort,
) -> Result<u8, PluginError> {
    let choice = store.conversation(port, conversation).await?.choice;
    let found = offer::found(port, conversation)
        .await?
        .map_err(|error| PluginError::failed(format!("the project's workflows cannot be read: {error}")))?;
    // While the worktree's are the project's, a worktree's choice is the
    // project's row, as in the menu.
    let chosen = match &choice {
        WorkflowChoice::Workflow { id, worktree } => Some((id.as_str(), *worktree && found.worktree.is_some())),
        WorkflowChoice::Default | WorkflowChoice::None => None,
    };
    let mut entries: Vec<ListedEntry> = Vec::new();
    let mut listed = |workflows: &Workflows, worktree: bool| {
        entries.extend(workflows.files.iter().map(|file| {
            let read = file.read();
            ListedEntry {
                id: file.id.clone(),
                worktree,
                path: file.path.clone(),
                current: Some((file.id.as_str(), worktree)) == chosen,
                pool: read.as_ref().is_ok_and(|workflow| workflow.pool),
                unavailable: read.as_ref().err().cloned(),
                name: read.ok().map(|workflow| workflow.name),
            }
        }));
    };
    listed(&found.project, false);
    if let Some(worktree) = &found.worktree {
        listed(worktree, true);
    }
    for note in notes(&found.project, chosen, &entries) {
        port.rpc().stderr(warning(&command(invocation), &note)).await?;
    }
    if invocation.json {
        return json(port, &entries).await;
    }
    let mut table = Table::new(["id", "worktree", "pool", "current", "status", "path", "name"]);
    for entry in &entries {
        table.row::<Cell>([
            entry.id.as_str().into(),
            entry.worktree.into(),
            entry.pool.into(),
            entry.current.into(),
            if entry.unavailable.is_some() { "unavailable" } else { "available" }.into(),
            entry.path.as_str().into(),
            entry.name.as_deref().into(),
        ]);
    }
    out(port, table.render()).await
}

/// The command's path as the agent writes it, which a warning names.
fn command(invocation: &RpcInvocation) -> String {
    format!("jush {}", invocation.path.join(" "))
}

/// What `jush workflows list` tells on stderr: that the project has no
/// workflows or cannot use them, that the conversation's workflow `chosen` is
/// no longer in the project, and why each file that cannot be used cannot.
fn notes(project: &Workflows, chosen: Option<(&str, bool)>, entries: &[ListedEntry]) -> Vec<String> {
    let mut notes = Vec::new();
    let Some(directory) = &project.directory else {
        notes.push(NO_WORKFLOWS.to_owned());
        return notes;
    };
    if let Some(reason) = &project.unavailable {
        notes.push(format!("the workflows in {directory} cannot be used: {reason}"));
    }
    if let Some((id, worktree)) = chosen
        && !entries.iter().any(|entry| entry.current)
    {
        let place = if worktree { "the worktree" } else { "the project" };
        notes.push(format!("this conversation's workflow {id} is no longer in {place}"));
    }
    for entry in entries {
        if let Some(reason) = &entry.unavailable {
            notes.push(format!("{} cannot be used: {reason}", entry.id));
        }
    }
    notes
}

async fn use_workflow(
    store: &Store,
    invocation: &RpcInvocation,
    conversation: &ConversationId,
    UseArgs { workflow, worktree }: UseArgs,
    port: &PluginPort,
) -> Result<u8, PluginError> {
    // The main agent's id is its conversation's.
    if invocation.caller.as_ref().is_none_or(|caller| caller.node.as_str() != conversation.as_str()) {
        return Err(refused("only the main agent picks this conversation's workflow"));
    }
    let wants_worktree = worktree.unwrap_or(false);
    if wants_worktree && (workflow == GLOBAL || workflow == NONE) {
        return Err(refused(format!("--worktree picks a workflow by its id, not {workflow}")));
    }
    let turned_off = || {
        PluginError::failed(
            "the user has subagents turned off for this conversation; ask the user to pick a workflow in the composer's Workflow menu",
        )
    };
    if workflow != NONE && store.conversation(port, conversation).await?.choice == WorkflowChoice::None {
        return Err(turned_off());
    }
    let (choice, name) = match workflow.as_str() {
        GLOBAL => (WorkflowChoice::Default, "Global Workflow".to_owned()),
        NONE => (WorkflowChoice::None, "No Subagents".to_owned()),
        id => usable(port, conversation, id, wants_worktree).await?,
    };
    let worktree = matches!(choice, WorkflowChoice::Workflow { worktree: true, .. });
    // The user may have turned them off while the workflow was looked up.
    if !page::choose(store, port, conversation, choice, page::Picker::Agent(invocation.job_id.clone())).await? {
        return Err(turned_off());
    }
    let used = Used { workflow, worktree, name };
    if invocation.json {
        return json(port, &used).await;
    }
    let mut fields = Fields::new();
    fields.field("Workflow", used.workflow.as_str());
    if used.worktree {
        fields.field("Worktree", "true");
    }
    fields.field("Name", used.name.as_str());
    out(port, fields.render()).await
}

/// The choice of the workflow `id` and its name, as the menu offers it:
/// listed in what the last search found, and usable. It is the project's, or
/// the worktree's when `worktree` asks for that or only the worktree has the
/// id; a worktree's that is the same as the project's is the project's.
async fn usable(
    port: &PluginPort,
    conversation: &ConversationId,
    id: &str,
    worktree: bool,
) -> Result<(WorkflowChoice, String), PluginError> {
    if worktree && page::place(port, conversation).await?.worktree_of().is_none() {
        return Err(PluginError::failed("this conversation works in no git worktree of its project"));
    }
    let found = offer::found(port, conversation)
        .await?
        .map_err(|error| PluginError::failed(format!("the project's workflows cannot be read: {error}")))?;
    let (workflows, worktree) = match &found.worktree {
        Some(own) if worktree || (found.project.get(id).is_none() && own.get(id).is_some()) => (own, true),
        _ => (&found.project, false),
    };
    let Some(directory) = &workflows.directory else {
        return Err(PluginError::failed(NO_WORKFLOWS));
    };
    if let Some(reason) = &workflows.unavailable {
        return Err(PluginError::failed(format!("the workflows in {directory} cannot be used: {reason}")));
    }
    let Some(file) = workflows.get(id) else {
        let place = if worktree { "the worktree" } else { "the project" };
        return Err(PluginError::failed(format!("{place} has no workflow \"{id}\"; jush workflows list lists them")));
    };
    let read = file
        .usable()
        .map_err(|reason| PluginError::failed(format!("workflow \"{id}\" cannot be used: {reason}")))?;
    if read.pool {
        return Err(refused("only the user can enable a worker pool in the Workflow menu"));
    }
    Ok((WorkflowChoice::Workflow { id: id.to_owned(), worktree }, read.name))
}

async fn check(invocation: &RpcInvocation, CheckArgs { file }: CheckArgs, port: &PluginPort) -> Result<u8, PluginError> {
    let device = DeviceId::try_from(invocation.device.as_str())
        .map_err(|_| PluginError::failed("the call names no device"))?;
    let paths = port
        .describe_device(device)
        .await?
        .paths
        .ok_or_else(|| PluginError::failed("the command's device is gone"))?;
    // The device reads the path against the directory as a shell there does,
    // following links before `..`.
    let read = DeviceRead::new(paths.beside(&invocation.cwd, &file), WORKFLOW_FILE_MAX_BYTES + 1);
    let answer = port
        .read_device_files(vec![read])
        .await?
        .pop()
        .ok_or_else(|| PluginError::failed("the device answered no file"))?;
    let text = workflow_text(answer).map_err(|reason| PluginError::failed(format!("{file}: {reason}")))?;
    let workflow =
        parse_workflow(&text).map_err(|error| PluginError::failed(format!("{file} does not read: {error}")))?;
    let checked = Checked {
        board_columns: workflow
            .board_schema()
            .map(|board| board.columns.into_iter().map(|column| column.id).collect())
            .unwrap_or_default(),
        warning: workflow.name_warning(),
        name: workflow.name,
        user_profiles: workflow.user_profiles,
        pool: workflow.pool,
        profiles: workflow
            .profiles
            .into_iter()
            .map(|profile| CheckedProfile { id: profile.id, description: profile.description })
            .collect(),
        file,
    };
    if let Some(note) = &checked.warning {
        port.rpc().stderr(warning(&command(invocation), note)).await?;
    }
    if invocation.json {
        return json(port, &checked).await;
    }
    let mut profiles = Table::new(["id", "description"]);
    for profile in &checked.profiles {
        profiles.row([profile.id.as_str(), profile.description.as_str()]);
    }
    let mut fields = Fields::new();
    fields
        .field("File", checked.file.as_str())
        .field("Name", checked.name.as_str())
        .table("Profiles", &profiles)
        .field("User profiles", if checked.user_profiles { "yes" } else { "no" })
        .field("Pool", if checked.pool { "yes" } else { "no" });
    if checked.board_columns.is_empty() {
        fields.field("Board", "off");
    } else {
        fields.field(
            "Board",
            format!("enabled ({} columns: {})", checked.board_columns.len(), checked.board_columns.join(", ")),
        );
    }
    out(port, fields.render()).await
}
