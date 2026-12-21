//! The web app's data and calls: Settings › Credentials reads the user
//! state and calls `create`, `update`, `remove` and `reveal`; the card above
//! the composer reads a conversation's state and calls `answer`.
//!
//! The user state carries a visible field's value and never a secret one's.
//! Only `reveal` answers a secret's value, to a caller who proved itself
//! lately, for a reply's card to copy or show. Each refusal is in words for
//! the user, which the web app words by its reason.

use std::collections::BTreeMap;

use garde::Validate;
use jush_plugin_interface::{Method, Page, PluginError, PluginPort, Scope, State as PageState};
use jush_web_api_protocol::ids::ConversationId;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::protocol::{
    ConversationRequests, CredentialField, CredentialsReason, CredentialsState, NewCredential, RemoveCredential,
    RequestAnswer, RevealField, RevealedValue, SavedCredential, UpdateCredential, refusal,
};
use crate::requests::Answer;
use crate::store::{self, Record, Stored, Values};
use crate::{State, now};

pub(crate) fn page() -> Page {
    Page::new("@jush-agent/plugin-credentials")
        .user_state(PageState::new::<CredentialsState>())
        .conversation_state(PageState::new::<ConversationRequests>())
        .method(Method::new::<NewCredential, SavedCredential>("create", Scope::User))
        .method(Method::new::<UpdateCredential, SavedCredential>("update", Scope::User))
        .method(Method::new::<RemoveCredential, ()>("remove", Scope::User))
        .method(Method::new::<RevealField, RevealedValue>("reveal", Scope::User).proved_lately())
        .method(Method::new::<RequestAnswer, ()>("answer", Scope::Conversation))
        .reasons::<CredentialsReason>()
}

fn refused(reason: CredentialsReason, message: impl Into<String>) -> PluginError {
    PluginError::refused(reason.word(), message)
}

fn not_found() -> PluginError {
    refused(CredentialsReason::NotFound, "This credential no longer exists.")
}

fn name_taken(other: &str) -> PluginError {
    refused(
        CredentialsReason::NameTaken,
        format!("Another credential is named \u{201c}{other}\u{201d}. Choose another name."),
    )
}

/// The user's credentials as Settings lists them.
pub(crate) async fn user_state(port: &PluginPort) -> Result<CredentialsState, PluginError> {
    let mut credentials = Vec::new();
    for stored in store::list(port).await? {
        let values = store::values(port, &stored.id).await?.values;
        credentials.push(stored.listed(&values));
    }
    Ok(CredentialsState { credentials })
}

/// The conversation's waiting requests.
pub(crate) async fn conversation_state(
    state: &State,
    conversation: &ConversationId,
    port: &PluginPort,
) -> Result<ConversationRequests, PluginError> {
    let saved = store::list(port).await?;
    Ok(ConversationRequests {
        requests: state.requests.of(conversation, &saved),
    })
}

fn params<P: DeserializeOwned + Validate<Context = ()>>(params: Map<String, Value>) -> Result<P, PluginError> {
    let params: P = serde_json::from_value(Value::Object(params)).map_err(|error| PluginError::Usage {
        message: error.to_string(),
    })?;
    params.validate().map_err(|report| PluginError::Usage {
        message: refusal(&report),
    })?;
    Ok(params)
}

fn plain<P: DeserializeOwned>(params: Map<String, Value>) -> Result<P, PluginError> {
    serde_json::from_value(Value::Object(params)).map_err(|error| PluginError::Usage {
        message: error.to_string(),
    })
}

fn result(value: impl Serialize) -> Value {
    serde_json::to_value(value).expect("a result encodes as JSON")
}

pub(crate) async fn call(
    state: &State,
    method: &str,
    params_of: Map<String, Value>,
    conversation: Option<&ConversationId>,
    port: &PluginPort,
) -> Result<Value, PluginError> {
    match (method, conversation) {
        ("create", None) => Ok(result(create(state, params(params_of)?, port).await?)),
        ("update", None) => Ok(result(update(state, params(params_of)?, port).await?)),
        ("remove", None) => {
            remove(state, plain(params_of)?, port).await?;
            Ok(Value::Null)
        }
        ("reveal", None) => Ok(result(reveal(plain(params_of)?, port).await?)),
        ("answer", Some(conversation)) => {
            answer(state, conversation, plain(params_of)?, port).await?;
            Ok(Value::Null)
        }
        (method, _) => Err(PluginError::failed(format!("the plugin has no method \"{method}\" here"))),
    }
}

/// Creates a credential, unless the user has one of its name, and answers
/// it as Settings lists it. A field without a value is missing.
async fn create(state: &State, new: NewCredential, port: &PluginPort) -> Result<SavedCredential, PluginError> {
    let mut fields = Vec::with_capacity(new.fields.len());
    let mut values = BTreeMap::new();
    for field in new.fields {
        // An empty value is one not typed yet: the field is missing.
        if !field.value.is_empty() {
            values.insert(field.name.clone(), field.value);
        }
        fields.push(CredentialField {
            name: field.name,
            label: field.label,
            kind: field.kind,
        });
    }
    let name = new.name.into_string();
    let now = now();
    let created = {
        let _changing = state.changing.lock().await;
        if let Some(other) = store::named(port, &name).await? {
            return Err(name_taken(&other.record.name));
        }
        let record = Record {
            name: name.clone(),
            note: new.note.unwrap_or_default(),
            fields,
            keep_until: new.keep.until(now),
            last_used_at: None,
            created_at: now,
            updated_at: now,
        };
        store::create(port, record, values.clone()).await?
    };
    state.changed(port, &[&name]).await?;
    Ok(created.listed(&values))
}

