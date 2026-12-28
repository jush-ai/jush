//! A root's turn a graceful shutdown interrupted, or the subagents it
//! interrupted while their root rested, resumed once the backend is back.
//!
//! The restart was Jush's doing, not the turn's, so the turn goes on by itself,
//! as the user's Resume would, unless the user's `resumeAfterRestart`
//! preference is off.
//!
//! # Marks
//!
//! Before the shard's close aborts the agent's turns, it marks each live tree
//! that works, its root's turn or a subagent's, in the control database
//! (`interrupted_turns`), so the next start finds them without opening a
//! conversation's database.
//!
//! The mark and the turn's `interrupted` record live in two databases, so the
//! mark comes first. A shutdown cut short, such as by a deployment that stops
//! waiting, still leaves a mark for each root it began to interrupt, and the
//! record is written when the conversation opens again.
//!
//! # Resuming
//!
//! - A marked root resumes when its last turn ended interrupted, whichever
//!   record says so. One whose turn ended otherwise before the abort reached it
//!   does not.
//! - A crash marks nothing: its turn waits for the user, so a turn that brought
//!   the backend down cannot bring it down again.
//! - Only a few of all users' open at a time ([`at_once`]), so the pages'
//!   requests go on meanwhile: of a user's that wait for no device any more,
//!   the last changed first. A page that opens a conversation opens its tree
//!   at once, whether or not its turn to resume has come.
//! - The start takes each mark before it acts on it, so a turn is resumed once
//!   for each shutdown that interrupted it.
//! - Its children come back with the tree, as a restored tree brings them,
//!   and each one's interrupted turn goes on.
//! - A conversation whose subagents the shutdown interrupted while its root
//!   rested is marked as such. Its tree is restored, which brings the
//!   subagents back, and its root stays as it was: an interrupted turn of the
//!   root's, which an earlier crash left, still waits for the user. Its mark
//!   is taken once the tree is open, and it is not `resuming`.
//! - Until the resume settles, a runner's welcome names the conversation as
//!   held, so its devices keep what they hold for it
//!   (`crates/backend-user-shard/src/shard/adoption.rs`).
//!
//! # The `resuming` status
//!
//! The restore may wait many seconds, such as for the runner of the
//! conversation's device to come back and its running commands to be taken
//! up, and others may open first. Meanwhile the conversation's status is
//! `resuming`, from the moment the marks are read with the preference on until
//! its resume settles, so no page shows as failed a turn Jush is about to run.
//! The shard holds the set in memory alone, since it lasts no longer than the
//! process.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use jush_agent_transcript::INTERRUPTED_CODE;
use jush_backend_database::StorageError;
use jush_backend_database::control::ControlService;
use jush_backend_device_access::{conversation_of, root_of};
use jush_backend_page_sync::Part;
use futures_util::StreamExt as _;
use futures_util::stream::FuturesUnordered;
use jush_shared_types::{ErrorBlock, SessionPhase, WorkflowChoice};
use jush_web_api_protocol::ids::ConversationId;
use tokio::sync::Semaphore;

use crate::shard::{Shard, Shards};

/// What the resume tells the model.
pub const RESTART_REASON: &str = "Jush resumed this turn after the backend restarted.";

/// How many conversations the shards together open at a time as they take them
/// up: one for each processor.
///
/// Reading a conversation and building its turn's request is work for a
/// processor, so more at a time end no sooner. With forty at a time none was
/// done for half a minute, and every request of a page waited as long. What an
/// opening waits for on a device is waited for before, since a wait needs no
/// processor.
fn at_once() -> usize {
    std::thread::available_parallelism().map_or(1, usize::from)
}

/// The conversations whose interrupted turn the shard is resuming.
#[derive(Default)]
pub(crate) struct RestartResumes(RefCell<HashSet<ConversationId>>);

impl RestartResumes {
    /// Whether the shard is resuming `conversation`'s turn.
    pub(crate) fn contains(&self, conversation: &ConversationId) -> bool {
        self.0.borrow().contains(conversation)
    }

