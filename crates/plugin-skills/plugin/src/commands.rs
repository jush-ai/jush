//! `jush skills`: the agent's only way to manage the user's skills, acting as
//! the page's methods do and failing as they would.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use jush_device_interface::{GroupBuilder, LeafBuilder, RpcInvocation};
use jush_shared_types::output::{self, Cell, Table, warning};
use jush_plugin_interface::{
    CommandPlugin, Placement, PluginError, PluginPort, PortHandled,
};
use jush_web_api_protocol::ids::WorkspaceId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::origin::Origin;
use crate::saved::{self, Author, Draft, Named, SavedSkill, VersionState};
use crate::saving::Outcome;
use crate::skill;
use crate::sources::{self, SavedSkillState, SkillState, SkillsState, Source, SourceState, UserSkill};
use crate::{Fetched, State};

const SUMMARY: &str = "The user's skills: list, add, update, remove, enable, disable, and the ones Jush keeps: save, download, history, diff, restore. A source is Global, whose skills every conversation receives, or a workspace's, whose skills that workspace's conversations receive; these commands see Global's and this conversation's workspace's. A skill another tool installs reaches no other device, and this conversation only from ~/.agents/skills of its device while the user has device skills on in Settings › Skills. Name a source by its repository, owner/repo for GitHub or an https URL; any spelling of one repository names the same source, and jush names the skills Jush keeps. Jush keeps every version of those: label-printer@4 is version 4, and a name alone the newest.";

/// The group's entry in the model's capability index.
const ENTRY: &str = "The user's skills: list, add, update, remove, enable, disable; save one for Jush to keep with every version, a new one only when the user asked for it or agreed: where work just done is worth keeping, ask; a skill another tool installs reaches no other device.";

const REFUSED_OUTPUT: &str =
    "writes the reason to stderr and exits non-zero, having changed nothing the reason does not name";

/// The input of `jush skills list`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListArgs {}

/// The input of `jush skills add`.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct AddArgs {
    /// owner/repo for GitHub, or an https URL of a git repository
    repository: String,
    /// A skill of the source, by name; every skill when none is given
    skill: Option<Vec<String>>,
    /// Add the source to this conversation's workspace instead of Global
    workspace: Option<bool>,
    /// The paired device, by name, that fetches the source with its own git, keys and network; the server without one
    fetch_with: Option<String>,
}

/// The input of `jush skills enable` and `disable`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SkillsArgs {
    /// owner/repo for GitHub, an https URL of a git repository, or jush for the skills Jush keeps
    repository: String,
    /// A skill of the source, by name; every skill when none is given
    skill: Option<Vec<String>>,
}

/// The input of `jush skills update` and `remove`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RepositoryArgs {
    /// owner/repo for GitHub, or an https URL of a git repository
    repository: String,
}

/// The input of `jush skills save`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SaveArgs {
    /// The skill's directory, with its SKILL.md
    directory: String,
    /// What this version changes and why, in a few words the user reads
    note: String,
    /// The version the directory was made from, such as label-printer@4; without it, the skill is a new one
    base: Option<String>,
    /// Keep a new skill in this conversation's workspace instead of Global
    workspace: Option<bool>,
}

/// The input of `jush skills download` and `history`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SkillArgs {
    /// The skill, by name
    skill: String,
}

/// The input of `jush skills diff`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DiffArgs {
    /// The older version, such as label-printer@4; a name alone, with no newer version given, is the one before the newest
    from: String,
    /// The newer version; the newest when it is not given
    to: Option<String>,
}

/// The input of `jush skills restore`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RestoreArgs {
    /// The version, such as label-printer@4
    version: String,
}

/// What `jush skills list --json` prints.
#[derive(Serialize, JsonSchema)]
struct Listed {
    sources: Vec<SourceState>,
    /// The skills Jush keeps.
    saved: Vec<SavedSkillState>,
}

