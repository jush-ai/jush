//! The titles of side questions' cards: one small request beside a side
//! question's first turn, on the user's small model.
//!
//! The request runs beside the turn instead of as a copy of the session, as a
//! compaction's summary does. That keeps the agent's system prompt, tools and
//! history out of a job that needs one message, and makes the title
//! independent of whether the turn succeeds.
//!
//! A conversation has no title in the core: whoever lists conversations names
//! them, with the same request (`crates/backend-user-shard/src/list/titles.rs`).

use tracing::Instrument as _;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use jush_agent_server::title::{title_from_response, title_request};
use jush_core_store::StorageError;
use jush_shared_types::{ModelSelection, NodeId};
use jush_web_api_protocol::ids::ConversationId;
use futures_util::future::LocalBoxFuture;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use super::small_requests::{SmallRequestFailure, SmallRequests};

/// The title requests of a core's side questions.
pub(crate) struct Titles {
    small_requests: Rc<SmallRequests>,
    /// Off, no request starts: a card keeps showing its question.
    enabled: bool,
    /// What stops each request in flight, by its conversation and its side
    /// question.
    in_flight: Rc<RefCell<HashMap<(ConversationId, NodeId), CancellationToken>>>,
}

/// What writes a side question's generated title.
pub(crate) type WriteTitle = Box<dyn FnOnce(String) -> LocalBoxFuture<'static, Result<(), StorageError>>>;

impl Titles {
    pub(super) fn new(small_requests: Rc<SmallRequests>, enabled: bool) -> Self {
        Self {
            small_requests,
            enabled,
            in_flight: Rc::default(),
        }
    }

    /// Starts a request titling the side question `side` of `conversation`
    /// after `message`, the words it asks about with its question, on
    /// `tasks`, and returns at once; `write` writes the title the request
    /// brought. A failure is logged and writes nothing.
    pub(crate) fn start(
        &self,
        tasks: &TaskTracker,
        conversation: ConversationId,
        side: NodeId,
        selection: ModelSelection,
        message: String,
        write: WriteTitle,
    ) {
        if !self.enabled {
            return;
        }
        let Some(small) = title_request(&message) else {
            return;
        };
        let cancel = CancellationToken::new();
        let key = (conversation.clone(), side);
        self.in_flight.borrow_mut().insert(key.clone(), cancel.clone());
        let small_requests = self.small_requests.clone();
        let in_flight = self.in_flight.clone();
        tasks.spawn_local(async move {
            let started = std::time::Instant::now();
            // The small model, once resolved, which the end's log line names.
            let mut answering = None;
            let titled = async {
                let model = answering.insert(small_requests.resolve(&selection).await?);
                let answer = small_requests.run_on(&conversation, model, small, cancel.clone()).await?;
                Ok::<&'static str, TitleFailure>(match answer.as_deref().and_then(title_from_response) {
                    Some(_) if cancel.is_cancelled() => "aborted",
                    Some(title) => {
                        write(title).await?;
                        "set"
                    }
                    None => "empty",
                })
            };
            let titled = titled.await;
            log_title(&key, answering.as_ref(), started, &titled);
            in_flight.borrow_mut().remove(&key);
        }
        .in_current_span());
    }

    /// Aborts the requests of the conversation `id`, as its deletion does.
    pub(crate) fn abort(&self, id: &ConversationId) {
        for ((conversation, _), cancel) in self.in_flight.borrow().iter() {
            if conversation == id {
                cancel.cancel();
            }
        }
    }

    /// Aborts every request, as the core's close does.
    pub(crate) fn abort_all(&self) {
        for cancel in self.in_flight.borrow().values() {
            cancel.cancel();
        }
    }
}

/// Why a request wrote nothing.
#[derive(Debug, thiserror::Error)]
enum TitleFailure {
    #[error(transparent)]
    Request(#[from] SmallRequestFailure),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

/// The line that ends a title request: whether it set a title, found no text
/// to title or an answer to take one from, was stopped, or failed. `small` is
/// the small model that answered, none before one was resolved.
fn log_title(
    (conversation, side): &(ConversationId, NodeId),
    small: Option<&ModelSelection>,
    started: std::time::Instant,
    titled: &Result<&'static str, TitleFailure>,
) {
    let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let provider = small.map(|small| small.provider_id.as_str());
    let model = small.map(|small| small.model.id.as_str());
    match titled {
        Ok(outcome) => {
            tracing::info!(event = "title.ended", %conversation, %side, provider, model, ms, outcome, "a title request ended");
        }
        Err(error) => {
            tracing::warn!(event = "title.ended", %conversation, %side, provider, model, ms, outcome = "failed", %error, "a title request ended");
        }
    }
}
