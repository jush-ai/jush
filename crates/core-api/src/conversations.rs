//! `/api/conversations`.
//!
//! The routes:
//!
//! - creating a conversation under the id its program chose;
//! - listing the caller's conversations;
//! - changing one's settings, releasing, forking and deleting it;
//! - its lane of the page connection, which the caller's core serves once
//!   it opened.
//!
//! A conversation the caller does not own answers like a missing one.

use std::sync::Arc;

use axum::Json;
use axum::extract::{FromRequest, Path, Request, State};
use axum::http::StatusCode;
use axum::http::header::CONTENT_TYPE;
use axum::response::{IntoResponse, Response};
use jush_core::conversation::earlier_history::{HistoryBatches, HistoryPart};
use jush_shared_types::Block;
use tokio::sync::mpsc;
use jush_core_device_access::transition::ChangeRefusal;
use jush_core_store::conversation_index::{ConversationRecord, Creation};
use jush_core_store::devices::NewDevice;
use jush_core_store::{conversation_attachments::{self, AttachmentNumber}};
use jush_runner_client::OpenedRead;
use jush_device_interface::ByteRange;
use jush_web_api_protocol::conversations::{
    ConversationDetail, ConversationPatch, CreatedConversation, ConversationUpdate, Conversations, CreateConversation, FieldResult,
    ForkAnswer, ForkRequest, SubagentMessage, SubagentMessageAnswer,
};
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::ids::{ConversationId, UserId};

use crate::api::Api;
use crate::body::{JSON_BODY_LIMIT, JsonBody, Lines, too_large};
use crate::connection::Opened;
use crate::error::ApiError;
use crate::caller::{Caller, CallerOf, Principal};
use crate::attached_devices;
use jush_core::conversation::{AgentsError, ForkPoint, ForkRefusal};
use jush_core::conversation::subagent_messages::SubagentMessageRefusal;
use jush_shared_types::NodeId;
use jush_core::services::CoreServices;
use jush_core_sync::etag_of;

pub fn not_found() -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        ErrorCode::ConversationNotFound,
        "No such conversation",
    )
}

/// The caller's conversation the path names; one of another user answers
/// like a missing one, so a request only ever reaches its owner's core.
pub async fn owned(
    services: &CoreServices,
    user: &UserId,
    id: &str,
) -> Result<ConversationRecord, ApiError> {
    let id = ConversationId::try_from(id).map_err(|_| not_found())?;
    let record = services
        .vault
        .stores()
        .store_of(user)
        .await?
        .conversation(id)
        .await?
        .ok_or_else(not_found)?;
    tracing::Span::current().record("conversation_id", tracing::field::display(&record.id));
    Ok(record)
}

/// `GET /conversations`: the caller's conversations, the one last active
/// first.
pub(crate) async fn list(
    State(state): State<Api>,
    Principal(user): Principal,
) -> Result<Json<Conversations>, ApiError> {
    let conversations = state
        .shards
        .of(&user)
        .call(move |core, _| async move { core.conversation_summaries().await })
        .await??;
    Ok(Json(Conversations { conversations }))
}