/// The `skills` group, whose leaves the plugin answers with its port.
pub(crate) fn commands() -> CommandPlugin {
    let group = GroupBuilder::new("skills", SUMMARY)
        .index_entry(ENTRY)
        .leaf(
            LeafBuilder::rpc("list", "The skill sources of Global and of this conversation's workspace and the skills Jush keeps there, whether each skill is on, and whether an update is available.")
                .input::<ListArgs>()
                .json_output::<Listed>()
                .success_output("a table of the skills: name, source (jush for one Jush keeps), place (Global or the workspace's name), what fetches it (server or a device's name), commit, the version of one Jush keeps, whether it is on, the source whose skill of that name is on and its place, and description; on stderr, a source that is updating, failed, has an update, or waits for its offline device; with --json, the sources with their skills and the skills Jush keeps, each with its workspace's id or none for Global")
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("add", "Add a skill source to Global, or with --workspace to this conversation's workspace, and wait for its first fetch; its skills start on, or only those --skill names. The server fetches it, or with --fetch-with a paired device with its own git, keys and network, which an SSH address needs.")
                .input::<AddArgs>()
                .positionals(["repository"])
                .describe("skill", "A skill of the source to turn on; the others stay off")
                .success_output("the commit pinned and the skills turned on and left off")
                .failure_output(format!("a repository that is not owner/repo, an https URL or an SSH address, one added already in any place, naming the place, an SSH address without --fetch-with, a --fetch-with device that is not paired or is offline, a failed fetch (the source stays, showing its failure), or a --skill the commit lacks or whose name a skill that is on has (the source stays, its skills as a new source's start); {REFUSED_OUTPUT}"))
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("update", "Fetch a source again, pin its newest commit, and wait for the fetch.")
                .input::<RepositoryArgs>()
                .positionals(["repository"])
                .success_output("the commit pinned and the skills turned on or off, or that nothing changed")
                .failure_output(format!("a repository neither Global nor this conversation's workspace has, a source whose device is offline or no longer paired, or a failed fetch; {REFUSED_OUTPUT}"))
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("remove", "Remove a source and its skills.")
                .input::<RepositoryArgs>()
                .positionals(["repository"])
                .success_output("the source and the skills removed")
                .failure_output(format!("a repository neither Global nor this conversation's workspace has, or jush: only the user deletes a skill Jush keeps, in Settings › Skills; {REFUSED_OUTPUT}"))
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("enable", "Turn on the named skills of a source, or every skill of it.")
                .input::<SkillsArgs>()
                .positionals(["repository"])
                .describe("skill", "A skill of the source to turn on; every skill when none is given")
                .success_output("the skills turned on")
                .failure_output(format!("a repository neither Global nor this conversation's workspace has, a skill the source lacks, or a skill whose name a skill that is on in any place has, naming that skill's source and place; {REFUSED_OUTPUT}"))
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("disable", "Turn off the named skills of a source, or every skill of it.")
                .input::<SkillsArgs>()
                .positionals(["repository"])
                .describe("skill", "A skill of the source to turn off; every skill when none is given")
                .success_output("the skills turned off")
                .failure_output(format!("a repository neither Global nor this conversation's workspace has, or a skill the source lacks; {REFUSED_OUTPUT}"))
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("save", "Keep a directory as a skill, or with --base as the next version of one: SKILL.md, whose front matter names and describes it, and every file beside it. It reaches every device and conversation of its place at once. Save a new skill only when the user asked for it or agreed. Correct one without asking when following it showed that a step is wrong, and tell the user what you changed. To change a skill, download it, change and try the copy, then save it with the version it came from.")
                .input::<SaveArgs>()
                .positionals(["directory"])
                .success_output("the version saved, its place, and whether it is on, or that nothing changed; on stderr, what of the directory was left out")
                .failure_output(format!("a directory without a SKILL.md that names and describes a skill, or with a symbolic link; without --base, a name Jush keeps a skill under already; with it, a version that is not the newest: stderr has the notes and the diff of what came after it, to put your change into; {REFUSED_OUTPUT}"))
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("download", "Write a copy of a skill to change into a new directory named after it, in the working directory: one Jush keeps, at any version, or one of a source.")
                .input::<SkillArgs>()
                .positionals(["skill"])
                .describe("skill", "label-printer, or one version of a skill Jush keeps, label-printer@4")
                .success_output("the version and the directory written")
                .failure_output(format!("a skill or version there is not, or a directory of its name that exists already; {REFUSED_OUTPUT}"))
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("history", "Every version of a skill Jush keeps, newest first.")
                .input::<SkillArgs>()
                .positionals(["skill"])
                .json_output::<Vec<VersionState>>()
                .success_output("a table of the versions: number, when it was saved, by whom, in which conversation, how many files it changed, and its note; with --json, also the files")
                .failure_output(format!("a skill Jush does not keep in Global or this conversation's workspace; {REFUSED_OUTPUT}"))
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("diff", "What changed between two versions of a skill Jush keeps.")
                .input::<DiffArgs>()
                .positionals(["from", "to"])
                .success_output("a unified diff, empty when the files are the same")
                .failure_output(format!("a skill or version there is not; {REFUSED_OUTPUT}"))
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("restore", "Bring back an old version of a skill Jush keeps: its files become the next version, and those after it stay.")
                .input::<RestoreArgs>()
                .positionals(["version"])
                .success_output("the version saved, or that nothing changed")
                .failure_output(format!("a skill or version there is not; {REFUSED_OUTPUT}"))
                .bind(PortHandled),
        );
    CommandPlugin::new(Placement::Jush, vec![group])
        .expect("the skills group is a valid declaration")
}

