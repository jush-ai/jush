//! A program's addresses: where its own server takes the calls from outside
//! that reach its cores, and the routes it hands each call on to.
//!
//! ```text
//! a vendor sends the --> program's server --> POST /sign-ins
//!   browser back                            {core, plugin, query}:
//!                                           signed in, or refused and why
//! ```
//!
//! The program declares the addresses as URI templates (RFC 6570, its
//! first level: `{name}` stands for a value), which a core fills each time
//! it writes one: a plugin's sign-in sends its return's to the vendor. The
//! core writes them, not the program, which may be away from a process on
//! its own as an agent works.

use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard};

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use jush_core::cores::CoreUnavailable;
use jush_plugin_host::{Callback, CallbackError};
use jush_web_api_protocol::cores::{CompleteSignIn, ProgramAddresses, SignInAnswer, SignInRefusal};
use jush_web_api_protocol::ids::UserId;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use url::Url;

use super::{Authorized, Process};
use crate::body::JsonBody;
use crate::error::ApiError;

/// What a template's value keeps as it is: RFC 3986's unreserved
/// characters.
const UNRESERVED: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');

/// A URI template of RFC 6570's first level.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Template(Vec<Part>);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Part {
    Text(String),
    /// A `{name}`.
    Value(String),
}

impl Template {
    /// Reads `text`, whose `{name}`s are among `names`, and which holds
    /// each of `needed`; filled, it is an `http` or `https` URL.
    fn read(text: &str, names: &[&str], needed: &[&str]) -> Result<Self, String> {
        let mut parts = Vec::new();
        let mut rest = text;
        while let Some(open) = rest.find('{') {
            let (before, after) = rest.split_at(open);
            let close = after.find('}').ok_or("a { is not closed")?;
            let name = &after[1..close];
            if !names.contains(&name) {
                return Err(format!("{{{name}}} is no value it takes, which are {}", braced(names)));
            }
            if before.contains('}') {
                return Err("a } closes no {".to_owned());
            }
            if !before.is_empty() {
                parts.push(Part::Text(before.to_owned()));
            }
            parts.push(Part::Value(name.to_owned()));
            rest = &after[close + 1..];
        }
        if rest.contains('}') {
            return Err("a } closes no {".to_owned());
        }
        if !rest.is_empty() {
            parts.push(Part::Text(rest.to_owned()));
        }
        if let Some(missing) = needed.iter().find(|name| !parts.contains(&Part::Value((**name).to_owned()))) {
            return Err(format!("it holds no {{{missing}}}"));
        }
        let template = Self(parts);
        let example: Vec<(&str, &str)> = names.iter().map(|name| (*name, "x")).collect();
        match template.fill(&example) {
            // A fragment never leaves the browser or the caller, and an OAuth
            // redirect URI may hold none (RFC 6749 § 3.1.2).
            Some(url) if url.fragment().is_some() => Err("it holds a fragment, which no call carries".to_owned()),
            Some(url) if matches!(url.scheme(), "http" | "https") => Ok(template),
            _ => Err("filled, it is no http or https URL".to_owned()),
        }
    }

    /// The URL with `values` in place of their names, each percent-encoded.
    fn fill(&self, values: &[(&str, &str)]) -> Option<Url> {
        let mut text = String::new();
        for part in &self.0 {
            match part {
                Part::Text(literal) => text.push_str(literal),
                Part::Value(name) => {
                    let (_, value) = values.iter().find(|(each, _)| each == name)?;
                    text.extend(utf8_percent_encode(value, UNRESERVED));
                }
            }
        }
        Url::parse(&text).ok()
    }
}

fn braced(names: &[&str]) -> String {
    names.iter().map(|name| format!("{{{name}}}")).collect::<Vec<_>>().join(" and ")
}

/// The addresses the programs declared, the last declaration standing.
#[derive(Default)]
pub(super) struct Addresses(RwLock<Declared>);

#[derive(Default)]
struct Declared {
    sign_in_return: Option<Template>,
}

impl Declared {
    fn read(addresses: &ProgramAddresses) -> Result<Self, String> {
        let read = |field: &str, text: &Option<String>, names: &[&str], needed: &[&str]| {
            text.as_deref()
                .map(|text| Template::read(text, names, needed))
                .transpose()
                .map_err(|refusal| format!("{field}: {refusal}"))
        };
        Ok(Self {
            sign_in_return: read("signInReturn", &addresses.sign_in_return, &["core", "plugin"], &[])?,
        })
    }
}

impl Addresses {
    fn read(&self) -> RwLockReadGuard<'_, Declared> {
        // No section panics while it holds the lock.
        self.0.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Where the vendor of the plugin `plugin` sends the browser back to
    /// after a sign-in the core `core` started.
    pub(super) fn sign_in_return(&self, core: &UserId, plugin: &str) -> Option<Url> {
        self.read()
            .sign_in_return
            .as_ref()?
            .fill(&[("core", core.as_str()), ("plugin", plugin)])
    }
}

/// `PUT /addresses`: declares where the program serves the calls from
/// outside, in place of the addresses declared before, 204; a template
/// that breaks a rule is refused, 400.
pub(super) async fn declare(
    State(process): State<Arc<Process>>,
    _: Authorized,
    JsonBody(addresses): JsonBody<ProgramAddresses>,
) -> Result<StatusCode, ApiError> {
    let declared = Declared::read(&addresses).map_err(ApiError::invalid_body)?;
    *process.addresses.0.write().unwrap_or_else(PoisonError::into_inner) = declared;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /sign-ins`: the return of a plugin's sign-in, which the program
/// received at its own address and hands on: how the sign-in ended.
pub(super) async fn complete_sign_in(
    State(process): State<Arc<Process>>,
    _: Authorized,
    JsonBody(sign_in): JsonBody<CompleteSignIn>,
) -> Result<Json<SignInAnswer>, ApiError> {
    let refused = |reason| Ok(Json(SignInAnswer::Refused { reason }));
    // A sign-in lasts while its core is open.
    let core = match UserId::try_from(sign_in.core) {
        Ok(core) if process.cores.serving(&core).is_some() => core,
        _ => return refused(SignInRefusal::Expired),
    };
    // A query that does not read brings no sign-in's state.
    let callback: Callback = serde_urlencoded::from_str(sign_in.query.trim_start_matches('?')).unwrap_or_default();
    let plugin = sign_in.plugin;
    let completed = match process
        .api
        .shards
        .of(&core)
        .call(move |core, cancel| async move { core.plugins().oauth_callback(&plugin, callback, cancel).await })
        .await
    {
        Ok(completed) => completed,
        // A core that closed as the browser came back took its sign-in along.
        Err(CoreUnavailable::Closing) => return refused(SignInRefusal::Expired),
        Err(failed) => return Err(failed.into()),
    };
    let reason = match completed {
        Ok(vendor) => return Ok(Json(SignInAnswer::SignedIn { vendor })),
        Err(CallbackError::UnknownPlugin(_)) => SignInRefusal::UnknownPlugin,
        Err(CallbackError::UnknownState) => SignInRefusal::Expired,
        Err(CallbackError::Denied { .. }) => SignInRefusal::Declined,
        Err(CallbackError::Exchange { vendor, failure }) => {
            tracing::warn!(event = "plugin_sign_in.failed", vendor, error = %failure, "a plugin's sign-in did not complete");
            SignInRefusal::VendorFailed
        }
        Err(CallbackError::Storage(error)) => return Err(error.into()),
    };
    refused(reason)
}
