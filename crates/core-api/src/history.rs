//! A conversation's history as its database holds it.
//!
//! The routes read, each of one agent, the root, a subagent or a side question,
//! named by its node:
//!
//! - one page of its transcript at a time, in light form, with the failure
//!   facts of its error blocks and the attachments its replies name, and its
//!   latest page, read from the window of its live session when it has one,
//!   with the transcript's version and the view of its live commands;
//! - a block whole;
//!
//! and where the call that started a command lies.
//!
//! No route wakes a device, and none needs a live session: a node that does not
//! run is read from its database.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use jush_core_store::tree::{self, BlockRead, Transcript};
use jush_core::conversation::{TranscriptRefusal, failure_facts};
use jush_shared_types::{Block, BlockId, CommandId, NodeId, TurnId};
use jush_web_api_protocol::conversations::{
    CommandOrigin, EndedOutput, TranscriptPage, TranscriptQuery, TurnState, WholeBlock,
};
use jush_web_api_protocol::error::ErrorCode;

use crate::api::Api;
use crate::conversations::owned;
use crate::error::ApiError;
use crate::caller::Principal;
use crate::query::QueryParams;

/// `GET /conversations/:id/agents/:node/transcript`: one page of an agent's
/// transcript. The latest page of a node a live session runs is read from its
/// window, at the session's version; any other is read from the store, at the
/// version the store holds, and no read restores a tree.
pub(crate) async fn transcript(
    State(state): State<Api>,
    Principal(user): Principal,
    Path((id, node)): Path<(String, String)>,
    QueryParams(query): QueryParams<TranscriptQuery>,
) -> Result<Json<TranscriptPage>, ApiError> {
    let services = &state.services;
    let record = owned(services, &user, &id).await?;
    let node = NodeId::try_from(node).map_err(|_| no_node())?;
    let read = state
        .shards
        .of(&user)
        .call(move |core, _| async move { core.transcript(&record.id, &node, query).await })
        .await?;
    read.map(Json).map_err(|refusal| {
        let message = refusal.to_string();
        match refusal {
            TranscriptRefusal::NoNode => no_node(),
            TranscriptRefusal::NoBlock => no_block(),
            TranscriptRefusal::Outside | TranscriptRefusal::Invalid(_) => {
                ApiError::new(StatusCode::BAD_REQUEST, ErrorCode::InvalidQuery, message)
            }
            TranscriptRefusal::Changed => ApiError::new(StatusCode::CONFLICT, ErrorCode::TranscriptChanged, message),
            TranscriptRefusal::Storage(error) => ApiError::conversation_unreadable(error),
            TranscriptRefusal::CacheChart(_) => {
                ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, ErrorCode::ConversationUnreadable, message)
            }
        }
    })
}

/// `GET /conversations/:id/agents/:node/blocks/:blockId`: a block whole, for
/// a row the page opens.
pub(crate) async fn block(
    State(state): State<Api>,
    Principal(user): Principal,
    Path((id, node, block)): Path<(String, String, String)>,
) -> Result<Json<WholeBlock>, ApiError> {
    let services = &state.services;
    let record = owned(services, &user, &id).await?;
    let block = BlockId::try_from(block).map_err(|_| no_block())?;
    let transcript = Transcript::Agent(NodeId::try_from(node).map_err(|_| no_node())?);
    let read = services.vault.stores().store_of(&user).await?.databases()
        .read(&record.id, move |connection| {
            tree::read_block(connection, &transcript, &block)
        })
        .await
        .map_err(ApiError::conversation_unreadable)?;
    let found = block_answer(read, no_node, no_block)?;
    let failures = failure_facts(&services.vault, &services.provider_registry, std::slice::from_ref(&found)).await;
    Ok(Json(WholeBlock {
        block: found,
        failures,
    }))
}

/// `GET /conversations/:id/turns/:turnId`: where the root's turn stands, by
/// the id of the message that started it.
pub(crate) async fn turn(
    State(state): State<Api>,
    Principal(user): Principal,
    Path((id, turn)): Path<(String, String)>,
) -> Result<Json<TurnState>, ApiError> {
    let record = owned(&state.services, &user, &id).await?;
    let turn = TurnId::try_from(turn).map_err(|_| no_turn())?;
    let conversation = record.id.clone();
    let found = state
        .shards
        .of(&user)
        .call(move |core, _| async move {
            core.turn_state(&conversation, &turn)
                .await
                .map_err(ApiError::conversation_unreadable)
        })
        .await??;
    found.map(Json).ok_or_else(no_turn)
}

/// A block read as its route answers it: a conversation without a database
/// yet holds no block.
pub fn block_answer(
    read: Option<BlockRead>,
    no_node: fn() -> ApiError,
    no_block: fn() -> ApiError,
) -> Result<Block, ApiError> {
    match read {
        Some(BlockRead::Block(block)) => Ok(block),
        Some(BlockRead::NoNode) => Err(no_node()),
        Some(BlockRead::NoBlock) | None => Err(no_block()),
    }
}

/// `GET /conversations/:id/commands/:commandId/output`: an ended command's
/// output as its terminal shows it.
pub(crate) async fn ended_output(
    State(state): State<Api>,
    Principal(user): Principal,
    Path((id, command)): Path<(String, String)>,
) -> Result<Json<EndedOutput>, ApiError> {
    let record = owned(&state.services, &user, &id).await?;
    let no_output = || {
        ApiError::new(
            StatusCode::NOT_FOUND,
            ErrorCode::NotFound,
            format!("No ended command {command} in this conversation"),
        )
    };
    let command_id = CommandId::try_from(command.clone()).map_err(|_| no_output())?;
    let output = state
        .shards
        .of(&user)
        .call(move |core, _| async move { core.ended_output(&record.id, &command_id).await })
        .await?
        .map_err(|error| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorCode::ConversationUnreadable,
                error.to_string(),
            )
        })?;
    output.map(Json).ok_or_else(no_output)
}

/// `GET /conversations/:id/commands/:commandId`: where the call that started
/// a command lies.
pub(crate) async fn command(
    State(state): State<Api>,
    Principal(user): Principal,
    Path((id, command)): Path<(String, String)>,
) -> Result<Json<CommandOrigin>, ApiError> {
    let services = &state.services;
    let record = owned(services, &user, &id).await?;
    let no_command = || {
        ApiError::new(
            StatusCode::NOT_FOUND,
            ErrorCode::NotFound,
            format!("No command {command} in this conversation"),
        )
    };
    let command_id = CommandId::try_from(command.clone()).map_err(|_| no_command())?;
    let wanted = command_id.clone();
    let (node, call) = services.vault.stores().store_of(&user).await?.databases()
        .read(&record.id, move |connection| tree::command_call(connection, &wanted))
        .await
        .map_err(ApiError::conversation_unreadable)?
        .flatten()
        .ok_or_else(no_command)?;
    Ok(Json(CommandOrigin {
        command_id,
        node,
        block_id: call.id,
    }))
}

fn no_node() -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        ErrorCode::NotFound,
        "No such agent in this conversation",
    )
}

fn no_block() -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        ErrorCode::BlockNotFound,
        "The transcript holds no such block",
    )
}

fn no_turn() -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        ErrorCode::TurnNotFound,
        "The conversation holds no turn of this message",
    )
}
