//! What a conversation's choice means for its agents: the subagents they can
//! start, and what the main agent reads of the workflow.

use jush_plugin_interface::{OfferedModel, OfferedProfile, PluginPort, PortFailure, Reply, SubagentOffer};
use jush_shared_types::{ContextChoice, SourceFacts, xml_escaped};
use serde_json::Value;

use crate::format::{WORKFLOW_EXTENSION, Workflow, WorkflowProfile};
use crate::protocol::WorkflowChoice;
use crate::search::Found;

const PREAMBLE: &str = "This is the workflow the user chose for this conversation. Follow it together with your other instructions; this block replaces any earlier one.";

/// What the block says once the conversation uses no workflow any more.
const NONE_LEFT: &str = "This conversation no longer uses a workflow; what an earlier block says of one no longer applies.";

/// What the block says to a side question, which reads the main agent's
/// blocks and does none of its work.
const NOT_ASIDE: &str = "A side question follows no workflow; what an earlier block says of one does not apply to it.";

/// What the search of the directory the port's conversation works in last
/// found, or why nothing did.
pub(crate) async fn found(
    port: &PluginPort, conversation: &jush_web_api_protocol::ids::ConversationId,
) -> Result<Result<Found, String>, PortFailure> {
    // A member may be on another branch or device. It still works with
    // the profiles and board offered by the owner of the assignment.
    let view = crate::binding::view(port, conversation).await;
    let found = match view {
        Ok(view) if view.member.is_some() => {
            let request = crate::binding::ToServer::Files { conversation: conversation.clone() };
            port.starter(serde_json::to_value(request).expect("a file request encodes")).await
                .map(|value| (!value.is_null()).then_some(value))
        }
        Err(error) => return Ok(Err(error.to_string())),
        _ => port.working_directory().await,
    };
    match found {
        Ok(Some(found)) => Ok(serde_json::from_value(found).map_err(|error| format!("what was found does not read: {error}"))),
        Ok(None) => Ok(Err("the conversation's device is not running".to_owned())),
        Err(PortFailure::Refused(refusal)) => Ok(Err(refusal.to_string())),
        Err(failure) => Err(failure),
    }
}

/// The subagents of a conversation that chose `choice`; none to leave them to
/// the user's settings.
pub(crate) async fn offer(port: &PluginPort, conversation: &jush_web_api_protocol::ids::ConversationId, choice: WorkflowChoice) -> Result<Option<SubagentOffer>, PortFailure> {
    let (id, worktree) = match choice {
        WorkflowChoice::Default => return Ok(None),
        WorkflowChoice::None => return Ok(Some(SubagentOffer::Off)),
        WorkflowChoice::Workflow { id, worktree } => (id, worktree),
    };
    let usable = found(port, conversation).await?.and_then(|found| {
        found.of(worktree).usable(&id).map(|(_, workflow)| workflow)
    });
    Ok(Some(match usable {
        Ok(workflow) => offered(workflow),
        Err(reason) => SubagentOffer::Unavailable {
            reason: format!("{reason}; the user picks another workflow in the composer's Workflow menu, or you pick one with jush workflows use <id>"),
            name: format!("workflow \"{id}\""),
        },
    }))
}

fn offered(workflow: Workflow) -> SubagentOffer {
    let board = workflow.board_schema().map(|board| board.instructions_text());
    let instructions: Vec<String> = workflow.subagent_instructions.into_iter().chain(board).collect();
    SubagentOffer::Profiles {
        name: workflow.name,
        profiles: workflow.profiles.into_iter().map(profile).collect(),
        with_settings: workflow.user_profiles,
        instructions: (!instructions.is_empty()).then(|| instructions.join("\n\n")),
    }
}

fn profile(profile: WorkflowProfile) -> OfferedProfile {
    let WorkflowProfile { id, description, instructions, spawning, web_search, model, provider, effort, tier, context } =
        profile;
    OfferedProfile {
        name: id,
        description,
        instructions,
        can_spawn: spawning,
        web_search,
        model: model.map(|id| OfferedModel {
            id,
            provider,
            effort,
            tier,
            context: context.and_then(|context| match context {
                ContextChoice::Default => None,
                ContextChoice::Full => Some("full".to_owned()),
                ContextChoice::Limit(tokens) => Some(tokens.to_string()),
            }),
        }),
    }
}

