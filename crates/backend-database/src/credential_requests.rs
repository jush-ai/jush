//! A conversation's credential requests: an agent asks the user to save a
//! credential, and its command waits for the answer.
//!
//! A request is gone once the user answers or declines it, once its command
//! stops waiting, or once its conversation is archived. Each change reads and
//! writes in one transaction.

use std::collections::BTreeMap;

use jush_shared_types::Timestamp;
use jush_web_api_protocol::credential_requests::CredentialRequestId;
use jush_web_api_protocol::credentials::{CredentialField, Keep};
use jush_web_api_protocol::ids::{ConversationId, UserId};
use garde::Validate;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use super::StorageError;
use super::columns::{decode, json, to_json};
use super::control::ControlService;
use super::credentials::{
    self, CredentialSeal, NewCredential, StoredCredential, values_of,
};
use super::drafts::archived;

const REQUESTS: &str = "credential_requests";

const REQUEST_COLUMNS: &str = "id, conversation_id, name, ask";

/// What a credential request asks for beside the name, as its `ask` column
/// holds it: credential request format 1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CredentialAsk {
    /// Why the agent asks; empty for no reason.
    #[garde(skip)]
    pub reason: String,
    #[garde(length(min = 1), dive)]
    pub fields: Vec<CredentialField>,
    /// How long the credential is kept once saved, as the agent decided.
    #[garde(skip)]
    pub keep: Keep,
}

/// A credential request as it is stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredRequest {
    pub id: CredentialRequestId,
    pub conversation: ConversationId,
    /// The credential's name.
    pub name: String,
    pub ask: CredentialAsk,
}

/// Why an answer changed nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnswerRefusal {
    /// The conversation is archived.
    Archived,
    /// No request of that id in the conversation.
    NotFound,
    /// The values do not fit the request's fields.
    InvalidAnswer(AnswerProblem),
    /// A credential of the requested name is saved with other fields, as
    /// the words for the user say.
    FieldsDiffer(String),
}

/// What answering a credential request saved, with the other conversations
/// whose credential requests of its name wait, whose renewal follows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answered {
    pub credential: StoredCredential,
    /// How long it is kept: the request's keep.
    pub keep: Keep,
    pub others: Vec<ConversationId>,
}

/// A request as a page lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub request: StoredRequest,
    /// Whether the user has a credential of its name, whatever its case,
    /// whose values it asks anew.
    pub renewal: bool,
}

/// What asking for a credential found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asked {
    /// The request waits for the user.
    Waiting,
    /// A credential of the name is saved with these other fields.
    FieldsDiffer(Vec<CredentialField>),
}

/// What an agent's save of a credential from its values did.
#[derive(Debug)]
pub enum SavedByAgent {
    /// The credential, new or with new values.
    Saved(Answered),
    /// A credential of the name is saved with these other fields.
    FieldsDiffer(Vec<CredentialField>),
    /// The values do not fit the fields.
    Unfit(AnswerProblem),
}

/// What a read of a credential's field found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialRead {
    /// The field's value; the credential's last use is now.
    Value(String),
    /// The user has no credential of that name.
    NoCredential,
    /// The credential has no field of that name, but these.
    NoField(Vec<CredentialField>),
    /// The field has no value yet: the user fills it in Settings.
    Missing,
}

impl ControlService {
    /// The conversation's credential requests, oldest first, each with
    /// whether it renews a saved credential.
    pub async fn credential_requests(
        &self,
        conversation: ConversationId,
    ) -> Result<Vec<Listed>, StorageError> {
        self.call(move |connection, _| {
            let requests = connection
                .prepare_cached(&format!(
                    "SELECT {REQUEST_COLUMNS} FROM credential_requests
                     WHERE conversation_id = ?1 ORDER BY created_at, rowid"
                ))?
                .query_map([conversation.as_str()], |row| Ok(request_row(row)))?
                .map(|row| row?)
                .collect::<Result<Vec<_>, StorageError>>()?;
            if requests.is_empty() {
                return Ok(Vec::new());
            }
            let owner = owner_of(connection, &conversation)?;
            requests
                .into_iter()
                .map(|request| {
                    let renewal = credentials::named(connection, &owner, &request.name)?.is_some();
                    Ok(Listed { request, renewal })
                })
                .collect()
        })
        .await
    }

