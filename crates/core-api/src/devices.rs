//! `/api/devices`: the devices of the caller's core.
//!
//! The routes:
//!
//! - what a program says of a device, its runner's token and its coming, what
//!   it tells the agents that work there, and its removal;
//! - browsing a device's directories to choose a target;
//! - a program's script on a device, outside any conversation.
//!
//! To a program, an id it names is a device, whose record its first use
//! makes. Browsing and a script reach the device through device access: whoever
//! runs the core starts it when it does that, and any other device without a
//! runner answers 409 `device_offline`.

use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use bytes::Bytes;
use jush_core_device_access::keeper::Asks;
use jush_core_device_access::scripts::{self, Script, ScriptEnd};
use jush_core_devices::command_context::device_context;
use jush_device_interface::{JobCaller, OutputRecord, WholeOutput};
use jush_shared_types::{Labels, NodeId, StreamKind};
use jush_core::{Core, ReachedDevice};
use jush_core_store::devices::{DeviceChange, DeviceRecord, NewDevice};
use jush_web_api_protocol::text::Trimmed;
use jush_core_devices::files::browse_directory;
use jush_device_interface::{DeviceError, DeviceErrorKind, MkdirOptions};
use jush_web_api_protocol::devices::{
    AnnounceDevice, DeviceAnswer, DeviceExec, DeviceExecResult, DeviceTokenAnswer, Devices, ExecOutput, UpdateDevice,
};
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::files::{
    CreateDeviceDirectory, CreatedDirectory, DeviceDirectoryQuery, DeviceDrives, Directory,
};
use jush_web_api_protocol::ids::{DeviceId, UserId};

use crate::api::Api;
use crate::body::JsonBody;
use crate::error::ApiError;
use crate::caller::{Caller, CallerOf, Principal};
use crate::query::QueryParams;

pub(crate) async fn list(
    State(state): State<Api>,
    Principal(user): Principal,
) -> Result<Json<Devices>, ApiError> {
    let devices = state
        .shards
        .of(&user)
        .call(|core, _| async move { core.device_list().await })
        .await??;
    Ok(Json(Devices { devices }))
}

/// Sets what the program says of a device: its name, the sentence about it
/// and its route, each that is present.
pub(crate) async fn update(
    State(state): State<Api>,
    Principal(user): Principal,
    Path(id): Path<String>,
    JsonBody(UpdateDevice { name, about, route }): JsonBody<UpdateDevice>,
) -> Result<Json<DeviceAnswer>, ApiError> {
    let id = device_named(&id)?;
    let change = DeviceChange {
        name: name.map(Trimmed::into_string),
        about,
        route,
        ..DeviceChange::default()
    };
    let changed = state
        .shards
        .of(&user)
        .call(move |core, _| async move {
            core.ensure_device(id.clone(), NewDevice::default()).await?;
            core.change_device(id, change).await
        })
        .await??;
    // A removal between the two took the device.
    let device = changed.ok_or_else(device_not_found)?;
    Ok(Json(DeviceAnswer { device }))
}

/// Removes a device, 204, which nothing refuses.
pub(crate) async fn remove(
    State(state): State<Api>,
    Principal(user): Principal,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let device = owned_device(&state, &user, &id).await?;
    state
        .shards
        .of(&user)
        .call(move |core, _| async move { core.remove_device(device.id).await })
        .await??;
    Ok(StatusCode::NO_CONTENT)
}

/// Answers 204 once a runner serves a device, at once while one does. The
/// product state tells less: it counts a device online for a while after its
/// runner dropped.
pub(crate) async fn online(
    State(state): State<Api>,
    Principal(user): Principal,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let id = device_named(&id)?;
    let online = state
        .shards
        .of(&user)
        .call(move |core, gone| async move {
            tokio::select! {
                () = core.devices().until_online(&id) => true,
                () = core.closed() => false,
                () = gone.cancelled() => false,
            }
        })
        .await?;
    if online { Ok(StatusCode::NO_CONTENT) } else { Err(ApiError::backend_closing()) }
}

/// Makes the token of a device's runner, which dials the process with it; the
/// one before opens nothing from then on.
pub(crate) async fn token(
    State(state): State<Api>,
    Principal(user): Principal,
    Path(id): Path<String>,
) -> Result<Json<DeviceTokenAnswer>, ApiError> {
    let id = device_named(&id)?;
    let token = state
        .shards
        .of(&user)
        .call(move |core, _| async move { core.device_token(id).await })
        .await??;
    Ok(Json(DeviceTokenAnswer {
        token: token.expose().to_owned(),
    }))
}

/// Tells the agents of each conversation that reaches a device something
/// about it, once, before their next request, 204.
pub(crate) async fn announce(
    State(state): State<Api>,
    Principal(user): Principal,
    Path(id): Path<String>,
    JsonBody(AnnounceDevice { text }): JsonBody<AnnounceDevice>,
) -> Result<StatusCode, ApiError> {
    let id = device_named(&id)?;
    state
        .shards
        .of(&user)
        .call(move |core, _| async move {
            core.ensure_device(id.clone(), NewDevice::default()).await?;
            core.announce_device(id, uuid::Uuid::new_v4().to_string(), text).await
        })
        .await??;
    Ok(StatusCode::NO_CONTENT)
}

