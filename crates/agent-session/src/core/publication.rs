//! What an update owes the page and the next save for waiting work.
//!
//! A mutable borrow means to check the final view, not that it changed.
//! For example, sending the first queued message next can put it back
//! exactly where it was. Only this module can skip or finish a check.

use std::ops::{Deref, DerefMut};

use super::{InputQueue, Opens, Published, SessionCore, SessionEvent, Watched};

/// Contents visible to publication change only through a mutable borrow.
pub(crate) struct Observed<T> {
    value: T,
    touched: bool,
}

impl<T> Observed<T> {
    pub(super) fn new(value: T) -> Self {
        Self { value, touched: true }
    }

    fn to_check(&mut self) -> Option<&T> {
        std::mem::take(&mut self.touched).then_some(&self.value)
    }
}

impl<T> Deref for Observed<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T> DerefMut for Observed<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.touched = true;
        &mut self.value
    }
}

/// Borrow for comparison. Copy only a new view, even when its queue
/// changed for another reason.
fn refresh<'a, T: Clone + PartialEq + 'a>(
    last: &mut Vec<T>, now: impl Iterator<Item = &'a T> + Clone,
) -> bool {
    if last.iter().eq(now.clone()) {
        return false;
    }
    *last = now.cloned().collect();
    true
}

impl Published {
    fn refresh_input(&mut self, inputs: &InputQueue) -> bool {
        let ids = inputs.agent_inputs().map(|input| &input.message.id);
        let messages = refresh(&mut self.agent_inputs, ids);
        let reports = refresh(&mut self.reports, inputs.reports(Opens::Turn));
        let next = refresh(&mut self.next_turn_reports, inputs.reports(Opens::Nothing));
        messages || reports || next
    }

    fn refresh_watches(&mut self, watched: &Watched) -> bool {
        // Ending work can change what the session awaits without changing
        // the watches a checkpoint keeps.
        self.awaited = watched.awaits();
        refresh(&mut self.watches, watched.watches())
    }
}

impl SessionCore {
    /// A restored checkpoint is already published. Its steers are queued
    /// sends, not live steers.
    pub(super) fn seed_publication(&mut self) {
        if let Some(inputs) = self.inputs.to_check() {
            self.published.refresh_input(inputs);
        }
        if let Some(watched) = self.watched.to_check() {
            self.published.refresh_watches(watched);
        }
        self.published.edits = self.edits.len();
    }

    pub(super) fn publish_waiting(&mut self, events: &mut Vec<SessionEvent>) {
        if let Some(actions) = self.pending.to_check() {
            let sends = actions.iter().filter(|a| a.is_send()).map(|a| &a.turn);
            if refresh(&mut self.published.queue, sends) {
                self.mark_state_changed();
                events.push(SessionEvent::QueueChanged { queue: self.queued_messages() });
            }
        }
        if let Some(inputs) = self.inputs.to_check() {
            let input_changed = self.published.refresh_input(inputs);
            let steers = refresh(&mut self.published.pending_steers, inputs.pending_steers());
            if steers {
                events.push(SessionEvent::PendingSteersChanged {
                    pending_steers: self.published.pending_steers.clone(),
                });
            }
            if input_changed || steers {
                self.mark_state_changed();
            }
        }
        if let Some(watched) = self.watched.to_check() && self.published.refresh_watches(watched) {
            self.mark_state_changed();
        }
        if self.edits.len() != self.published.edits {
            self.published.edits = self.edits.len();
            self.mark_state_changed();
        }
        if self.starting() != self.published.starting.as_ref() {
            let starting = self.starting().cloned();
            if starting.iter().chain(&self.published.starting).any(|message| message.schedule.is_some()) {
                self.mark_state_changed();
            }
            self.published.starting = starting.clone();
            events.push(SessionEvent::StartingChanged { starting });
        }
        if let Some(writing) = self.writing.to_check()
            && refresh(&mut self.published.pending_calls, writing.iter().map(|w| &w.call))
        {
            events.push(SessionEvent::PendingCallsChanged {
                pending_calls: self.published.pending_calls.clone(),
            });
        }
    }
}