    /// Forgets the credential request `request`, which the user declined.
    pub async fn decline_credential(
        &self,
        conversation: ConversationId,
        request: CredentialRequestId,
    ) -> Result<Result<(), AnswerRefusal>, StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            if let Err(refusal) = waiting(&transaction, &conversation, &request)? {
                return Ok(Err(refusal));
            }
            transaction.execute("DELETE FROM credential_requests WHERE id = ?1", [request.as_str()])?;
            transaction.commit()?;
            Ok(Ok(()))
        })
        .await
    }

    /// Records a credential request of an agent of the conversation as `id`,
    /// unless the user has a credential of the name with other fields.
    pub async fn ask_credential(
        &self,
        conversation: ConversationId,
        id: CredentialRequestId,
        name: String,
        ask: CredentialAsk,
    ) -> Result<Asked, StorageError> {
        self.call(move |connection, now| {
            let transaction = connection.transaction()?;
            let owner = owner_of(&transaction, &conversation)?;
            if let Some(saved) = credentials::named(&transaction, &owner, &name)?
                && !saved.same_fields(&ask.fields)
            {
                return Ok(Asked::FieldsDiffer(saved.fields));
            }
            transaction.execute(
                "INSERT INTO credential_requests (id, conversation_id, name, ask, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id.as_str(), conversation.as_str(), name, to_json(&ask), now.as_millisecond()],
            )?;
            transaction.commit()?;
            Ok(Asked::Waiting)
        })
        .await
    }

    /// Answers the credential request `request` with `values`, kept as the
    /// request's `keep` says, in one transaction.
    ///
    /// It saves a new credential of the request's name, or new values of the saved
    /// one with the same fields, and forgets the request, whose agent waits for
    /// the answer.
    pub async fn answer_credential(
        &self,
        conversation: ConversationId,
        request: CredentialRequestId,
        values: BTreeMap<String, String>,
        seal: std::sync::Arc<dyn CredentialSeal>,
    ) -> Result<Result<Answered, AnswerRefusal>, StorageError> {
        self.call(move |connection, now| {
            let transaction = connection.transaction()?;
            let stored = match waiting(&transaction, &conversation, &request)? {
                Ok(stored) => stored,
                Err(refusal) => return Ok(Err(refusal)),
            };
            if let Err(problem) = fitting(&stored.ask.fields, &values) {
                return Ok(Err(AnswerRefusal::InvalidAnswer(problem)));
            }
            let name = &stored.name;
            let answered = match store(&transaction, &conversation, name, &stored.ask, values, now, &*seal)? {
                Ok(answered) => answered,
                Err(_) => {
                    return Ok(Err(AnswerRefusal::FieldsDiffer(format!(
                        "\u{201c}{name}\u{201d} already has other fields; answer with the same fields or choose another name."
                    ))));
                }
            };
            transaction.execute("DELETE FROM credential_requests WHERE id = ?1", [request.as_str()])?;
            transaction.commit()?;
            Ok(Ok(answered))
        })
        .await
    }

    /// Saves the credential `name` an agent of the conversation gave
    /// `values` for, or new values of the saved one of that name with the
    /// same fields, kept as `ask` says, in one transaction.
    pub async fn save_credential(
        &self,
        conversation: ConversationId,
        name: String,
        ask: CredentialAsk,
        values: BTreeMap<String, String>,
        seal: std::sync::Arc<dyn CredentialSeal>,
    ) -> Result<SavedByAgent, StorageError> {
        self.call(move |connection, now| {
            if let Err(problem) = fitting(&ask.fields, &values) {
                return Ok(SavedByAgent::Unfit(problem));
            }
            let transaction = connection.transaction()?;
            Ok(match store(&transaction, &conversation, &name, &ask, values, now, &*seal)? {
                Ok(answered) => {
                    transaction.commit()?;
                    SavedByAgent::Saved(answered)
                }
                Err(fields) => SavedByAgent::FieldsDiffer(fields),
            })
        })
        .await
    }

    /// Forgets the credential request `request`, whose command no longer
    /// waits for it. Answers whether it was there.
    pub async fn withdraw_credential_request(
        &self,
        request: CredentialRequestId,
    ) -> Result<bool, StorageError> {
        self.call(move |connection, _| {
            let removed = connection.execute("DELETE FROM credential_requests WHERE id = ?1", [request.as_str()])?;
            Ok(removed > 0)
        })
        .await
    }

    /// Forgets every credential request, as the backend starts: the
    /// commands that waited for them ended with the run before.
    pub async fn withdraw_credential_requests(&self) -> Result<(), StorageError> {
        self.call(move |connection, _| {
            connection.execute("DELETE FROM credential_requests", [])?;
            Ok(())
        })
        .await
    }

    /// The field `field` of the user's credential `name`, for an agent of
    /// the conversation.
    ///
    /// Its value, read now as the credential's last use.
    pub async fn read_credential(
        &self,
        conversation: ConversationId,
        name: String,
        field: String,
        seal: std::sync::Arc<dyn CredentialSeal>,
    ) -> Result<CredentialRead, StorageError> {
        self.call(move |connection, now| {
            let transaction = connection.transaction()?;
            let owner = owner_of(&transaction, &conversation)?;
            let Some(stored) = credentials::named(&transaction, &owner, &name)? else {
                return Ok(CredentialRead::NoCredential);
            };
            if !stored.fields.iter().any(|known| known.name == field) {
                return Ok(CredentialRead::NoField(stored.fields));
            }
            let mut values = values_of(&transaction, &stored, &*seal)?;
            let Some(value) = values.remove(&field) else {
                return Ok(CredentialRead::Missing);
            };
            transaction.execute(
                "UPDATE user_credentials SET last_used_at = ?2 WHERE id = ?1",
                params![stored.id.as_str(), now.as_millisecond()],
            )?;
            transaction.commit()?;
            Ok(CredentialRead::Value(value))
        })
        .await
    }
}

