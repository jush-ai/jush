//! A project's deletion, which archives its conversations.

use jush_backend_product_store::projects::ProjectDeletion;
use jush_core::Core;
use jush_core_sync::Part;
use jush_web_api_protocol::ids::ProjectId;

use super::conversations::archived;
use super::{ConversationList, ListRefusal, projects_marked};

/// Deletes the user's project `id` and archives every conversation in it, as
/// one change of the list, while the core holds each of them for its devices
/// to let go of it.
///
/// A conversation of it whose work runs refuses the deletion, as it refuses
/// its archive, and nothing changes; so does one that moved in or was made
/// meanwhile.
pub async fn delete(core: &Core, id: &ProjectId) -> Result<(), ListRefusal> {
    let list = ConversationList::of(core);
    let _turn = list.archives.acquire().await;
    let store = list.store();
    let mut conversations = store.project_conversations(id.clone(), false).await?;
    conversations.sort();
    let held = store.archive_group(conversations.clone()).await?;
    let deleted = async {
        match store.delete_project(id.clone(), conversations, held.clone()).await? {
            ProjectDeletion::Deleted => Ok(()),
            ProjectDeletion::Missing => Err(ListRefusal::ProjectNotFound),
            ProjectDeletion::Changed => Err(ListRefusal::Running),
        }
    };
    core.release_with(&held, deleted).await?;
    for conversation in &held {
        archived(core, conversation);
    }
    core.mark(Part::ConversationOrder);
    projects_marked(core);
    Ok(())
}
