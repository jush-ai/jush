//! The `jush agent profiles` group
//! (`crates/agent-server/src/server/tree/profiles.rs`).
//!
//! It lists, shows, creates, edits and deletes the user's profiles through the
//! product's settings path.

use std::rc::Weak;

use jush_agent_tools::{DeviceResolver, ModelChoice, ModelEdit, NewProfileDraft, ProfileEdit};
use jush_device_interface::{GroupBuilder, LeafBuilder, RpcError, RpcPort, TypedRpc};
use jush_shared_types::{ContextChoice, output::warning, trim};
use schemars::JsonSchema;
use serde::Deserialize;

use super::{
    AgentServer,
    commands::{Invoked, fail, json, out, refuse, verb},
    tree::{Deleted, ListedProfile, ProfileAnswer},
};

/// The `--model` value that makes a profile inherit the parent's model.
const PARENT: &str = "parent";

const PROFILES_GROUP: &str = "The user's subagent profiles: list them, show one, and create, edit or delete them; a change reaches every conversation.";

const LIST_SUMMARY: &str = "List the profiles this conversation's agents may spawn with, as they are now: the chosen workflow's, then the user's enabled ones unless the workflow keeps them out, each with its source (the workflow's name or user), the model, effort and context its children run (inherited for the parent's), and when to use it. profiles show tells what an unavailable one is missing; a warning on stderr says when subagents are off. A read, not a wait.";

const SHOW_SUMMARY: &str = "Show every field of one profile profiles list lists, or of one of the user's, enabled or not: name, source (the workflow's name or user), description, status, model (- for the parent's, or the model with its provider entry, effort and tier), context, spawning, web search, enabled, and its instructions in full. A read.";

const CREATE_SUMMARY: &str = "Create a subagent profile, enabled unless --disabled. Without --model it inherits the parent's model. Its instructions, added to a child's system prompt, are stdin when given, else none. While this conversation runs a workflow that keeps the user's profiles out, a spawn here cannot take it, and a warning says so.";

const EDIT_SUMMARY: &str = "Change the fields the options name and keep the others. --model parent inherits the parent's model again; --effort or --tier alone change those of the profile's own model. Stdin replaces the instructions; --no-instructions removes them.";

const DELETE_SUMMARY: &str = "Delete a subagent profile; a child already running on it goes on.";

const NAME: &str = "The profile's name, the --profile value of spawn: 1 to 40 lowercase letters, digits and hyphens, starting with a letter; not default.";
const DESCRIPTION: &str = "When an agent should use the profile: one line of 1 to 500 characters, which `jush agent profiles list` shows.";
const MODEL: &str = "A model id of an entry `jush providers show` shows.";
const PROVIDER: &str = "The provider entry offering --model, by its name or id; needed only when more than one entry offers that id.";
const EFFORT: &str = "An effort the model lists, or off to turn thinking off; without it the model's default effort.";
const TIER: &str = "A service tier the model offers, such as fast, or default for the vendor's default tier.";
const CONTEXT: &str = "The context window the profile's children use: full, a size up to the model's window such as 350K, 1M or 272000 (`jush providers show` gives each model's window), or default for the user's context limit on the model. Needs a model of the profile's own.";
const INSTRUCTIONS: &str = "Text added to a child's system prompt after Jush's, which it never replaces: what this kind of subagent is for and how it works.";

/// The input of `jush agent profiles list`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    /// Read the profiles of a prospective parent by its moveRef.
    parent: Option<String>,
}

/// The input of `show` and `delete`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NameArgs {
    name: String,
}

/// The input of `jush agent profiles create`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct CreateArgs {
    name: String,
    description: String,
    model: Option<String>,
    provider: Option<String>,
    effort: Option<String>,
    tier: Option<String>,
    #[schemars(with = "Option<String>")]
    context: Option<ContextChoice>,
    /// Children of this profile may not spawn children of their own.
    no_spawning: Option<bool>,
    /// Children of this profile may use vendor-hosted web search while their provider entry has it on (default).
    web_search: Option<bool>,
    /// Turn vendor-hosted web search off for children of this profile.
    no_web_search: Option<bool>,
    /// Create it disabled: agents cannot use it until it is enabled.
    disabled: Option<bool>,
    instructions: Option<String>,
}

