//! When the failure of a root's last turn passes, and what the turn does then.
//!
//! What arrives after a failed turn has the turn go on. The shard looks at the
//! failure as the root comes to rest and says at once that it has passed,
//! unless its vendor named when it takes requests again, such as a usage limit
//! that resets at 09:00, and that time is still to come. Until then the turn
//! waits, and takes what arrives into itself:
//!
//! ```text
//!               no time to come
//! root rests ───────────────────────────────► passed: what arrived, or
//! after a  │                                  arrives, has the turn go on
//! failure  │ a time to come                       ▲
//!          ▼                                      │
//!     row written ──► timer sleeps ──► row taken ─┤
//!                         │                       │
//!                         └─ a request could ─────┘
//!                            succeed before
//! ```
//!
//! - A request could succeed before the time when the conversation uses another
//!   model, or as its entry's accounts say (`failure_facts.rs`). The shard looks
//!   again as either changes, and before a message from outside the tree is
//!   admitted.
//! - At the time, a turn that took nothing is resumed, as the user's Resume
//!   would, when the user's `resumeAtRetry` preference says so at that moment.
//!   A wait that ended before its time keeps its timer for that alone.
//! - A wait goes once its time came, and once the root rests with no failed
//!   turn or with another failure, as after the user acted.
//! - The rows outlast a restart: the backend's start opens the shard of each
//!   user who has one, which arms their timers again without opening any
//!   conversation. A row is taken before its conversation opens, so a turn that
//!   brings the backend down does not run again at each start, and only a few
//!   conversations open at a time.
//! - A turn that failed before its conversation was restored and has no row may
//!   hold messages of any age, so they start nothing, neither as it opens nor
//!   at its time: the next thing that arrives has the turn go on. It waits in
//!   memory alone until something arrives, for `resumeAtRetry`.
//! - A turn a shutdown or a crash interrupted failed at no vendor: nothing
//!   starts as its conversation opens, and a message from outside the tree has
//!   it go on, unless it is about to resume by itself (`restart_resume.rs`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::time::Duration;

use jush_agent_session::{AgentSession, AutomaticResume, TakenInput};
use jush_agent_transcript::INTERRUPTED_CODE;
use jush_backend_database::StorageError;
use jush_backend_database::control::ControlService;
use jush_backend_database::failure_waits::FailureWait;
use jush_backend_database::subagent_conversations::SubagentOutcome;
use jush_backend_database::tree::{self, BlockRead, Transcript};
use jush_backend_device_access::root_of;
use jush_backend_page_sync::Part;
use jush_shared_gates::{KeyedSerialGate, Purpose};
use jush_shared_types::{Block, BlockId, ErrorBlock, SessionPhase, Timestamp};
use jush_web_api_protocol::ids::ConversationId;
use tokio::sync::SemaphorePermit;
use tokio_util::task::AbortOnDropHandle;

use super::failure_facts::{could_succeed, failure_facts, refused_account};
use crate::shard::{Shard, Shards};

/// How long the shard waits between two rounds of looks at the conversations
/// that wait: each answer can bring its account's usage, and so a change of the
/// providers.
const BETWEEN_LOOKS: Duration = Duration::from_secs(1);

/// The conversations whose failed turn waits.
#[derive(Default)]
pub(crate) struct FailureWaits {
    waits: RefCell<HashMap<ConversationId, Armed>>,
    /// One look at a conversation's failure at a time.
    pub(super) looks: KeyedSerialGate<ConversationId>,
    /// The number of the next timer, which tells a timer that fires whether
    /// it is still its conversation's.
    next: Cell<u64>,
}

struct Armed {
    number: u64,
    wait: FailureWait,
    /// The wait has its row: a turn that failed before its session was restored
    /// goes on with what it took only then.
    stored: bool,
    /// The failure, once a look read it.
    failure: Option<Rc<ErrorBlock>>,
    /// The failure passed before its time: nothing is left to look at, and
    /// the timer stays for the user's `resumeAtRetry`.
    passed: bool,
    task: AbortOnDropHandle<()>,
}

/// What a look at the failed last turn of a conversation's root found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FailureLook {
    /// The turn waits, and goes on with what it takes at this time.
    Waits(Timestamp),
    /// The turn goes on now with what it took.
    GoesOn,
    /// No failure waits: what arrives has the turn go on, or the last turn did
    /// not fail.
    Rests,
}

