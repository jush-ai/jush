//! A Responses request's body, encoded once: the same bytes make the HTTP
//! body, a socket's whole message and a socket's increment.

use std::sync::Arc;

use bytes::Bytes;
use serde::Serialize;
use sha2::{Digest as _, Sha256};
use tokio_tungstenite::tungstenite::Utf8Bytes;

use crate::{json_body, openai_request::InputItem};

/// A request's body: its fields but `input` as JSON, and each `input` item as
/// JSON of its own. Cloning it copies no item.
#[derive(Debug, Clone)]
pub struct Encoded {
    /// The JSON object of every field but `input`: what a request must share
    /// with the one before to go on from its response.
    pub(super) meta: Arc<str>,
    /// The fields only an HTTP body has, as JSON without braces.
    http_only: &'static str,
    pub(super) items: Arc<[EncodedItem]>,
}

/// One `input` item, with what the next request compares it by.
#[derive(Debug)]
pub(super) struct EncodedItem {
    json: String,
    /// The digest of `json`: a baseline keeps it in place of the item, whose
    /// pictures may be megabytes.
    pub(super) digest: ItemDigest,
    pub(super) semantic: SemanticItem,
}

pub(super) type ItemDigest = [u8; 32];

/// What an item says, where the endpoint may have written the same item
/// itself, in other bytes.
#[derive(Debug, Clone)]
pub(super) enum SemanticItem {
    /// Only Jush writes such an item, so its bytes say it all.
    SentOnly,
    /// A call's result, which only Jush writes too.
    CallOutput,
    Reasoning {
        id: Option<String>,
        encrypted_content: Option<String>,
    },
    FunctionCall {
        call_id: String,
        name: String,
        arguments: serde_json::Value,
    },
    AssistantText(String),
    Recorded(serde_json::Value),
}

impl Encoded {
    /// The body of `meta`, every field but `input`, at least one, and
    /// `input`. `http_only` are the fields an HTTP body has besides, such as
    /// `"stream":true`; empty for none.
    pub fn new(meta: &impl Serialize, input: Vec<InputItem<'_>>, http_only: &'static str) -> Self {
        let meta = String::from_utf8(json_body(meta)).expect("a JSON body is UTF-8");
        Self {
            meta: meta.into(),
            http_only,
            items: input.into_iter().map(EncodedItem::new).collect(),
        }
    }

    /// The body as an HTTP request carries it.
    pub fn http(&self) -> Bytes {
        Bytes::from(self.object("", self.http_only, self.items.iter()).into_bytes())
    }

    /// The whole request as a socket's message.
    pub(super) fn whole(&self) -> Utf8Bytes {
        self.object(CREATE, "", self.items.iter()).into()
    }

    /// The request as a socket's message that goes on from the response
    /// `previous`, with the items at `places`.
    pub(super) fn increment(&self, previous: &str, places: &[usize]) -> Utf8Bytes {
        let previous = serde_json::to_string(previous).expect("an id serializes to JSON");
        let items = places.iter().map(|place| &self.items[*place]);
        self.object(CREATE, &format!("\"previous_response_id\":{previous}"), items).into()
    }

    /// The object of `first`, the meta fields, `more` and `items` as `input`.
    fn object<'a>(&self, first: &str, more: &str, items: impl Iterator<Item = &'a EncodedItem> + Clone) -> String {
        let fields = &self.meta[1..self.meta.len() - 1];
        let size: usize = items.clone().map(|item| item.json.len() + 1).sum();
        let mut object = String::with_capacity(first.len() + fields.len() + more.len() + size + 16);
        object.push('{');
        object.push_str(first);
        object.push_str(fields);
        if !more.is_empty() {
            object.push(',');
            object.push_str(more);
        }
        object.push_str(",\"input\":[");
        for (index, item) in items.enumerate() {
            if index > 0 {
                object.push(',');
            }
            object.push_str(&item.json);
        }
        object.push_str("]}");
        object
    }
}

/// What makes a socket's message a request.
const CREATE: &str = "\"type\":\"response.create\",";

impl EncodedItem {
    fn new(item: InputItem<'_>) -> Self {
        let json = serde_json::to_string(&item).expect("an input item serializes to JSON");
        let semantic = match item {
            InputItem::Developer(_) | InputItem::ConfigurationUpdate(_) | InputItem::User(_) => SemanticItem::SentOnly,
            InputItem::FunctionCallOutput(_) => SemanticItem::CallOutput,
            InputItem::Reasoning(reasoning) => SemanticItem::Reasoning {
                id: reasoning.id,
                encrypted_content: reasoning.encrypted_content,
            },
            InputItem::FunctionCall(_) => function_call(&json),
            InputItem::Assistant(_) => assistant_text(&json),
            InputItem::Recorded(_) => {
                serde_json::from_str(&json).map_or(SemanticItem::SentOnly, SemanticItem::Recorded)
            }
        };
        Self {
            digest: Sha256::digest(json.as_bytes()).into(),
            json,
            semantic,
        }
    }
}

fn function_call(json: &str) -> SemanticItem {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
        return SemanticItem::SentOnly;
    };
    let text = |key: &str| value.get(key).and_then(serde_json::Value::as_str);
    let (Some(call_id), Some(name), Some(arguments)) = (text("call_id"), text("name"), text("arguments")) else {
        return SemanticItem::SentOnly;
    };
    SemanticItem::FunctionCall {
        call_id: call_id.to_owned(),
        name: name.to_owned(),
        arguments: parsed_arguments(arguments),
    }
}

/// A call's arguments as JSON, or as the text they are when they are none.
pub(super) fn parsed_arguments(arguments: &str) -> serde_json::Value {
    serde_json::from_str(arguments).unwrap_or_else(|_| serde_json::Value::String(arguments.to_owned()))
}

fn assistant_text(json: &str) -> SemanticItem {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
        return SemanticItem::SentOnly;
    };
    value
        .get("content")
        .and_then(|parts| parts.get(0))
        .and_then(|part| part.get("text"))
        .and_then(serde_json::Value::as_str)
        .map_or(SemanticItem::SentOnly, |text| SemanticItem::AssistantText(text.to_owned()))
}
