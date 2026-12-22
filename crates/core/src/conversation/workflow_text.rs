//! The workflow a conversation chose, as its main agent reads it
//! (`crates/core/src/conversation/workflows.rs`): the workflow's instructions,
//! and its profiles as the only subagents the main agent can spawn, so that
//! work none of them is for stays its own without a spawn failing first.

use std::rc::Weak;

use futures_util::future::LocalBoxFuture;
use jush_agent_tools::{ContextAnswer, ContextSource, NodeContext, SeenBlock, WORKFLOW_EXTENSION};
use jush_core_device_access::conversation_of;
use jush_shared_types::{ContextBlockKind, SourceFacts, TurnId, WORKFLOWS_SOURCE, WorkflowChoice, xml_escaped};
use jush_web_api_protocol::ids::ConversationId;

use super::project_files::KeptWorkflows;
use crate::Core;

const PREAMBLE: &str = "This is the workflow the user chose for this conversation. Follow it together with your other instructions; this block replaces any earlier one.";

/// What the block says once the conversation uses no workflow any more.
const NONE_LEFT: &str = "This conversation no longer uses a workflow; what an earlier block says of one no longer applies.";

/// What the block says to a side question, which reads the main agent's
/// blocks and does none of its work.
const NOT_ASIDE: &str = "A side question follows no workflow; what an earlier block says of one does not apply to it.";

/// The workflow source.
pub(crate) struct WorkflowSource {
    pub(crate) core: Weak<Core>,
}

/// A workflow's name, file, and its instructions with its profiles.
struct WorkflowText {
    name: String,
    path: String,
    text: String,
}

/// The instructions and profiles of the workflow `id` the conversation
/// chose, the worktree's with `worktree`, as the core holds its workflows,
/// or that it spawns nothing while it cannot be used, as its spawns fail;
/// none before the core holds them.
async fn workflow_text(
    core: &Core,
    conversation: &ConversationId,
    id: &str,
    worktree: bool,
    user_profiles_available: bool,
) -> Option<WorkflowText> {
    let found = match core.kept_workflows(conversation, worktree).await {
        Ok(KeptWorkflows::Found(found)) => found,
        Ok(KeptWorkflows::None) => return None,
        Err(error) => {
            tracing::warn!(event = "project_workflows.read_failed", %conversation, %error, "the project's workflows were not taken");
            return None;
        }
    };
    let file = found.files.iter().find(|file| file.id == id);
    if let Some(reason) = found.unavailable(id) {
        let path = file.map(|file| file.path.clone()).or_else(|| {
            found.directory.as_ref().map(|directory| format!("{directory}/{id}{WORKFLOW_EXTENSION}"))
        });
        return Some(WorkflowText {
            name: id.to_owned(),
            path: path.unwrap_or_default(),
            text: format!("This workflow cannot be used: {reason}."),
        });
    }
    let file = file.expect("an available workflow is listed");
    let workflow = file.read.as_ref().ok().expect("an available workflow reads");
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
    let offer_users = workflow.user_profiles && user_profiles_available;
    if !workflow.profiles.is_empty() || offer_users {
        let only = if offer_users { "The" } else { "The only" };
        let mut spawn_list = format!(
            "{only} subagents you can spawn, with jush agent spawn --profile <id>:"
        );
        for profile in &workflow.profiles {
            spawn_list.push_str(&format!("\n- {}: {}", profile.id, profile.description));
        }
        if offer_users {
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
    Some(WorkflowText {
        name: workflow.name.clone(),
        path: file.path.clone(),
        text: parts.join("\n\n"),
    })
}

impl ContextSource for WorkflowSource {
    fn name(&self) -> &str {
        WORKFLOWS_SOURCE
    }

    fn context<'a>(
        &'a self,
        node: NodeContext<'a>,
        _: &'a TurnId,
        seen: &'a [SeenBlock<'a>],
    ) -> LocalBoxFuture<'a, Result<Option<ContextAnswer>, String>> {
        Box::pin(async move {
            if node.node != node.root {
                let follows = seen.last().is_some_and(|newest| newest.text != NONE_LEFT && newest.text != NOT_ASIDE);
                return Ok((node.side && follows).then(|| ContextAnswer::of(NOT_ASIDE.to_owned(), ContextBlockKind::WORKFLOWS)));
            }
            let Some(core) = self.core.upgrade() else {
                return Ok(None);
            };
            let conversation = conversation_of(node.root);
            let workflow = match core.workflow_choice(&conversation).await? {
                WorkflowChoice::Workflow { id, worktree } => {
                    let user_profiles_available = core.store().subagent_settings().await.is_ok_and(|settings| {
                        settings.enabled && settings.profiles.iter().any(|profile| profile.enabled)
                    });
                    workflow_text(&core, &conversation, &id, worktree, user_profiles_available).await
                }
                WorkflowChoice::Default | WorkflowChoice::None => None,
            };
            let newest = seen.last();
            let answer = match workflow {
                Some(WorkflowText { name, path, text }) => ContextAnswer {
                    facts: Some(SourceFacts::from_iter([("name".to_owned(), name.as_str().into()), ("path".to_owned(), path.into())])),
                    ..ContextAnswer::of(
                        format!("{PREAMBLE}\n\n<workflow name=\"{}\">\n{text}\n</workflow>", xml_escaped(&name)),
                        ContextBlockKind::WORKFLOWS,
                    )
                },
                None if newest.is_some_and(|newest| newest.text != NONE_LEFT) => {
                    ContextAnswer::of(NONE_LEFT.to_owned(), ContextBlockKind::WORKFLOWS)
                }
                None => return Ok(None),
            };
            Ok((newest.map(|newest| (newest.text, newest.facts)) != Some((answer.text.as_str(), answer.facts.as_ref())))
                .then_some(answer))
        })
    }
}
