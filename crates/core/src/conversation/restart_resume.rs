//! A graceful shutdown marks a running turn before stopping it. A mark
//! for other work reopens the session without starting a model request.
//! Recovery consults the owner before taking either mark. While a turn
//! is waiting for a slot the page already shows it as resuming.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use jush_agent_session::AutomaticResume;
use jush_core_device_access::{conversation_of, root_of};
use jush_core_sync::Part;
use futures_util::StreamExt as _;
use futures_util::stream::FuturesUnordered;
use jush_shared_types::SessionPhase;
use jush_web_api_protocol::ids::ConversationId;
use tokio::sync::Semaphore;

use crate::Core;

/// What the resume tells the model.
pub const RESTART_REASON: &str = "Jush resumed this turn after the backend restarted.";


/// The conversations whose interrupted turn the core is resuming.
#[derive(Default)]
pub(crate) struct RestartResumes {
    opening: RefCell<HashSet<ConversationId>>,
    /// Only marks a missing owner deferred. Never replay a mark whose
    /// opening is already under way or which a user chose not to resume.
    held: RefCell<HashSet<ConversationId>>,
}

impl RestartResumes {
    /// Whether the core is resuming `conversation`'s turn.
    pub(crate) fn contains(&self, conversation: &ConversationId) -> bool {
        self.opening.borrow().contains(conversation)
    }

    /// Every conversation the core is resuming.
    pub(crate) fn all(&self) -> Vec<ConversationId> {
        self.opening.borrow().iter().cloned().collect()
    }
}

/// A conversation in the core's `RestartResumes` while it lives; each entry
/// and exit changes the conversation's summary.
struct Resuming<'a> {
    core: &'a Core,
    conversation: ConversationId,
    /// The resume started the turn: the root's entry stops saying it resumes
    /// in the step its phase changes, so the guard leaves it alone.
    started: bool,
}

impl<'a> Resuming<'a> {
    fn begin(core: &'a Core, conversation: &ConversationId) -> Self {
        core.restart_resumes().opening.borrow_mut().insert(conversation.clone());
        core.agent().resuming_changed(&root_of(conversation));
        core.mark(Part::Conversation(conversation.clone()));
        Self { core, conversation: conversation.clone(), started: false }
    }
}

impl Drop for Resuming<'_> {
    fn drop(&mut self) {
        self.core.restart_resumes().opening.borrow_mut().remove(&self.conversation);
        if !self.started {
            self.core.agent().resuming_changed(&root_of(&self.conversation));
        }
        self.core.mark(Part::Conversation(self.conversation.clone()));
        self.core.control().recheck(&self.conversation);
    }
}

