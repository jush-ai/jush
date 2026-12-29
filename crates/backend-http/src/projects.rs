//! Projects: the user's directories on their devices, each named by its
//! directory.
//!
//! They are created and deleted as pointers that never touch a file, but a
//! new Cloud project's directory, which its creation makes. Deleting one
//! archives its conversations and keeps it, marked deleted, to come back.

use serde::Deserialize;
use jush_plugin_workflows::protocol::SetProjectPool;
use jush_backend_user_shard::list::pools::{self, PoolSwitchError};
use jush_web_api_protocol::projects::{PoolHistory, PoolStopAllAnswer};
use jush_web_api_protocol::ids::UserId;
use jush_backend_product_store::projects::ProjectRecord;
use jush_web_api_protocol::projects::ProjectDto;
use axum::extract::Query;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use jush_backend_product_store::devices::DeviceOrigin;
use jush_backend_product_store::saved::ScopeSwitch;
use jush_backend_product_store::projects::ProjectCreation;
use jush_core_device_access::transition::ChangeRefusal;
use jush_core_sync::Part;
use jush_web_api_protocol::conversations::ConversationTarget;
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::ids::ProjectId;
use jush_web_api_protocol::projects::{
    ChangeProject, CreateProject, SavedScopeSwitch, ProjectAnswer, Projects,
};

use super::AppState;
use jush_core_api::body::JsonBody;
use jush_core_api::error::ApiError;
use jush_core_api::caller::Principal;
use jush_core_api::devices::device_not_found;
use jush_backend_user_shard::list::cloud_project::{CloudProject, create as create_on_cloud};
use jush_backend_user_shard::list::projects::delete as delete_project;
use jush_backend_user_shard::list::projects_marked;

pub(crate) async fn list(
    State(state): State<AppState>,
    Principal(user): Principal,
) -> Result<Json<Projects>, ApiError> {
    let rows = state.services.product_stores.of(&user).await?.projects().await?;
    let projects = state.api.shards.of(&user).call(move |core, _| async move { pools::projects(&core, rows).await }).await??;
    Ok(Json(Projects { projects }))
}

async fn dto(state: &AppState, user: &UserId, project: ProjectRecord) -> Result<ProjectDto, ApiError> {
    Ok(state.api.shards.of(user).call(move |core, _| async move { pools::project(&core, project).await }).await??)
}

#[derive(Deserialize)]
pub(super) struct PoolHistoryQuery {
    #[serde(default)]
    workflow: Option<String>,
}

/// `PUT /projects/{id}/pool`: enable, switch, or leave a project-wide worker
/// pool after explicit user confirmation.
pub(super) async fn set_pool(
    State(state): State<AppState>,
    Principal(user): Principal,
    Path(id): Path<String>,
    JsonBody(request): JsonBody<SetProjectPool>,
) -> Result<Json<ProjectAnswer>, ApiError> {
    let id = project_id(id)?;
    let result = state
        .api.shards
        .of(&user)
        .call(move |core, _| async move {
            pools::set_project_pool(&core, id, request).await
        })
        .await?;
    let project = result.map_err(pool_error)?;
    Ok(Json(ProjectAnswer { project }))
}

/// `GET /projects/{id}/pool/history`: finished pool worker conversations for
/// the project's active (or requested) pool workflow.
pub(super) async fn pool_history(
    State(state): State<AppState>,
    Principal(user): Principal,
    Path(id): Path<String>,
    Query(query): Query<PoolHistoryQuery>,
) -> Result<Json<PoolHistory>, ApiError> {
    let id = project_id(id)?;
    let result = state
        .api.shards
        .of(&user)
        .call(move |core, _| async move { pools::pool_history(&core, id, query.workflow).await })
        .await?;
    let history = result.map_err(pool_error)?;
    Ok(Json(history))
}

/// `POST /projects/{id}/pool/stop-all`: abort all running worker pool
/// conversations in this project.
pub(super) async fn stop_all_pool(
    State(state): State<AppState>,
    Principal(user): Principal,
    Path(id): Path<String>,
) -> Result<Json<PoolStopAllAnswer>, ApiError> {
    let id = project_id(id)?;
    let result = state
        .api.shards
        .of(&user)
        .call(move |core, _| async move { pools::stop(&core, id, None).await })
        .await?;
    let stopped = result.map_err(pool_error)?;
    Ok(Json(PoolStopAllAnswer { stopped }))
}