    /// Every conversation the shard is resuming.
    pub(crate) fn all(&self) -> Vec<ConversationId> {
        self.0.borrow().iter().cloned().collect()
    }
}

/// A conversation in the shard's `RestartResumes` while it lives; each entry
/// and exit changes the conversation's summary.
struct Resuming<'a> {
    shard: &'a Shard,
    conversation: ConversationId,
    /// The resume started the turn: the root's entry stops saying it resumes
    /// in the step its phase changes, so the guard leaves it alone.
    started: bool,
}

impl<'a> Resuming<'a> {
    fn begin(shard: &'a Shard, conversation: &ConversationId) -> Self {
        shard.restart_resumes().0.borrow_mut().insert(conversation.clone());
        shard.agent().resuming_changed(&root_of(conversation));
        shard.mark(Part::Conversation(conversation.clone()));
        Self { shard, conversation: conversation.clone(), started: false }
    }
}

impl Drop for Resuming<'_> {
    fn drop(&mut self) {
        self.shard.restart_resumes().0.borrow_mut().remove(&self.conversation);
        if !self.started {
            self.shard.agent().resuming_changed(&root_of(&self.conversation));
        }
        self.shard.mark(Part::Conversation(self.conversation.clone()));
        self.shard.delegation().recheck(self.conversation.clone());
        self.shard.follow_runs(&self.conversation);
    }
}

impl Shard {
    /// Marks each live tree whose agents work, before the shutdown aborts
    /// them: its root's running turn, or only its subagents' while the root
    /// rests. A mark not written leaves the root's turn to the user's
    /// Resume, and the subagents to the conversation's next opening.
    pub(crate) async fn mark_working_trees(&self) {
        let agent = self.agent();
        let mut working: std::collections::HashMap<ConversationId, SessionPhase> = agent
            .live_roots()
            .into_iter()
            .filter_map(|root| {
                let tree = agent.tree(&root)?;
                let session = tree.root().session();
                let phase = session.phase();
                let conv = conversation_of(&root);
                let busy = phase != SessionPhase::Idle
                    || tree.agents_work()
                    || self.subagents().has_live_children_sync(&conv);
                // An idle root gets no resume mark. Leave its watches for
                // restart before a late report can open an unmarked turn.
                // A running turn, in contrast, must be marked before Stop.
                if phase == SessionPhase::Idle { session.stop() }
                busy.then_some((conv, phase))
            })
            .collect();
        let control = &self.services().control;
        // Also mark every running subagent (including ones currently idle while
        // waiting on a background command or grandchild) so startup reconciliation
        // keeps them alive instead of aborting them.
        if let Ok(live_subs) = control.live_subagents_for_user(self.user().clone()).await {
            for sub in live_subs {
                let phase = agent
                    .tree(&root_of(&sub.conversation_id))
                    .map(|tree| tree.root().session().phase())
                    .unwrap_or(SessionPhase::Idle);
                working.entry(sub.conversation_id).or_insert(phase);
            }
        }
        for (conversation, phase) in working {
            let root = phase != SessionPhase::Idle;
            match control.mark_interrupted_turn(conversation.clone(), root).await {
                Ok(_) => tracing::info!(
                    event = "recovery.candidate_chosen",
                    %conversation,
                    stage = "marked",
                    reason = if root { "turn_running" } else { "subagents_working" },
                    turn_state_at_shutdown = ?phase,
                    "work the shutdown interrupts was marked"
                ),
                Err(error) => tracing::error!(
                    event = "turn_mark.failed",
                    %conversation,
                    outcome = "waits_for_resume",
                    error = &error as &dyn std::error::Error,
                    "a turn the shutdown interrupts was not marked"
                ),
            }
        }
    }

