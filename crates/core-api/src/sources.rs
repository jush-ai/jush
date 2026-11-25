//! The blocks a Markdown document's preview draws from fenced blocks
//! `jush-<tag>`, such as a widget's page in a `jush-widget` block.
//!
//! - `POST /api/source-blocks { plugin, tag, source }`: the plugin reads
//!   the source into the block's facts and its HTML document
//!   (`SourceBlock` in `crates/plugin-interface/src/request.rs`). The
//!   backend holds the document by the source's SHA-256, its ID, and answers
//!   the ID and the facts.
//! - `GET /api/plugins/:plugin/sources/:tag/:id`: the held document, which
//!   the block's component frames as it frames a reply block's
//!   (`blocks.rs`), sandboxed into an opaque origin.
//!
//! The plugin keeps nothing of a source, so the backend holds each document
//! in memory, once per user, plugin, tag and ID, while the page may still
//! frame it: a day after the last request that named it, and within
//! `HELD_PER_USER` bytes for each user, the documents named longest ago let
//! go first. A start drops them all. A frame whose document is gone tells the
//! preview, which asks for its block again.
//!
//! Neither route answers for a plugin the user has turned off: the preview
//! shows the block's code then, as it does for a block the plugin cannot
//! draw. A program's page reads only the documents it asked for itself.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use jush_web_api_protocol::ids::{ConversationId, UserId};
use jush_web_api_protocol::plugins::{SourceBlockAnswer, SourceBlockFacts, SourceBlockRead};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::api::Api;
use crate::blocks::{served, unavailable};
use crate::body::JsonBody;
use crate::caller::CallerOf;
use crate::error::ApiError;

/// How long a document is held after the last request that named it: a
/// preview open for a day still frames its blocks again, such as in a new
/// appearance, without the page asking for them anew.
const HELD_FOR: Duration = Duration::from_secs(24 * 60 * 60);

/// How many bytes of documents the backend holds for one user. A request may
/// bring a source of up to the body limit, and nothing else bounds how many
/// a user's previews ask for in a day; past it, the documents named longest
/// ago are let go, and a preview that frames one again asks for it anew.
const HELD_PER_USER: usize = 32 * 1024 * 1024;

/// The documents of the blocks drawn from sources, in memory.
#[derive(Default)]
pub struct SourceDocuments {
    held: Mutex<HashMap<SourceKey, Held>>,
}

/// Whose block a document is: the user's, or the conversation's of a
/// program's page of the user's, of the plugin's tag, by its ID.
#[derive(Clone, PartialEq, Eq, Hash)]
struct SourceKey {
    user: UserId,
    page: Option<ConversationId>,
    plugin: String,
    tag: String,
    id: String,
}

struct Held {
    document: Arc<str>,
    facts: Value,
    used: Instant,
}

impl SourceDocuments {
    /// The block `key` names while it is held, which keeps it another day;
    /// those past their day are let go first.
    fn named(&self, key: &SourceKey) -> Option<(Arc<str>, Value)> {
        let mut held = self.held.lock().expect("the source documents are intact");
        held.retain(|_, block| block.used.elapsed() < HELD_FOR);
        let block = held.get_mut(key)?;
        block.used = Instant::now();
        Some((block.document.clone(), block.facts.clone()))
    }

    /// Holds the block `key` names, letting go of those past their day, and
    /// of the user's named longest ago while theirs pass `HELD_PER_USER`.
    fn hold(&self, key: SourceKey, document: String, facts: Value) {
        let mut held = self.held.lock().expect("the source documents are intact");
        held.retain(|_, block| block.used.elapsed() < HELD_FOR);
        let user = key.user.clone();
        held.insert(key.clone(), Held { document: document.into(), facts, used: Instant::now() });
        let mut theirs: Vec<(SourceKey, Instant, usize)> = held
            .iter()
            .filter(|(each, _)| each.user == user && **each != key)
            .map(|(each, block)| (each.clone(), block.used, block.document.len()))
            .collect();
        let mut bytes = theirs.iter().map(|(_, _, size)| size).sum::<usize>() + held[&key].document.len();
        theirs.sort_by_key(|(_, used, _)| *used);
        for (oldest, _, size) in theirs {
            if bytes <= HELD_PER_USER {
                break;
            }
            held.remove(&oldest);
            bytes -= size;
        }
    }
}

/// Whether `user`'s plugin draws the blocks of `tag` from their sources now.
async fn draws(state: &Api, user: &UserId, plugin: &str, tag: &str) -> Result<bool, ApiError> {
    let (plugin, tag) = (plugin.to_owned(), tag.to_owned());
    state
        .shards
        .of(user)
        .call(move |core, _| async move { core.plugins().draws_source_blocks(&plugin, &tag).await })
        .await?
        .map_err(crate::plugins::refused)
}

/// `POST /source-blocks { plugin, tag, source }`: the block `source` draws
/// as, its plugin asked once while the backend holds its document.
pub(crate) async fn read(
    State(state): State<Api>,
    CallerOf(caller): CallerOf,
    JsonBody(read): JsonBody<SourceBlockRead>,
) -> Result<Json<SourceBlockAnswer>, ApiError> {
    let user = caller.principal().clone();
    let id = format!("{:x}", Sha256::digest(read.source.as_bytes()));
    let page = caller.scope().map(|scope| scope.conversation().clone());
    let key = SourceKey { user: user.clone(), page, plugin: read.plugin, tag: read.tag, id };
    if !draws(&state, &user, &key.plugin, &key.tag).await? {
        return Ok(Json(SourceBlockAnswer { source_block: None }));
    }
    if let Some((_, facts)) = state.sources.named(&key) {
        return Ok(Json(SourceBlockAnswer { source_block: Some(SourceBlockFacts { id: key.id, facts }) }));
    }
    let (plugin, tag, source) = (key.plugin.clone(), key.tag.clone(), read.source);
    let block = state
        .shards
        .of(&user)
        .call(move |core, cancel| async move { core.plugins().source_block(&plugin, &tag, source, cancel).await })
        .await?
        .map_err(crate::plugins::refused)?;
    let Some(block) = block else {
        return Ok(Json(SourceBlockAnswer { source_block: None }));
    };
    let id = key.id.clone();
    state.sources.hold(key, block.document, block.facts.clone());
    Ok(Json(SourceBlockAnswer { source_block: Some(SourceBlockFacts { id, facts: block.facts }) }))
}

/// `GET /plugins/:plugin/sources/:tag/:id`: the document of a block drawn
/// from a source while the backend holds it.
pub(crate) async fn document(
    State(state): State<Api>,
    CallerOf(caller): CallerOf,
    Path((plugin, tag, id)): Path<(String, String, String)>,
) -> Response {
    let user = caller.principal().clone();
    let page = caller.scope().map(|scope| scope.conversation().clone());
    match draws(&state, &user, &plugin, &tag).await {
        Ok(true) => {}
        Ok(false) => return unavailable(StatusCode::NOT_FOUND).await,
        Err(error) => return unavailable(error.into_response().status()).await,
    }
    match state.sources.named(&SourceKey { user, page, plugin, tag, id }) {
        Some((document, _)) => served(Some(document.to_string())).await,
        None => unavailable(StatusCode::NOT_FOUND).await,
    }
}