#[derive(Deserialize)]
pub(super) struct PoolStopQuery {
    round: Option<u64>,
}

/// `POST /projects/{id}/pool/{conversationId}/stop`: abort one running pool
/// worker conversation in this project.
pub(super) async fn stop_pool_worker(
    State(state): State<AppState>,
    Principal(user): Principal,
    Path((id, conversation_id)): Path<(String, String)>,
    Query(query): Query<PoolStopQuery>,
) -> Result<StatusCode, ApiError> {
    let id = project_id(id)?;
    let conversation_id = jush_web_api_protocol::ids::ConversationId::try_from(conversation_id)
        .map_err(|_| not_found())?;
    let result = state
        .api.shards
        .of(&user)
        .call(move |core, _| async move {
            pools::stop(&core, id, Some((conversation_id, query.round))).await
        })
        .await?;
    result.map_err(pool_error)?;
    Ok(StatusCode::NO_CONTENT)
}

fn pool_error(error: PoolSwitchError) -> ApiError {
    match error {
        PoolSwitchError::ProjectNotFound => not_found(),
        PoolSwitchError::InvalidWorkflow(message) => ApiError::new(
            StatusCode::CONFLICT,
            ErrorCode::PoolWorkflowInvalid,
            message,
        ),
        PoolSwitchError::DeviceUnavailable(message) => ApiError::new(
            StatusCode::CONFLICT,
            ErrorCode::DeviceOffline,
            message,
        ),
        PoolSwitchError::Storage(error) => error.into(),
    }
}

/// A directory on one of the user's devices, or a new project on the
/// user's Cloud.
pub(crate) async fn create(
    State(state): State<AppState>,
    Principal(user): Principal,
    JsonBody(request): JsonBody<CreateProject>,
) -> Result<(StatusCode, Json<ProjectAnswer>), ApiError> {
    let project = match request {
        CreateProject::Device { workspace_id, device_id, path } => {
            // The directory as it is stored for a conversation there, so two
            // spellings of one directory are one project
            // (`crates/core-device-access/src/directories.rs`).
            let row = state.services.product_stores.of(&user).await?.device(device_id.clone()).await?;
            if !row.is_some_and(|row| row.origin == DeviceOrigin::Paired) {
                return Err(device_not_found());
            }
            let named = ConversationTarget {
                device: device_id.clone(),
                path: Some(path.as_str().to_owned()),
            };
            let named = state
                .api
                .shards
                .of(&user)
                .call(move |core, _| async move { core.device_core().destination(named).await })
                .await?
                .map_err(|refusal| match refusal {
                    ChangeRefusal::RestrictedDevice => ApiError::new(
                        StatusCode::CONFLICT,
                        ErrorCode::RestrictedDevice,
                        "A restricted device cannot hold a project",
                    ),
                    refusal => refusal.into(),
                })?;
            // A device removed meanwhile is none of the user's.
            let kept = state.services.stores.of(&user).await?.selected(named).await?.map_err(|_| device_not_found())?;
            let Some(path) = kept.path else {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    ErrorCode::ProjectIsHome,
                    "Your home folder holds the conversations outside projects. Choose a folder in it.",
                ));
            };
            match state.services.product_stores.of(&user).await?.create_project(workspace_id, device_id, path).await? {
                ProjectCreation::Created(project) => project,
                ProjectCreation::Exists(project) => {
                    return Err(ApiError::new(
                        StatusCode::CONFLICT,
                        ErrorCode::ProjectExists,
                        format!("The project {} has this directory", project.name),
                    )
                    .with_project(dto(&state, &user, project).await?));
                }
                ProjectCreation::WorkspaceNotFound => return Err(workspace_not_found()),
            }
        }
        CreateProject::Cloud { workspace_id, name } => {
            let name = name.into_string();
            let shown = name.clone();
            match state
                .api
                .shards
                .of(&user)
                .call(move |core, _| async move { create_on_cloud(&core, workspace_id, name).await })
                .await??
            {
                CloudProject::Made(project) => project,
                CloudProject::NameTaken => {
                    return Err(ApiError::new(
                        StatusCode::CONFLICT,
                        ErrorCode::ProjectNameTaken,
                        format!("The name “{shown}” is already taken. Choose a different name."),
                    )
                    .with_param("name", shown));
                }
                CloudProject::NameInvalid => {
                    return Err(ApiError::new(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        ErrorCode::ProjectNameInvalid,
                        "A project’s name can’t contain “/” or “\\”, or be “.” or “..”.",
                    ));
                }
                CloudProject::WorkspaceNotFound => return Err(workspace_not_found()),
            }
        }
    };
    // Through the core, which also tells the device's runner the new
    // project's directory, whose worktrees it reports.
    state
        .api
        .shards
        .of(&user)
        .call(move |core, _| async move { projects_marked(&core) })
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(ProjectAnswer {
            project: dto(&state, &user, project).await?,
        }),
    ))
}

