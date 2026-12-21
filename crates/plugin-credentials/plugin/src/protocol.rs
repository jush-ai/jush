//! What the web app reads and sends of the credentials, and the rules a
//! name, a field and a value follow wherever they arrive, a page's call or
//! an agent's command alike.

use std::collections::{BTreeMap, BTreeSet};

use garde::Validate;
use jiff::SignedDuration;
use jush_shared_types::{Nullable, Timestamp};
use jush_web_api_protocol::text::Trimmed;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::rust::unwrap_or_skip;

/// How a field is meant to be used: a secret is typed hidden and left out of
/// what an agent lists, a visible one is shown as it is. It is advice, not a
/// rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FieldKind {
    Secret,
    Visible,
}

impl FieldKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Secret => "secret",
            Self::Visible => "visible",
        }
    }
}

/// How long a credential is kept: a time from when it is saved, or until
/// the user removes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum Keep {
    #[serde(rename = "1h")]
    Hour,
    #[serde(rename = "1d")]
    Day,
    #[serde(rename = "30d")]
    Month,
    #[serde(rename = "always")]
    Always,
}

impl Keep {
    /// How long from its save it is kept; none for always.
    pub fn duration(self) -> Option<SignedDuration> {
        match self {
            Self::Hour => Some(SignedDuration::from_hours(1)),
            Self::Day => Some(SignedDuration::from_hours(24)),
            Self::Month => Some(SignedDuration::from_hours(24 * 30)),
            Self::Always => None,
        }
    }

    /// When a credential kept so from `now` is removed; none for always.
    pub fn until(self, now: Timestamp) -> Option<Timestamp> {
        // A time past the calendar's end is kept always.
        self.duration()
            .and_then(|duration| now.to_jiff().checked_add(duration).ok())
            .map(Timestamp::truncate)
    }
}

/// A field as a credential lists it: never its value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase")]
pub struct CredentialField {
    /// Lowercase letters, digits, `_` and `-`, which `read` names.
    #[garde(length(chars, min = 1), pattern(r"^[a-z0-9_-]+$"))]
    pub name: String,
    /// What the card and Settings call it.
    #[garde(length(chars, min = 1))]
    #[schemars(with = "Trimmed")]
    pub label: Trimmed,
    #[garde(skip)]
    pub kind: FieldKind,
}

/// A field with its value, as a new credential carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NewField {
    #[garde(length(chars, min = 1), pattern(r"^[a-z0-9_-]+$"))]
    pub name: String,
    #[garde(length(chars, min = 1))]
    #[schemars(with = "Trimmed")]
    pub label: Trimmed,
    #[garde(skip)]
    pub kind: FieldKind,
    #[garde(skip)]
    pub value: String,
}

/// A field as Settings lists it: a visible field with its value, a secret one
/// without, which an agent reads and a reply's card asks for alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ListedField {
    pub name: String,
    pub label: String,
    pub kind: FieldKind,
    /// A visible field's value; none for a secret one.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "String")]
    pub value: Option<String>,
    /// Whether it has no value yet, as a field added in Settings has until
    /// the user types one. An agent's read of it is refused.
    pub missing: bool,
}

/// A credential's name: trimmed, then at least one character.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(transparent)]
#[schemars(inline)]
#[garde(transparent)]
pub struct CredentialName(#[garde(length(chars, min = 1))] pub Trimmed);

impl CredentialName {
    pub fn into_string(self) -> String {
        self.0.into_string()
    }
}

/// One credential as Settings lists it, its values left out but a visible
/// field's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SavedCredential {
    pub id: String,
    pub name: String,
    /// The reason it was asked for, which the user can edit; empty for none.
    pub note: String,
    pub fields: Vec<ListedField>,
    /// When it is removed; null while it is kept always.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<Timestamp>")]
    pub keep_until: Option<Timestamp>,
    /// When an agent last read it; null before.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<Timestamp>")]
    pub last_used_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// The plugin's user state: the user's credentials in name order, as
/// Settings › Credentials lists them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CredentialsState {
    pub credentials: Vec<SavedCredential>,
}

/// `create`: a new credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NewCredential {
    #[garde(dive)]
    pub name: CredentialName,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "String")]
    #[garde(skip)]
    pub note: Option<String>,
    #[garde(length(min = 1), dive, custom(distinct_new))]
    pub fields: Vec<NewField>,
    #[garde(skip)]
    pub keep: Keep,
}

/// `update`: the credential `id`, and what changes of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateCredential {
    #[garde(skip)]
    pub id: String,
    #[garde(dive)]
    pub patch: CredentialPatch,
}