/// `POST /conversations { id, ... }`: creates a conversation.
///
/// - A new conversation with what the request names answers 201.
/// - The caller's conversation of that id again applies nothing and answers
///   200.
/// - A first message the request carries is admitted once the record exists,
///   and the answer says whether it was taken or why not; the conversation
///   exists either way, and a request sent again takes the message once.
/// - Another user's conversation holding the id, or a Fork reserving it,
///   answers 409 `id_unavailable`.
///
/// A part of the request that is refused answers its own status and code, and
/// nothing is created. Both successes answer the conversation.
///
/// With `content-type: application/x-ndjson` the body is the request on its
/// first line and the history the conversation starts with after it, one
/// transcript block a line, oldest first
/// (`crates/core/src/conversation/earlier_history.rs`). A block refused
/// answers 400 `invalid_body` naming its place in the history, and creates
/// nothing; the caller's conversation of that id answers 200 with its
/// history untouched, and another creation of the id while the history is
/// stored 409 `id_unavailable`. The request's line is a JSON body's size at
/// most; a line over its limit answers 413 `too_large`, and a body that
/// stalls 408 `transfer_stalled`.
pub(crate) async fn create(
    State(state): State<Api>,
    Principal(user): Principal,
    body: Request,
) -> Result<(StatusCode, Json<CreatedConversation>), ApiError> {
    let shard = state.shards.of(&user);
    let creating = |request: CreateConversation, history: Option<HistoryBatches>| {
        shard.call(move |core, _| async move {
            // To a program, an id it names is a device.
            core.ensure_device(request.target.device.clone(), NewDevice::default()).await?;
            core.create_conversation_sending(request, history).await
        })
    };
    let (creation, first_message) = if carries_lines(&body) {
        let mut lines = Lines::new(body, HISTORY_LINE_LIMIT);
        let first = lines
            .next()
            .await?
            .ok_or_else(|| ApiError::invalid_body("The body holds no conversation"))?;
        // The request itself is a JSON body's size at most.
        if first.len() > JSON_BODY_LIMIT {
            return Err(too_large());
        }
        let request: CreateConversation = crate::body::decode(&first)?;
        // One batch waits while the core saves the one before it, so a
        // history is held about two batches at a time.
        let (sender, history) = mpsc::channel(1);
        let creation = creating(request, Some(history));
        let sending = send_history(lines, sender);
        tokio::pin!(creation, sending);
        // A creation that answers first, such as for an id that has a
        // conversation, answers at once, and the rest of the body is not read.
        let mut sent = None;
        let created = loop {
            tokio::select! {
                created = &mut creation => break created,
                outcome = &mut sending, if sent.is_none() => sent = Some(outcome),
            }
        };
        // A body that broke off is why its creation stopped.
        if let Some(Err(error)) = sent {
            return Err(error);
        }
        created
    } else {
        let JsonBody(request) = JsonBody::<CreateConversation>::from_request(body, &()).await?;
        creating(request, None).await
    }?
    .map_err(attached_devices::refused)?;
    let (status, record) = match creation {
        Creation::Created(record) => (StatusCode::CREATED, record),
        Creation::Existing(record) => (StatusCode::OK, record),
        Creation::Unavailable => return Err(id_unavailable()),
        Creation::DeviceUnknown => return Err(attached_devices::refused(ChangeRefusal::DeviceNotFound)),
    };
    let (conversation, metadata) = state
        .shards
        .of(&user)
        .call(move |core, _| async move {
            let conversation = core.conversation_summary(record.clone()).await?;
            Ok::<_, jush_core_store::StorageError>((conversation, core.conversation_metadata(record).await?))
        })
        .await??;
    Ok((status, Json(CreatedConversation { conversation, metadata, first_message })))
}

/// The refusal of an id another conversation holds or a Fork reserved.
pub fn id_unavailable() -> ApiError {
    ApiError::new(StatusCode::CONFLICT, ErrorCode::IdUnavailable, "Conversation id is unavailable")
}

/// The most a line of a history holds, a block's JSON. A line is held whole
/// until it is read, so it has a bound; a block names its media and holds
/// none of their bytes, so none comes near this one.
const HISTORY_LINE_LIMIT: usize = 25 * 1024 * 1024;

/// About how much of a history one save writes. A batch is held until it is
/// saved, so a history of any length takes about this much at a time, while
/// the saves of a long one stay few.
const HISTORY_BATCH_BYTES: usize = 8 * 1024 * 1024;

/// Whether `request`'s body is newline-delimited JSON: a creation with its
/// history.
fn carries_lines(request: &Request) -> bool {
    request
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|essence| essence.trim().eq_ignore_ascii_case("application/x-ndjson"))
}

/// Reads the blocks of a history a line at a time and hands them to the
/// creation in batches of about [`HISTORY_BATCH_BYTES`], then its end; it
/// stops once the creation no longer listens, as after it refused a block.
/// A line that is no block is the creation's to refuse; a body that breaks
/// off sends no end, so the creation stops, and answers why.
async fn send_history(
    mut lines: Lines,
    sender: mpsc::Sender<Result<HistoryPart, String>>,
) -> Result<(), ApiError> {
    let mut batch = Vec::new();
    let mut bytes = 0;
    let mut position = 0;
    while let Some(line) = lines.next().await? {
        position += 1;
        match serde_json::from_slice::<Block>(&line) {
            Ok(block) => {
                bytes += line.len();
                batch.push(block);
            }
            Err(error) => {
                let _ = sender.send(Err(format!("Block {position} of the history: {error}"))).await;
                return Ok(());
            }
        }
        if bytes >= HISTORY_BATCH_BYTES {
            if sender.send(Ok(HistoryPart::Blocks(std::mem::take(&mut batch)))).await.is_err() {
                return Ok(());
            }
            bytes = 0;
        }
    }
    if !batch.is_empty() && sender.send(Ok(HistoryPart::Blocks(batch))).await.is_err() {
        return Ok(());
    }
    let _ = sender.send(Ok(HistoryPart::Ended)).await;
    Ok(())
}