    /// Takes up the user's turns a shutdown interrupted, each while it holds
    /// one of `slots`.
    async fn resume_interrupted_turns(self: Rc<Self>, slots: Arc<Semaphore>) {
        if self.is_closing() { return }
        let services = self.services();
        let started = std::time::Instant::now();
        let marked = match services.control.interrupted_turns(self.user().clone()).await {
            Ok(marked) => marked,
            Err(error) => {
                // The marks stay for the next start.
                tracing::warn!(event = "interrupted_turns.read_failed", user = %self.user(), step = "marks", %error, "the turns the shutdown interrupted were not read");
                return;
            }
        };
        let on = match services.control.preferences(self.user().clone()).await {
            Ok(preferences) => preferences.resume_after_restart != Some(false),
            Err(error) => {
                tracing::warn!(event = "interrupted_turns.read_failed", user = %self.user(), step = "preferences", %error, "the preferences were not read for the turns the shutdown interrupted");
                return;
            }
        };
        let candidates = marked.len();
        let shard = &*self;
        // Each shows as resuming from now on, while it waits for its turn.
        let waiting: Vec<_> = marked
            .into_iter()
            .map(|mark| {
                let resuming = (mark.root && on).then(|| Resuming::begin(shard, &mark.conversation));
                (mark, resuming)
            })
            .collect();
        let mut preparing: FuturesUnordered<_> = waiting
            .into_iter()
            .enumerate()
            .map(|(place, (mark, resuming))| async move {
                // An opening reads the conversation's workflow, for which it
                // waits up to 5 s while the device is not back yet. Read here
                // first, it is held by the time the conversation opens.
                shard.delegation().await_recovery(&mark.conversation).await;
                let kept = shard.keep_before_opening(&mark.conversation);
                if on
                    && let Ok(WorkflowChoice::Workflow { worktree, .. }) = shard.workflow_choice(&mark.conversation).await
                {
                    let _ = shard.project_workflows(&mark.conversation, worktree).await;
                }
                (place, (mark, resuming, kept))
            })
            .collect();
        // Many are ready in the same moment, as when their device comes back:
        // a slot goes to the first of them in the marks' order.
        let mut ready = BTreeMap::new();
        let mut opening = FuturesUnordered::new();
        let mut settled = Vec::with_capacity(candidates);
        loop {
            tokio::select! {
                biased;
                Some((place, one)) = preparing.next() => {
                    ready.insert(place, one);
                }
                slot = slots.acquire(), if !ready.is_empty() => {
                    let Some((_, (mark, resuming, kept))) = ready.pop_first() else {
                        continue;
                    };
                    opening.push(async move {
                        let _held = (slot, kept);
                        if mark.root {
                            shard.resume_interrupted_turn(mark.conversation, resuming).await
                        } else {
                            shard.restore_working_subagents(mark.conversation, on).await
                        }
                    });
                }
                Some(outcome) = opening.next() => settled.push(outcome),
                else => break,
            }
        }
        let count = |wanted: &str| settled.iter().filter(|outcome| **outcome == wanted).count();
        tracing::info!(
            event = "recovery.ended",
            user = %self.user(),
            candidates,
            resumed = count("resumed"),
            restored = count("restored"),
            held_by_preference = count("held"),
            skipped = count("skipped"),
            failed = count("failed"),
            ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            "the turns a shutdown interrupted were taken up"
        );
    }