/// What changes of a credential; an absent member stays as it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CredentialPatch {
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "CredentialName")]
    #[garde(dive)]
    pub name: Option<CredentialName>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "String")]
    #[garde(skip)]
    pub note: Option<String>,
    /// The fields as they now are, in order. A field that keeps its name and
    /// its kind keeps its value; a new one, or one whose kind changed, has
    /// none until `values` gives it one.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "CredentialFields")]
    #[garde(dive)]
    pub fields: Option<CredentialFields>,
    /// A new value for each field it names, a secret one's included; an empty
    /// one leaves the field missing. A value is written, never answered.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[garde(skip)]
    pub values: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "unwrap_or_skip")]
    #[schemars(with = "Keep")]
    #[garde(skip)]
    pub keep: Option<Keep>,
}

/// A credential's fields: at least one, each with its own name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(transparent)]
#[schemars(inline)]
#[garde(transparent)]
pub struct CredentialFields(
    #[garde(length(min = 1), dive, custom(distinct_fields))] pub Vec<CredentialField>,
);

/// `remove`: the credential `id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoveCredential {
    pub id: String,
}

/// `reveal`: the field `field` of the credential `id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevealField {
    pub id: String,
    pub field: String,
}

/// What `reveal` answers: one field's value, which a card in a reply copies
/// or shows to the credential's owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RevealedValue {
    pub value: String,
}

/// A credential an agent asks the user to save, which its command waits
/// for: new, or new values of the saved one of that name, which has the
/// same fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CredentialRequest {
    pub id: String,
    pub name: String,
    /// Why the agent asks; empty when it gave no reason.
    pub reason: String,
    pub fields: Vec<CredentialField>,
    /// How long the credential is kept once saved, as the agent decided; the
    /// card says it.
    pub keep: Keep,
    /// It asks new values for a saved credential of its name, whatever the
    /// name's case.
    pub renewal: bool,
}

/// The plugin's conversation state: the conversation's credential requests,
/// oldest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConversationRequests {
    pub requests: Vec<CredentialRequest>,
}

/// `answer`: the user's answer to the request `request`, which its waiting
/// command returns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "answer", rename_all = "snake_case", deny_unknown_fields)]
pub enum RequestAnswer {
    /// Saves the credential with every field's value by its name, which the
    /// plugin checks against the request's fields, kept as the request's
    /// `keep` says.
    Save {
        request: String,
        values: BTreeMap<String, String>,
    },
    /// The user declined.
    Decline { request: String },
}

/// Why the plugin refused a page's call. Its message is in words for the
/// user, in English; the web app words each reason itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CredentialsReason {
    /// The user has no credential of that id, or it has no such field.
    NotFound,
    /// Another of the user's credentials has the name.
    NameTaken,
    /// The conversation has no waiting request of that id: another page
    /// answered it first, or its command stopped waiting.
    RequestNotFound,
    /// The answer has no value for one of the request's fields.
    ValueMissing,
    /// The answer has a value for a field the request does not ask.
    UnknownField,
    /// A credential of the requested name is saved with other fields.
    FieldsDiffer,
}

impl CredentialsReason {
    pub(crate) fn word(self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::NameTaken => "name_taken",
            Self::RequestNotFound => "request_not_found",
            Self::ValueMissing => "value_missing",
            Self::UnknownField => "unknown_field",
            Self::FieldsDiffer => "fields_differ",
        }
    }
}

/// Each field's name once.
pub fn distinct<'a>(names: impl IntoIterator<Item = &'a str>) -> garde::Result {
    let mut seen = BTreeSet::new();
    for name in names {
        if !seen.insert(name) {
            return Err(garde::Error::new(format!(
                "Two fields are named \u{201c}{name}\u{201d}. Give each field its own name."
            )));
        }
    }
    Ok(())
}

fn distinct_new(fields: &[NewField], _: &()) -> garde::Result {
    distinct(fields.iter().map(|field| field.name.as_str()))
}

fn distinct_fields(fields: &[CredentialField], _: &()) -> garde::Result {
    distinct(fields.iter().map(|field| field.name.as_str()))
}

/// The words a refused call says to the user, who reads them as they are:
/// one sentence for each rule broken, found by the path of the value that
/// broke it, since garde's own words name the check, not what to do.
pub fn refusal(report: &garde::Report) -> String {
    let mut sentences: Vec<String> = Vec::new();
    for (path, error) in report.iter() {
        let path = path.to_string();
        let sentence = if path.ends_with("fields") {
            "A credential has at least one field, each with its own name.".to_owned()
        } else if path.ends_with("name") && !path.contains("fields") {
            "Enter a name.".to_owned()
        } else if path.ends_with(".name") {
            "A field\u{2019}s name has lowercase letters, digits, \u{201c}_\u{201d} and \u{201c}-\u{201d}.".to_owned()
        } else if path.ends_with(".label") {
            "Enter a label for each field.".to_owned()
        } else {
            error.message().to_owned()
        };
        if !sentences.contains(&sentence) {
            sentences.push(sentence);
        }
    }
    sentences.join(" ")
}
