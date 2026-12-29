//! `/api/conversations`, the user's list of conversations: listing it,
//! making and forking a conversation, changing its fields one patch at a
//! time or in a batch, acknowledging its output, deleting it, and the app's
//! Search.
//!
//! A conversation the caller does not have answers like a missing one. An
//! archived one is read: the core's routes that would use its devices or
//! change it answer 409 `conversation_archived` ([`refuse_archived`]), which
//! the core, knowing no archive, does not refuse itself.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use jush_backend_product_store::conversations::ReadStatus;
use jush_backend_user_shard::list::conversations::{Made, apply_patch, create as make, fork as make_fork};
use jush_backend_user_shard::list::search::search as find;
use jush_backend_user_shard::list::{ConversationList, ListRefusal, listed_conversation, listed_conversations};
use jush_backend_user_shard::services::Services;
use jush_core_api::body::JsonBody;
use jush_core_api::caller::Principal;
use jush_core_api::conversations::{agents_unread, fork_point, fork_refused, id_unavailable, not_found, owned};
use jush_core_api::error::ApiError;
use jush_core_api::query::QueryParams;
use jush_core_store::{StorageError, tree};
use jush_core_sync::{Part, etag_of};
use jush_web_api_protocol::conversations::ForkRequest;
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::ids::{ConversationId, UserId};
use jush_web_api_protocol::listed::{
    CreateListedConversation, CreatedListedConversation, ListedBatch, ListedBatchAnswer, ListedBatchResult,
    ListedConversations, ListedConversationsQuery, ListedDetail, ListedFieldResult, ListedFork, ListedPatch, ListedUpdate,
    ReadRequest,
};
use jush_web_api_protocol::search::{SearchQuery, SearchResults};

use super::AppState;

/// `GET /conversations?archived=`: the caller's conversations that are
/// archived, the last archived first, or that are not, in sidebar order.
pub(super) async fn list(
    State(state): State<AppState>,
    Principal(user): Principal,
    QueryParams(query): QueryParams<ListedConversationsQuery>,
) -> Result<Json<ListedConversations>, ApiError> {
    let archived = query.archived.0;
    let conversations = state
        .api
        .shards
        .of(&user)
        .call(move |core, _| async move { listed_conversations(&core, Some(archived)).await })
        .await??;
    Ok(Json(ListedConversations { conversations }))
}

/// `POST /conversations { id, ... }`: creates a conversation.
///
/// - A new conversation with what the request names answers 201.
/// - The caller's conversation of that id again applies nothing and answers
///   200.
/// - A first message the request carries is admitted once the conversation
///   exists, and the answer says whether it was taken or why not; the
///   conversation exists either way, and a request sent again takes the
///   message once.
/// - A Fork reserving the id answers 409 `id_unavailable`.
///
/// A part of the request that is refused answers its own status and code, and
/// nothing is created. Both successes answer the conversation.
pub(super) async fn create(
    State(state): State<AppState>,
    Principal(user): Principal,
    JsonBody(request): JsonBody<CreateListedConversation>,
) -> Result<(StatusCode, Json<CreatedListedConversation>), ApiError> {
    let made = state
        .api
        .shards
        .of(&user)
        .call(move |core, _| async move { make(&core, request).await })
        .await?
        .map_err(refused)?;
    match made {
        Made::New(created) => Ok((StatusCode::CREATED, Json(created))),
        Made::There(created) => Ok((StatusCode::OK, Json(created))),
        Made::Unavailable => Err(id_unavailable()),
    }
}

/// `GET /conversations/:id`: the conversation as the sidebar lists it, its
/// metadata with its entity tag, its suggested replies and its agents at
/// their version. It answers from the live tree or, with none, from the
/// store, and wakes no device.
pub(super) async fn detail(
    State(state): State<AppState>,
    Principal(user): Principal,
    Path(id): Path<String>,
) -> Result<Json<ListedDetail>, ApiError> {
    let record = owned(&state.services, &user, &id).await?;
    let detail = state
        .api
        .shards
        .of(&user)
        .call(move |core, _| async move {
            let id = record.id.clone();
            let conversation = listed_conversation(&core, &id).await?.ok_or_else(not_found)?;
            let metadata = core.conversation_metadata(record).await?;
            let suggested_replies = ConversationList::of(&core).store().suggested_replies(id.clone()).await?;
            let (agents, entries) = core.conversation_agents(&id).await.map_err(agents_unread)?;
            Ok::<_, ApiError>(ListedDetail {
                conversation,
                metadata_tag: etag_of(&metadata),
                metadata,
                suggested_replies,
                agents,
                entries,
            })
        })
        .await??;
    Ok(Json(detail))
}

