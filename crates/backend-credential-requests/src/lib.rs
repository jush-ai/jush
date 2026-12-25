//! An agent's credential requests: `jush credentials request` asks the user
//! to save a credential and waits for the answer, which the page sends.
//!
//! The crate holds:
//!
//! - The request a command raises, which the command waits on until the user
//!   saves the credential or declines.
//! - The user's answer, which ends that wait.
//! - The agent's save and read of a credential, which reach the user's
//!   credentials through the same store.
//!
//! What it needs of its user's shard it reaches through
//! [`CredentialRequestShard`].
//!
//! ```text
//! jush credentials request ... -> request recorded, the call waits
//!                                     | the user: Save / Decline
//!                          the credential saved, the call returns the answer
//! ```
//!
//! A request is gone once answered or declined, once its command stops
//! waiting, and once its conversation is archived; a restart withdraws every
//! one, since the commands that waited ended with the run before.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::Arc;

use jush_backend_database::StorageError;
use jush_backend_database::control::ControlService;
use jush_backend_database::credential_requests::{
    AnswerProblem, AnswerRefusal, Answered, Asked, CredentialAsk, CredentialRead, Listed,
    SavedByAgent,
};
use jush_backend_database::credentials::{CredentialSeal, StoredCredential};
use jush_backend_page_sync::{Part, Revisions, UserMarks};
use jush_device_interface::{RpcError, RpcInvocation, RpcPort};
use jush_web_api_protocol::credential_requests::{
    ConversationCredentialRequests, CredentialRequestAnswer, CredentialRequest, CredentialRequestId,
};
use jush_web_api_protocol::credentials::{CredentialField, Keep};
use jush_web_api_protocol::ids::ConversationId;
use futures_util::future::LocalBoxFuture;
use tokio::sync::oneshot;

/// What the credential requests need of their user's shard.
pub trait CredentialRequestShard {
    fn control(&self) -> &ControlService;

    /// The marks of the user's changes, which reach each of the user's
    /// pages.
    fn marks(&self) -> UserMarks;

    /// The revision of each conversation's requests.
    fn revisions(&self) -> &Revisions;

    /// Runs `task` as a task of the shard, which the shard's close waits
    /// for.
    fn spawn(&self, task: LocalBoxFuture<'static, ()>);

    /// The shard, for a task that outlives the call that starts it.
    fn this(&self) -> Rc<dyn CredentialRequestShard>;

    /// The commands that wait for the answers to their requests.
    fn waits(&self) -> &Waits;

    /// What seals and opens the values of the user's credentials.
    fn credential_seal(&self) -> Arc<dyn CredentialSeal>;

    /// The user's credentials changed: every page receives them, and the
    /// expiry looks at their times again.
    fn credentials_changed(&self);

    /// An agent of the conversation asks the user to save the credential
    /// `name` by the request `request`, which the user's browsers are
    /// notified of.
    fn asked(&self, conversation: &ConversationId, request: CredentialRequestId, name: String);
}

/// How a credential request was answered, which its waiting command
/// returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// The user saved the credential, kept as `keep` says.
    Saved {
        credential: StoredCredential,
        keep: Keep,
    },
    /// The user declined.
    Declined,
    /// The request is gone without an answer: its conversation was
    /// archived.
    Withdrawn,
}

/// The commands that wait for the answers to their requests, by request.
#[derive(Default)]
pub struct Waits(RefCell<HashMap<CredentialRequestId, Waiting>>);

struct Waiting {
    conversation: ConversationId,
    answer: oneshot::Sender<Answer>,
}

impl Waits {
    /// Answers the command of the request `request`.
    fn answer(&self, request: &CredentialRequestId, answer: Answer) {
        if let Some(waiting) = self.0.borrow_mut().remove(request) {
            // A command that stopped waiting withdraws its request itself.
            let _ = waiting.answer.send(answer);
        }
    }
}

/// A command's wait for the answer to its request, which ends its entry in
/// [`Waits`] however the command ends. When the command ends without an
/// answer, stopped or its handler dropped, the request is withdrawn, since
/// nobody waits for it.
struct Wait {
    shard: Rc<dyn CredentialRequestShard>,
    conversation: ConversationId,
    request: CredentialRequestId,
}

