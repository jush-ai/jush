//! The replies the user is likely to send next: as a conversation rests after
//! work that ended a turn with an answer, one small request on the user's
//! small model asks for them (`suggestion_request.rs`).
//!
//! Work that ended no turn asks for none, such as a compaction, and neither
//! does a turn that ended without text. What a request answered is stored
//! with the answer it follows (`jush_backend_product_store`), and stays;
//! the conversation's lane sends the newest, so a page the backend's restart
//! reconnects shows what it showed; the page shows it only under that
//! answer. Work that starts while a request runs cancels it, as do an archive
//! and the core's close.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use jush_agent_server::small_request::SmallRequest;
use jush_backend_product_store::suggested_replies::AnsweredReplies;
use jush_core::Core;
use jush_core::conversation::small_requests::SmallRequestFailure;
use jush_core_device_access::root_of;
use jush_core_store::StorageError;
use jush_core_sync::Part;
use jush_plugin_interface::EndedTurn;
use jush_shared_types::{BlockId, ModelSelection};
use jush_web_api_protocol::conversations::TurnOutcome;
use jush_web_api_protocol::ids::ConversationId;
use sha2::{Digest as _, Sha256};
use tokio_util::sync::CancellationToken;
use tracing::Instrument as _;

use super::ConversationList;
use super::suggestion_request::{answer_of, suggestion_request, suggestions_from_response};

/// The suggested replies of a user's conversations.
#[derive(Default)]
pub(super) struct SuggestedReplies {
    /// The turn each conversation had ended last as it last started or
    /// stopped, none before its first: only a later one's answer asks for
    /// suggestions.
    ended: RefCell<HashMap<ConversationId, Option<BlockId>>>,
    /// Each conversation's request in flight, by its number, which tells it
    /// from a request it replaced.
    in_flight: Rc<RefCell<HashMap<ConversationId, (u64, CancellationToken)>>>,
    /// The number of the next request.
    next: Cell<u64>,
}

impl SuggestedReplies {
    /// Stops the conversation `id`'s request, as work that starts and an
    /// archive do; the page offers an archived conversation's none.
    pub(super) fn stop(&self, id: &ConversationId) {
        if let Some((_, cancel)) = self.in_flight.borrow_mut().remove(id) {
            cancel.cancel();
        }
    }

    /// Stops every request, as the core's close does.
    pub(super) fn abort_all(&self) {
        for (_, cancel) in self.in_flight.borrow_mut().drain().map(|(_, request)| request) {
            cancel.cancel();
        }
    }
}

/// Follows the conversation's work: as it starts, stops its request and notes
/// the turn that had ended last; as it stops, asks for suggestions when a
/// turn ended since, `last_turn`, with an answer. A stop whose start came too
/// close before it to be told is one that brings a turn the user `asked` for.
pub(super) fn follow(core: &Core, conversation: &ConversationId, running: bool, last_turn: Option<&EndedTurn>, asked: bool) {
    if core.is_closing() {
        return;
    }
    let suggested = &ConversationList::of(core).suggested_replies;
    let last = last_turn.map(|turn| turn.id.clone());
    if running {
        suggested.stop(conversation);
        suggested.ended.borrow_mut().insert(conversation.clone(), last);
        return;
    }
    let since = match suggested.ended.borrow().get(conversation) {
        Some(before) => last != *before,
        None => asked,
    };
    if !since {
        return;
    }
    suggested.ended.borrow_mut().insert(conversation.clone(), last);
    if !last_turn.is_some_and(|turn| turn.outcome == TurnOutcome::Finished && turn.answer.is_some()) {
        return;
    }
    let Some(tree) = core.agent().tree(&root_of(conversation)) else {
        return;
    };
    let session = tree.root().session();
    let transcript = session.transcript();
    let Some(answer) = answer_of(&transcript.blocks) else {
        return;
    };
    if let Some(request) = suggestion_request(&transcript.blocks, &answer.id) {
        start(core, conversation.clone(), answer.id.clone(), request);
    }
}

/// Starts the request for the answer `answer` of the conversation `id`, and
/// returns at once. The user's switch is read as it starts; off, it asks
/// nothing. A failure is logged and keeps none; either way its end tells the
/// conversation's pages.
fn start(core: &Core, id: ConversationId, answer: BlockId, request: SmallRequest) {
    let list = ConversationList::of(core);
    let suggested = &list.suggested_replies;
    let cancel = CancellationToken::new();
    let number = suggested.next.get();
    suggested.next.set(number + 1);
    if let Some((_, earlier)) = suggested.in_flight.borrow_mut().insert(id.clone(), (number, cancel.clone())) {
        earlier.cancel();
    }
    let in_flight = suggested.in_flight.clone();
    let store = list.store().clone();
    let held = core.this();
    core.tasks().spawn_local(
        async move {
            let started = std::time::Instant::now();
            // The small model, once resolved, which the end's log line names.
            let mut small = None;
            let ended = async {
                if !ConversationList::of(&held).store().preferences().await?.suggests_replies() {
                    return Ok::<_, Failure>("off");
                }
                let instruction_hash = instruction_hash(&request.instruction);
                let response = held.small_request(&id, request, &mut small, cancel.clone()).await?;
                // Stopped, or replaced by a later request: what it brought is stale.
                let current = in_flight.borrow().get(&id).is_some_and(|(of, _)| *of == number);
                let Some(answering) = small.as_ref().filter(|_| current && !cancel.is_cancelled()) else {
                    return Ok("aborted");
                };
                let replies = response.as_deref().map(suggestions_from_response).unwrap_or_default();
                let outcome = if replies.is_empty() { "none" } else { "kept" };
                let answered = AnsweredReplies {
                    block_id: answer.clone(),
                    provider_id: answering.provider_id.to_string(),
                    model: answering.model.id.to_string(),
                    instruction_hash,
                    response,
                    replies,
                };
                store.keep_suggested_replies(id.clone(), answered).await?;
                Ok(outcome)
            }
            .await;
            log(&id, small.as_ref(), started, &ended);
            {
                let mut in_flight = in_flight.borrow_mut();
                if in_flight.get(&id).is_some_and(|(of, _)| *of == number) {
                    in_flight.remove(&id);
                }
            }
            held.mark(Part::Metadata(id));
        }
        .in_current_span(),
    );
}

/// Why a request kept nothing.
#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Request(#[from] SmallRequestFailure),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

/// A hash of `instruction`, which tells the answers of one text from another's
/// with no number to raise by hand. Sixteen digits tell a handful of texts apart.
fn instruction_hash(instruction: &str) -> String {
    Sha256::digest(instruction)[..8].iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The line that ends a request: whether it kept suggestions, found none,
/// was off or stopped, or failed. `small` is the small model that answered, none
/// before one was resolved.
fn log(conversation: &ConversationId, small: Option<&ModelSelection>, started: std::time::Instant, ended: &Result<&'static str, Failure>) {
    let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let provider = small.map(|small| small.provider_id.as_str());
    let model = small.map(|small| small.model.id.as_str());
    match ended {
        Ok(outcome) => tracing::info!(event = "suggested_replies.ended", %conversation, provider, model, ms, outcome, "a suggested replies request ended"),
        Err(error) => tracing::warn!(event = "suggested_replies.ended", %conversation, provider, model, ms, outcome = "failed", error = %error, "a suggested replies request ended"),
    }
}