/// What a leaf prints: its output, or why it refused.
type Printed = Result<String, String>;

/// Runs the leaf `invocation` names, which [`CommandPlugin::check`]
/// checked, and answers its exit status.
pub(crate) async fn run(
    state: &Rc<State>,
    invocation: RpcInvocation,
    port: &PluginPort,
) -> Result<u8, PluginError> {
    let leaf = invocation.path.last().cloned().unwrap_or_default();
    let printed = match leaf.as_str() {
        "list" => list(state, &invocation, port).await?,
        "add" => refusal(add(state, args(&invocation)?, port).await)?,
        "update" => refusal(update(state, args(&invocation)?, port).await)?,
        "remove" => refusal(remove(state, args(&invocation)?, port).await)?,
        "enable" => refusal(switch(state, args(&invocation)?, port, true).await)?,
        "disable" => refusal(switch(state, args(&invocation)?, port, false).await)?,
        "save" => refusal(save(state, &invocation, port).await)?,
        "download" => refusal(download(state, args(&invocation)?, port).await)?,
        "history" => refusal(history(state, &invocation, port).await)?,
        "diff" => refusal(diff(state, args(&invocation)?, port).await)?,
        "restore" => refusal(restore(state, &invocation, port).await)?,
        _ => return Err(PluginError::failed("no such skills command")),
    };
    let rpc = port.rpc();
    match printed {
        Ok(text) => {
            rpc.stdout(text).await?;
            Ok(0)
        }
        // The dispatcher tells it after the command's path.
        Err(reason) => Err(PluginError::failed(reason)),
    }
}

/// A refusal the page would see becomes what the command prints on stderr;
/// any other failure fails the call.
fn refusal(result: Result<Printed, PluginError>) -> Result<Printed, PluginError> {
    match result {
        Err(PluginError::Refused { message, .. }) => Ok(Err(message)),
        Err(PluginError::Port { refusal }) => Ok(Err(refusal.to_string())),
        result => result,
    }
}

fn args<A: DeserializeOwned>(invocation: &RpcInvocation) -> Result<A, PluginError> {
    serde_json::from_value(Value::Object(invocation.args.clone())).map_err(|error| {
        PluginError::failed(format!("the arguments do not decode as declared: {error}"))
    })
}

/// Whether a command names the skills Jush keeps in place of a repository.
fn is_saved(repository: &str) -> bool {
    repository.trim() == saved::SOURCE
}

/// The id of the source `repository` names, which must be in Global or in
/// the conversation's workspace: a command never reaches another
/// workspace's sources.
async fn source_id(state: &State, port: &PluginPort, repository: &str) -> Result<String, PluginError> {
    if is_saved(repository) {
        return Err(PluginError::refused(
            "source_saved",
            "Jush keeps these skills itself: there is no repository to fetch, and only the user deletes one, in Settings › Skills; turn one off with jush skills disable jush --skill <name>",
        ));
    }
    let id = Origin::parse(repository)
        .map(|origin| origin.id())
        .map_err(|message| PluginError::refused("invalid_origin", message))?;
    let (library, places) = state.library(port).await?;
    match library.sources.get(&id) {
        Some((source, _)) if places.offered(source.workspace.as_ref()) => Ok(id),
        _ => Err(sources::not_found(repository)),
    }
}

