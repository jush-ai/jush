//! A project on the user's Cloud: a new project directory there, named
//! by the project's name.
//!
//! It is made on the Cloud as the core reaches any device
//! (`crates/core/src/device.rs`), which wakes a stopped Cloud.

use jush_backend_cloud::access::CLOUD_HOME;
use jush_backend_cloud::user_core::CloudOfCore;
use jush_backend_product_store::projects::{ProjectCreation, ProjectRecord};
use jush_core::Core;
use jush_core_device_access::access::DeviceAccessError;
use jush_core_device_access::keeper::Asks;
use jush_device_interface::{Device as _, DeviceError, DeviceErrorKind, DeviceFs, MkdirOptions};
use jush_web_api_protocol::ids::WorkspaceId;

use super::ConversationList;

/// What a new Cloud project came to.
#[derive(Debug)]
pub enum CloudProject {
    /// Made, or brought back: the user had deleted the directory's project.
    Made(ProjectRecord),
    /// A folder of the name is in `~/projects` already.
    NameTaken,
    /// The name cannot name a folder.
    NameInvalid,
    /// The workspace is not the user's.
    WorkspaceNotFound,
}

/// Makes `~/projects/<name>` on the user's Cloud, then the project over
/// it in the user's `workspace`. Every project of the user is a directory
/// on the same Cloud.
///
/// A project the user deleted of that directory comes back, its folder
/// with what it holds; any other folder of the name, made by a project
/// or not, refuses the name, as a file manager refuses a second folder
/// of one name.
pub async fn create(core: &Core, workspace: WorkspaceId, name: String) -> Result<CloudProject, DeviceAccessError> {
    if name.contains(['/', '\\', '\0']) || name == "." || name == ".." {
        return Ok(CloudProject::NameInvalid);
    }
    let device = core.cloud_core().cloud_device().await?.id;
    let cloud = core.reach_device(&device, Asks::Owner).await?.ok_or_else(|| DeviceError::new(DeviceErrorKind::Offline, "the Cloud is offline"))?;
    let paths = cloud.remote.identity().paths;
    let projects = paths.join(cloud.home.as_deref().unwrap_or(CLOUD_HOME), "projects");
    let path = paths.join(&projects, &name);
    let store = ConversationList::of(core).store();
    match store.workspace_project(workspace.clone(), device.clone(), path.clone()).await? {
        Some(kept) if !kept.deleted => return Ok(CloudProject::NameTaken),
        Some(_) => {}
        None => {
            DeviceFs::mkdir(&cloud.remote, &projects, MkdirOptions { recursive: true }).await?;
            if let Err(error) = DeviceFs::mkdir(&cloud.remote, &path, MkdirOptions { recursive: false }).await {
                return match error.kind {
                    DeviceErrorKind::Failed { code: Some(code) } if code == "EEXIST" => Ok(CloudProject::NameTaken),
                    _ => Err(error.into()),
                };
            }
        }
    }
    Ok(match store.create_project(workspace, device, path).await? {
        ProjectCreation::Created(project) => CloudProject::Made(project),
        ProjectCreation::Exists(_) => CloudProject::NameTaken,
        ProjectCreation::WorkspaceNotFound => CloudProject::WorkspaceNotFound,
    })
}