/// `PATCH /conversations/:id`: each field applied on its own, the archive
/// first. All applied answers 200 with the conversation and each field's
/// result; a patch of one field that is refused answers that field's status
/// and code; any other refusal among several fields answers 207.
pub(super) async fn patch(
    State(state): State<AppState>,
    Principal(user): Principal,
    Path(id): Path<String>,
    JsonBody(patch): JsonBody<ListedPatch>,
) -> Result<(StatusCode, Json<ListedUpdate>), ApiError> {
    let id = ConversationId::try_from(id).map_err(|_| not_found())?;
    let update = state
        .api
        .shards
        .of(&user)
        .call(move |core, _| async move { apply_patch(&core, &id, patch).await })
        .await??
        .ok_or_else(not_found)?;
    if let [ListedFieldResult::Failed { code, message, http_status, .. }] = update.results.as_slice() {
        let status = StatusCode::from_u16(*http_status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        return Err(ApiError::new(status, *code, message.clone()));
    }
    let failed = update.results.iter().any(|result| matches!(result, ListedFieldResult::Failed { .. }));
    let status = if failed { StatusCode::MULTI_STATUS } else { StatusCode::OK };
    Ok((status, Json(update)))
}

/// `POST /conversations/batch { items }`: patches, each answered
/// on its own, 207 always; a conversation the caller does not have is its
/// item's refusal.
pub(super) async fn batch(
    State(state): State<AppState>,
    Principal(user): Principal,
    JsonBody(ListedBatch { items }): JsonBody<ListedBatch>,
) -> Result<(StatusCode, Json<ListedBatchAnswer>), ApiError> {
    let results = state
        .api
        .shards
        .of(&user)
        .call(move |core, _| async move {
            let mut results = Vec::with_capacity(items.len());
            for item in items {
                results.push(match apply_patch(&core, &item.id, item.patch).await? {
                    Some(ListedUpdate { conversation, results, .. }) => ListedBatchResult::Updated {
                        id: item.id,
                        conversation: Box::new(conversation),
                        results,
                    },
                    None => ListedBatchResult::Refused {
                        id: item.id,
                        code: ErrorCode::ConversationNotFound,
                        message: "No such conversation".into(),
                    },
                });
            }
            Ok::<_, StorageError>(results)
        })
        .await??;
    Ok((StatusCode::MULTI_STATUS, Json(ListedBatchAnswer { results })))
}

/// `DELETE /conversations/:id`: deletes the conversation, archived or not,
/// 204. Nothing refuses it: its work stops first. A conversation the caller
/// does not have, one whose deletion has begun included, answers 404.
pub(super) async fn delete(
    State(state): State<AppState>,
    Principal(user): Principal,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let id = ConversationId::try_from(id).map_err(|_| not_found())?;
    let deleted = state
        .api
        .shards
        .of(&user)
        .call(move |core, _| async move { core.delete_conversation(&id).await })
        .await??;
    if deleted { Ok(StatusCode::NO_CONTENT) } else { Err(not_found()) }
}

/// `POST /conversations/:id/fork { id, blockId | beforeTurn }`: the
/// conversation `id` with this conversation's history through the assistant
/// text `blockId` or before the turn `beforeTurn`, 201; the same attempt
/// again, 200.
pub(super) async fn fork(
    State(state): State<AppState>,
    Principal(user): Principal,
    Path(source): Path<String>,
    JsonBody(request): JsonBody<ForkRequest>,
) -> Result<(StatusCode, Json<ListedFork>), ApiError> {
    let source = ConversationId::try_from(source).map_err(|_| not_found())?;
    let id = request.id.clone();
    let point = fork_point(request);
    let (fork, created) = state
        .api
        .shards
        .of(&user)
        .call(move |core, _| async move { make_fork(&core, source, id, point).await })
        .await?
        .map_err(fork_refused)?;
    let status = if created { StatusCode::CREATED } else { StatusCode::OK };
    Ok((status, Json(fork)))
}

/// `POST /conversations/:id/read { revision }`: acknowledges the output the
/// page showed, and what waits for the user there, 204. The read revision
/// only moves forward; a revision beyond the output and notifications answers
/// 409 `invalid_revision`. An acknowledgement that changes nothing announces
/// nothing.
pub(super) async fn read(
    State(services): State<Arc<Services>>,
    Principal(user): Principal,
    Path(id): Path<String>,
    JsonBody(ReadRequest { revision }): JsonBody<ReadRequest>,
) -> Result<StatusCode, ApiError> {
    let record = owned(&services, &user, &id).await?;
    let output = services
        .stores
        .of(&user)
        .await?
        .databases()
        .read(&record.id, tree::output_revision)
        .await
        .map_err(ApiError::conversation_unreadable)?
        .unwrap_or_default();
    let waits = record.waits.last().copied();
    let list = services.product_stores.of(&user).await?;
    match list.mark_conversation_read(record.id.clone(), output, revision, waits).await? {
        ReadStatus::Advanced => services.sync.mark(&user, Part::Conversation(record.id)),
        ReadStatus::Unchanged => {}
        ReadStatus::BeyondCurrent => return Err(ApiError::new(
            StatusCode::CONFLICT,
            ErrorCode::InvalidRevision,
            "Cannot read beyond current output",
        )),
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /search?q=&workspace=`: the caller's conversations that match. A
/// query outside its bounds answers 400 `invalid_query`.
pub(super) async fn search(
    State(state): State<AppState>,
    Principal(user): Principal,
    QueryParams(SearchQuery { q, workspace }): QueryParams<SearchQuery>,
) -> Result<Json<SearchResults>, ApiError> {
    let results = state
        .api
        .shards
        .of(&user)
        .call(move |core, _| async move { find(&core, &q, workspace.as_ref()).await })
        .await??;
    Ok(Json(SearchResults { results }))
}

/// A refusal of the list as the route's answer.
pub(super) fn refused(refusal: ListRefusal) -> ApiError {
    match refusal {
        ListRefusal::Core(refusal) => refusal.into(),
        ListRefusal::Storage(error) => error.into(),
        refusal => {
            let (code, status) = refusal.code();
            let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            ApiError::new(status, code, refusal.to_string())
        }
    }
}

/// Refuses, over the core's routes, a request that would use the devices of
/// an archived conversation of the caller's, or change it.
pub(super) async fn refuse_archived(
    State(services): State<Arc<Services>>,
    Principal(user): Principal,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    if let Some(id) = works_in(request.method(), request.uri().path()) {
        check_active(&services, &user, id, "The conversation is archived").await?;
    }
    Ok(next.run(request).await)
}

/// The conversation whose devices a request to `path` uses, or that it
/// changes; none for one that only reads what the core keeps.
fn works_in<'a>(method: &Method, path: &'a str) -> Option<&'a str> {
    let (id, rest) = path.strip_prefix("/conversations/")?.split_once('/')?;
    let mut rest = rest.split('/');
    let acts = match rest.next()? {
        "fs" | "changes" | "devices" => true,
        "side-questions" => !method.is_safe(),
        "agents" => rest.nth(1) == Some("messages"),
        "attachments" => rest.nth(1) == Some("file"),
        _ => false,
    };
    acts.then_some(id)
}

/// Refuses the conversation `id` of `user` in the words `reason` while it is
/// archived; one the user does not have is left to the route.
pub(super) async fn check_active(services: &Services, user: &UserId, id: &str, reason: &str) -> Result<(), ApiError> {
    let Ok(id) = ConversationId::try_from(id) else {
        return Ok(());
    };
    if services.product_stores.of(user).await?.archived(id).await? == Some(true) {
        return Err(ApiError::new(StatusCode::CONFLICT, ErrorCode::ConversationArchived, reason));
    }
    Ok(())
}