async fn list(
    state: &Rc<State>,
    invocation: &RpcInvocation,
    port: &PluginPort,
) -> Result<Printed, PluginError> {
    let (_, places) = state.library(port).await?;
    let SkillsState { sources, saved, .. } = state.state(port).await?;
    let mut listed = Listed { sources, saved };
    listed.sources.retain(|source| places.offered(source.workspace.as_ref()));
    listed.saved.retain(|skill| places.offered(skill.workspace.as_ref()));
    let devices = if listed.sources.iter().any(|source| source.fetcher.is_some()) {
        port.devices().await?
    } else {
        Vec::new()
    };
    let fetcher = |source: &SourceState| -> String {
        match &source.fetcher {
            None => "server".to_owned(),
            Some(id) => devices
                .iter()
                .find(|device| device.id == *id)
                .map_or_else(|| "a device no longer paired".to_owned(), |device| device.name.clone()),
        }
    };
    // What a source's row cannot say: that it is being fetched, failed or
    // has an update, told on stderr.
    let command = invocation.path.join(" ");
    for source in &listed.sources {
        let mut notes = Vec::new();
        if source.fetching {
            notes.push("updating".to_owned());
        }
        if let Some(failure) = &source.failure {
            notes.push(format!("the last fetch failed: {}", failure.message));
        }
        if source.update_available {
            notes.push("an update is available".to_owned());
        }
        if source.skills.is_empty() {
            notes.push("no skills".to_owned());
        }
        if let Some(id) = &source.fetcher {
            match devices.iter().find(|device| device.id == *id) {
                Some(device) if !device.online => notes.push(format!("waiting for {}, which is offline", device.name)),
                Some(_) => {}
                None => notes.push("its device is no longer paired; choose another in Settings › Skills".to_owned()),
            }
        }
        for note in notes {
            port.rpc().stderr(warning(&command, &format!("{}: {note}", source.origin))).await?;
        }
    }
    if invocation.json {
        let mut text = serde_json::to_string(&listed).expect("the state encodes as JSON");
        text.push('\n');
        return Ok(Ok(text));
    }
    let mut table = Table::new(["name", "source", "place", "fetched by", "commit", "version", "enabled", "taken by", "description"]);
    let taken_by = |skill: &SkillState| {
        skill
            .taken_by
            .as_ref()
            .map(|origin| format!("{origin}, in {}", places.name(skill.taken_in.as_ref())))
    };
    for saved in &listed.saved {
        table.row::<Cell>([
            saved.skill.name.as_str().into(),
            saved::SOURCE.into(),
            places.name(saved.workspace.as_ref()).into(),
            None::<&str>.into(),
            None::<&str>.into(),
            saved.version.into(),
            saved.skill.enabled.into(),
            taken_by(&saved.skill).as_deref().into(),
            saved.skill.description.as_str().into(),
        ]);
    }
    for source in &listed.sources {
        for skill in &source.skills {
            table.row::<Cell>([
                skill.name.as_str().into(),
                source.origin.as_str().into(),
                places.name(source.workspace.as_ref()).into(),
                fetcher(source).into(),
                source.commit.as_deref().map(short).into(),
                None::<&str>.into(),
                skill.enabled.into(),
                taken_by(skill).as_deref().into(),
                skill.description.as_str().into(),
            ]);
        }
    }
    Ok(Ok(table.render()))
}

/// The conversation's workspace, for `--workspace`.
async fn current_workspace(state: &State, port: &PluginPort) -> Result<WorkspaceId, PluginError> {
    let (_, places) = state.library(port).await?;
    places
        .current()
        .cloned()
        .ok_or_else(|| PluginError::refused("no_workspace", "--workspace needs a conversation's workspace"))
}

async fn add(state: &Rc<State>, args: AddArgs, port: &PluginPort) -> Result<Printed, PluginError> {
    let workspace = if args.workspace.unwrap_or(false) {
        Some(current_workspace(state, port).await?)
    } else {
        None
    };
    let fetcher = match &args.fetch_with {
        None => None,
        Some(name) => {
            let devices = port.devices().await?;
            let Some(device) = devices.iter().find(|device| device.name.eq_ignore_ascii_case(name.trim())) else {
                let names: Vec<&str> = devices
                    .iter()
                    .filter(|device| !device.restricted)
                    .map(|device| device.name.as_str())
                    .collect();
                return Ok(Err(format!("no paired device is named \"{name}\"; the paired devices are {}", names.join(", "))));
            };
            if device.restricted {
                return Ok(Err(format!("{} is restricted and cannot fetch skills", device.name)));
            }
            Some(device.id.clone())
        }
    };
    let id = state.add_source(port, &args.repository, workspace, fetcher).await?;
    let fetched = state.wait_fetch(port, &id).await?;
    if let Some(refused) = fetch_refusal(fetched) {
        return Ok(Err(refused));
    }
    let (source, _) = sources::read_one(port, &id).await?;
    let Some(named) = args.skill else {
        return Ok(Ok(format!(
            "Added {}{}",
            pinned(&source),
            changes(None, &source)
        )));
    };
    let named: BTreeSet<String> = named.into_iter().collect();
    let (library, places) = state.library(port).await?;
    let mut problems = Vec::new();
    for name in &named {
        if !source.skills.iter().any(|skill| skill.name == *name) {
            problems.push(format!("the commit has no skill \"{name}\""));
            continue;
        }
        if let Err(error) = sources::switch(&library, &places, &id, &BTreeSet::from([name.clone()]), true) {
            problems.push(error.to_string());
        }
    }
    if !problems.is_empty() {
        return Ok(Err(format!(
            "{} was added with its skills as a new source's start: {}",
            source.origin,
            problems.join("; ")
        )));
    }
    let chosen = state.choose(port, &id, &named).await?;
    Ok(Ok(format!("Added {}{}", pinned(&chosen), changes(None, &chosen))))
}

