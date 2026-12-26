//! The push notifications of the user's conversations, and what marks one
//! unread.
//!
//! Three things notify:
//!
//! - a turn of the root that is the user's to hear of and that ends, with an
//!   answer or an error, once the conversation no longer runs;
//! - an agent's request for a credential;
//! - what the agent sends with `jush notify send`.
//!
//! Each goes, in the background and in the order they came, to the subscriptions
//! that chose it, but those of a session one of whose pages shows its
//! conversation, as the pages say on their synchronization channels. A page that
//! closes or loses its connection therefore stops holding its conversation's
//! notifications back. The accounts service's sender delivers it.
//!
//! A turn is the user's to hear of when the user's message or steer or an
//! unread schedule's message started or joined it. One another conversation or
//! a quiet schedule started is not, and one a command's end or a subagent's
//! message woke is as the turn before it was
//! (`jush_agent_session::AgentSession::take_turn_ends_asked_by_user`). Its
//! agent tells what is worth telling with `jush notify send`. A schedule's
//! message that opens a turn after the user's never hides it (§ Telling turns
//! apart).
//!
//! The same end, kept on the conversation's row, marks the conversation unread
//! in the sidebar, so a dot and the notification of a turn's end never
//! disagree. What the agent sends marks it too, whether or not a browser takes
//! the notification (`Shard::mark_notified`).
//!
//! A turn the user stopped notifies nothing, since the user was there, and
//! the end of a turn notifies no session one of whose pages is in front of
//! the user, focused and visible: the page shows it. The end of a turn that
//! answers an ACP client's prompt, while that client follows the conversation
//! or once it was told the end, neither notifies nor marks the conversation
//! unread: the client shows it (`crate::acp::ShownTurns`).
//!
//! # The device in use
//!
//! A session is in use for [`IN_USE_MINUTES`] after one of its pages said
//! the user acted on it, while that page's channel lives. While another
//! session is in use and its own is not, a subscription quiet while the user
//! is on another device is not notified of the end of a turn: the user is at
//! the other device, which notifies. Who is notified is decided as the turn
//! ends, and nothing is sent to it later. A request
//! that needs the user and what the agent sends reach every subscription that
//! chose them.
//!
//! # Telling turns apart
//!
//! A turn's end is told apart from the turns that ended before by the turn that
//! had ended last when the tree started to work, which the shard keeps while it
//! works. The session keeps the ends of turns the user is to hear of, judged as
//! each turn's inputs and end arrived, and the shard takes them at each rest:
//! the latest of those it took at the rest after work that no ACP client
//! shows is the one notified of, so a turn that starts after it never stands
//! in for it, and a compaction or a retry since changes nothing.
//!
//! - A turn that starts and ends between two status changes still notifies.
//! - Work that ends no turn, such as a compaction or a retry the user stopped,
//!   notifies nothing.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use jush_agent_session::{EndedTurn, TurnOutcome};
use jush_backend_database::push::StoredPushSubscription;
use jush_backend_database::{StorageError, tree};
use jush_backend_device_access::root_of;
use jush_backend_page_sync::Part;
use jush_shared_types::BlockId;
use jush_web_api_protocol::ids::ConversationId;
use jush_web_api_protocol::credential_requests::CredentialRequestId;
use jush_web_api_protocol::push::{ANSWER_START_CHARS, IN_USE_MINUTES, PushMessage};
use jush_web_api_protocol::sessions::SessionId;
use tokio::time::Instant;

use crate::shard::Shard;

/// How long a session stays in use after the last input to one of its pages.
const IN_USE_FOR: Duration = Duration::from_secs(IN_USE_MINUTES * 60);

/// Each session's open pages, by page: what each said on its channel.
type Pages = Rc<RefCell<HashMap<SessionId, HashMap<u64, PageSays>>>>;

/// What one page said on its synchronization channel.
#[derive(Default)]
struct PageSays {
    /// The conversation it shows, focused and visible.
    showing: Option<ConversationId>,
    /// Whether it is focused and visible, in front of the user.
    front: bool,
    /// When the user last acted on it, by the backend's clock.
    used: Option<Instant>,
}

/// What the shard keeps for the notifications of its conversations.
#[derive(Default)]
pub(crate) struct Notifications {
    /// Each conversation whose tree works, with the block that ended its
    /// latest ended turn when the work started.
    working: RefCell<HashMap<ConversationId, Option<BlockId>>>,
    pages: Pages,
    /// The number the next page's synchronization channel is known by.
    next_page: Cell<u64>,
    /// Held while one notification is delivered, so the next goes after it,
    /// to the subscriptions left once its gone ones were removed.
    delivering: tokio::sync::Mutex<()>,
}