/// The waiting request `request` of the conversation, or why there is none
/// to answer.
fn waiting(
    connection: &Connection,
    conversation: &ConversationId,
    request: &CredentialRequestId,
) -> Result<Result<StoredRequest, AnswerRefusal>, StorageError> {
    if archived(connection, conversation)? {
        return Ok(Err(AnswerRefusal::Archived));
    }
    let stored = connection
        .query_row(
            &format!("SELECT {REQUEST_COLUMNS} FROM credential_requests WHERE id = ?1 AND conversation_id = ?2"),
            params![request.as_str(), conversation.as_str()],
            |row| Ok(request_row(row)),
        )
        .optional()?
        .transpose()?;
    Ok(stored.ok_or(AnswerRefusal::NotFound))
}

/// The user who owns the conversation.
fn owner_of(connection: &Connection, conversation: &ConversationId) -> Result<UserId, StorageError> {
    let owner: String = connection.query_row(
        "SELECT user_id FROM conversations WHERE id = ?1",
        [conversation.as_str()],
        |row| row.get(0),
    )?;
    decode("conversations", "user_id", UserId::try_from(owner))
}

/// Why an answer does not fit its request: its English is the refusal's
/// message, and the field it names is the value the page words it with.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AnswerProblem {
    /// The field labelled `label` has no value.
    #[error("Enter a value for \u{201c}{label}\u{201d}.")]
    ValueMissing { label: String },
    /// The answer has a value for `name`, which the request does not ask.
    #[error("The request has no field \u{201c}{name}\u{201d}.")]
    UnknownField { name: String },
}

/// Saves the credential `name` with `values`, or new values of the saved one
/// of that name, kept as `ask` says. A saved one with other fields is left
/// as it is, and its fields answered.
fn store(
    connection: &Connection,
    conversation: &ConversationId,
    name: &str,
    ask: &CredentialAsk,
    values: BTreeMap<String, String>,
    now: Timestamp,
    seal: &dyn CredentialSeal,
) -> Result<Result<Answered, Vec<CredentialField>>, StorageError> {
    let owner = owner_of(connection, conversation)?;
    let keep_until = credentials::keep_until(now, ask.keep)?;
    let id = match credentials::named(connection, &owner, name)? {
        Some(saved) if !saved.same_fields(&ask.fields) => return Ok(Err(saved.fields)),
        Some(saved) => {
            credentials::renew(connection, &saved, &values, keep_until, now, seal)?;
            saved.id
        }
        None => credentials::insert(
            connection,
            &owner,
            &NewCredential {
                name: name.to_owned(),
                note: ask.reason.clone(),
                fields: ask.fields.clone(),
                values,
                keep_until,
            },
            now,
            seal,
        )?,
    };
    let credential = credentials::by_id(connection, &owner, &id)?.expect("the credential was just written");
    let others = credentials::waiting_for(connection, &owner, &[name])?;
    Ok(Ok(Answered {
        credential,
        keep: ask.keep,
        others: others.into_iter().collect(),
    }))
}

/// Whether `values` holds a value for each of `fields`
/// and nothing else.
fn fitting(
    fields: &[CredentialField],
    values: &BTreeMap<String, String>,
) -> Result<(), AnswerProblem> {
    for field in fields {
        if !values.contains_key(&field.name) {
            return Err(AnswerProblem::ValueMissing { label: field.label.as_str().to_owned() });
        }
    }
    if let Some(other) = values
        .keys()
        .find(|name| !fields.iter().any(|field| &field.name == *name))
    {
        return Err(AnswerProblem::UnknownField { name: other.clone() });
    }
    Ok(())
}

fn request_row(row: &Row<'_>) -> Result<StoredRequest, StorageError> {
    Ok(StoredRequest {
        id: decode(
            REQUESTS,
            "id",
            CredentialRequestId::try_from(row.get::<_, String>("id")?),
        )?,
        conversation: decode(
            REQUESTS,
            "conversation_id",
            ConversationId::try_from(row.get::<_, String>("conversation_id")?.as_str()),
        )?,
        name: row.get("name")?,
        ask: json(REQUESTS, "ask", &row.get::<_, String>("ask")?)?,
    })
}
