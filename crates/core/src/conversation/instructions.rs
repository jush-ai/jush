//! The instructions source: the product's side of the instructions block
//! (`crates/agent-server/src/instructions.rs`).
//!
//! It gives the block:
//!
//! - the user's personal instructions;
//! - the project's instruction files, which the core keeps for each working
//!   directory and reads again when a runner's watch reports a change, unless
//!   the conversation's agents read none, when it neither searches nor
//!   watches the device for them;
//! - for the root, the workflow the conversation chose
//!   (`crates/core/src/conversation/workflows.rs`): its
//!   instructions, and its profiles as the only subagents the root can spawn,
//!   so that work none of them is for stays the root's own without a spawn
//!   failing first.

use std::rc::{Rc, Weak};

use jush_agent_server::instructions::{self, NONE_LEFT, ProjectFile, WorkflowText, render};
use jush_agent_tools::{ContextAnswer, ContextSource, NodeContext, SeenBlock, WORKFLOW_EXTENSION};
use jush_core_device_access::conversation_of;
use jush_core_device_access::kept::Found;
use jush_core_device_access::plugin_files::ReadFilesError;
use jush_runner_protocol::files::{Subject, SubscriptionKind};
use jush_shared_types::{INSTRUCTIONS_SOURCE, TurnId, WorkflowChoice};
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use futures_util::future::LocalBoxFuture;
use tokio_util::sync::CancellationToken;

use super::project_files::KeptWorkflows;
use crate::Core;

/// The product's instructions source, asked after the execution context.
pub(crate) struct Instructions {
    pub(crate) core: Weak<Core>,
}

impl Instructions {
    pub(crate) fn new(core: Weak<Core>) -> Self {
        Self { core }
    }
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

impl ContextSource for Instructions {
    fn name(&self) -> &str {
        INSTRUCTIONS_SOURCE
    }

    fn context<'a>(
        &'a self,
        node: NodeContext<'a>,
        _: &'a TurnId,
        seen: &'a [SeenBlock<'a>],
    ) -> LocalBoxFuture<'a, Result<Option<ContextAnswer>, String>> {
        Box::pin(async move {
            let Some(core) = self.core.upgrade() else {
                return Ok(None);
            };
            let personal = core
                .store().instructions()
                .await
                .map_err(|error| format!("the personal instructions cannot be read: {error}"))?;
            let placement = core
                .node_placement(node)
                .await
                .map_err(|error| format!("the working directory cannot be read: {error}"))?;
            let conversation = conversation_of(node.root);
            let record = core
                .store()
                .conversation(conversation.clone())
                .await
                .map_err(|error| format!("the conversation cannot be read: {error}"))?
                .ok_or("the conversation is gone")?;
            // The workflow's element is the root's alone. Its
            // discovery and the files' start together, so their first
            // searches share one hold.
            let chosen = match record.workflow {
                WorkflowChoice::Workflow { id, worktree } if node.node == node.root => Some((id, worktree)),
                _ => None,
            };
            let workflow = async {
                match &chosen {
                    Some((id, worktree)) => {
                        let user_profiles_available = core
                            .store()
                            .subagent_settings()
                            .await
                            .map(|settings| {
                                settings.enabled
                                    && settings.profiles.iter().any(|profile| profile.enabled)
                            })
                            .unwrap_or(false);
                        workflow_text(&core, &conversation, id, *worktree, user_profiles_available).await
                    }
                    None => None,
                }
            };
            let files = async {
                if record.project_instructions {
                    core.kept_instructions(&conversation, &placement).await
                } else {
                    // A request that read the setting before it was turned
                    // off may have kept the files again since.
                    core.project_files().release_instructions(&conversation);
                    Rc::from([])
                }
            };
            let (files, workflow) = futures_util::join!(files, workflow);
            let answer = match render(
                &personal,
                &files,
                workflow.as_ref(),
                Some(placement.directory.as_str()),
            ) {
                Some(answer) => answer,
                None if seen.last().is_some_and(|newest| newest.text != NONE_LEFT) => {
                    ContextAnswer::from(NONE_LEFT.to_owned())
                }
                None => return Ok(None),
            };
            Ok((seen.last().map(|newest| (newest.text, newest.instructions))
                != Some((answer.text.as_str(), answer.instructions.as_slice())))
                .then_some(answer))
        })
    }
}

/// The project files for a node in `cwd` on the conversation's device
/// `device`, root first, whole, with what to watch
/// (`crates/agent-server/src/instructions.rs`).
pub(crate) async fn search_instructions(
    core: &Core,
    conversation: &ConversationId,
    device: &DeviceId,
    cwd: &str,
    cancel: &CancellationToken,
) -> Result<Found<Rc<[ProjectFile]>>, ReadFilesError> {
    let paths = core
        .device_paths(device)
        .await
        .map_err(|error| ReadFilesError::Access(error.into()))?;
    let access = core.device_core();
    let found = instructions::search(paths, cwd, |reads| async move {
        let (answers, _) = access.read_files_on(conversation, Some(device), &reads, cancel).await?;
        Ok::<_, ReadFilesError>(answers)
    })
    .await?;
    for (path, reason) in &found.unreadable {
        tracing::info!(event = "instruction_file.unreadable", %conversation, %path, %reason, "a project instruction file cannot be read");
    }
    for path in &found.growing {
        tracing::info!(event = "instruction_file.left_out", %conversation, %path, reason = "growing", "a project instruction file kept growing while it was read; it is left out until it next changes");
    }
    let watch = found
        .watch
        .into_iter()
        .map(|path| Subject {
            kind: SubscriptionKind::File,
            path,
            suffix: None,
        })
        .collect();
    Ok(Found {
        value: found.files.into(),
        watch,
    })
}