impl FailureWaits {
    /// Ends every timer, for the shard's close; the rows stay for the next
    /// start.
    pub(crate) fn clear(&self) {
        self.waits.borrow_mut().clear();
    }

    /// Deleting a conversation also deletes its wait row by cascade.
    pub(crate) fn forget(&self, conversation: &ConversationId) {
        self.waits.borrow_mut().remove(conversation);
    }

    /// Lets go of the timer `number` of `conversation` as it fires, so that it
    /// runs on: dropping its handle would abort it.
    fn release(&self, conversation: &ConversationId, number: u64) {
        let mut waits = self.waits.borrow_mut();
        if waits.get(conversation).is_some_and(|armed| armed.number == number)
            && let Some(armed) = waits.remove(conversation)
        {
            drop(armed.task.detach());
        }
    }

    /// What `conversation` waits for, and whether that has its row.
    fn of(&self, conversation: &ConversationId) -> Option<(FailureWait, bool)> {
        self.waits
            .borrow()
            .get(conversation)
            .map(|armed| (armed.wait.clone(), armed.stored))
    }

    /// The conversations whose wait has not ended.
    fn waiting(&self) -> Vec<ConversationId> {
        let waits = self.waits.borrow();
        waits.iter().filter(|(_, armed)| !armed.passed).map(|(id, _)| id.clone()).collect()
    }
}

impl Shard {
    /// The conversation's root changed its phase, or its tree opened or went:
    /// looks at the failure of a live root at rest. A root that works changes
    /// nothing, since its action's end decides.
    pub(crate) fn follow_failed_turn(&self, conversation: &ConversationId) {
        if self.is_closing() {
            return;
        }
        let Some(tree) = self.agent().tree(&root_of(conversation)) else {
            return;
        };
        let session = tree.root().session();
        if session.phase() != SessionPhase::Idle {
            return;
        }
        if session.failed_turn().is_none() && self.failure_waits().of(conversation).is_none() {
            return;
        }
        let shard = self.this();
        let conversation = conversation.clone();
        self.tasks().spawn_local(async move {
            shard.look_at_failure(&conversation).await;
        });
    }

    /// Looks at the failure of the conversation's last turn: says that it has
    /// passed, or has the turn wait for the time its vendor named.
    ///
    /// The conversation is one whose tree is open, or one that waits, whose
    /// tree opens when its failure has passed.
    pub(crate) async fn look_at_failure(&self, conversation: &ConversationId) -> FailureLook {
        let _look = self.failure_waits().looks.acquire(conversation.clone()).await;
        let Some(failure) = self.failure_at_rest(conversation).await else {
            return FailureLook::Rests;
        };
        match self.services().control.assignments().may_retry(conversation.clone(), failure.id.clone()).await {
            Ok(true) => {}
            Ok(false) => {
                // A role change retires the retry, not the next message. A
                // reopened transcript still ends in the old error.
                if let Some(tree) = self.agent().tree(&root_of(conversation)) {
                    tree.root().session().failure_passed(&failure.id, TakenInput::Stays);
                }
                return FailureLook::Rests;
            }
            Err(error) => {
                tracing::warn!(event = "failed_turn_wait.read_failed", %conversation, %error);
                return FailureLook::Rests;
            }
        }
        let known = self
            .failure_waits()
            .of(conversation)
            .filter(|(wait, _)| wait.error == failure.id);
        if known.is_none() {
            self.forget_failure_wait(conversation).await;
        }
        if failure.code.as_deref() == Some(INTERRUPTED_CODE) {
            return FailureLook::Rests;
        }
        let services = self.services();
        let retry_at = self.retry_at(&failure).await;
        let Some(retry_at) = retry_at.filter(|at| *at > services.clock.now()) else {
            return self.pass_look(conversation, &failure.id, known.is_some_and(|(_, stored)| stored)).await;
        };
        let account = match &known {
            Some((wait, _)) => wait.account.clone(),
            None => refused_account(&services.vault, &failure).await,
        };
        let wait = FailureWait { error: failure.id.clone(), retry_at, account };
        let had_row = known.as_ref().is_some_and(|(_, stored)| *stored);
        let mut stored = had_row && known.as_ref().is_some_and(|(kept, _)| kept == &wait);
        if !stored && (had_row || !self.failed_before_restore(conversation)) {
            stored = match services.control.keep_failure_wait(conversation.clone(), wait.clone()).await {
                Ok(()) => true,
                Err(error) => {
                    tracing::warn!(event = "failed_turn_wait.write_failed", %conversation, turn = %wait.error, %error, "what a failed turn waits for was not stored; a restart loses it");
                    false
                }
            };
        }
        if known.as_ref() != Some(&(wait.clone(), stored)) {
            self.arm_failure_wait(conversation.clone(), wait.clone(), stored);
        }
        if self.uses_other_model(conversation, &failure).await
            || could_succeed(&services.vault, &services.provider_registry, &failure, wait.account.as_ref()).await
        {
            return self.pass_look(conversation, &failure.id, stored).await;
        }
        FailureLook::Waits(retry_at)
    }

