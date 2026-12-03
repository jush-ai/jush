//! A conversation's credential requests: what a page reads to show the card
//! above the composer, and the answer it sends.

use std::collections::BTreeMap;

use jush_shared_types::MAX_SAFE_INTEGER;

use crate::credentials::{CredentialField, Keep};
use garde::Validate;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

jush_shared_types::id!(
    /// A credential request's id, which the backend assigns when an agent
    /// asks.
    CredentialRequestId
);

/// A credential an agent asks the user to save, which its command waits
/// for: new, or new values of the saved one of that name, which has the
/// same fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase")]
pub struct CredentialRequest {
    #[garde(skip)]
    pub id: CredentialRequestId,
    #[garde(skip)]
    pub name: String,
    /// Why the agent asks; empty when it gave no reason.
    #[garde(skip)]
    pub reason: String,
    #[garde(dive)]
    pub fields: Vec<CredentialField>,
    /// How long the credential is kept once saved, as the agent decided; the
    /// card says it.
    #[garde(skip)]
    pub keep: Keep,
    /// It asks new values for a saved credential of its name, whatever the
    /// name's case.
    #[garde(skip)]
    pub renewal: bool,
}

/// A conversation's credential requests, oldest first, with the revision
/// they were read at, as its metadata carries them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase")]
pub struct ConversationCredentialRequests {
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub revision: u64,
    #[garde(dive)]
    pub requests: Vec<CredentialRequest>,
}

/// `POST /conversations/:id/credential-requests/:request`: the user's
/// answer, which the waiting command returns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(tag = "answer", rename_all = "snake_case", deny_unknown_fields)]
#[garde(allow_unvalidated)]
pub enum CredentialRequestAnswer {
    /// Saves the credential with every field's value by its name, which the
    /// backend checks against the request's fields, kept as the request's
    /// `keep` says.
    Save { values: BTreeMap<String, String> },
    /// The user declined.
    Decline,
}