/// One page's synchronization channel as the notifications know it, held
/// while the channel lives: what the page shows and when it was used, which
/// the backend forgets when the channel ends.
pub(crate) struct OpenPage {
    pages: Pages,
    session: SessionId,
    page: u64,
}

impl OpenPage {
    /// Notes that the page shows `conversation`, focused and visible, or
    /// none, and whether it is in front of the user.
    pub(crate) fn show(&self, conversation: Option<ConversationId>, front: bool) {
        self.says(|says| {
            says.showing = conversation;
            says.front = front;
        });
    }

    /// Notes that the user acted on the page now.
    pub(crate) fn used(&self) {
        self.says(|says| says.used = Some(Instant::now()));
    }

    fn says(&self, change: impl FnOnce(&mut PageSays)) {
        let mut pages = self.pages.borrow_mut();
        change(
            pages
                .entry(self.session.clone())
                .or_default()
                .entry(self.page)
                .or_default(),
        );
    }
}

impl Drop for OpenPage {
    fn drop(&mut self) {
        let mut pages = self.pages.borrow_mut();
        if let Some(session) = pages.get_mut(&self.session) {
            session.remove(&self.page);
            if session.is_empty() {
                pages.remove(&self.session);
            }
        }
    }
}

/// Where a notification goes now: the subscriptions that chose it, but
/// those it leaves out.
pub(crate) struct Recipients {
    /// The subscriptions it is delivered to.
    pub(crate) now: Vec<StoredPushSubscription>,
    /// How many a page of their session holds back, as it shows the
    /// conversation or, for the end of a turn, is in front of the user.
    pub(crate) shown: usize,
    /// How many stay quiet as the user is on another device.
    elsewhere: usize,
}

impl Notifications {
    /// A page of `session` that opens its synchronization channel, which
    /// shows nothing and was not used until it says.
    pub(crate) fn page(&self, session: SessionId) -> OpenPage {
        let page = self.next_page.get();
        self.next_page.set(page + 1);
        OpenPage {
            pages: self.pages.clone(),
            session,
            page,
        }
    }

    /// Whether a page of `session` shows `conversation`, or is in front of
    /// the user while `front` counts.
    fn shows(&self, session: &SessionId, conversation: &ConversationId, front: bool) -> bool {
        self.pages.borrow().get(session).is_some_and(|pages| {
            pages
                .values()
                .any(|says| says.showing.as_ref() == Some(conversation) || (front && says.front))
        })
    }

    /// The sessions in use now.
    pub(crate) fn in_use(&self) -> Vec<SessionId> {
        let now = Instant::now();
        self.pages
            .borrow()
            .iter()
            .filter(|(_, pages)| {
                pages
                    .values()
                    .filter_map(|says| says.used)
                    .any(|used| used + IN_USE_FOR > now)
            })
            .map(|(session, _)| session.clone())
            .collect()
    }
}

impl Shard {
    pub(crate) fn notifications(&self) -> &Notifications {
        &self.notifications
    }

    /// Whether the conversation's tree works on something whose rest
    /// `follow_turn_end` has yet to judge.
    pub(crate) fn rest_pending(&self, conversation: &ConversationId) -> bool {
        self.notifications.working.borrow().contains_key(conversation)
    }