    /// Whether the last turn of the conversation's root failed before its
    /// session was restored and took nothing since, as that of a closed tree
    /// did once it opens.
    fn failed_before_restore(&self, conversation: &ConversationId) -> bool {
        self.agent()
            .tree(&root_of(conversation))
            .is_none_or(|tree| tree.root().session().failed_before_restore())
    }

    /// A place among the few conversations that open at a time as their failure
    /// passes; none once the shard closes.
    async fn opening(&self) -> Option<SemaphorePermit<'_>> {
        let place = tokio::select! {
            place = self.services().failure_openings.acquire() => place.ok()?,
            () = self.closed() => return None,
        };
        (!self.is_closing()).then_some(place)
    }

    /// The failure of the conversation's last turn while its root rests: of its
    /// live root, or of a tree that is closed the one it waits for. A live root
    /// whose last turn did not fail waits for nothing any more.
    async fn failure_at_rest(&self, conversation: &ConversationId) -> Option<Rc<ErrorBlock>> {
        if let Some(tree) = self.agent().tree(&root_of(conversation)) {
            let session = tree.root().session();
            if !matches!(session.phase(), SessionPhase::Idle | SessionPhase::CompactingIdle) {
                return None;
            }
            let failure = session.failed_turn().map(Rc::new);
            if failure.is_none() {
                self.forget_failure_wait(conversation).await;
            }
            return failure;
        }
        let (error, read) = {
            let waits = self.failure_waits().waits.borrow();
            let armed = waits.get(conversation)?;
            (armed.wait.error.clone(), armed.failure.clone())
        };
        if read.is_some() {
            return read;
        }
        let transcript = Transcript::Agent(root_of(conversation));
        let id = error.clone();
        let failure = match self
            .services()
            .conversations
            .read(conversation, move |connection| tree::read_block(connection, &transcript, &id))
            .await
        {
            Ok(Some(BlockRead::Block(Block::Error(failure)))) => Rc::new(failure),
            // The conversation was deleted.
            Ok(_) => {
                self.forget_failure_wait(conversation).await;
                return None;
            }
            Err(unread) => {
                tracing::warn!(event = "failed_turn_wait.read_failed", %conversation, turn = %error, error = %unread, "the failure a closed conversation waits for was not read");
                return None;
            }
        };
        if let Some(armed) = self.failure_waits().waits.borrow_mut().get_mut(conversation)
            && armed.wait.error == error
        {
            armed.failure = Some(failure.clone());
        }
        Some(failure)
    }

    /// When the vendor of `failure` takes requests again, as its provider
    /// reads its record and its accounts' usage; none for a failure that names
    /// no time, or one whose provider entry is gone.
    async fn retry_at(&self, failure: &ErrorBlock) -> Option<Timestamp> {
        let services = self.services();
        let blocks = [Block::Error(failure.clone())];
        let facts = failure_facts(&services.vault, &services.provider_registry, &blocks).await?;
        facts.get(&failure.id)?.retry_at
    }

    /// Whether the conversation's next request goes to another model than the
    /// one that failed.
    async fn uses_other_model(&self, conversation: &ConversationId, failure: &ErrorBlock) -> bool {
        let next = match self.agent().tree(&root_of(conversation)) {
            Some(tree) => Some(tree.root().session().latest_model()),
            None => match self.services().control.conversation(conversation.clone()).await {
                Ok(record) => record.and_then(|record| record.model),
                Err(error) => {
                    tracing::warn!(event = "failed_turn_wait.read_failed", %conversation, turn = %failure.id, %error, "the model of a conversation that waits was not read");
                    None
                }
            },
        };
        next.is_some_and(|next| next.provider_id != failure.model.provider_id || next.model.id != failure.model.model.id)
    }

    /// Ends the wait for the failure `error`, which has passed: in the live
    /// tree, or in the one a conversation that waits opens. `stored` says
    /// whether the wait has its row.
    async fn pass_look(&self, conversation: &ConversationId, error: &BlockId, stored: bool) -> FailureLook {
        if let Some(armed) = self.failure_waits().waits.borrow_mut().get_mut(conversation)
            && &armed.wait.error == error
        {
            armed.passed = true;
        }
        if let Some(tree) = self.agent().tree(&root_of(conversation)) {
            return if pass_failure(tree.root().session(), error, stored) {
                FailureLook::GoesOn
            } else {
                FailureLook::Rests
            };
        }
        let Some(_place) = self.opening().await else {
            return FailureLook::Rests;
        };
        if self.go_on(conversation, error, stored).await == "went_on" { FailureLook::GoesOn } else { FailureLook::Rests }
    }

    /// Forgets what the conversation waits for. One that waits for nothing, as
    /// most do, writes nothing.
    async fn forget_failure_wait(&self, conversation: &ConversationId) {
        let Some(armed) = self.failure_waits().waits.borrow_mut().remove(conversation) else {
            return;
        };
        if !armed.stored {
            return;
        }
        if let Err(error) = self.services().control.take_failure_wait(conversation.clone(), armed.wait).await {
            // Its time finds another last turn and starts nothing.
            tracing::warn!(event = "failed_turn_wait.forget_failed", %conversation, %error, "what a failed turn waited for was not removed");
        }
    }

    /// Arms the conversation's timer for `wait`, whose row is written when
    /// `stored`, replacing the one it had; none once the shard closes, whose
    /// close ended the timers and waits for its tasks.
    fn arm_failure_wait(&self, conversation: ConversationId, wait: FailureWait, stored: bool) {
        if self.is_closing() {
            return;
        }
        let waits = self.failure_waits();
        let number = waits.next.get();
        waits.next.set(number + 1);
        let task = self.tasks().spawn_local(failure_wait_timer(
            Rc::downgrade(&self.this()),
            conversation.clone(),
            number,
            wait.clone(),
            stored,
        ));
        let task = AbortOnDropHandle::new(task);
        waits
            .waits
            .borrow_mut()
            .insert(conversation, Armed { number, wait, stored, failure: None, passed: false, task });
    }

    /// Arms a timer for each of the user's stored waits, as the shard opens at
    /// the backend's start. A conversation a page opened meanwhile, whose turn
    /// is taken to have none, waits by its row from now on.
    async fn arm_failure_waits(self: Rc<Self>) {
        match self.services().control.failure_waits(self.user().clone()).await {
            Ok(stored) => {
                for (conversation, wait) in stored {
                    if self.failure_waits().of(&conversation).is_none_or(|(_, stored)| !stored) {
                        self.arm_failure_wait(conversation, wait, true);
                    }
                }
            }
            Err(error) => {
                tracing::warn!(event = "failed_turn_wait.read_failed", user = %self.user(), %error, "what the failed turns wait for was not read");
            }
        }
    }

    /// Looks again at the conversations that wait each time the user's
    /// providers change, their accounts' usage included, until the shard closes.
    pub(crate) async fn follow_failure_waits(self: Rc<Self>) {
        let changes = self.services().sync.watch(self.user());
        loop {
            tokio::select! {
                () = changes.marked() => {}
                () = self.closed() => return,
            }
            if !changes.take().parts.contains(&Part::Providers) {
                continue;
            }
            let waiting = self.failure_waits().waiting();
            if waiting.is_empty() {
                continue;
            }
            for conversation in waiting {
                // Counted among the tree's openers, so the shard's close waits
                // for it before the agent shuts down.
                let Some(_opening) = self.use_trees() else { return };
                self.look_at_failure(&conversation).await;
            }
            tokio::select! {
                () = tokio::time::sleep(BETWEEN_LOOKS) => {}
                () = self.closed() => return,
            }
        }
    }

    /// The conversation's model changed: looks again at the failure it waits
    /// for, once the change is done, whose turn on the conversation's settings
    /// the opening of its tree waits for.
    pub(crate) fn follow_model_change(&self, conversation: &ConversationId) {
        if self.failure_waits().of(conversation).is_none() {
            return;
        }
        let Some(opening) = self.use_trees() else { return };
        let shard = self.this();
        let conversation = conversation.clone();
        self.tasks().spawn_local(async move {
            let _opening = opening;
            shard.look_at_failure(&conversation).await;
        });
    }

    /// Before a message from outside the conversation's tree is admitted: looks
    /// at the failure of its last turn, so the message has the turn go on when a
    /// request could succeed now.
    ///
    /// A turn interrupted by a backend shutdown or crash also stops holding
    /// once no restart-resume of its root is pending, so an incoming message
    /// or subagent completion notice can wake the conversation while crashes
    /// and restore-time checkpoint input still wait for the user. Returns
    /// whether a restart-resume of `conversation`'s root is pending.
    pub(crate) async fn settle_failure_hold(&self, conversation: &ConversationId) -> bool {
        let interrupted = self
            .agent()
            .tree(&root_of(conversation))
            .and_then(|tree| tree.root().session().failed_turn())
            .filter(|failure| failure.code.as_deref() == Some(INTERRUPTED_CODE));
        let Some(interrupted) = interrupted else {
            self.look_at_failure(conversation).await;
            return false;
        };
        if self.restart_resume_pending(conversation).await {
            return true;
        }
        if let Some(tree) = self.agent().tree(&root_of(conversation)) {
            tree.root().session().failure_passed(&interrupted.id, TakenInput::Stays);
        }
        false
    }

    /// Whether `conversation`'s root has a graceful-shutdown resume still
    /// pending (either actively running in `RestartResumes` or marked
    /// `root = 1` in `interrupted_turns` while `resumeAfterRestart` is on).
    async fn restart_resume_pending(&self, conversation: &ConversationId) -> bool {
        if self.restart_resumes().contains(conversation) {
            return true;
        }
        let control = &self.services().control;
        let has_mark = match control.has_interrupted_root_turn(conversation.clone()).await {
            Ok(has_mark) => has_mark,
            Err(_) => return true,
        };
        if !has_mark {
            return false;
        }
        control
            .preferences(self.user().clone())
            .await
            .map(|preferences| preferences.resume_after_restart != Some(false))
            .unwrap_or(true)
    }

    /// The time `wait` came: takes its row when it is `stored`, then has the
    /// conversation's failed turn go on. A turn that took nothing resumes when
    /// the user's preference says so. Answers how it settled, as
    /// [`go_on`](Self::go_on) does, or `queued` for admission.
    async fn end_failure_wait(&self, conversation: &ConversationId, wait: FailureWait, stored: bool) -> &'static str {
        // The row stays for the next start.
        let Some(_place) = self.opening().await else {
            return "skipped";
        };
        let error = wait.error.clone();
        let control = &self.services().control;
        if stored {
            match control.take_failure_wait(conversation.clone(), wait).await {
                Ok(true) => {}
                Ok(false) => return "skipped",
                Err(unread) => {
                    tracing::warn!(event = "failed_turn_wait.take_failed", %conversation, turn = %error, error = %unread, "a failed turn's wait was not taken");
                    return "failed";
                }
            }
        }
        let settled = self.go_on(conversation, &error, stored).await;
        if settled != "held" {
            return settled;
        }
        match control.preferences(self.user().clone()).await {
            Ok(preferences) if preferences.resume_at_retry == Some(true) => {}
            Ok(_) => return "held",
            Err(unread) => {
                tracing::warn!(event = "failed_turn_wait.read_failed", %conversation, turn = %error, error = %unread, "the preferences were not read as a failure passed");
                return "failed";
            }
        }
        match self.resume_unfinished_turn(conversation, AutomaticResume::AtRetry(&error)).await {
            Ok(true) => "queued",
            Ok(false) => "skipped",
            Err(why) => {
                tracing::warn!(event = "failed_turn_wait.resume_failed", %conversation, turn = %error, %why, "a failed turn was not resumed as its failure passed");
                "failed"
            }
        }
    }

    /// Opens the conversation, whose failure `error` has passed, and has its
    /// failed turn go on with what it took. The caller holds its place among
    /// those that open ([`opening`](Self::opening)). `stored` says whether the
    /// wait had its row.
    ///
    /// Answers how it settled: `went_on`, `held` for a turn that waits for the
    /// next thing that arrives, `skipped` or `failed`.
    async fn go_on(&self, conversation: &ConversationId, error: &BlockId, stored: bool) -> &'static str {
        match self.comes_back_by_itself(conversation).await {
            Ok(true) => {}
            Ok(false) => return "skipped",
            Err(why) => {
                tracing::warn!(event = "failed_turn_wait.read_failed", %conversation, turn = %error, %why, "a conversation whose failure passed was not read");
                return "failed";
            }
        }
        if let Err(why) = self.restore_tree(conversation).await {
            tracing::warn!(event = "failed_turn_wait.open_failed", %conversation, turn = %error, %why, "a conversation whose failure passed was not opened");
            return "failed";
        }
        let Some(tree) = self.agent().tree(&root_of(conversation)) else {
            return "skipped";
        };
        if pass_failure(tree.root().session(), error, stored) { "went_on" } else { "held" }
    }

    /// Whether the conversation may start work nobody asks for now: it is there
    /// and not archived, nor a subagent's that was stopped.
    async fn comes_back_by_itself(&self, conversation: &ConversationId) -> Result<bool, StorageError> {
        let control = &self.services().control;
        if control.conversation(conversation.clone()).await?.is_none_or(|record| record.archived()) {
            return Ok(false);
        }
        let subagent = control.subagent_conversation(conversation.clone()).await?;
        Ok(subagent.is_none_or(|subagent| subagent.outcome != Some(SubagentOutcome::Aborted)))
    }

    /// Restore the tree and prepare the action as for a user resume. The
    /// session checks the triggering event against its current history.
    pub(crate) async fn resume_unfinished_turn(
        &self, conversation: &ConversationId, event: AutomaticResume<'_>,
    ) -> Result<bool, String> {
        self.restore_tree(conversation).await?;
        let _files = self
            .conversations()
            .slot(conversation)
            .file_gate()
            .enter(Purpose::Demand)
            .await;
        match self.resume_admitted(conversation).await {
            Ok(true) => {}
            Ok(false) => return Ok(false),
            Err(error) => return Err(format!("the resume was not prepared: {error}")),
        }
        let subagent = self.services().control.subagent_conversation(conversation.clone()).await;
        match subagent.map_err(|error| error.to_string())? {
            Some(subagent) if subagent.outcome == Some(SubagentOutcome::Aborted) => return Ok(false),
            _ => {}
        }
        let Some(tree) = self.agent().tree(&root_of(conversation)) else {
            return Ok(false);
        };
        tree.root().session().resume_automatically(event).map_err(|refusal| refusal.to_string())
    }
}

