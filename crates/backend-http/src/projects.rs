//! Projects: the user's directories on their devices, each named by its
//! directory.
//!
//! They are created and deleted as pointers that never touch a file, but a
//! new Cloud project's directory, which its creation makes. Deleting one
//! archives its conversations and keeps it, marked deleted, to come back.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use jush_backend_database::saved::ScopeSwitch;
use jush_backend_database::projects::{ProjectChange, ProjectCreation, new_project_id};
use jush_backend_page_sync::Part;
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::ids::ProjectId;
use jush_web_api_protocol::projects::{
    ChangeProject, CreateProject, PoolHistory, PoolStopAllAnswer, ProjectAnswer, Projects,
    SavedScopeSwitch, SetProjectPool,
};
use serde::Deserialize;

use super::AppState;
use super::body::JsonBody;
use super::error::ApiError;
use super::gate::AuthUser;
use jush_backend_user_shard::conversation::{CloudProject, PoolSwitchError};

pub(super) async fn list(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> Result<Json<Projects>, ApiError> {
    let projects = state
        .shards
        .of(&user.id)
        .call(|shard, _| async move { shard.project_dtos().await })
        .await??;
    Ok(Json(Projects { projects }))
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
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
    JsonBody(request): JsonBody<SetProjectPool>,
) -> Result<Json<ProjectAnswer>, ApiError> {
    let id = project_id(id)?;
    let result = state
        .shards
        .of(&user.id)
        .call(move |shard, _| async move {
            shard
                .set_project_pool(&id, request.workflow_id, request.initiating)
                .await
        })
        .await?;
    let project = result.map_err(pool_error)?;
    Ok(Json(ProjectAnswer { project }))
}

/// `GET /projects/{id}/pool/history`: finished pool worker conversations for
/// the project's active (or requested) pool workflow.
pub(super) async fn pool_history(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
    Query(query): Query<PoolHistoryQuery>,
) -> Result<Json<PoolHistory>, ApiError> {
    let id = project_id(id)?;
    let result = state
        .shards
        .of(&user.id)
        .call(move |shard, _| async move { shard.pool_history(&id, query.workflow).await })
        .await?;
    let history = result.map_err(pool_error)?;
    Ok(Json(history))
}

/// `POST /projects/{id}/pool/stop-all`: abort all running worker pool
/// conversations in this project.
pub(super) async fn stop_all_pool(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
) -> Result<Json<PoolStopAllAnswer>, ApiError> {
    let id = project_id(id)?;
    let result = state
        .shards
        .of(&user.id)
        .call(move |shard, _| async move { shard.stop_all_pool_workers(&id).await })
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
    AuthUser(user): AuthUser,
    Path((id, conversation_id)): Path<(String, String)>,
    Query(query): Query<PoolStopQuery>,
) -> Result<StatusCode, ApiError> {
    let id = project_id(id)?;
    let conversation_id = jush_web_api_protocol::ids::ConversationId::try_from(conversation_id)
        .map_err(|_| not_found())?;
    let result = state
        .shards
        .of(&user.id)
        .call(move |shard, _| async move {
            shard.stop_pool_worker(&id, &conversation_id, query.round).await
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
pub(super) async fn create(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    JsonBody(request): JsonBody<CreateProject>,
) -> Result<(StatusCode, Json<ProjectAnswer>), ApiError> {
    let project = match request {
        CreateProject::Device { workspace_id, device_id, path } => {
            // The directory as its device names it, so two spellings of one
            // directory are one project (`crates/backend-database/src/selection.rs`).
            let resolving = device_id.clone();
            let path = state
                .shards
                .of(&user.id)
                .call(move |shard, _| async move {
                    shard.device_shard().device_directory(&resolving, path.as_str()).await
                })
                .await?
                .map_err(super::attached_devices::refused)?;
            match state
            .services
            .control
            .create_project(new_project_id(), user.id.clone(), workspace_id, device_id, path)
            .await?
        {
            ProjectCreation::Created(project) => project,
            ProjectCreation::Exists(project) => {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    ErrorCode::ProjectExists,
                    format!("The project {} has this directory", project.name),
                )
                .with_project(project.dto()));
            }
            ProjectCreation::Home => {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    ErrorCode::ProjectIsHome,
                    "Your home folder holds the conversations outside projects. Choose a folder in it.",
                ));
            }
            ProjectCreation::DeviceNotFound => {
                return Err(ApiError::new(
                    StatusCode::NOT_FOUND,
                    ErrorCode::DeviceNotFound,
                    "No such device",
                ));
            }
            ProjectCreation::RestrictedDevice => {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    ErrorCode::RestrictedDevice,
                    "A restricted device cannot hold a project",
                ));
            }
            ProjectCreation::WorkspaceNotFound => return Err(workspace_not_found()),
        }
        }
        CreateProject::Cloud { workspace_id, name } => {
            let name = name.into_string();
            let shown = name.clone();
            match state
                .shards
                .of(&user.id)
                .call(move |shard, _| async move { shard.create_cloud_project(workspace_id, name).await })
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
    // Through the shard, which also tells the device's runner the new
    // project's directory, whose worktrees it reports.
    state
        .shards
        .of(&user.id)
        .call(move |shard, _| async move { shard.mark(Part::Projects) })
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(ProjectAnswer {
            project: project.dto(),
        }),
    ))
}

/// What the project's next conversation starts with.
pub(super) async fn change(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
    JsonBody(change): JsonBody<ChangeProject>,
) -> Result<Json<ProjectAnswer>, ApiError> {
    let id = project_id(id)?;
    let change = ProjectChange {
        last_model: change.last_model,
        last_workflow: change.last_workflow,
    };
    let project = state
        .services
        .control
        .change_project(user.id.clone(), id, change)
        .await?
        .ok_or_else(not_found)?;
    state.services.sync.mark(&user.id, Part::Projects);
    let dto = state
        .shards
        .of(&user.id)
        .call(move |shard, _| async move { shard.project_dto(project).await })
        .await??;
    Ok(Json(ProjectAnswer { project: dto }))
}

/// Switches how the project's conversations keep their saved messages,
/// moving them in the same step; every page that shows one of the
/// conversations whose list changed receives its new list.
pub(super) async fn switch_saved_scope(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
    JsonBody(switch): JsonBody<SavedScopeSwitch>,
) -> Result<Json<ProjectAnswer>, ApiError> {
    let id = project_id(id)?;
    let switched = state
        .services
        .control
        .switch_saved_scope(user.id.clone(), id.clone(), switch.scope, switch.to)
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
        state.services.sync.mark(&user.id, Part::Metadata(conversation));
    }
    state.services.sync.mark(&user.id, Part::Projects);
    let project = state.services.control.project(id).await?.ok_or_else(not_found)?;
    let dto = state
        .shards
        .of(&user.id)
        .call(move |shard, _| async move { shard.project_dto(project).await })
        .await??;
    Ok(Json(ProjectAnswer { project: dto }))
}

/// Archives the project's conversations and deletes it, as one transition
/// the user's shard makes.
pub(super) async fn delete(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let id = project_id(id)?;
    state
        .shards
        .of(&user.id)
        .call(move |shard, _| async move { shard.delete_project(&id).await })
        .await?
        .map_err(super::attached_devices::refused)?;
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
pub(super) fn workspace_not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, ErrorCode::WorkspaceNotFound, "No such workspace")
}
