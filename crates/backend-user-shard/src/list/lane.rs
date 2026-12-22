//! What the server adds to a conversation's lane for a page of the web app:
//! what the list keeps beside the conversation, its draft, its messages saved
//! for later, its shares and its suggested replies, as they change; and the
//! archive, which refuses every frame but those that follow.

use std::cell::RefCell;
use std::rc::Rc;

use futures_util::future::LocalBoxFuture;
use jush_conversation_lane_protocol::{ClientContent, ClientFrame, Followed};
use jush_core::Core;
use jush_core::conversation::{LaneSide, SavedSend, SavedTurn};
use jush_core_store::StorageError;
use jush_core_sync::{Part, etag_of};
use jush_shared_gates::KeyedPermit;
use jush_shared_types::TurnId;
use jush_web_api_protocol::conversations::ConversationFrame;
use jush_web_api_protocol::drafts::{ATTACHMENT_MARK, DraftFile};
use jush_web_api_protocol::error::ErrorCode;
use jush_web_api_protocol::ids::ConversationId;
use jush_web_api_protocol::saved::SavedMessage;

use super::{ConversationList, ListRefusal};
use crate::server_starter::ServerCore;
use crate::shares::shares_of;

/// The server's side of one page's lane of one conversation.
pub struct ListLane {
    core: Rc<Core>,
    conversation: ConversationId,
    held: RefCell<Held>,
}

/// What the page holds of the values it follows: the revision of the draft,
/// and the entity tag of each other; none for a value it does not follow.
#[derive(Default)]
struct Held {
    draft: Option<u64>,
    saved: Option<String>,
    shares: Option<String>,
    suggested_replies: Option<String>,
}

impl ListLane {
    pub fn new(core: &Rc<Core>, conversation: &ConversationId) -> Self {
        Self {
            core: core.clone(),
            conversation: conversation.clone(),
            held: RefCell::default(),
        }
    }

    /// Adds to `frames` those of the values whose version now is another
    /// than the page holds, which it holds from then on.
    async fn read(&self, frames: &mut Vec<ConversationFrame>) -> Result<(), StorageError> {
        let store = ConversationList::of(&self.core).store();
        let id = &self.conversation;
        let (saved, shares, suggested, draft) = {
            let held = self.held.borrow();
            (held.saved.is_some(), held.shares.is_some(), held.suggested_replies.is_some(), held.draft)
        };
        if saved {
            let saved = store.saved_listing(id.clone()).await?;
            let etag = etag_of(&saved);
            if replaced(&mut self.held.borrow_mut().saved, &etag) {
                frames.push(ConversationFrame::Saved { saved, etag });
            }
        }
        if shares {
            let shares = shares_of(self.core.server_services(), self.core.user(), id).await?;
            let etag = etag_of(&shares);
            if replaced(&mut self.held.borrow_mut().shares, &etag) {
                frames.push(ConversationFrame::Shares { shares, etag });
            }
        }
        if suggested {
            let replies = store.suggested_replies(id.clone()).await?;
            let etag = etag_of(&replies);
            if replaced(&mut self.held.borrow_mut().suggested_replies, &etag) {
                frames.push(ConversationFrame::SuggestedReplies { replies, etag });
            }
        }
        if let Some(held) = draft
            && store.conversation(id.clone()).await?.is_some_and(|row| row.draft_revision > held)
        {
            let draft = store.draft(id.clone()).await?;
            self.held.borrow_mut().draft = Some(draft.revision);
            frames.push(ConversationFrame::Draft { draft });
        }
        Ok(())
    }

    async fn saved_send(&self, id: &str, turn: &TurnId) -> Result<SavedSend, StorageError> {
        let list = ConversationList::of(&self.core);
        let store = list.store();
        let conversation = &self.conversation;
        let sharers = store.saved_sharers(conversation.clone()).await?;
        let sending = Sending {
            core: self.core.clone(),
            conversation: conversation.clone(),
            message: id.to_owned(),
            turn: turn.clone(),
            _turn: list.sends.acquire(sharers.key).await,
        };
        if let Some(message) = store.saved_message(conversation.clone(), id.to_owned()).await? {
            return Ok(SavedSend::Listed { content: content_of(message), turn: Box::new(sending) });
        }
        Ok(match store.sent_as(conversation.clone(), id.to_owned()).await? {
            Some(sent) if sent == *turn => SavedSend::Sent,
            _ => SavedSend::Gone { turn: Some(Box::new(sending)) },
        })
    }
}

/// Makes `held`, the tag of a value the page follows, `etag`, and answers
/// whether it was another; false for a value the page stopped following
/// meanwhile.
fn replaced(held: &mut Option<String>, etag: &str) -> bool {
    match held {
        Some(held) if held != etag => {
            etag.clone_into(held);
            true
        }
        _ => false,
    }
}