/// Changes a credential as the patch says, unless another of the user's
/// has its new name, and answers it as Settings lists it.
async fn update(state: &State, update: UpdateCredential, port: &PluginPort) -> Result<SavedCredential, PluginError> {
    let UpdateCredential { id, patch } = update;
    let (changed, values, names) = {
        let _changing = state.changing.lock().await;
        let Some(mut stored) = store::by_id(port, &id).await? else {
            return Err(not_found());
        };
        let name = patch.name.map(|name| name.into_string());
        if let Some(name) = &name
            && let Some(other) = store::named(port, name).await?
            && other.id != stored.id
        {
            return Err(name_taken(&other.record.name));
        }
        let Values { mut values, revision } = store::values(port, &stored.id).await?;
        let before = values.clone();
        let fields = patch.fields.map(|fields| fields.0).unwrap_or_else(|| stored.record.fields.clone());
        // A field keeps its value while it keeps its name and its kind: a
        // secret made visible starts missing, so no list ever shows it.
        values.retain(|name, _| {
            let was = stored.record.fields.iter().find(|field| &field.name == name);
            fields
                .iter()
                .any(|field| &field.name == name && was.is_some_and(|was| was.kind == field.kind))
        });
        for (name, value) in patch.values {
            if !fields.iter().any(|field| field.name == name) {
                continue;
            }
            if value.is_empty() {
                values.remove(&name);
            } else {
                values.insert(name, value);
            }
        }
        let now = now();
        let old_name = stored.record.name.clone();
        let record = &mut stored.record;
        if let Some(name) = name {
            record.name = name;
        }
        if let Some(note) = patch.note {
            record.note = note;
        }
        record.fields = fields;
        if let Some(keep) = patch.keep {
            record.keep_until = keep.until(now);
        }
        record.updated_at = now;
        if values != before {
            store::write_values(port, &stored.id, &Values { values: values.clone(), revision }).await?;
        }
        store::write(port, &stored).await?;
        let names = [old_name, stored.record.name.clone()];
        (stored, values, names)
    };
    state.changed(port, &[&names[0], &names[1]]).await?;
    Ok(changed.listed(&values))
}

/// Removes a credential: a waiting request of its name no longer renews
/// it.
async fn remove(state: &State, remove: RemoveCredential, port: &PluginPort) -> Result<(), PluginError> {
    let removed = {
        let _changing = state.changing.lock().await;
        let Some(stored) = store::by_id(port, &remove.id).await? else {
            return Err(not_found());
        };
        store::remove(port, &stored).await?;
        stored
    };
    state.changed(port, &[&removed.record.name]).await
}

/// The value of a credential's field, which its owner copies from a card.
async fn reveal(reveal: RevealField, port: &PluginPort) -> Result<RevealedValue, PluginError> {
    if store::by_id(port, &reveal.id).await?.is_none() {
        return Err(not_found());
    }
    let value = store::values(port, &reveal.id)
        .await?
        .values
        .remove(&reveal.field)
        .ok_or_else(not_found)?;
    Ok(RevealedValue { value })
}

/// Answers the conversation's request: a save stores the credential for the
/// request's keep, and a decline forgets the request. Its command, which
/// waits, returns with the answer.
async fn answer(state: &State, conversation: &ConversationId, answer: RequestAnswer, port: &PluginPort) -> Result<(), PluginError> {
    let request_not_found = || {
        refused(
            CredentialsReason::RequestNotFound,
            "The conversation has no credential request of that id",
        )
    };
    // One answer at a time, so two pages never both save one request.
    let changing = state.changing.lock().await;
    match answer {
        RequestAnswer::Decline { request } => {
            if !state.requests.answer(conversation, &request, Answer::Declined) {
                return Err(request_not_found());
            }
            drop(changing);
            port.changed(Scope::Conversation).await?;
        }
        RequestAnswer::Save { request, values } => {
            let Some((name, ask)) = state.requests.asked(conversation, &request) else {
                return Err(request_not_found());
            };
            fitting(&ask.fields, &values)?;
            let saved: Stored = store::save(port, &name, &ask.fields, &ask.reason, ask.keep, values, now())
                .await?
                .map_err(|_| {
                    refused(
                        CredentialsReason::FieldsDiffer,
                        format!("\u{201c}{name}\u{201d} already has other fields; answer with the same fields or choose another name."),
                    )
                })?;
            state.requests.answer(conversation, &request, Answer::Saved(saved));
            drop(changing);
            port.changed(Scope::Conversation).await?;
            state.changed(port, &[&name]).await?;
        }
    }
    Ok(())
}

/// Whether `values` holds a value for each of `fields` and nothing else.
fn fitting(fields: &[CredentialField], values: &BTreeMap<String, String>) -> Result<(), PluginError> {
    for field in fields {
        if !values.contains_key(&field.name) {
            return Err(refused(
                CredentialsReason::ValueMissing,
                format!("Enter a value for \u{201c}{}\u{201d}.", field.label.as_str()),
            ));
        }
    }
    if let Some(other) = values.keys().find(|name| !fields.iter().any(|field| &field.name == *name)) {
        return Err(refused(
            CredentialsReason::UnknownField,
            format!("The request has no field \u{201c}{other}\u{201d}."),
        ));
    }
    Ok(())
}