/// Says to the session that its failure `error` has passed, and answers whether
/// its failed turn goes on: with what it took, unless the turn failed before the
/// session was restored, took nothing since and its wait was not `stored`.
fn pass_failure(session: &AgentSession, error: &BlockId, stored: bool) -> bool {
    let old = !stored && session.failed_before_restore();
    session.failure_passed(error, if old { TakenInput::Stays } else { TakenInput::GoesOn })
}

/// The timer `number` of `conversation`: waits for the time `wait` names, then
/// has the failed turn go on.
async fn failure_wait_timer(
    shard: Weak<Shard>,
    conversation: ConversationId,
    number: u64,
    wait: FailureWait,
    stored: bool,
) {
    let left = {
        let Some(live) = shard.upgrade() else {
            return;
        };
        let left = wait.retry_at.to_jiff().duration_since(live.services().clock.now().to_jiff());
        tracing::info!(event = "failed_turn_wait.scheduled", %conversation, turn = %wait.error, retry_at_ms = wait.retry_at.as_millisecond(), "a failed turn waits until its vendor takes requests again");
        Duration::try_from(left).unwrap_or(Duration::ZERO)
    };
    tokio::time::sleep(left).await;
    let Some(live) = shard.upgrade() else {
        return;
    };
    // Counted among the tree's openers before the timer lets go of its
    // handle, which the shard's close no longer aborts: the close waits for
    // it before the agent shuts down, and it opens nothing once the close
    // began.
    let Some(_opening) = live.use_trees() else { return };
    let _look = live.failure_waits().looks.acquire(conversation.clone()).await;
    live.failure_waits().release(&conversation, number);
    let turn = wait.error.clone();
    let outcome = live.end_failure_wait(&conversation, wait, stored).await;
    tracing::info!(event = "failed_turn_wait.settled", %conversation, %turn, outcome, "the time a failed turn waited for came");
}

/// Opens at start the shard of each user with a failed turn that waits, which
/// arms their timers in the background, so the start waits for none.
pub async fn arm_failure_waits(control: &ControlService, shards: &Shards) -> Result<(), StorageError> {
    for owner in control.failure_wait_owners().await? {
        let handed = shards.of(&owner).adopt(Shard::arm_failure_waits).await;
        if handed.is_err() {
            // The backend is shutting down; the rows stay for the next start.
            return Ok(());
        }
    }
    Ok(())
}