impl Core {
    pub fn resuming(&self, conversation: &ConversationId) -> bool {
        self.restart_resumes().contains(conversation)
    }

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
                    || self.control().working(&conv);
                // An idle root gets no resume mark. Leave its watches for
                // restart before a late report can open an unmarked turn.
                // A running turn, in contrast, must be marked before Stop.
                if phase == SessionPhase::Idle { session.stop() }
                busy.then_some((conv, phase))
            })
            .collect();
        match self.control().outstanding().await {
            Ok(ids) => for id in ids {
                let phase = agent.tree(&root_of(&id)).map_or(SessionPhase::Idle, |tree| tree.root().session().phase());
                working.entry(id).or_insert(phase);
            },
            Err(error) => tracing::error!(event = "recovery.work_read_failed", %error),
        }
        for (conversation, phase) in working {
            let root = phase != SessionPhase::Idle;
            match self.store().mark_interrupted_turn(conversation.clone(), root).await {
                Ok(_) => tracing::info!(
                    event = "recovery.candidate_chosen",
                    %conversation,
                    stage = "marked",
                    reason = if root { "turn_running" } else { "work_pending" },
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
    pub(crate) async fn resume_interrupted_turns(self: Rc<Self>, slots: Arc<Semaphore>) {
        self.resume_marks(slots, None).await;
    }

    /// An owner became available after the process opened this core.
    pub fn restore_held(&self) {
        self.tasks().spawn_local(self.this().arm_failure_waits());
        let held = std::mem::take(&mut *self.restart_resumes().held.borrow_mut());
        if !held.is_empty() {
            self.tasks().spawn_local(self.this().resume_marks(crate::start_passes::restore_budget(), Some(held)));
        }
    }

    async fn resume_marks(self: Rc<Self>, slots: Arc<Semaphore>, only: Option<HashSet<ConversationId>>) {
        if self.is_closing() { return }
        let started = std::time::Instant::now();
        let marked = match self.store().interrupted_turns().await {
            Ok(marked) => marked,
            Err(error) => {
                // The marks stay for the next start.
                tracing::warn!(event = "interrupted_turns.read_failed", user = %self.user(), step = "marks", %error, "the turns the shutdown interrupted were not read");
                return;
            }
        };
        let on = match self.store().preferences().await {
            Ok(preferences) => preferences.resume_after_restart != Some(false),
            Err(error) => {
                tracing::warn!(event = "interrupted_turns.read_failed", user = %self.user(), step = "preferences", %error, "the preferences were not read for the turns the shutdown interrupted");
                return;
            }
        };
        let core = &*self;
        // Each shows as resuming from now on, while it waits for its turn.
        let waiting: Vec<_> = marked
            .into_iter()
            .filter(|mark| only.as_ref().is_none_or(|held| held.contains(&mark.conversation)))
            .map(|mark| {
                let resuming = (mark.root && on).then(|| Resuming::begin(core, &mark.conversation));
                (mark, resuming)
            })
            .collect();
        let candidates = waiting.len();
        let mut preparing: FuturesUnordered<_> = waiting
            .into_iter()
            .enumerate()
            .map(|(place, (mark, resuming))| async move {
                let ready = core.control().before_restore(&mark.conversation).await;
                if ready.is_err() {
                    core.restart_resumes().held.borrow_mut().insert(mark.conversation.clone());
                }
                (place, (mark, resuming, ready))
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
                Some((place, (mark, resuming, checked))) = preparing.next() => {
                    if let Err(error) = checked {
                        tracing::warn!(event = "recovery.held", conversation = %mark.conversation, %error);
                        settled.push("deferred");
                    } else {
                        ready.insert(place, (mark, resuming));
                    }
                }
                slot = slots.acquire(), if !ready.is_empty() => {
                    let Some((_, (mark, resuming))) = ready.pop_first() else {
                        continue;
                    };
                    opening.push(async move {
                        let _held = slot;
                        if mark.root {
                            core.resume_interrupted_turn(mark.conversation, resuming).await
                        } else {
                            core.restore_waiting(mark.conversation, on).await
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
            deferred = count("deferred"),
            skipped = count("skipped"),
            failed = count("failed"),
            ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            "the turns a shutdown interrupted were taken up"
        );
    }

    /// Keep the mark until the session has opened. A reconnect meanwhile
    /// must still find the commands the session has yet to recover.
    async fn restore_waiting(&self, conversation: ConversationId, on: bool) -> &'static str {
        let Some(_opening) = self.use_trees() else { return "skipped" };
        let settled = if !on {
            "held"
        } else if let Err(why) = self.restore_tree(&conversation).await {
            tracing::warn!(event = "interrupted_turn.settled", %conversation, outcome = "failed", %why, "interrupted work was not restored");
            "failed"
        } else {
            tracing::info!(event = "interrupted_turn.settled", %conversation, outcome = "restored", "interrupted work was restored");
            "restored"
        };
        let outcome = match self.store().take_interrupted_turn(conversation.clone()).await {
            Ok(true) => settled,
            Ok(false) => "skipped",
            Err(error) => {
                tracing::warn!(event = "interrupted_turn.take_up_failed", %conversation, %error, "a mark of interrupted work was not taken");
                "failed"
            }
        };
        self.control().recheck(&conversation);
        outcome
    }

    /// Takes the conversation's mark and resumes its root's turn if that turn
    /// ended interrupted, unless `resuming` is none, as with the user's
    /// preference off. Answers how it settled: `resumed`, `held` for that
    /// preference, `skipped` or `failed`.
    async fn resume_interrupted_turn(&self, conversation: ConversationId, resuming: Option<Resuming<'_>>) -> &'static str {
        // Don't consume a restart mark unless we can finish the attempt.
        let Some(_opening) = self.use_trees() else { return "skipped" };
        match self.store().take_interrupted_turn(conversation.clone()).await {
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
            self.control().recheck(&conversation);
            return "held";
        };
        match self.resume_unfinished_turn(&conversation, AutomaticResume::AfterRestart(RESTART_REASON)).await {
            Ok(true) => {
                resuming.started = true;
                tracing::info!(event = "interrupted_turn.settled", %conversation, outcome = "resumed", "a turn the shutdown interrupted resumed");
                "resumed"
            }
            Ok(false) => {
                tracing::info!(event = "interrupted_turn.settled", %conversation, outcome = "skipped", reason = "not_interrupted_or_not_ours", "a marked turn was not the conversation's to resume");
                "skipped"
            }
            Err(why) => {
                tracing::warn!(event = "interrupted_turn.settled", %conversation, outcome = "failed", %why, "a turn the shutdown interrupted was not resumed");
                "failed"
            }
        }
    }
}