async fn update(
    state: &Rc<State>,
    args: RepositoryArgs,
    port: &PluginPort,
) -> Result<Printed, PluginError> {
    let id = source_id(state, port, &args.repository).await?;
    let (before, _) = sources::read_one(port, &id).await?;
    state.ready_to_fetch(port, &id).await?;
    let fetched = state.wait_fetch(port, &id).await?;
    if let Some(refused) = fetch_refusal(fetched) {
        return Ok(Err(refused));
    }
    let (after, _) = sources::read_one(port, &id).await?;
    if after.commit.is_some() && after.commit == before.commit {
        return Ok(Ok(format!(
            "{} is at its newest commit, {}; nothing changed.\n",
            after.origin,
            after.commit.as_deref().map(short).unwrap_or_default()
        )));
    }
    Ok(Ok(format!(
        "Updated {}{}",
        pinned(&after),
        changes(Some(&before), &after)
    )))
}

async fn remove(
    state: &Rc<State>,
    args: RepositoryArgs,
    port: &PluginPort,
) -> Result<Printed, PluginError> {
    let id = source_id(state, port, &args.repository).await?;
    let (source, _) = sources::read_one(port, &id).await?;
    state.remove_source(port, &id).await?;
    let names: Vec<&str> = source.skills.iter().map(|skill| skill.name.as_str()).collect();
    let skills = if names.is_empty() {
        String::new()
    } else {
        format!(" and its skills: {}", names.join(", "))
    };
    Ok(Ok(format!("Removed {}{skills}.\n", source.origin)))
}

async fn switch(
    state: &Rc<State>,
    args: SkillsArgs,
    port: &PluginPort,
    enabled: bool,
) -> Result<Printed, PluginError> {
    if is_saved(&args.repository) {
        return switch_saved(state, args.skill, port, enabled).await;
    }
    let id = source_id(state, port, &args.repository).await?;
    let (before, _) = sources::read_one(port, &id).await?;
    let named = args.skill.map(|names| names.into_iter().collect::<BTreeSet<_>>());
    let chosen = |source: &Source| match &named {
        Some(names) => names.clone(),
        None => source.skills.iter().map(|skill| skill.name.clone()).collect(),
    };
    state.switch(port, &id, chosen, enabled).await?;
    let (after, _) = sources::read_one(port, &id).await?;
    let changed = changes(Some(&before), &after);
    if changed.is_empty() {
        return Ok(Ok(format!("{}: nothing changed.\n", after.origin)));
    }
    Ok(Ok(format!("{}:\n{}", after.origin, changed.trim_start_matches('\n'))))
}

/// Turns the saved skills `named`, or every one this conversation is offered,
/// on or off.
async fn switch_saved(
    state: &Rc<State>,
    named: Option<Vec<String>>,
    port: &PluginPort,
    enabled: bool,
) -> Result<Printed, PluginError> {
    let (library, places) = state.library(port).await?;
    let chosen: BTreeMap<String, String> = match named {
        Some(names) => {
            let mut chosen = BTreeMap::new();
            for name in names {
                let (id, _) = library.saved_named(port, &places, &name).await?;
                chosen.insert(id.to_owned(), name);
            }
            chosen
        }
        None => library
            .saved
            .iter()
            .filter(|(_, (skill, _))| places.offered(skill.workspace.as_ref()))
            .map(|(id, (skill, _))| (id.clone(), skill.current.name.clone()))
            .collect(),
    };
    let changed: Vec<&str> = chosen
        .iter()
        .filter(|(id, _)| library.saved[*id].0.enabled != enabled)
        .map(|(_, name)| name.as_str())
        .collect();
    state.switch_saved(port, &chosen.keys().cloned().collect(), enabled).await?;
    Ok(Ok(match (changed.is_empty(), enabled) {
        (true, _) => "Nothing changed.\n".to_owned(),
        (false, true) => format!("Turned on: {}\n", changed.join(", ")),
        (false, false) => format!("Turned off: {}\n", changed.join(", ")),
    }))
}

/// Who runs `invocation`: the agent whose job called it, or the user.
fn author(invocation: &RpcInvocation) -> Author {
    match invocation.caller {
        Some(_) => Author::Agent { conversation: invocation.context.conversation.clone() },
        None => Author::User,
    }
}