/// `GET /conversations/:id/attachments/:attachment/file`: whether the file the
/// attachment was uploaded from is there to open in the Files window in its
/// copy's place, asked once each time the page opens a card of the attachment.
///
/// It answers 204 while the file is a regular file on the conversation's
/// primary device, and that device is the device the attachment was uploaded
/// from; no byte of the file is read. It answers 404 `not_found` for an
/// attachment the conversation does not have or that names no file, for a
/// file that is not there, and while the conversation runs on another device. It
/// is a look, admitted as a user stream is (`look_at_device_on`): a stopped device
/// answers 409 `device_stopped` and is not started, and an offline device answers
/// as it does for any look.
pub(crate) async fn attachment_file(
    State(state): State<Api>,
    Principal(user): Principal,
    Path((id, attachment)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let services = &state.services;
    let record = owned(services, &user, &id).await?;
    let no_file = || {
        ApiError::new(
            StatusCode::NOT_FOUND,
            ErrorCode::NotFound,
            format!("The file attachment {attachment} was uploaded from is not on the conversation's device"),
        )
    };
    let number: AttachmentNumber = attachment.parse().map_err(|_| no_file())?;
    let row = services.vault.stores().store_of(&user).await?.databases()
        .read(&record.id, move |connection| conversation_attachments::read(connection, number))
        .await
        .map_err(ApiError::conversation_unreadable)?
        .flatten()
        .ok_or_else(no_file)?;
    let source = row.source.clone().ok_or_else(no_file)?;
    let conversation = record.id;
    let found = state
        .shards
        .of(&user)
        .call(move |core, cancel| async move {
            core
                .device_core()
                .look_at_device_on(&conversation, &source.device, &cancel, async |device| {
                    // A read of no bytes opens the file, as a `HEAD` of
                    // `fs/raw` does; a path that is no regular file fails it.
                    let empty = ByteRange { offset: 0, length: Some(0) };
                    device.device.read_pipe(&source.path, empty).await.ok().map(|_: OpenedRead| ())
                })
                .await
                .map_err(ApiError::from)
        })
        .await??;
    found.flatten().ok_or_else(no_file)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `PATCH /conversations/:id`: each field applied on its own. All applied
/// answers 200 with the conversation and each field's result; a patch of one
/// field that is refused answers that field's status and code; any other
/// refusal among several fields answers 207.
pub(crate) async fn patch(
    State(state): State<Api>,
    CallerOf(caller): CallerOf,
    Path(id): Path<String>,
    JsonBody(patch): JsonBody<ConversationPatch>,
) -> Result<(StatusCode, Json<ConversationUpdate>), ApiError> {
    if let Some(scope) = caller.scope() {
        crate::page::patch(scope, &patch)?;
    }
    let user = caller.principal().clone();
    let id = ConversationId::try_from(id).map_err(|_| not_found())?;
    // To a program, an id it names is a device; its page chooses among those
    // the core has.
    let named = patch.target.as_ref().filter(|_| caller.scope().is_none()).map(|target| target.device.clone());
    let mut update = state
        .shards
        .of(&user)
        .call(move |core, _| async move {
            if let Some(device) = named {
                core.ensure_device(device, NewDevice::default()).await?;
            }
            core.apply_patch(&id, patch).await
        })
        .await??
        .ok_or_else(not_found)?;
    if let Some(scope) = caller.scope() {
        scope.hide(&mut update.metadata);
        scope.hide_tabs(&mut update.conversation, &state.services);
    }
    let failures: Vec<&FieldResult> = update
        .results
        .iter()
        .filter(|result| matches!(result, FieldResult::Failed { .. }))
        .collect();
    if let (
        [
            FieldResult::Failed {
                code,
                message,
                http_status,
                ..
            },
        ],
        1,
    ) = (failures.as_slice(), update.results.len())
    {
        let status =
            StatusCode::from_u16(*http_status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        return Err(ApiError::new(status, *code, message.clone()));
    }
    let status = if failures.is_empty() {
        StatusCode::OK
    } else {
        StatusCode::MULTI_STATUS
    };
    Ok((status, Json(update)))
}

/// `POST /conversations/:id/release`: has the conversation's devices let go
/// of it, 204: they close its browser and delete its scratch files. It keeps
/// its history, and holds its devices again with its next work. One whose
/// work runs refuses with 409 `turn_in_flight`.
pub(crate) async fn release(
    State(state): State<Api>,
    Principal(user): Principal,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let id = ConversationId::try_from(id).map_err(|_| not_found())?;
    state
        .shards
        .of(&user)
        .call(move |core, _| async move { core.release(&id).await })
        .await?
        .map_err(attached_devices::refused)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /conversations/:id`: deletes the conversation, 204. Nothing
/// refuses it: its work stops first. A conversation the caller
/// does not have, one whose deletion has begun included, answers 404.
pub(crate) async fn delete(
    State(state): State<Api>,
    Principal(user): Principal,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let id = ConversationId::try_from(id).map_err(|_| not_found())?;
    let deleted = state
        .shards
        .of(&user)
        .call(move |core, _| async move { core.delete_conversation(&id).await })
        .await??;
    if deleted {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(not_found())
    }
}

/// `GET /conversations/:id`: the conversation as the list has it, its
/// metadata with its entity tag and its agents at their version. It answers
/// from the live tree or, with none, from the store, and wakes no device.
pub(crate) async fn detail(
    State(state): State<Api>,
    CallerOf(caller): CallerOf,
    Path(id): Path<String>,
) -> Result<Json<ConversationDetail>, ApiError> {
    let user = caller.principal().clone();
    let record = owned(&state.services, &user, &id).await?;
    let scope = caller.scope().cloned();
    let detail = state
        .shards
        .of(&user)
        .call(move |core, _| async move {
            let id = record.id.clone();
            let mut conversation = core.conversation_summary(record.clone()).await?;
            let mut metadata = core.conversation_metadata(record).await?;
            if let Some(scope) = &scope {
                scope.hide(&mut metadata);
                scope.hide_tabs(&mut conversation, core.services());
            }
            let (agents, entries) = core.conversation_agents(&id).await.map_err(agents_unread)?;
            Ok::<_, ApiError>(ConversationDetail {
                conversation,
                metadata_tag: etag_of(&metadata),
                metadata,
                agents,
                entries,
            })
        })
        .await??;
    Ok(Json(detail))
}

/// The refusal of a read of a conversation's agents.
pub fn agents_unread(error: AgentsError) -> ApiError {
    match error {
        AgentsError::Device(error) => ApiError::from(error),
        AgentsError::Unreadable(error) => {
            ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, ErrorCode::ConversationUnreadable, error.to_string())
        }
    }
}

/// `POST /conversations/:id/agents/:node/messages { id?, text }`: hands the
/// subagent `node` the message, which it takes once however often it is sent,
/// and answers its id.
pub(crate) async fn message_subagent(
    State(state): State<Api>,
    Principal(user): Principal,
    Path((id, node)): Path<(String, String)>,
    JsonBody(message): JsonBody<SubagentMessage>,
) -> Result<Json<SubagentMessageAnswer>, ApiError> {
    let record = owned(&state.services, &user, &id).await?;
    let no_subagent = || ApiError::new(StatusCode::NOT_FOUND, ErrorCode::NotFound, "No such subagent");
    let node = NodeId::try_from(node).map_err(|_| no_subagent())?;
    let answered = state
        .shards
        .of(&user)
        .call(move |core, _| async move { core.message_subagent(&record.id, &node, message).await })
        .await?;
    let refusal = match answered {
        Ok(answer) => return Ok(Json(answer)),
        Err(refusal) => refusal,
    };
    let reason = refusal.to_string();
    Err(match refusal {
        SubagentMessageRefusal::NoSubagent => no_subagent(),
        // The main agent is no subagent; its messages go to the conversation.
        SubagentMessageRefusal::MainAgent => {
            ApiError::new(StatusCode::NOT_FOUND, ErrorCode::NotFound, "The main agent takes messages as the conversation's")
        }
        SubagentMessageRefusal::Refused(reason) => ApiError::new(StatusCode::CONFLICT, ErrorCode::SendFailed, reason),
        SubagentMessageRefusal::RunRefused(reason) => ApiError::new(StatusCode::CONFLICT, ErrorCode::RunRefused, reason),
        SubagentMessageRefusal::Conversation(ErrorCode::ConversationNotFound, _) => not_found(),
        SubagentMessageRefusal::Conversation(code, message) => ApiError::new(StatusCode::CONFLICT, code, message),
        SubagentMessageRefusal::Failed(_) => {
            ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, ErrorCode::InternalError, reason)
        }
        SubagentMessageRefusal::Closing => {
            ApiError::new(StatusCode::SERVICE_UNAVAILABLE, ErrorCode::BackendClosing, reason)
        }
    })
}

/// `POST /conversations/:id/fork { id, blockId | beforeTurn }`: the
/// conversation `id` with this conversation's history through the assistant
/// text `blockId` or before the turn `beforeTurn`, 201; the same attempt
/// again, 200.
pub(crate) async fn fork(
    State(state): State<Api>,
    CallerOf(caller): CallerOf,
    Path(source): Path<String>,
    JsonBody(request): JsonBody<ForkRequest>,
) -> Result<(StatusCode, Json<ForkAnswer>), ApiError> {
    let user = caller.principal().clone();
    let source = ConversationId::try_from(source).map_err(|_| not_found())?;
    let id = request.id.clone();
    let point = fork_point(request);
    let (forked, mut conversation, mut metadata) = state
        .shards
        .of(&user)
        .call(move |core, _| async move {
            let forked = core.fork(source, id, point).await?;
            let conversation = core.conversation_summary(forked.record.clone()).await?;
            let metadata = core.conversation_metadata(forked.record.clone()).await?;
            Ok::<_, ForkRefusal>((forked, conversation, metadata))
        })
        .await?
        .map_err(fork_refused)?;
    // The fork carries the source's settings, which a program's page reads
    // none of.
    if let Some(scope) = caller.scope() {
        scope.hide(&mut metadata);
        scope.hide_tabs(&mut conversation, &state.services);
    }
    let status = if forked.created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(ForkAnswer { conversation, metadata })))
}

/// Where the fork `request` asks for ends.
pub fn fork_point(request: ForkRequest) -> ForkPoint {
    // The body's check let one of the two through.
    match (request.block_id, request.before_turn) {
        (Some(block), _) => ForkPoint::Through(block),
        (None, Some(turn)) => ForkPoint::Before(turn),
        (None, None) => unreachable!("a fork's body names one end"),
    }
}

pub fn fork_refused(refusal: ForkRefusal) -> ApiError {
    let message = refusal.to_string();
    match refusal {
        ForkRefusal::SourceNotFound => not_found(),
        ForkRefusal::Conflict => {
            ApiError::new(StatusCode::CONFLICT, ErrorCode::ForkConflict, message)
        }
        ForkRefusal::Unavailable => {
            ApiError::new(StatusCode::CONFLICT, ErrorCode::IdUnavailable, message)
        }
        ForkRefusal::Target(_) => ApiError::new(
            StatusCode::BAD_REQUEST,
            ErrorCode::InvalidForkTarget,
            message,
        ),
        ForkRefusal::Storage(error) => error.into(),
        ForkRefusal::Failed(_) | ForkRefusal::Plugin(_) => ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorCode::InternalError,
            message,
        ),
    }
}

/// The lane of the conversation `id` of `caller`, which its core serves until
/// the lane ends.
pub(crate) async fn open_lane(state: &Api, caller: Arc<dyn Caller>, id: &str) -> Result<Opened, ApiError> {
    let user = caller.principal().clone();
    let record = owned(&state.services, &user, id).await?;
    let conversation = record.id.clone();
    let shards = state.shards.clone();
    Ok(Opened {
        conversation: Some(conversation),
        ..Opened::new(move |lane, reader| async move {
            // A core that is closing takes no lane: it drops, and the
            // connection closes as the backend does.
            let _ = shards
                .of(&user)
                .adopt(move |core| {
                    let side = caller.lane_side(&core, &record.id);
                    core.serve_conversation_lane(record, lane, reader, side)
                })
                .await;
        })
    })
}
