//! A conversation's creation.
//!
//! One request makes the conversation with what it starts with, its target and
//! its settings. Each is checked as its own change would check it before
//! anything is created, so a refused one creates nothing.
//!
//! A first message the request carries is admitted once the record exists
//! (`create_conversation_sending`), as the conversation lane admits a
//! `send` (`lane.rs`, `admit_first_message`): the creation does not wait
//! for the page's lane, and the conversation exists whether or not the
//! session takes the message.
//!
//! Its directory is selected as a move's is, in the transaction that creates
//! it, which makes the directory's project when there is none, by the
//! directory's name on its device (`crates/backend-database/src/selection.rs`).

use jush_backend_database::conversation_index::{ConversationStart, Creation};
use jush_backend_device_access::transition::ChangeRefusal;
use jush_backend_page_sync::Part;
use jush_shared_types::WorkflowChoice;
use jush_web_api_protocol::conversations::{
    ConversationTarget, CreateConversation, FirstMessageAnswer, ModelSettings,
};
use jush_web_api_protocol::ids::{ConversationId, DeviceId, WorkspaceId};
use jush_web_api_protocol::workflows::KeptWorkflowList;

use crate::shard::Shard;

impl Shard {
    /// Creates the conversation as the request says, then admits the first
    /// message it carries, if any, in the session the creation opens
    /// (`admit_first_message`). The conversation exists whatever the message's
    /// answer is, and one that already existed takes the message as a repeated
    /// request would: once.
    pub async fn create_conversation_sending(
        &self,
        mut request: CreateConversation,
    ) -> Result<(Creation, Option<FirstMessageAnswer>), ChangeRefusal> {
        let first_message = request.first_message.take();
        let creation = self.create_conversation(request).await?;
        let answer = match (&creation, first_message) {
            (Creation::Created(record) | Creation::Existing(record), Some(message)) => {
                Some(self.this().admit_first_message(&record.id, message).await)
            }
            _ => None,
        };
        Ok((creation, answer))
    }

    /// Creates the user's conversation `request.id` as the request says,
    /// without its first message, which the caller admits. The
    /// user's conversation of that id answers as it is, and nothing of the
    /// request applies to it.
    pub async fn create_conversation(
        &self,
        request: CreateConversation,
    ) -> Result<Creation, ChangeRefusal> {
        let control = &self.services().control;
        if let Some(record) = control.conversation(request.id.clone()).await? {
            return Ok(if record.owner == *self.user() {
                Creation::Existing(record)
            } else {
                Creation::Unavailable
            });
        }
        let id = request.id.clone();
        let start = self.conversation_start(request).await?;
        self.create_started(id, start).await
    }

    /// Creates the user's conversation `id` with what `start` says, checked:
    /// the page's request, or an agent's `jush conversation new`
    /// (`organize.rs`).
    pub(crate) async fn create_started(
        &self,
        id: ConversationId,
        mut start: ConversationStart,
    ) -> Result<Creation, ChangeRefusal> {
        let control = &self.services().control;
        // Its directory is the one its device names (§ Resolve a target).
        start.target = self.device_shard().resolved_destination(start.target).await?;
        start.workflow = self
            .checked_starting_workflow(&start.workspace, &start.target, start.workflow, false)
            .await?;
        let (created, made) = control
            .create_conversation_selecting(self.user().clone(), id, start)
            .await?;
        if made.is_some() {
            self.mark(Part::Projects);
        }
        match created {
            Creation::Created(record) => {
                self.mark(Part::Conversation(record.id.clone()));
                self.mark(Part::ConversationOrder);
                Ok(Creation::Created(record))
            }
            Creation::Unselectable(reason) => Err(reason.into()),
            created => Ok(created),
        }
    }