/// The device `id` for a request that does not belong to a conversation, held
/// until the answer is dropped.
async fn reached(core: &Core, id: &DeviceId) -> Result<ReachedDevice, ApiError> {
    core.reach_device(id, Asks::Owner).await?.ok_or_else(ApiError::device_offline)
}

/// A directory of a device, its home when the query names none,
/// with the device's number before it listed, as the folder dialog's watch
/// compares it.
pub(crate) async fn browse(
    State(state): State<Api>,
    CallerOf(caller): CallerOf,
    Path(id): Path<String>,
    QueryParams(query): QueryParams<DeviceDirectoryQuery>,
) -> Result<axum::response::Response, ApiError> {
    let device = device_of(&state, &*caller, &id).await?;
    let requested = query.path.map(|path| path.as_str().to_owned());
    let listed = state
        .shards
        .of(caller.principal())
        .call(move |core, _| async move {
            let ReachedDevice { remote, home, .. } = &reached(&core, &device.id).await?;
            let home = home.clone();
            let path = requested
                .or_else(|| home.clone())
                .ok_or_else(|| ApiError::invalid_query("Missing path query parameter"))?;
            let (entries, read_at) = browse_directory(remote, &path)
                .await
                .map_err(device_fs_error)?;
            let directory = Directory {
                path,
                home,
                entries,
            };
            Ok::<_, ApiError>((directory, read_at))
        })
        .await??;
    let (directory, read_at) = listed;
    Ok(crate::files::read_answer(&read_at, Json(directory)))
}

/// `POST /devices/:id/exec`: runs a script on a device, outside any
/// conversation, as the agent's shell runs a command, and answers once it
/// ended. A caller that goes away first, as a program whose connection ends,
/// has it stopped. The core's close answers at once; the device stops the
/// script when it connects again (`crates/runner-client/src/device_jobs.rs`).
pub(crate) async fn exec(
    State(state): State<Api>,
    CallerOf(caller): CallerOf,
    Path(id): Path<String>,
    JsonBody(exec): JsonBody<DeviceExec>,
) -> Result<Json<DeviceExecResult>, ApiError> {
    let device = device_of(&state, &*caller, &id).await?;
    state
        .shards
        .of(caller.principal())
        .call(move |core, gone| async move {
            let reached = reached(&core, &device.id).await?;
            let script = Script {
                script: exec.script,
                cwd: exec.cwd.or_else(|| reached.home.clone()),
                env: exec.env,
                stdin: Some(Bytes::from(exec.stdin)),
                context: device_context(core.store(), &device.id).await?,
                caller: JobCaller {
                    node: NodeId::try_from("program").expect("a name is not empty"),
                    tool_use_id: "exec".into(),
                    turn: None,
                    labels: Labels::new(),
                    assignment_id: None,
                },
                commands: None,
            };
            let time = exec.timeout_ms.map(Duration::from_millis);
            let began = Instant::now();
            let stop = gone.child_token();
            let run = scripts::run(&reached.remote, script, time, &stop);
            tokio::pin!(run);
            let ran = tokio::select! {
                ran = &mut run => ran,
                () = core.closed() => {
                    stop.cancel();
                    run.await
                }
            };
            // A script that never started leaves the device as it was.
            let ran = ran.map_err(|error| {
                ApiError::new(
                    StatusCode::CONFLICT,
                    ErrorCode::DeviceOffline,
                    format!("The script did not start: {}", error.message),
                )
            })?;
            tracing::info!(
                event = "device_exec.ended",
                device_id = %device.id,
                end = ?ran.end,
                elapsed_ms = u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX),
                "a program's script on a device ended"
            );
            let output = exec_output(&ran.output);
            let timeout_ms = exec.timeout_ms.unwrap_or_default();
            match ran.end {
                ScriptEnd::Exited(exit_code) => Ok(Json(DeviceExecResult { exit_code, output })),
                // What the script did is the caller's, not the backend's: no
                // 5xx, which the backend's log counts as its own failure.
                ScriptEnd::TimedOut { stopped: true } => Err(ApiError::new(
                    StatusCode::CONFLICT,
                    ErrorCode::CommandTimedOut,
                    format!("The script ran past {timeout_ms} ms and was stopped"),
                )
                .with_output(output)),
                ScriptEnd::TimedOut { stopped: false } => Err(ApiError::new(
                    StatusCode::CONFLICT,
                    ErrorCode::DeviceLost,
                    format!("The script ran past {timeout_ms} ms while the device's runner was away"),
                )),
                ScriptEnd::Lost(reason) => Err(ApiError::new(
                    StatusCode::CONFLICT,
                    ErrorCode::DeviceLost,
                    format!("The device lost the script: {reason}"),
                )),
                // The core closes, or the caller went away and reads no answer.
                ScriptEnd::Stopped => Err(ApiError::backend_closing()),
            }
        })
        .await?
}