/// `count` files.
fn files(count: usize) -> String {
    if count == 1 { "1 file".to_owned() } else { format!("{count} files") }
}

async fn save(state: &Rc<State>, invocation: &RpcInvocation, port: &PluginPort) -> Result<Printed, PluginError> {
    let args: SaveArgs = args(invocation)?;
    let command = invocation.path.join(" ");
    let note = args.note.trim();
    if note.is_empty() {
        return Ok(Err("--note must say what this version changes".into()));
    }
    let base = args.base.as_deref().map(Named::parse).transpose()?;
    let workspace = args.workspace.unwrap_or(false);
    if workspace && base.is_some() {
        return Ok(Err("--workspace is for a new skill; the user moves one Jush keeps in Settings › Skills".into()));
    }
    let except = saved::LEFT_OUT.map(str::to_owned).to_vec();
    let mut directory = port.read_job_directory(args.directory.clone(), except).await?;
    if !directory.left_out.is_empty() {
        let left_out = format!("left out: {}", directory.left_out.join(", "));
        port.rpc().stderr(output::note(&command, &left_out)).await?;
    }
    let Some(manifest) = directory.files.iter().find(|file| file.path == "SKILL.md") else {
        return Ok(Err(format!("{} has no SKILL.md", args.directory)));
    };
    let skill = match skill::parse_to_save(&saved::bytes(port, manifest).await?) {
        Ok(skill) => skill,
        Err(reason) => return Ok(Err(format!("SKILL.md is not a skill: {reason}"))),
    };
    let size = format!("{}, {} bytes", files(directory.files.len()), directory.size);
    let mut draft = Draft { skill, files: Vec::new(), by: author(invocation), note: note.to_owned(), restores: None };
    let Some(base) = base else {
        draft.files = directory.files;
        let workspace = if workspace { Some(current_workspace(state, port).await?) } else { None };
        let skill = state.save_new(port, draft, workspace).await?;
        return Ok(Ok(format!("{} saved in {}: {size}\n", skill.current.label(), on_or_off(state, port, &skill).await?)));
    };
    let Some(number) = base.number else {
        return Ok(Err(format!("--base needs the version your copy was made from, such as {}@4", base.name)));
    };
    let (library, places) = state.library(port).await?;
    let (id, kept) = library.saved_named(port, &places, &base.name).await?;
    let Some(from) = saved::version(port, id, kept, number).await? else {
        return Ok(Err(no_version(kept, number)));
    };
    if !directory.keeps_executable {
        for file in &mut directory.files {
            file.executable = from.files.iter().any(|old| old.path == file.path && old.executable);
        }
    }
    draft.files = directory.files;
    match state.save_next(port, id, number, draft).await? {
        Outcome::Outdated { current } => {
            // Read again: what came first may have come since the first read.
            let (library, _) = state.library(port).await?;
            let (now, _) = library.saved_skill(id)?;
            let mut text = String::new();
            for version in saved::history(port, id, now).await?.iter().filter(|version| version.number > number) {
                text.push_str(&format!("{}@{}: {}\n", current.name, version.number, noted(version)));
            }
            text.push('\n');
            text.push_str(&saved::diff(port, &from.files, &current.files).await?);
            port.rpc().stderr(text).await?;
            Ok(Err(format!(
                "{} is the newest, and your copy was made from version {number}: nothing was saved. Put your change into the files as they are now (the diff above, or a new copy), then save with --base {}",
                current.label(),
                current.label()
            )))
        }
        outcome => saved_next(state, port, outcome).await,
    }
}

/// What a version that took the place of another prints.
async fn saved_next(state: &State, port: &PluginPort, outcome: Outcome) -> Result<Printed, PluginError> {
    Ok(match outcome {
        Outcome::Saved { skill, changed } => Ok(format!(
            "{} saved in {}: {} changed\n",
            skill.current.label(),
            on_or_off(state, port, &skill).await?,
            files(changed)
        )),
        Outcome::Unchanged { current } => Ok(format!("The files are those of {}; nothing was saved.\n", current.label())),
        Outcome::Outdated { current } => Err(format!("{} was saved meanwhile; nothing was saved", current.label())),
    })
}

/// The place of `skill` and whether it is on, with the skill that keeps it off.
async fn on_or_off(state: &State, port: &PluginPort, skill: &SavedSkill) -> Result<String, PluginError> {
    let (library, places) = state.library(port).await?;
    let place = places.name(skill.workspace.as_ref());
    if skill.enabled {
        return Ok(format!("{place} and on"));
    }
    Ok(match library.holder(&skill.current.name, |_| false) {
        Some(holder) => format!(
            "{place} and off, since the skill of that name from {} in {} is on",
            holder.origin,
            places.name(holder.workspace)
        ),
        None => format!("{place} and off"),
    })
}