    /// What the conversation starts with, each part checked as a patch
    /// checks it.
    async fn conversation_start(
        &self,
        request: CreateConversation,
    ) -> Result<ConversationStart, ChangeRefusal> {
        let target = request
            .target
            .unwrap_or(ConversationTarget::Cloud { path: None });
        let model = match request.model {
            Some(choice) => Some(
                self.chosen_selection(&ModelSettings {
                    provider_id: choice.provider_id,
                    model_id: choice.model_id,
                    thinking_effort: request.thinking_effort,
                    service_tier_id: request.service_tier_id.flatten(),
                })
                .await?,
            ),
            None if request.thinking_effort.is_some() || request.service_tier_id.is_some() => {
                return Err(ChangeRefusal::ModelNotSelected);
            }
            None => None,
        };
        Ok(ConversationStart {
            workspace: request.workspace_id,
            title: request.title.map(|title| title.into_string()),
            pinned: request.pinned.unwrap_or(false),
            target,
            model,
            workflow: request.workflow.unwrap_or_default(),
        })
    }

    async fn is_pool_workflow_in(&self, device_id: &DeviceId, dir: &str, wf_id: &str) -> bool {
        match self.device_workflows(device_id, dir).await {
            Ok(KeptWorkflowList::Read { list, .. }) => list
                .workflows
                .iter()
                .any(|listed| listed.id == wf_id && listed.pool),
            _ => false,
        }
    }

    /// Guards `workflow` for a newly created or forked conversation against
    /// silently storing a `pool: true` workflow on an individual conversation:
    ///
    /// - Inside a project whose pool is already active, passing the active pool
    ///   workflow normalizes to a non-pool pre-pool default so leaving pool
    ///   mode restores it cleanly.
    /// - When `allow_pool_fallback` is true (such as forking a pool worker) or
    ///   when `workflow` matches a previously remembered `last_workflow` whose
    ///   YAML later gained `pool: true`, falls back to `WorkflowChoice::Default`.
    /// - Passing any other `pool: true` workflow is refused with
    ///   `PoolConfirmationRequired`, since pool mode can only be enabled after
    ///   explicit user confirmation via `PUT /projects/:id/pool`.
    pub(crate) async fn checked_starting_workflow(
        &self,
        workspace: &WorkspaceId,
        target: &ConversationTarget,
        workflow: WorkflowChoice,
        allow_pool_fallback: bool,
    ) -> Result<WorkflowChoice, ChangeRefusal> {
        let WorkflowChoice::Workflow { id: wf_id, worktree } = &workflow else {
            return Ok(workflow);
        };
        let control = &self.services().control;
        let project = match target {
            ConversationTarget::Project { project_id } => control
                .project(project_id.clone())
                .await?
                .filter(|p| p.user == *self.user() && !p.deleted),
            ConversationTarget::Device { device_id, path } => control
                .projects(self.user().clone())
                .await?
                .into_iter()
                .find(|p| p.workspace == *workspace && p.device == *device_id && p.path == *path),
            ConversationTarget::Cloud { .. } => None,
        };
        let lookup = match (&project, target) {
            (Some(proj), _) => Some((proj.device.clone(), proj.path.clone())),
            (None, ConversationTarget::Device { device_id, path }) => {
                Some((device_id.clone(), path.clone()))
            }
            _ => None,
        };
        let prefs = control.preferences(self.user().clone()).await?;
        let remembered = super::starting::starting_choices(&prefs, project.as_ref()).workflow;
        if let Some(proj) = &project
            && let Some(active_pool) = &proj.pool_workflow_id
            && active_pool == wf_id
            && !worktree
        {
            if let WorkflowChoice::Workflow { id: ref rem_id, .. } = remembered
                && let Some((ref device_id, ref dir)) = lookup
                && self.is_pool_workflow_in(device_id, dir, rem_id).await
            {
                return Ok(WorkflowChoice::Default);
            }
            return Ok(remembered);
        }
        if let Some((device_id, dir)) = lookup
            && self.is_pool_workflow_in(&device_id, &dir, wf_id).await
        {
            if allow_pool_fallback || workflow == remembered {
                return Ok(WorkflowChoice::Default);
            }
            return Err(ChangeRefusal::PoolConfirmationRequired(format!(
                "Workflow \"{wf_id}\" enables a project-wide worker pool; confirm enabling it in the Workflow menu"
            )));
        }
        Ok(workflow)
    }
}