/// A workflow's name, file, and its instructions with its profiles.
struct WorkflowText {
    name: String,
    path: String,
    text: String,
}

/// The instructions of the workflow `id`, the worktree's with `worktree`, and
/// its profiles as the only subagents the main agent can start, so that work
/// none of them is for stays its own without a spawn failing first; or that
/// it cannot be used, as its spawns fail. None for one with nothing to say.
fn workflow_text(found: &Found, id: &str, worktree: bool) -> Option<WorkflowText> {
    let workflows = found.of(worktree);
    let (file, workflow) = match workflows.usable(id) {
        Ok(usable) => usable,
        Err(reason) => {
            let path = workflows.get(id).map(|file| file.path.clone()).or_else(|| {
                workflows.directory.as_ref().map(|directory| format!("{directory}/{id}{WORKFLOW_EXTENSION}"))
            });
            return Some(WorkflowText {
                name: id.to_owned(),
                path: path.unwrap_or_default(),
                text: format!("This workflow cannot be used: {reason}."),
            });
        }
    };
    let mut parts: Vec<String> = Vec::new();
    if let Some(instructions) = workflow
        .instructions
        .as_deref()
        .map(str::trim_end)
        .filter(|instructions| !instructions.trim().is_empty())
    {
        parts.push(instructions.to_owned());
    }
    // The user's profiles go by a pointer to the command that lists them, so
    // an edit in Settings changes no conversation's transcript.
    const USERS: &str = "The user's own profiles, which jush agent profiles list shows.";
    if !workflow.profiles.is_empty() || workflow.user_profiles {
        let only = if workflow.user_profiles { "The" } else { "The only" };
        let mut spawn_list = format!("{only} subagents you can spawn, with jush agent spawn --profile <id>:");
        for profile in &workflow.profiles {
            spawn_list.push_str(&format!("\n- {}: {}", profile.id, profile.description));
        }
        if workflow.user_profiles {
            spawn_list.push_str(&format!("\n- {USERS}"));
        }
        parts.push(spawn_list);
    }
    if let Some(board) = workflow.board_schema() {
        parts.push(board.instructions_text());
    }
    if parts.is_empty() {
        return None;
    }
    Some(WorkflowText { name: workflow.name, path: file.path.clone(), text: parts.join("\n\n") })
}

/// The block of a side question, which reads the main agent's.
pub(crate) fn aside(newest: Option<&String>) -> Reply {
    let follows = newest.is_some_and(|newest| newest != NONE_LEFT && newest != NOT_ASIDE);
    Reply::Context { text: follows.then(|| NOT_ASIDE.to_owned()), facts: None }
}

/// The block the main agent of a conversation that chose `choice` reads now;
/// none when its newest block, `newest` with `facts`, says the same, or
/// before a search of its directory found anything.
pub(crate) fn block(
    choice: &WorkflowChoice,
    found: Option<Value>,
    newest: Option<&String>,
    facts: Option<SourceFacts>,
) -> Reply {
    let none = Reply::Context { text: None, facts: None };
    let workflow = match choice {
        WorkflowChoice::Workflow { id, worktree } => match found.map(serde_json::from_value::<Found>) {
            Some(Ok(found)) => workflow_text(&found, id, *worktree),
            Some(Err(error)) => {
                tracing::warn!(event = "workflows.unread", %error, "what a workflow search found does not read");
                return none;
            }
            None => return none,
        },
        WorkflowChoice::Default | WorkflowChoice::None => None,
    };
    match workflow {
        Some(WorkflowText { name, path, text }) => {
            let text = format!("{PREAMBLE}\n\n<workflow name=\"{}\">\n{text}\n</workflow>", xml_escaped(&name));
            let told = SourceFacts::from_iter([("name".to_owned(), name.into()), ("path".to_owned(), path.into())]);
            if newest == Some(&text) && facts.as_ref() == Some(&told) {
                return none;
            }
            Reply::Context { text: Some(text), facts: Some(told) }
        }
        None if newest.is_some_and(|newest| newest != NONE_LEFT) => {
            Reply::Context { text: Some(NONE_LEFT.to_owned()), facts: None }
        }
        None => none,
    }
}