/// What the project's next conversation starts with.
pub(crate) async fn change(
    State(state): State<AppState>,
    Principal(user): Principal,
    Path(id): Path<String>,
    JsonBody(change): JsonBody<ChangeProject>,
) -> Result<Json<ProjectAnswer>, ApiError> {
    let id = project_id(id)?;
    let list = state.services.product_stores.of(&user).await?;
    let project = match change.last_model {
        Some(model) => list.remember_project_model(id, model).await?,
        None => list.project(id).await?.filter(|project| !project.deleted),
    };
    let project = project.ok_or_else(not_found)?;
    state.services.sync.mark(&user, Part::Projects);
    Ok(Json(ProjectAnswer {
        project: dto(&state, &user, project).await?,
    }))
}

/// Switches how the project's conversations keep their saved messages,
/// moving them in the same step; every page that shows one of the
/// conversations whose list changed receives its new list.
pub(crate) async fn switch_saved_scope(
    State(state): State<AppState>,
    Principal(user): Principal,
    Path(id): Path<String>,
    JsonBody(switch): JsonBody<SavedScopeSwitch>,
) -> Result<Json<ProjectAnswer>, ApiError> {
    let id = project_id(id)?;
    let switched = state.services.product_stores.of(&user).await?.switch_saved_scope(id.clone(), switch.scope, switch.to)
        .await?;
    let changed = match switched {
        ScopeSwitch::Switched(changed) => changed,
        ScopeSwitch::Missing => return Err(not_found()),
        ScopeSwitch::DestinationNeeded => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                ErrorCode::SavedDestinationNeeded,
                "The project has saved messages: name the conversation that takes them",
            ));
        }
        ScopeSwitch::DestinationInvalid => {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                ErrorCode::SavedDestinationInvalid,
                "That conversation is not one of the project's that is not archived",
            ));
        }
    };
    for conversation in changed {
        state.services.sync.mark(&user, Part::Metadata(conversation));
    }
    state.services.sync.mark(&user, Part::Projects);
    let project = state.services.product_stores.of(&user).await?.project(id).await?.ok_or_else(not_found)?;
    Ok(Json(ProjectAnswer {
        project: dto(&state, &user, project).await?,
    }))
}

/// Archives the project's conversations and deletes it, as one change
/// (`crates/backend-user-shard/src/list/projects.rs`).
pub(crate) async fn delete(
    State(state): State<AppState>,
    Principal(user): Principal,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let id = project_id(id)?;
    state
        .api
        .shards
        .of(&user)
        .call(move |core, _| async move { delete_project(&core, &id).await })
        .await?
        .map_err(super::conversations::refused)?;
    Ok(StatusCode::NO_CONTENT)
}

fn project_id(id: String) -> Result<ProjectId, ApiError> {
    ProjectId::try_from(id).map_err(|_| not_found())
}

fn not_found() -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        ErrorCode::ProjectNotFound,
        "No such project",
    )
}

/// The refusal of a workspace the user does not have.
pub(crate) fn workspace_not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, ErrorCode::WorkspaceNotFound, "No such workspace")
}