fn no_version(skill: &SavedSkill, number: u32) -> String {
    format!("{} has no version {number}; the newest is {}", skill.current.name, skill.current.number)
}

/// A version's note, or what it brought back.
fn noted(version: &VersionState) -> String {
    match version.restores {
        Some(number) => format!("Restored version {number}"),
        None => version.note.clone(),
    }
}

async fn download(state: &Rc<State>, args: SkillArgs, port: &PluginPort) -> Result<Printed, PluginError> {
    let named = Named::parse(&args.skill)?;
    let (library, places) = state.library(port).await?;
    let found = library.saved_named(port, &places, &named.name).await;
    let (label, name, copied) = match (found, named.number) {
        (Ok((id, skill)), number) => {
            let number = number.unwrap_or(skill.current.number);
            let Some(version) = saved::version(port, id, skill, number).await? else {
                return Ok(Err(no_version(skill, number)));
            };
            // The version by the skill's name now, which is what --base takes:
            // the one it had then may be another skill's.
            (format!("{}@{number}", skill.current.name), version.name.clone(), version.files)
        }
        (Err(error), Some(_)) => return Err(error),
        (Err(error), None) => {
            // The one that is on, among those of its name.
            let mut offered: Vec<(&Source, &UserSkill)> = library
                .sources
                .values()
                .filter(|(source, _)| places.offered(source.workspace.as_ref()))
                .flat_map(|(source, _)| source.skills.iter().map(move |skill| (source, skill)))
                .filter(|(_, skill)| skill.name == named.name)
                .collect();
            offered.sort_by_key(|(_, skill)| !skill.enabled);
            let Some((source, skill)) = offered.first() else {
                return Err(error);
            };
            let label = format!("{} from {}", skill.name, source.origin);
            (label, sources::directory_name(&skill.name), skill.files.clone())
        }
    };
    let count = files(copied.len());
    let path = port.write_job_directory(name, copied).await?;
    Ok(Ok(format!("{label} is in {path}: {count}\n")))
}

async fn history(state: &Rc<State>, invocation: &RpcInvocation, port: &PluginPort) -> Result<Printed, PluginError> {
    let args: SkillArgs = args(invocation)?;
    let (library, places) = state.library(port).await?;
    let (id, skill) = library.saved_named(port, &places, &Named::parse(&args.skill)?.name).await?;
    let versions = saved::history(port, id, skill).await?;
    if invocation.json {
        let mut text = serde_json::to_string(&versions).expect("the versions encode as JSON");
        text.push('\n');
        return Ok(Ok(text));
    }
    let mut table = Table::new(["version", "saved", "by", "conversation", "files changed", "note"]);
    for version in &versions {
        let (by, conversation) = match &version.by {
            Author::User => ("user", None),
            Author::Agent { conversation } => ("agent", Some(conversation.as_str())),
        };
        table.row::<Cell>([
            version.number.into(),
            version.saved_at.into(),
            by.into(),
            conversation.into(),
            version.changes.len().into(),
            noted(version).as_str().into(),
        ]);
    }
    Ok(Ok(table.render()))
}

async fn diff(state: &Rc<State>, args: DiffArgs, port: &PluginPort) -> Result<Printed, PluginError> {
    let from = Named::parse(&args.from)?;
    let to = args.to.as_deref().map(Named::parse).transpose()?;
    let (library, places) = state.library(port).await?;
    let (id, skill) = library.saved_named(port, &places, &from.name).await?;
    if let Some(to) = &to
        && to.name != from.name
    {
        return Ok(Err(format!("{} and {} are two skills; compare two versions of one", from.name, to.name)));
    }
    let newest = skill.current.number;
    // A name alone is the newest version, but the newest against itself says
    // nothing: then it is what the newest changed.
    let before = from.number.unwrap_or(if to.is_some() { newest } else { newest - 1 });
    let after = to.and_then(|to| to.number).unwrap_or(newest);
    let mut sides = Vec::new();
    for number in [before, after] {
        // Before the first version there was nothing.
        let files = match saved::version(port, id, skill, number).await? {
            Some(version) => version.files,
            None if number == 0 => Vec::new(),
            None => return Ok(Err(no_version(skill, number))),
        };
        sides.push(files);
    }
    Ok(Ok(saved::diff(port, &sides[0], &sides[1]).await?))
}