/// The input of `jush agent profiles edit`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct EditArgs {
    /// The name of the profile to change.
    profile: String,
    /// A new name for the profile.
    name: Option<String>,
    description: Option<String>,
    model: Option<String>,
    provider: Option<String>,
    effort: Option<String>,
    tier: Option<String>,
    #[schemars(with = "Option<String>")]
    context: Option<ContextChoice>,
    /// Children of this profile may spawn children of their own.
    spawning: Option<bool>,
    /// Children of this profile may not spawn children of their own.
    no_spawning: Option<bool>,
    /// Children of this profile may use vendor-hosted web search while their provider entry has it on.
    web_search: Option<bool>,
    /// Turn vendor-hosted web search off for children of this profile.
    no_web_search: Option<bool>,
    /// Agents may use the profile.
    enabled: Option<bool>,
    /// Agents may not use the profile until it is enabled again.
    disabled: Option<bool>,
    /// Remove the profile's instructions.
    no_instructions: Option<bool>,
    instructions: Option<String>,
}

/// The `profiles` group of every node.
pub(super) fn profiles_group<H: DeviceResolver>(server: Weak<AgentServer<H>>) -> GroupBuilder {
    GroupBuilder::new("profiles", PROFILES_GROUP)
        .leaf(
            LeafBuilder::rpc("list", LIST_SUMMARY)
                .input::<ListArgs>()
                .json_output::<Vec<ListedProfile>>()
                .bind(TypedRpc::new(verb(server.clone(), list))),
        )
        .leaf(
            LeafBuilder::rpc("show", SHOW_SUMMARY)
                .input::<NameArgs>()
                .describe("name", "The profile's name.")
                .positionals(["name"])
                .json_output::<ProfileAnswer>()
                .bind(TypedRpc::new(verb(server.clone(), show))),
        )
        .leaf(
            LeafBuilder::rpc("create", CREATE_SUMMARY)
                .input::<CreateArgs>()
                .describe("name", NAME)
                .describe("description", DESCRIPTION)
                .describe("model", format!("{MODEL} Omit to inherit the parent's model."))
                .describe("provider", PROVIDER)
                .describe("effort", EFFORT)
                .describe("tier", TIER)
                .describe("context", CONTEXT)
                .describe("instructions", INSTRUCTIONS)
                .positionals(["name"])
                .stdin_field("instructions")
                .json_output::<ProfileAnswer>()
                .bind(TypedRpc::new(verb(server.clone(), create))),
        )
        .leaf(
            LeafBuilder::rpc("edit", EDIT_SUMMARY)
                .input::<EditArgs>()
                .describe("name", format!("A new name for the profile. {NAME}"))
                .describe("description", DESCRIPTION)
                .describe(
                    "model",
                    format!("{MODEL} parent makes the profile inherit the parent's model."),
                )
                .describe("provider", PROVIDER)
                .describe("effort", EFFORT)
                .describe("tier", TIER)
                .describe("context", CONTEXT)
                .describe("instructions", INSTRUCTIONS)
                .positionals(["profile"])
                .stdin_field("instructions")
                .stdin_unless(["no-instructions"])
                .json_output::<ProfileAnswer>()
                .bind(TypedRpc::new(verb(server.clone(), edit))),
        )
        .leaf(
            LeafBuilder::rpc("delete", DELETE_SUMMARY)
                .input::<NameArgs>()
                .describe("name", "The profile's name.")
                .positionals(["name"])
                .json_output::<Deleted>()
                .bind(TypedRpc::new(verb(server, delete))),
        )
}

async fn list<H: DeviceResolver>(call: Invoked<H, ListArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let owner = if let Some(reference) = &call.args.parent {
        if !call.may_move() { return fail("role_unavailable: only an independent main agent can choose a parent") }
        let Some(coordinator) = call.server.coordinator() else { return fail("role_unavailable: no coordinator") };
        let parent = reference.parse().map_err(|reason: &str| RpcError::Usage(reason.to_owned()))?;
        coordinator.profile_owner(&call.caller, parent).await.map_err(RpcError::Failed)?
    } else { call.tree.root().id().clone() };
    let listing = match call.tree.profiles(&owner).await {
        Ok(listing) => listing,
        Err(error) => return fail(&error),
    };
    if let Some(note) = listing.note() {
        port.stderr(warning(&call.command, &note)).await?;
    }
    for unavailable in listing.unavailable() {
        port.stderr(warning(&call.command, unavailable)).await?;
    }
    if call.json {
        return json(&port, &listing.profiles()).await;
    }
    out(&port, listing.render()).await
}

async fn show<H: DeviceResolver>(call: Invoked<H, NameArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let shown = call.tree.profile(&call.args.name).await;
    answered(&port, call.json, shown).await
}

