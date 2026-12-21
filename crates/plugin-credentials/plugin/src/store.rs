//! The user's credentials as the plugin keeps them:
//!
//! - each one's name, note, fields and times as the plugin's value
//!   `credential.<id>`, credential format 1;
//! - its values, a JSON object of each field's value by the field's name, as
//!   the plugin's secret `<id>`, which the plugin host seals.
//!
//! A credential is written secret first and removed value first, so a list,
//! which the values make, never names one without its secret. A rename
//! changes the value alone. The callers hold the plugin's lock for every
//! change, so two never interleave, and a revision a write names is the one
//! read under the lock.

use std::collections::{BTreeMap, BTreeSet};

use jush_plugin_interface::{PluginError, PluginPort, SecretName, StoredValue};
use jush_shared_types::Timestamp;
use serde::{Deserialize, Serialize};

use crate::protocol::{CredentialField, FieldKind, Keep, ListedField, SavedCredential};

/// The prefix of a credential's value key.
const PREFIX: &str = "credential.";

/// What a credential's value holds: credential format 1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Record {
    pub name: String,
    pub note: String,
    pub fields: Vec<CredentialField>,
    /// None while it is kept always.
    pub keep_until: Option<Timestamp>,
    pub last_used_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Record {
    /// Whether `fields` are this credential's: the same names, each of the
    /// same kind, whatever their labels and order.
    pub fn same_fields(&self, fields: &[CredentialField]) -> bool {
        shape(&self.fields) == shape(fields)
    }
}

fn shape(fields: &[CredentialField]) -> BTreeSet<(&str, &'static str)> {
    fields.iter().map(|field| (field.name.as_str(), field.kind.as_str())).collect()
}

/// A credential as it is stored, without its values.
#[derive(Debug, Clone)]
pub(crate) struct Stored {
    pub id: String,
    pub record: Record,
    pub revision: u64,
}

impl Stored {
    /// The credential as Settings lists it, its visible fields with their
    /// values among `values` and its secret ones without.
    pub fn listed(&self, values: &BTreeMap<String, String>) -> SavedCredential {
        let record = &self.record;
        SavedCredential {
            id: self.id.clone(),
            name: record.name.clone(),
            note: record.note.clone(),
            fields: record
                .fields
                .iter()
                .map(|field| ListedField {
                    name: field.name.clone(),
                    label: field.label.as_str().to_owned(),
                    kind: field.kind,
                    value: match field.kind {
                        FieldKind::Visible => values.get(&field.name).cloned(),
                        FieldKind::Secret => None,
                    },
                    missing: !values.contains_key(&field.name),
                })
                .collect(),
            keep_until: record.keep_until,
            last_used_at: record.last_used_at,
            created_at: record.created_at,
            updated_at: record.updated_at,
        }
    }
}

/// A credential's values, by field name, with the revision of their secret.
pub(crate) struct Values {
    pub values: BTreeMap<String, String>,
    pub revision: u64,
}

fn key(id: &str) -> String {
    format!("{PREFIX}{id}")
}

fn secret_name(id: &str) -> Result<SecretName, PluginError> {
    SecretName::try_from(id.to_owned()).map_err(PluginError::failed)
}

fn stored(id: &str, value: StoredValue) -> Result<Stored, PluginError> {
    let record = serde_json::from_value(value.value).map_err(|error| {
        PluginError::failed(format!("the credential {id} is not one this release reads: {error}"))
    })?;
    Ok(Stored {
        id: id.to_owned(),
        record,
        revision: value.revision,
    })
}

/// The user's credentials, in name order.
pub(crate) async fn list(port: &PluginPort) -> Result<Vec<Stored>, PluginError> {
    let mut credentials = port
        .values()
        .await?
        .into_iter()
        .filter_map(|(key, value)| key.strip_prefix(PREFIX).map(|id| stored(id, value)))
        .collect::<Result<Vec<_>, _>>()?;
    credentials.sort_by(|a, b| (&a.record.name, &a.id).cmp(&(&b.record.name, &b.id)));
    Ok(credentials)
}

/// The user's credential `id`.
pub(crate) async fn by_id(port: &PluginPort, id: &str) -> Result<Option<Stored>, PluginError> {
    match port.value(key(id)).await? {
        Some(value) => Ok(Some(stored(id, value)?)),
        None => Ok(None),
    }
}