async fn restore(state: &Rc<State>, invocation: &RpcInvocation, port: &PluginPort) -> Result<Printed, PluginError> {
    let args: RestoreArgs = args(invocation)?;
    let version = Named::parse(&args.version)?;
    let Some(number) = version.number else {
        return Ok(Err(format!("say which version to bring back, such as {}@1", version.name)));
    };
    let (library, places) = state.library(port).await?;
    let (id, _) = library.saved_named(port, &places, &version.name).await?;
    let outcome = state.restore(port, id, number, author(invocation)).await?;
    saved_next(state, port, outcome).await
}

/// What a fetch that did not pin a commit prints, if it did not.
fn fetch_refusal(fetched: Fetched) -> Option<String> {
    match fetched {
        Fetched::Pinned => None,
        Fetched::Failed(message) => Some(format!("the fetch failed: {message}")),
        Fetched::Removed => Some("the source was removed while it was fetched".into()),
        Fetched::Stopped => Some("the fetch was cut off: the backend stopped, or the device that fetches the source went offline".into()),
        Fetched::Superseded => Some("another fetcher took the source over during the fetch".into()),
    }
}

/// `<origin> at <commit>.` and a line break.
fn pinned(source: &Source) -> String {
    match &source.commit {
        Some(commit) => format!("{} at {}.\n", source.origin, short(commit)),
        None => format!("{}.\n", source.origin),
    }
}

/// The skills a change turned on and off, from `before`, none for a new
/// source, to `after`; a new source also lists the skills that start off.
fn changes(before: Option<&Source>, after: &Source) -> String {
    let was: BTreeMap<&str, bool> = before
        .map(|source| {
            source
                .skills
                .iter()
                .map(|skill| (skill.name.as_str(), skill.enabled))
                .collect()
        })
        .unwrap_or_default();
    let now: BTreeMap<&str, bool> = after
        .skills
        .iter()
        .map(|skill| (skill.name.as_str(), skill.enabled))
        .collect();
    let on: Vec<&str> = now
        .iter()
        .filter(|(name, enabled)| **enabled && !was.get(*name).copied().unwrap_or(false))
        .map(|(name, _)| *name)
        .collect();
    let off: Vec<&str> = was
        .iter()
        .filter(|(name, enabled)| **enabled && !now.get(*name).copied().unwrap_or(false))
        .map(|(name, _)| *name)
        .collect();
    let mut text = String::new();
    if !on.is_empty() {
        text.push_str(&format!("Turned on: {}\n", on.join(", ")));
    }
    if !off.is_empty() {
        text.push_str(&format!("Turned off: {}\n", off.join(", ")));
    }
    if before.is_none() {
        let left: Vec<&str> = now
            .iter()
            .filter(|(_, enabled)| !**enabled)
            .map(|(name, _)| *name)
            .collect();
        if !left.is_empty() {
            text.push_str(&format!("Left off: {}\n", left.join(", ")));
        }
    }
    text
}

/// A commit's first 12 hexadecimal digits.
fn short(commit: &str) -> &str {
    &commit[..commit.len().min(12)]
}

impl State {
    /// Starts a fetch of source `id`, or joins the one that runs, and waits
    /// for its end.
    async fn wait_fetch(self: &Rc<Self>, port: &PluginPort, id: &str) -> Result<Fetched, PluginError> {
        let mut end = self.start_fetch(port.clone(), id.to_owned());
        let ended = end
            .wait_for(Option::is_some)
            .await
            .map_err(|_| PluginError::failed("the fetch was cut off"))?
            .clone();
        ended
            .expect("the wait ends with the fetch's end")
            .map_err(PluginError::failed)
    }

    /// Turns on exactly the skills `named` of source `id` and the others
    /// off, writing again over another write that came first.
    async fn choose(
        &self,
        port: &PluginPort,
        id: &str,
        named: &BTreeSet<String>,
    ) -> Result<Source, PluginError> {
        let _one = self.changing.lock().await;
        let chosen = loop {
            let (mut library, places) = self.library(port).await?;
            let (source, revision) = library.sources.get(id).cloned().ok_or_else(|| sources::not_found(id))?;
            let others: BTreeSet<String> = source
                .skills
                .iter()
                .map(|skill| skill.name.clone())
                .filter(|name| !named.contains(name))
                .collect();
            let off = sources::switch(&library, &places, id, &others, false)?;
            library.sources.insert(id.to_owned(), (off, revision));
            let chosen = sources::switch(&library, &places, id, named, true)?;
            match sources::write(port, id, &chosen, Some(revision)).await {
                Ok(_) => break chosen,
                Err(failure) if sources::conflict(&failure) => continue,
                Err(failure) => return Err(failure.into()),
            }
        };
        self.directories_changed(port).await?;
        Ok(chosen)
    }
}