impl Drop for Wait {
    fn drop(&mut self) {
        if self.shard.waits().0.borrow_mut().remove(&self.request).is_none() {
            return;
        }
        let shard = self.shard.clone();
        let conversation = self.conversation.clone();
        let request = self.request.clone();
        self.shard.spawn(Box::pin(async move {
            match shard.control().withdraw_credential_request(request.clone()).await {
                Ok(true) => changed(&*shard, &conversation),
                Ok(false) => {}
                // The next start withdraws every credential request left.
                Err(error) => tracing::warn!(event = "credential_request.withdraw_failed", %request, %error, "a credential request was not withdrawn"),
            }
        }));
    }
}

/// Why a page's answer failed. The refusals are in words for the user, who
/// reads them as they are.
#[derive(Debug, thiserror::Error)]
pub enum AnswerError {
    #[error("The conversation is archived")]
    Archived,
    #[error("The conversation has no credential request of that id")]
    NotFound,
    #[error("{0}")]
    InvalidAnswer(AnswerProblem),
    #[error("{0}")]
    FieldsDiffer(String),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

impl From<AnswerRefusal> for AnswerError {
    fn from(refusal: AnswerRefusal) -> Self {
        match refusal {
            AnswerRefusal::Archived => Self::Archived,
            AnswerRefusal::NotFound => Self::NotFound,
            AnswerRefusal::InvalidAnswer(reason) => Self::InvalidAnswer(reason),
            AnswerRefusal::FieldsDiffer(reason) => Self::FieldsDiffer(reason),
        }
    }
}

fn conversation_of(invocation: &RpcInvocation) -> Result<ConversationId, RpcError> {
    ConversationId::try_from(invocation.context.conversation.as_str())
        .map_err(|_| RpcError::Failed("the call names no conversation".into()))
}

/// Asks the user for the credential `name` and waits for the answer, until
/// the call is stopped, which withdraws the request. A credential of the
/// name saved with other fields refuses the request before the user sees
/// it.
pub async fn ask_credential(
    shard: &dyn CredentialRequestShard,
    invocation: &RpcInvocation,
    name: String,
    ask: CredentialAsk,
    port: &RpcPort,
) -> Result<Answer, RpcError> {
    let caller_conversation = conversation_of(invocation)?;
    // Surface subagent credential requests on their owning root conversation so
    // the user sees and answers them on the parent page.
    let conversation = match shard
        .control()
        .subagent_conversation(caller_conversation.clone())
        .await
    {
        Ok(Some(sub)) => sub.root_conversation_id.unwrap_or(caller_conversation),
        _ => caller_conversation,
    };
    let request = CredentialRequestId::try_from(uuid::Uuid::new_v4().to_string()).expect("a UUID is not empty");
    // Waiting before the request is stored, so an answer that comes at
    // once finds its command.
    let (answer, answered) = oneshot::channel();
    shard.waits().0.borrow_mut().insert(
        request.clone(),
        Waiting {
            conversation: conversation.clone(),
            answer,
        },
    );
    let _wait = Wait {
        shard: shard.this(),
        conversation: conversation.clone(),
        request: request.clone(),
    };
    let asked = shard
        .control()
        .ask_credential(conversation.clone(), request.clone(), name.clone(), ask)
        .await
        .map_err(|error| RpcError::Failed(error.to_string()))?;
    if let Asked::FieldsDiffer(fields) = asked {
        return Err(fields_differ(&name, &fields));
    }
    changed(shard, &conversation);
    shard.asked(&conversation, request, name);
    tokio::select! {
        // The sender goes only with the answer or a withdrawal.
        answer = answered => Ok(answer.unwrap_or(Answer::Withdrawn)),
        () = port.cancelled() => Err(RpcError::Failed("the call was cancelled".into())),
    }
}

/// Saves the credential `name` from the `values` the call's agent piped,
/// kept as `ask` says, or new values of the saved one of that name, which
/// has the same fields.
pub async fn save_credential(
    shard: &dyn CredentialRequestShard,
    invocation: &RpcInvocation,
    name: String,
    ask: CredentialAsk,
    values: BTreeMap<String, String>,
) -> Result<Answered, RpcError> {
    let conversation = conversation_of(invocation)?;
    let saved = shard
        .control()
        .save_credential(conversation.clone(), name.clone(), ask, values, shard.credential_seal())
        .await
        .map_err(|error| RpcError::Failed(error.to_string()))?;
    match saved {
        SavedByAgent::Saved(answered) => {
            changed(shard, &conversation);
            for other in &answered.others {
                changed(shard, other);
            }
            shard.credentials_changed();
            Ok(answered)
        }
        SavedByAgent::FieldsDiffer(fields) => Err(fields_differ(&name, &fields)),
        SavedByAgent::Unfit(problem) => Err(RpcError::Failed(problem.to_string())),
    }
}

/// The refusal of a credential whose name is saved with other `fields`.
fn fields_differ(name: &str, fields: &[CredentialField]) -> RpcError {
    let fields = fields
        .iter()
        .map(|field| format!("{}:{}", field.name, field.kind.as_str()))
        .collect::<Vec<_>>()
        .join(", ");
    RpcError::Failed(format!(
        "\u{201c}{name}\u{201d} is saved with other fields ({fields}): use those fields, or another name"
    ))
}

/// Answers the waiting commands of the conversation's requests, which an
/// archive withdrew.
pub fn withdrawn(shard: &dyn CredentialRequestShard, conversation: &ConversationId) {
    let requests: Vec<CredentialRequestId> = shard
        .waits()
        .0
        .borrow()
        .iter()
        .filter(|(_, waiting)| waiting.conversation == *conversation)
        .map(|(request, _)| request.clone())
        .collect();
    for request in requests {
        shard.waits().answer(&request, Answer::Withdrawn);
    }
}

/// The value of the field `field` of the credential `name`, for the call's
/// agent.
pub async fn read_credential(
    shard: &dyn CredentialRequestShard,
    invocation: &RpcInvocation,
    name: String,
    field: String,
) -> Result<String, RpcError> {
    let conversation = conversation_of(invocation)?;
    let read = shard
        .control()
        .read_credential(conversation, name.clone(), field.clone(), shard.credential_seal())
        .await
        .map_err(|error| RpcError::Failed(error.to_string()))?;
    match read {
        CredentialRead::Value(value) => {
            shard.credentials_changed();
            Ok(value)
        }
        CredentialRead::NoCredential => Err(RpcError::Failed(format!(
            "\u{201c}{name}\u{201d}: the user has no credential of that name; `jush credentials list` lists them"
        ))),
        CredentialRead::Missing => Err(RpcError::Failed(format!(
            "\u{201c}{name}\u{201d}: the field \u{201c}{field}\u{201d} has no value yet; the user fills it in Settings \u{203a} Credentials"
        ))),
        CredentialRead::NoField(fields) => Err(RpcError::Failed(format!(
            "\u{201c}{name}\u{201d}: no field \u{201c}{field}\u{201d}; its fields are {}",
            fields
                .iter()
                .map(|field| field.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

/// The conversation's requests, as a page reads them, with the revision read
/// before them: a change made during the read raises the revision past it.
pub async fn read(
    shard: &dyn CredentialRequestShard,
    conversation: &ConversationId,
) -> Result<ConversationCredentialRequests, StorageError> {
    let revision = shard.revisions().of(conversation);
    let requests = shard
        .control()
        .credential_requests(conversation.clone())
        .await?
        .into_iter()
        .map(|Listed { request, renewal }| CredentialRequest {
            id: request.id,
            name: request.name,
            reason: request.ask.reason,
            fields: request.ask.fields,
            keep: request.ask.keep,
            renewal,
        })
        .collect();
    Ok(ConversationCredentialRequests { revision, requests })
}

/// Answers the request `request`: a save stores the credential for the
/// request's keep, and a decline forgets the request. Its command, which
/// waits, returns with the answer.
pub async fn answer(
    shard: &dyn CredentialRequestShard,
    conversation: &ConversationId,
    request: CredentialRequestId,
    answer: CredentialRequestAnswer,
) -> Result<(), AnswerError> {
    match answer {
        CredentialRequestAnswer::Save { values } => {
            let Answered { credential, keep, others } = shard
                .control()
                .answer_credential(conversation.clone(), request.clone(), values, shard.credential_seal())
                .await??;
            changed(shard, conversation);
            for other in &others {
                changed(shard, other);
            }
            shard.credentials_changed();
            shard.waits().answer(&request, Answer::Saved { credential, keep });
        }
        CredentialRequestAnswer::Decline => {
            shard.control().decline_credential(conversation.clone(), request.clone()).await??;
            changed(shard, conversation);
            shard.waits().answer(&request, Answer::Declined);
        }
    }
    Ok(())
}

/// The conversation's requests changed, as an archive that withdrew them
/// changes them: its revision rises and every page receives its summary.
pub fn changed(shard: &dyn CredentialRequestShard, conversation: &ConversationId) {
    shard.revisions().raise(conversation);
    shard.marks().mark(Part::Conversation(conversation.clone()));
}