    /// Follows the conversation's status: as its tree starts to run, notes
    /// the turn that had ended last; as it rests after work that ended a
    /// turn, runs the schedules that wait for it to finish
    /// (`Shard::fire_done`), and notifies of the latest turn the user is to
    /// hear of that ended since and no ACP client shows, unless the user stopped
    /// the last one. Called on each change of the tree's status.
    pub(crate) fn follow_turn_end(&self, conversation: &ConversationId) {
        if self.is_closing() {
            return;
        }
        let tree = self.agent().tree(&root_of(conversation));
        let mut working = self.notifications.working.borrow_mut();
        match tree {
            Some(tree) if tree.is_running() => {
                working
                    .entry(conversation.clone())
                    .or_insert_with(|| tree.root().session().ended_turn());
            }
            // A tree no longer loaded did not end a turn as it closed.
            None => {
                working.remove(conversation);
            }
            Some(tree) => {
                // Keep waiting while this conversation still has live child
                // subagents: it is not truly at rest until its children settle.
                if self.subagents().has_live_children_sync(conversation) {
                    return;
                }
                let is_subagent = tree.is_subagent() || self.subagents().parents_of(conversation).is_some();
                let session = tree.root().session();
                // Taken at every rest, whatever follows, so a turn is
                // notified of at most once, and only at the rest after it.
                // A turn an ACP client shows is the client's, as a page in
                // front of the user shows it.
                let ends = session.take_turn_ends_asked_by_user();
                let taken = ends.len();
                let asked = self.shown_turns().unshown(conversation, ends);
                if taken > 0 && asked.is_none() {
                    tracing::info!(event = "conversation.turn_end_shown", %conversation, "an ACP client shows the ends of the turns it asked for");
                }
                let Some(before) = working.remove(conversation) else {
                    return;
                };
                let ended = session.ended_turn_result().filter(|last| before.as_ref() != Some(&last.id));
                let Some(last) = ended else {
                    // A turn stopped before the model answered leaves no end,
                    // and its subagent rests all the same.
                    if is_subagent {
                        self.settle_rested_subagent(conversation.clone());
                    }
                    return;
                };
                let error = match last.outcome {
                    TurnOutcome::Failed => session.failed_turn().map(|failure| failure.message),
                    _ => None,
                };
                self.fire_done(conversation, last.clone(), error.clone());
                self.settle_wakes_at_rest(conversation, last.clone(), error.clone());
                if is_subagent {
                    self.on_subagent_rest(conversation.clone(), last, error);
                    return;
                }
                // A turn the user stopped last says the user was there.
                if last.outcome == TurnOutcome::Stopped {
                    return;
                }
                let Some(ended) = asked.map(|asked| asked.end) else {
                    return;
                };
                let this = self.this();
                let conversation = conversation.clone();
                self.tasks().spawn_local(async move {
                    this.mark_asked_end(&conversation, &ended).await;
                    this.notify_turn_end(conversation, ended).await;
                });
            }
        }
    }

    /// Keeps `ended` on the conversation's row, which marks it unread until
    /// the user reads it: the output revision at this rest holds the turn's
    /// end.
    async fn mark_asked_end(&self, conversation: &ConversationId, ended: &EndedTurn) {
        let output = self.summary_facts(conversation).await.revision;
        let failed = ended.outcome == TurnOutcome::Failed;
        match self.services().control.mark_ended(conversation.clone(), output, failed).await {
            Ok(true) => self.mark(Part::Conversation(conversation.clone())),
            Ok(false) => {}
            Err(error) => tracing::warn!(
                event = "conversation.unread_unsaved",
                %conversation,
                %error,
                "the end of a turn the user is to hear of was not kept, so it shows as read"
            ),
        }
    }

    /// Marks unread the conversation the sidebar shows for `conversation`,
    /// whose agent sends the user a notification: itself, or the one a
    /// subagent belongs to. A pool worker belongs to none. Answers whether it
    /// marked one.
    pub(crate) async fn mark_notified(&self, conversation: &ConversationId) -> Result<bool, StorageError> {
        let services = self.services();
        let Some(record) = services.control.conversation(conversation.clone()).await? else {
            return Ok(false);
        };
        let shown = match record.subagent {
            _ if record.pool.is_some() => None,
            Some(subagent) => subagent.root_conversation_id,
            None => Some(record.id),
        };
        let Some(shown) = shown else {
            return Ok(false);
        };
        let output = services.conversations.read(&shown, tree::output_revision).await?.unwrap_or_default();
        let marked = services.control.mark_notified(shown.clone(), output).await?;
        if marked {
            self.mark(Part::Conversation(shown));
        }
        Ok(marked)
    }

    /// Notifies of `ended`, a turn the user is to hear of that the
    /// conversation's root ended with an answer or an error.
    async fn notify_turn_end(&self, conversation: ConversationId, ended: EndedTurn) {
        let Some(title) = self.conversation_title(&conversation).await else {
            return;
        };
        let turn = ended.id.as_str().to_owned();
        let message = match ended.outcome {
            TurnOutcome::Answered => PushMessage::TurnFinished {
                conversation_id: conversation,
                title,
                turn,
                answer_start: ended
                    .answer
                    .map(|answer| answer.chars().take(ANSWER_START_CHARS).collect()),
            },
            TurnOutcome::Failed => PushMessage::TurnFailed {
                conversation_id: conversation,
                title,
                turn,
            },
            TurnOutcome::Stopped => return,
        };
        self.push(message, None);
    }