    /// Restores the tree of a conversation whose subagents the shutdown
    /// interrupted while its root rested, when `on`: each subagent goes on,
    /// and the root, whose own turn the shutdown did not interrupt, stays as
    /// it was, its status included. The mark is taken once the tree is open,
    /// so until then a runner's welcome names the conversation as held. A
    /// restore that runs twice brings back what one does. Answers how it
    /// settled: `restored`, `held` for the user's preference, `skipped` or
    /// `failed`.
    async fn restore_working_subagents(&self, conversation: ConversationId, on: bool) -> &'static str {
        let Some(_opening) = self.use_trees() else { return "skipped" };
        let settled = if !on {
            "held"
        } else if let Err(why) = self.restore_tree(&conversation).await {
            tracing::warn!(event = "interrupted_turn.settled", %conversation, outcome = "failed", %why, "the subagents the shutdown interrupted were not restored");
            "failed"
        } else {
            tracing::info!(event = "interrupted_turn.settled", %conversation, outcome = "restored", "the subagents the shutdown interrupted went on");
            "restored"
        };
        let outcome = match self.services().control.take_interrupted_turn(conversation.clone()).await {
            Ok(true) => settled,
            Ok(false) => "skipped",
            Err(error) => {
                tracing::warn!(event = "interrupted_turn.take_up_failed", %conversation, %error, "a mark of the subagents the shutdown interrupted was not taken");
                "failed"
            }
        };
        // A subagent that finished its turn during the shutdown window (after
        // `follow_turn_end` returned early while closing, before `mark_working_trees`
        // ran) was marked `root = 0`. Settle it now if it is at rest with no live
        // children or running commands.
        self.delegation().recheck(conversation);
        outcome
    }

    /// Takes the conversation's mark and resumes its root's turn if that turn
    /// ended interrupted, unless `resuming` is none, as with the user's
    /// preference off. Answers how it settled: `resumed`, `held` for that
    /// preference, `skipped` or `failed`.
    async fn resume_interrupted_turn(&self, conversation: ConversationId, resuming: Option<Resuming<'_>>) -> &'static str {
        // Don't consume a restart mark unless we can finish the attempt.
        let Some(_opening) = self.use_trees() else { return "skipped" };
        match self.services().control.take_interrupted_turn(conversation.clone()).await {
            Ok(true) => {}
            Ok(false) => return "skipped",
            Err(error) => {
                tracing::warn!(event = "interrupted_turn.take_up_failed", %conversation, %error, "a turn the shutdown interrupted was not taken up");
                return "failed";
            }
        }
        tracing::info!(
            event = "recovery.candidate_chosen",
            %conversation,
            stage = "taken",
            reason = "mark_present",
            "a turn the shutdown interrupted was taken up"
        );
        let Some(mut resuming) = resuming else {
            tracing::info!(event = "interrupted_turn.settled", %conversation, outcome = "held", reason = "user_preference", "a turn the shutdown interrupted waits for the user");
            self.delegation().recheck(conversation);
            return "held";
        };
        let interrupted = |record: &ErrorBlock| record.code.as_deref() == Some(INTERRUPTED_CODE);
        match self
            .resume_unfinished_turn(&conversation, interrupted, Some(RESTART_REASON), jush_agent_session::TurnSource::Continuation)
            .await
        {
            Ok(true) => {
                resuming.started = true;
                tracing::info!(event = "interrupted_turn.settled", %conversation, outcome = "resumed", "a turn the shutdown interrupted resumed");
                "resumed"
            }
            Ok(false) => {
                tracing::info!(event = "interrupted_turn.settled", %conversation, outcome = "skipped", reason = "not_interrupted_or_not_ours", "a marked turn was not the conversation's to resume");
                self.delegation().recheck(conversation);
                "skipped"
            }
            Err(why) => {
                tracing::warn!(event = "interrupted_turn.settled", %conversation, outcome = "failed", %why, "a turn the shutdown interrupted was not resumed");
                self.delegation().recheck(conversation);
                "failed"
            }
        }
    }
}

/// Takes up at start the turns the last shutdown interrupted: each owner's
/// shard resumes its own in the background, so the start waits for none.
pub async fn resume_after_restart(control: &ControlService, shards: &Shards) -> Result<(), StorageError> {
    let slots = Arc::new(Semaphore::new(at_once()));
    let mut owners: HashSet<_> = control.interrupted_turn_owners().await?.into_iter().collect();
    owners.extend(control.delegation_owners().await?);
    for owner in owners {
        let slots = slots.clone();
        let handed = shards.of(&owner).adopt(|shard| shard.resume_interrupted_turns(slots)).await;
        if handed.is_err() {
            // The backend is shutting down; the next start takes up what is
            // left.
            return Ok(());
        }
    }
    Ok(())
}