/// A script's output as the contract carries it: each stream's bytes read as
/// UTF-8, and the bytes the device left out or that were not read from it.
fn exec_output(output: &WholeOutput) -> ExecOutput {
    let mut streams = [Vec::new(), Vec::new()];
    let mut left_out = output.missing().map_or(0, |missing| missing.bytes);
    for record in output.records() {
        match record {
            OutputRecord::Output(StreamKind::Stdout, bytes) => streams[0].extend_from_slice(bytes),
            OutputRecord::Output(StreamKind::Stderr, bytes) => streams[1].extend_from_slice(bytes),
            OutputRecord::LeftOut(bytes) => left_out += bytes,
        }
    }
    let [stdout, stderr] = streams.map(|bytes| {
        String::from_utf8(bytes).unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
    });
    ExecOutput {
        stdout,
        stderr,
        left_out_bytes: left_out,
    }
}

/// A Windows device's logical drives, empty on Unix, read at the
/// device's number it answers.
pub(crate) async fn drives(
    State(state): State<Api>,
    CallerOf(caller): CallerOf,
    Path(id): Path<String>,
) -> Result<axum::response::Response, ApiError> {
    let device = device_of(&state, &*caller, &id).await?;
    let (drives, read_at) = state
        .shards
        .of(caller.principal())
        .call(move |core, _| async move {
            let reached = reached(&core, &device.id).await?;
            reached.remote.list_drives().await.map_err(device_fs_error)
        })
        .await??;
    Ok(crate::files::read_answer(&read_at, Json(DeviceDrives { drives })))
}

/// Makes a directory, with its parents, on a device.
pub(crate) async fn make_directory(
    State(state): State<Api>,
    CallerOf(caller): CallerOf,
    Path(id): Path<String>,
    JsonBody(CreateDeviceDirectory { path }): JsonBody<CreateDeviceDirectory>,
) -> Result<(StatusCode, Json<CreatedDirectory>), ApiError> {
    let device = device_of(&state, &*caller, &id).await?;
    let path = path.as_str().to_owned();
    let made = state
        .shards
        .of(caller.principal())
        .call(move |core, _| async move {
            let reached = reached(&core, &device.id).await?;
            let recursive = MkdirOptions { recursive: true };
            jush_device_interface::DeviceFs::mkdir(&reached.remote, &path, recursive)
                .await
                .map_err(device_fs_error)?;
            Ok::<_, ApiError>(CreatedDirectory { path })
        })
        .await??;
    Ok((StatusCode::CREATED, Json(made)))
}

/// The device a route names, which need not be known yet; a text that no
/// device can have as its id names none, and the error says why.
pub(crate) fn device_named(id: &str) -> Result<DeviceId, ApiError> {
    DeviceId::try_from(id)
        .map_err(|error| ApiError::new(StatusCode::NOT_FOUND, ErrorCode::DeviceNotFound, format!("There is no device \"{id}\": {error}")))
}

/// The device `id` of the caller's core, whose record its first use by a
/// program makes; 404 for one the caller does not have.
async fn device_of(state: &Api, caller: &dyn Caller, id: &str) -> Result<DeviceRecord, ApiError> {
    if caller.names_devices() {
        let id = device_named(id)?;
        state
            .shards
            .of(caller.principal())
            .call(move |core, _| async move { core.ensure_device(id, NewDevice::default()).await })
            .await??;
    }
    owned_device(state, caller.principal(), id).await
}

/// The device `id` of the caller's core; 404 otherwise.
pub async fn owned_device(state: &Api, user: &UserId, id: &str) -> Result<DeviceRecord, ApiError> {
    let id = device_named(id)?;
    let device = state
        .store(user)
        .await?
        .device(id)
        .await?
        .filter(DeviceRecord::is_device)
        .ok_or_else(device_not_found)?;
    tracing::Span::current().record("device_id", tracing::field::display(&device.id));
    Ok(device)
}

pub fn device_not_found() -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        ErrorCode::DeviceNotFound,
        "No such device",
    )
}

/// A device route's filesystem failure: nothing at the path answers 404,
/// anything else the device refused 400.
fn device_fs_error(error: DeviceError) -> ApiError {
    match error.kind {
        DeviceErrorKind::Offline => ApiError::device_offline(),
        _ if error.code() == Some("ENOENT") => {
            let gone = ApiError::new(StatusCode::NOT_FOUND, ErrorCode::FsError, error.message);
            // Nothing there is an answer, read at a number like any other.
            match error.read_at {
                Some(read_at) => gone.with_read_at(read_at),
                None => gone,
            }
        }
        _ => ApiError::new(StatusCode::BAD_REQUEST, ErrorCode::FsError, error.message),
    }
}
