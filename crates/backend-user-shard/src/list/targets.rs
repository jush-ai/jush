//! Where the pages say a conversation works, beside where the core has it: a
//! project, a conversation's own directory on the Cloud, or another directory
//! of a device. To the core the Cloud is a device like any other, and each of
//! these is a directory there.

use jush_backend_cloud::user_core::CloudOfCore;
use jush_backend_product_store::{session_directory, session_of};
use jush_core::Core;
use jush_core_store::StorageError;
use jush_web_api_protocol::conversations::ConversationTarget;
use jush_web_api_protocol::ids::{ConversationId, DeviceId, WorkspaceId};
use jush_web_api_protocol::listed::ListedTarget;

use super::{ConversationList, ListRefusal};

/// Where the core runs the conversation `id` of `workspace` that a page wants
/// at `target`; the Cloud, which its first use makes, when it names none.
pub(crate) async fn core_target(
    core: &Core,
    id: &ConversationId,
    workspace: &WorkspaceId,
    target: Option<ListedTarget>,
) -> Result<ConversationTarget, ListRefusal> {
    let project = match target.unwrap_or(ListedTarget::Cloud { path: None }) {
        ListedTarget::Cloud { path } => return Ok(on_cloud(core, path.unwrap_or_else(|| session_directory(id))).await?),
        ListedTarget::Device { device_id, path } => {
            return Ok(ConversationTarget {
                device: device_id,
                path: Some(path),
            });
        }
        ListedTarget::Project { project_id } => project_id,
    };
    let project = ConversationList::of(core)
        .store
        .project(project)
        .await?
        .filter(|project| project.workspace == *workspace && !project.deleted)
        .ok_or(ListRefusal::ProjectNotFound)?;
    Ok(ConversationTarget {
        device: project.device,
        path: Some(project.path),
    })
}

/// Where the core runs a fork `id` of the conversation `source`: none for
/// where the source works. A restricted device takes no new conversation, so
/// the fork of one that works there gets its own directory on the Cloud.
pub(super) async fn fork_target(
    core: &Core,
    source: &ConversationId,
    id: &ConversationId,
) -> Result<Option<ConversationTarget>, StorageError> {
    let Some(source) = core.store().conversation(source.clone()).await? else {
        return Ok(None);
    };
    let device = core.store().device(source.target.device).await?;
    match device.is_some_and(|device| device.restricted) {
        true => on_cloud(core, session_directory(id)).await.map(Some),
        false => Ok(None),
    }
}

/// The directory `path` on the user's Cloud.
async fn on_cloud(core: &Core, path: String) -> Result<ConversationTarget, StorageError> {
    let cloud = core.cloud_core().cloud_device().await?;
    Ok(ConversationTarget {
        device: cloud.id,
        path: Some(path),
    })
}

/// How the pages show the conversation `id` that works at `target`, which is in
/// no project, on a device whose home is `home`, of a user whose Cloud is
/// `cloud`: on the Cloud, in its own directory, that of the conversation it was
/// forked from, or the Cloud's home; else by its device and directory.
pub(super) fn listed_target(
    cloud: Option<&DeviceId>,
    id: &ConversationId,
    home: Option<&String>,
    target: ConversationTarget,
) -> ListedTarget {
    let ConversationTarget { device, path } = target;
    let path = match path {
        Some(path) if cloud == Some(&device) => match session_of(&path) {
            Some(own) if own == *id => return ListedTarget::Cloud { path: None },
            Some(_) => return ListedTarget::Cloud { path: Some(path) },
            None => path,
        },
        Some(path) => path,
        None => {
            let home = home.cloned().unwrap_or_else(|| "~".to_owned());
            if cloud == Some(&device) {
                return ListedTarget::Cloud { path: Some(home) };
            }
            home
        }
    };
    ListedTarget::Device { device_id: device, path }
}