    /// Notifies that an agent of the conversation asks the user to save the
    /// credential `name`.
    pub(crate) fn notify_asked(&self, conversation: &ConversationId, request: CredentialRequestId, name: String) {
        let this = self.this();
        let conversation = conversation.clone();
        self.tasks().spawn_local(async move {
            let Some(title) = this.conversation_title(&conversation).await else {
                return;
            };
            let message = PushMessage::CredentialRequest {
                conversation_id: conversation,
                title,
                request,
                name,
            };
            this.push(message, None);
        });
    }

    /// The conversation's title, null while it has none; none when the
    /// conversation is gone or cannot be read.
    async fn conversation_title(&self, conversation: &ConversationId) -> Option<Option<String>> {
        match self.services().control.conversation(conversation.clone()).await {
            Ok(record) => record.map(|record| record.title),
            Err(error) => {
                tracing::warn!(event = "notification.conversation_read_failed", %conversation, %error, "a conversation was not read for its notification");
                None
            }
        }
    }

    /// Where `message` goes now: to the subscriptions that chose it, but
    /// those of a session a page of which shows its conversation, and,
    /// for the end of a turn, those quiet while the user is on another
    /// device, when another session is in use and theirs is not.
    ///
    /// `in_use` are the sessions in use when the notification came, which
    /// decide it however long it waits for the ones before.
    pub(crate) async fn recipients(&self, message: &PushMessage, in_use: &[SessionId]) -> Result<Recipients, StorageError> {
        let subscriptions = self.services().push.subscriptions(self.user().clone()).await?;
        let mut recipients = Recipients {
            now: Vec::new(),
            shown: 0,
            elsewhere: 0,
        };
        for subscription in subscriptions {
            if !message.chosen_by(&subscription.events) {
                continue;
            }
            if self
                .notifications
                .shows(&subscription.session, message.conversation(), message.can_stay_quiet())
            {
                recipients.shown += 1;
            } else if message.can_stay_quiet()
                && subscription.quiet_while_elsewhere
                && !in_use.is_empty()
                && !in_use.contains(&subscription.session)
            {
                recipients.elsewhere += 1;
            } else {
                recipients.now.push(subscription);
            }
        }
        Ok(recipients)
    }

    /// Delivers `message` in the background, after the notifications before
    /// it: to `recipients`, or else to the subscriptions it goes to then. A
    /// failure is logged.
    pub(crate) fn push(&self, message: PushMessage, recipients: Option<Recipients>) {
        let this = self.this();
        let in_use = self.notifications.in_use();
        self.tasks().spawn_local(async move {
            let _turn = this.notifications.delivering.lock().await;
            let started = std::time::Instant::now();
            let recipients = match recipients {
                Some(recipients) => recipients,
                None => match this.recipients(&message, &in_use).await {
                    Ok(recipients) => recipients,
                    Err(error) => {
                        tracing::warn!(event = "push_subscriptions.read_failed", user = %this.user(), %error, "the push subscriptions were not read");
                        return;
                    }
                },
            };
            let kind = match &message {
                PushMessage::TurnFinished { .. } => "turn_finished",
                PushMessage::TurnFailed { .. } => "turn_failed",
                PushMessage::CredentialRequest { .. } => "credential_request",
                PushMessage::Agent { .. } => "agent",
            };
            let Recipients { now: recipients, shown: suppressed, elsewhere } = recipients;
            if recipients.is_empty() {
                // No browser chose its kind, or each that did had a page
                // showing its conversation, as `suppressed_by_page` counts,
                // or stays quiet as the user is on another device, as
                // `quiet_elsewhere` counts.
                tracing::info!(
                    event = "notification.unsent",
                    user = %this.user(),
                    conversation = %message.conversation(),
                    kind,
                    suppressed_by_page = suppressed,
                    quiet_elsewhere = elsewhere,
                    "a notification went to no browser"
                );
                return;
            }
            let services = this.services();
            let Some(contact) = services.public_url.get() else {
                // The backend serves only once it listens, which sets it.
                tracing::error!(event = "notification.too_early", conversation = %message.conversation(), "a notification came before the backend listened");
                return;
            };
            let removed = services
                .push
                .deliver(this.user(), &message, &recipients, contact.as_str())
                .await;
            // A push service that refused one is logged by the sender.
            tracing::info!(
                event = "notification.sent",
                user = %this.user(),
                conversation = %message.conversation(),
                kind,
                recipients = recipients.len(),
                suppressed_by_page = suppressed,
                quiet_elsewhere = elsewhere,
                removed_gone = removed,
                ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                "a notification was sent to the push services of its browsers"
            );
            // Each session says whether its browser has notifications on.
            if removed {
                this.mark(jush_backend_page_sync::Part::Sessions);
            }
        });
    }
}
