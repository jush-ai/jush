//! The changes of the user's workspaces that reach beyond their row: a
//! deletion, which deletes the workspace's conversations first, and moves
//! into a workspace, which change what the pages show of each conversation.

use jush_backend_conversation_list::workspaces::{MoveRefusal, WorkspaceDeletion};
use jush_core::Core;
use jush_core_store::StorageError;
use jush_core_sync::Part;
use jush_web_api_protocol::ids::{ConversationId, ProjectId, WorkspaceId};

use super::conversations::remove_unmade;
use super::{ConversationList, projects_changed, projects_marked};

/// Why a workspace's deletion was refused.
#[derive(Debug, thiserror::Error)]
pub enum WorkspaceRefusal {
    #[error("No such workspace")]
    NotFound,
    /// It is the user's last workspace, which stays.
    #[error("Your last workspace stays")]
    Last,
    /// A conversation moved in or was created while its conversations were
    /// deleted.
    #[error("A conversation came into the workspace meanwhile; try again")]
    Changed,
    #[error(transparent)]
    Storage(#[from] StorageError),
}

/// Deletes the user's workspace `id`: each of its conversations, archived
/// ones included, as a deletion of the conversation deletes it, then its
/// projects and the workspace. The last workspace is refused before
/// anything is deleted.
pub async fn delete(core: &Core, id: &WorkspaceId) -> Result<(), WorkspaceRefusal> {
    let list = ConversationList::of(core);
    let _turn = list.workspace_changes.acquire().await;
    let store = list.store();
    let workspaces = store.workspaces().await?;
    if !workspaces.iter().any(|workspace| workspace.id == *id) {
        return Err(WorkspaceRefusal::NotFound);
    }
    if workspaces.len() == 1 {
        return Err(WorkspaceRefusal::Last);
    }
    let conversations = store.workspace_conversations(id.clone()).await?.ok_or(WorkspaceRefusal::NotFound)?;
    for conversation in &conversations {
        // One moved to another workspace meanwhile stays.
        let there = store.conversation(conversation.clone()).await?;
        if there.is_none_or(|row| row.workspace != *id) {
            continue;
        }
        if !core.delete_conversation(conversation).await? {
            // The core has none: only the row is left.
            let _turn = list.creations.acquire(conversation.as_str().to_ascii_lowercase()).await;
            remove_unmade(core, conversation).await?;
        }
    }
    match store.delete_workspace(id.clone()).await? {
        WorkspaceDeletion::Deleted => {}
        WorkspaceDeletion::Missing => return Err(WorkspaceRefusal::NotFound),
        WorkspaceDeletion::Last => return Err(WorkspaceRefusal::Last),
        WorkspaceDeletion::Changed => return Err(WorkspaceRefusal::Changed),
    }
    core.mark(Part::Workspaces);
    projects_marked(core);
    Ok(())
}

/// Moves the user's `conversations` and `projects` into the user's
/// workspace `id` (`ListStore::move_to_workspace`). One that a deletion of
/// its workspace is about to delete is gone by its turn, never moved and
/// deleted all the same.
pub async fn move_into(
    core: &Core,
    id: &WorkspaceId,
    conversations: Vec<ConversationId>,
    projects: Vec<ProjectId>,
) -> Result<Result<(), MoveRefusal>, StorageError> {
    let list = ConversationList::of(core);
    let _turn = list.workspace_changes.acquire().await;
    Ok(list
        .store()
        .move_to_workspace(id.clone(), conversations, projects)
        .await?
        .map(|moved| projects_changed(core, moved)))
}