/// The user's credential named `name` whatever its case: *GitHub token* and
/// *github token* are one name.
pub(crate) async fn named(port: &PluginPort, name: &str) -> Result<Option<Stored>, PluginError> {
    let wanted = name.to_lowercase();
    Ok(list(port)
        .await?
        .into_iter()
        .find(|stored| stored.record.name.to_lowercase() == wanted))
}

/// The credential's values. A credential without its secret has none, as
/// one a removal left half way.
pub(crate) async fn values(port: &PluginPort, id: &str) -> Result<Values, PluginError> {
    let Some(secret) = port.secret(secret_name(id)?).await? else {
        return Ok(Values {
            values: BTreeMap::new(),
            revision: 0,
        });
    };
    let values = serde_json::from_str(&secret.value)
        .map_err(|_| PluginError::failed(format!("the values of the credential {id} are not ones this release reads")))?;
    Ok(Values {
        values,
        revision: secret.revision,
    })
}

/// Writes the credential's values over those `values` was read with.
pub(crate) async fn write_values(port: &PluginPort, id: &str, values: &Values) -> Result<(), PluginError> {
    let text = serde_json::to_string(&values.values).expect("values encode as JSON");
    let revision = (values.revision > 0).then_some(values.revision);
    port.write_secret(secret_name(id)?, text, revision).await?;
    Ok(())
}

/// Writes the credential's record over the one `stored` was read with.
pub(crate) async fn write(port: &PluginPort, stored: &Stored) -> Result<(), PluginError> {
    let document = serde_json::to_value(&stored.record).expect("a credential encodes as JSON");
    port.write_value(key(&stored.id), document, Some(stored.revision)).await?;
    Ok(())
}

/// Writes a new credential, its values first, and answers it.
pub(crate) async fn create(
    port: &PluginPort,
    record: Record,
    values: BTreeMap<String, String>,
) -> Result<Stored, PluginError> {
    let id = uuid::Uuid::new_v4().to_string();
    write_values(port, &id, &Values { values, revision: 0 }).await?;
    let document = serde_json::to_value(&record).expect("a credential encodes as JSON");
    let revision = port.write_value(key(&id), document, None).await?;
    Ok(Stored { id, record, revision })
}

/// Removes the credential, its record first.
pub(crate) async fn remove(port: &PluginPort, stored: &Stored) -> Result<(), PluginError> {
    port.remove_value(key(&stored.id), stored.revision).await?;
    let name = secret_name(&stored.id)?;
    if let Some(secret) = port.secret(name.clone()).await? {
        port.remove_secret(name, secret.revision).await?;
    }
    Ok(())
}

/// Saves the credential `name` with `values`, kept as `keep` says from
/// `now`, or new values of the saved one of that name; a new one notes
/// `note`. A saved one with other fields is left as it is, and its fields
/// answered.
pub(crate) async fn save(
    port: &PluginPort,
    name: &str,
    fields: &[CredentialField],
    note: &str,
    keep: Keep,
    values: BTreeMap<String, String>,
    now: Timestamp,
) -> Result<Result<Stored, Vec<CredentialField>>, PluginError> {
    let keep_until = keep.until(now);
    match named(port, name).await? {
        Some(saved) if !saved.record.same_fields(fields) => Ok(Err(saved.record.fields)),
        Some(mut saved) => {
            let revision = self::values(port, &saved.id).await?.revision;
            write_values(port, &saved.id, &Values { values, revision }).await?;
            saved.record.keep_until = keep_until;
            saved.record.updated_at = now;
            write(port, &saved).await?;
            Ok(Ok(saved))
        }
        None => {
            let record = Record {
                name: name.to_owned(),
                note: note.to_owned(),
                fields: fields.to_vec(),
                keep_until,
                last_used_at: None,
                created_at: now,
                updated_at: now,
            };
            Ok(Ok(create(port, record, values).await?))
        }
    }
}

/// Removes the credentials whose time came by `now`, and answers them with
/// when the next one's comes.
pub(crate) async fn expire(port: &PluginPort, now: Timestamp) -> Result<(Vec<Stored>, Option<Timestamp>), PluginError> {
    let (due, kept): (Vec<Stored>, Vec<Stored>) = list(port)
        .await?
        .into_iter()
        .partition(|stored| stored.record.keep_until.is_some_and(|until| until <= now));
    for stored in &due {
        remove(port, stored).await?;
    }
    let next = kept.iter().filter_map(|stored| stored.record.keep_until).min();
    Ok((due, next))
}
