//! A conversation's credential request route: the user's answer to one of
//! its requests, in the user's shard; its metadata carries the requests.
//!
//! An archived conversation refuses an answer.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use jush_backend_credential_requests::{AnswerError, answer as answer_request};
use jush_backend_database::credential_requests::AnswerProblem;
use jush_web_api_protocol::credential_requests::{CredentialRequestAnswer, CredentialRequestId};
use jush_web_api_protocol::error::ErrorCode;

use super::AppState;
use super::body::JsonBody;
use super::conversations::owned;
use super::error::ApiError;
use super::gate::AuthUser;

/// `POST /conversations/:id/credential-requests/:request`.
pub(super) async fn answer(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path((id, request)): Path<(String, String)>,
    body: Result<JsonBody<CredentialRequestAnswer>, ApiError>,
) -> Result<StatusCode, ApiError> {
    let record = owned(&state.services, &user.id, &id).await?;
    let JsonBody(answer) = body?;
    let request = CredentialRequestId::try_from(request).map_err(|_| refused(AnswerError::NotFound))?;
    let conversation = record.id;
    state
        .shards
        .of(&user.id)
        .call(move |shard, _| async move {
            answer_request(shard.credential_request_shard(), &conversation, request, answer).await
        })
        .await?
        .map_err(refused)?;
    Ok(StatusCode::NO_CONTENT)
}

fn refused(error: AnswerError) -> ApiError {
    let message = error.to_string();
    match error {
        AnswerError::Archived => ApiError::new(
            StatusCode::CONFLICT,
            ErrorCode::ConversationArchived,
            message,
        ),
        AnswerError::NotFound => ApiError::new(
            StatusCode::NOT_FOUND,
            ErrorCode::CredentialRequestNotFound,
            message,
        ),
        // The field the page words the refusal with, under the form.
        AnswerError::InvalidAnswer(problem) => {
            let refusal = ApiError::new(StatusCode::BAD_REQUEST, ErrorCode::InvalidAnswer, message);
            match problem {
                AnswerProblem::ValueMissing { label } => refusal.with_param("field", label),
                AnswerProblem::UnknownField { .. } => refusal,
            }
        }
        AnswerError::FieldsDiffer(_) => ApiError::new(
            StatusCode::CONFLICT,
            ErrorCode::CredentialFieldsDiffer,
            message,
        ),
        AnswerError::Storage(error) => error.into(),
    }
}