impl LaneSide for ListLane {
    fn refuses<'a>(&'a self, frame: &'a ClientFrame) -> LocalBoxFuture<'a, Option<(ErrorCode, String)>> {
        Box::pin(async move {
            // An archived conversation is followed to hear of its restoring.
            if matches!(frame, ClientFrame::Follow { .. } | ClientFrame::Unfollow { .. } | ClientFrame::Close {}) {
                return None;
            }
            match ConversationList::of(&self.core).store().archived(self.conversation.clone()).await {
                Ok(Some(true)) => Some((ErrorCode::ConversationArchived, ARCHIVED.to_owned())),
                Ok(_) => None,
                Err(error) => {
                    let refusal = ListRefusal::from(error);
                    Some((refusal.code().0, refusal.to_string()))
                }
            }
        })
    }

    fn opened(&self, draft: u64) {
        self.held.borrow_mut().draft = Some(draft);
    }

    fn follows(&self, value: &Followed, tag: Option<String>) {
        let mut held = self.held.borrow_mut();
        match value {
            Followed::Saved => held.saved = tag,
            Followed::Shares => held.shares = tag,
            Followed::SuggestedReplies => held.suggested_replies = tag,
            // The core's own.
            Followed::Metadata | Followed::Agents | Followed::Transcript { .. } => {}
        }
    }

    fn changed(&self) -> LocalBoxFuture<'_, Vec<ConversationFrame>> {
        Box::pin(async move {
            let mut frames = Vec::new();
            if let Err(error) = self.read(&mut frames).await {
                tracing::warn!(
                    event = "conversation_view.read_failed",
                    conversation = %self.conversation,
                    error = &error as &dyn std::error::Error,
                    "what the list keeps of a conversation was not read for its page"
                );
            }
            // What was read counts as held by the page, so it goes.
            frames
        })
    }

    fn saved<'a>(&'a self, id: &'a str, turn: &'a TurnId) -> LocalBoxFuture<'a, Result<SavedSend, String>> {
        Box::pin(async move { self.saved_send(id, turn).await.map_err(|error| error.to_string()) })
    }
}

/// What a page or an agent reads as it starts work in an archived
/// conversation.
pub(super) const ARCHIVED: &str = "Restore the conversation before writing to it";

/// The send of a message saved for later, which holds its turn among the
/// sends of its list.
struct Sending {
    core: Rc<Core>,
    conversation: ConversationId,
    message: String,
    turn: TurnId,
    _turn: KeyedPermit<String>,
}

impl SavedTurn for Sending {
    /// Takes the message off its list. One removed meanwhile is gone
    /// already. A failure leaves it listed though sent; it is logged, since
    /// the send it follows has happened and has its own answer.
    fn taken(self: Box<Self>) -> LocalBoxFuture<'static, ()> {
        Box::pin(async move {
            let Self { core, conversation, message, turn, _turn } = *self;
            match ConversationList::of(&core).store().take_saved(conversation.clone(), message, turn).await {
                Ok(true) => saved_changed(&core, &conversation).await,
                Ok(false) => {}
                Err(error) => tracing::error!(
                    event = "saved_message.stuck",
                    %conversation,
                    error = &error as &dyn std::error::Error,
                    "a sent message saved for later stayed on its list"
                ),
            }
        })
    }
}

/// Tells every page that shows a conversation whose list of saved messages
/// `conversation` shows, its project's conversations when the project shares
/// one, that the list changed, and the projects' record its count when it is
/// a project's. A failed read tells the conversation's own pages.
async fn saved_changed(core: &Core, conversation: &ConversationId) {
    match ConversationList::of(core).store().saved_sharers(conversation.clone()).await {
        Ok(sharers) => {
            for sharer in sharers.conversations {
                core.mark(Part::Metadata(sharer));
            }
            if sharers.project {
                core.mark(Part::Projects);
            }
        }
        Err(error) => {
            tracing::warn!(
                event = "saved_message.sharers_unread",
                %conversation,
                error = &error as &dyn std::error::Error,
                "the conversations that share a saved messages list were not read"
            );
            core.mark(Part::Metadata(conversation.clone()));
        }
    }
}

/// The content a saved message sends: its text split at the marks where its
/// files stand, as the page joins a message's content, without the blank space
/// at its ends.
fn content_of(message: SavedMessage) -> Vec<ClientContent> {
    let mut files = message.files.into_iter().map(|file| match file {
        DraftFile::Upload {
            r#ref, file_name, ..
        } => ClientContent::Upload {
            r#ref: r#ref.into_string(),
            file_name,
        },
        DraftFile::RemoteFile { device_id, path } => ClientContent::RemoteFile { device_id, path },
    });
    let parts: Vec<&str> = message.text.split(ATTACHMENT_MARK).collect();
    let last = parts.len() - 1;
    let mut content = Vec::new();
    for (index, part) in parts.into_iter().enumerate() {
        let part = if index == 0 { part.trim_start() } else { part };
        let part = if index == last { part.trim_end() } else { part };
        if !part.trim().is_empty() {
            content.push(ClientContent::Text {
                text: part.to_owned(),
            });
        }
        if index < last {
            content.extend(files.next());
        }
    }
    // Files without a mark follow the text.
    content.extend(files);
    content
}
