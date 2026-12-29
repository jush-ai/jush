//! The titles conversations get from their first messages: the message's
//! opening at once, then one the user's small model writes beside the first
//! turn, only while the title is still the one its request began from.
//!
//! The request runs beside the first turn instead of as a copy of the
//! session, as a compaction's summary does. That keeps the agent's system
//! prompt, tools and history out of a job that needs one message, and makes
//! the title independent of whether the first turn succeeds.
//!
//! An archive, a deletion and the core's close stop a request.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

use jush_agent_server::title::{title_from_message, title_from_response, title_request};
use jush_backend_product_store::ProductStore;
use jush_core::Core;
use jush_core::conversation::small_requests::SmallRequestFailure;
use jush_core_store::StorageError;
use jush_shared_types::ModelSelection;
use jush_web_api_protocol::ids::ConversationId;
use tokio_util::sync::CancellationToken;
use tracing::Instrument as _;

use super::ConversationList;

/// The title requests of a user's conversations.
#[derive(Default)]
pub(super) struct Titles {
    /// What stops each request in flight. A conversation has at most one,
    /// since only its first message starts one.
    in_flight: Rc<RefCell<HashMap<ConversationId, CancellationToken>>>,
}

impl Titles {
    /// Stops the request of the conversation `id`.
    pub(super) fn abort(&self, id: &ConversationId) {
        if let Some(cancel) = self.in_flight.borrow().get(id) {
            cancel.cancel();
        }
    }

    /// Stops every request.
    pub(super) fn abort_all(&self) {
        for cancel in self.in_flight.borrow().values() {
            cancel.cancel();
        }
    }
}

/// Titles the user's conversation `id` after its first message, which says
/// `text`, when its title is still the placeholder.
pub(super) async fn title_first_message(core: &Core, id: &ConversationId, text: &str) -> Result<(), StorageError> {
    let title = title_from_message(text);
    // A first message without text starts none; the placeholder stays.
    if title.is_empty() {
        return Ok(());
    }
    let list = ConversationList::of(core);
    if !list.store().title_from_first_message(id.clone(), title.clone()).await? {
        return Ok(());
    }
    super::pools::title_changed(core, id).await;
    if core.services().conversation_tuning.titles && !core.is_closing() {
        start(core, id.clone(), text.to_owned(), title);
    }
    Ok(())
}

/// Starts the request of the conversation `id`, whose first message says
/// `message` and whose title is `from`, and returns at once. A failure is
/// logged and writes nothing.
fn start(core: &Core, id: ConversationId, message: String, from: String) {
    let cancel = CancellationToken::new();
    let list = ConversationList::of(core);
    let in_flight = list.titles.in_flight.clone();
    in_flight.borrow_mut().insert(id.clone(), cancel.clone());
    let store = list.store().clone();
    let held = core.this();
    // The title logs under what asked for it, such as a socket's send.
    core.tasks().spawn_local(
        async move {
            let started = Instant::now();
            // The small model, once resolved, which the end's log line names.
            let mut answering = None;
            let titled = generate(&held, &store, &id, &message, from, &cancel, &mut answering).await;
            log(&id, answering.as_ref(), started, &titled);
            in_flight.borrow_mut().remove(&id);
            if matches!(titled, Ok("set")) { super::pools::title_changed(&held, &id).await; }
        }
        .in_current_span(),
    );
}

/// Why a request wrote nothing.
#[derive(Debug, thiserror::Error)]
enum TitleFailure {
    #[error(transparent)]
    Request(#[from] SmallRequestFailure),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

/// Asks the small model for a title of the conversation `id` and writes it,
/// unless the request is stopped first. Answers how it ended: `set`, `empty`
/// for a message or an answer with no title in it, or `aborted`; `answering`
/// holds the small model once resolved.
async fn generate(
    core: &Core,
    store: &ProductStore,
    id: &ConversationId,
    message: &str,
    from: String,
    cancel: &CancellationToken,
    answering: &mut Option<ModelSelection>,
) -> Result<&'static str, TitleFailure> {
    let Some(request) = title_request(message) else {
        return Ok("empty");
    };
    let answer = core.small_request(id, request, answering, cancel.clone()).await?;
    if cancel.is_cancelled() {
        return Ok("aborted");
    }
    let Some(title) = answer.as_deref().and_then(title_from_response) else {
        return Ok("empty");
    };
    Ok(if store.generated_title(id.clone(), title, from).await? { "set" } else { "unchanged" })
}

/// The line that ends a title request. `small` is the small model that
/// answered, none before one was resolved.
fn log(
    conversation: &ConversationId,
    small: Option<&ModelSelection>,
    started: Instant,
    titled: &Result<&'static str, TitleFailure>,
) {
    let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let provider = small.map(|small| small.provider_id.as_str());
    let model = small.map(|small| small.model.id.as_str());
    match titled {
        Ok(outcome) => tracing::info!(event = "title.ended", %conversation, provider, model, ms, outcome, "a title request ended"),
        Err(error) => tracing::warn!(event = "title.ended", %conversation, provider, model, ms, outcome = "failed", %error, "a title request ended"),
    }
}