async fn create<H: DeviceResolver>(
    call: Invoked<H, CreateArgs>,
    port: RpcPort,
) -> Result<u8, RpcError> {
    let args = call.args;
    let choice = ModelChoice {
        model: args.model,
        provider: args.provider,
        effort: args.effort,
        tier: args.tier,
    };
    let model = match choice.model.as_deref() {
        None | Some(PARENT) if names_own(&choice) => {
            return refuse(
                "--provider, --effort and --tier name the profile's own model; give --model too, or omit them to inherit the parent's model",
            );
        }
        None | Some(PARENT) => None,
        Some(_) => Some(choice),
    };
    let web_search = match pair(args.web_search, args.no_web_search, "--web-search", "--no-web-search") {
        Ok(value) => value.unwrap_or(true),
        Err(reason) => return refuse(&reason),
    };
    let draft = NewProfileDraft {
        name: args.name,
        description: args.description,
        model,
        context: args.context,
        instructions: given(args.instructions),
        can_spawn: args.no_spawning != Some(true),
        web_search,
        enabled: args.disabled != Some(true),
    };
    let created = match call.tree.create_profile(draft).await {
        Ok((created, warned)) => {
            if let Some(warned) = warned {
                port.stderr(warning(&call.command, &warned)).await?;
            }
            Ok(created)
        }
        Err(error) => Err(error),
    };
    answered(&port, call.json, created).await
}

async fn edit<H: DeviceResolver>(call: Invoked<H, EditArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let args = call.args;
    let choice = ModelChoice {
        model: args.model,
        provider: args.provider,
        effort: args.effort,
        tier: args.tier,
    };
    let model = match choice.model.as_deref() {
        Some(PARENT) if names_own(&choice) => {
            return refuse(
                "--provider, --effort and --tier name the profile's own model; --model parent takes the parent's",
            );
        }
        Some(PARENT) => Some(ModelEdit::Parent),
        None if choice.provider.is_some() => {
            return refuse("--provider names the entry of --model; give --model too");
        }
        None if !names_own(&choice) => None,
        _ => Some(ModelEdit::Choose(choice)),
    };
    let edit = ProfileEdit {
        name: args.name,
        description: args.description,
        model,
        context: args.context,
        instructions: if args.no_instructions == Some(true) {
            Some(None)
        } else {
            given(args.instructions).map(Some)
        },
        can_spawn: match pair(args.spawning, args.no_spawning, "--spawning", "--no-spawning") {
            Ok(value) => value,
            Err(reason) => return refuse(&reason),
        },
        web_search: match pair(args.web_search, args.no_web_search, "--web-search", "--no-web-search") {
            Ok(value) => value,
            Err(reason) => return refuse(&reason),
        },
        enabled: match pair(args.enabled, args.disabled, "--enabled", "--disabled") {
            Ok(value) => value,
            Err(reason) => return refuse(&reason),
        },
    };
    if edit == ProfileEdit::default() {
        return refuse("nothing to change: give an option, or the instructions on stdin");
    }
    let changed = call.tree.edit_profile(&args.profile, edit).await;
    answered(&port, call.json, changed).await
}

async fn delete<H: DeviceResolver>(
    call: Invoked<H, NameArgs>,
    port: RpcPort,
) -> Result<u8, RpcError> {
    match call.tree.delete_profile(&call.args.name).await {
        Ok(deleted) if call.json => json(&port, &deleted).await,
        Ok(deleted) => out(&port, deleted.render()).await,
        Err(error) => fail(&error),
    }
}

/// Prints a profile a read or a change answered, or fails with why not.
async fn answered(
    port: &RpcPort,
    json_output: bool,
    answer: Result<ProfileAnswer, String>,
) -> Result<u8, RpcError> {
    match answer {
        Ok(answer) if json_output => json(port, &answer).await,
        Ok(answer) => out(port, answer.render()).await,
        Err(error) => fail(&error),
    }
}

/// The instructions stdin gives: none when it is empty, as it is when the
/// caller gives no stdin.
fn given(stdin: Option<String>) -> Option<String> {
    stdin
        .map(|text| trim(&text).to_owned())
        .filter(|text| !text.is_empty())
}

/// Whether the options name a provider, an effort or a tier, which only a
/// model of the profile's own has.
fn names_own(choice: &ModelChoice) -> bool {
    choice.provider.is_some() || choice.effort.is_some() || choice.tier.is_some()
}

/// A switch two flags set: on, off, or unchanged when neither is given.
fn pair(
    on: Option<bool>,
    off: Option<bool>,
    on_flag: &str,
    off_flag: &str,
) -> Result<Option<bool>, String> {
    match (on == Some(true), off == Some(true)) {
        (true, true) => Err(format!("{on_flag} and {off_flag} contradict each other; give one")),
        (true, false) => Ok(Some(true)),
        (false, true) => Ok(Some(false)),
        (false, false) => Ok(None),
    }
}
