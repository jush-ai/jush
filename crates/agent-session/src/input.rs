//! A session's waiting input: the steers it accepted, which people write in
//! the composer and schedules send ("human steers" below), the agent messages
//! it admitted and the command reports that arrived, each waiting for a
//! continuation boundary.
//!
//! Pure state: the session decides when a boundary takes them.
//!
//! An agent message enters the same queue as a human steer. Its delivery is
//! steering (it enters an active turn at its next boundary, and no provider
//! receives input in the middle of a request) and its representation is the
//! `agent_message` block. There is no separate inbox, scheduler or delivery
//! loop for it.
//!
//! It never cancels a tool or restarts the turn, so a boundary can come later
//! than the arrival, and the page must not claim the model has read a receipt
//! because the runtime accepted it.
//!
//! Pending input is checked again before the session commits idle or a child
//! closes, so a race between finishing and admission cannot lose a message. A
//! compaction keeps it outside the compacted prefix and takes it before
//! inference resumes.
//!
//! A human steer that no model's turn takes opens the next turn: the session's
//! scheduler, never the action that ran, decides it (`SessionCore::start_next`).
//! So what the user sends is answered, or given back by the user's Recall.
//!
//! The checkpoint keeps the human steers at the front of its queue, where a
//! shutdown moves them: a session restored from it runs them as messages. A
//! client that reconnects reads the list from the live session.

use std::collections::HashMap;

use jush_shared_gates::GateLease;
use jush_shared_types::{AgentMessage, AgentMessageEvent, BlockId, CommandId, CommandReport, PendingSteer, Timestamp, TurnId};

use jush_agent_store::{InputGuard, InputPurpose, PendingAgentInput};

use super::{AgentMessageError, InputDecision, InputPermit, InputPolicy, TurnSource};

/// A caller must hold the receiving assignment's turn for a requested
/// reply, an append or a report. A report also relies on the call site on
/// the selected path. Neither hold travels into the queue.
pub enum Notice<'a> {
    Message,
    Requested(&'a InputPermit, Option<InputGuard>),
    Append(&'a InputPermit),
    Report(&'a InputPermit, &'a GateLease),
}

impl Notice<'_> {
    /// An ordinary send needs its own commit before the recipient can
    /// take it. An append, a reply or a product event has its own owner.
    pub fn ordinary(&self, message: &AgentMessage) -> bool {
        matches!(self, Self::Message) && !message.event.is_from_product()
    }

    pub(super) fn admit(
        self, message: &AgentMessage,
        held: impl FnOnce(&InputPermit, Option<&GateLease>) -> bool,
    ) -> Result<InputPurpose, AgentMessageError> {
        let check = |turn: &InputPermit, path: Option<&GateLease>| {
            if turn.key() == &message.recipient_id && held(turn, path) { Ok(()) }
            else { Err(AgentMessageError::Recipient) }
        };
        let purpose = match self {
            Self::Message => InputPurpose::Message,
            Self::Requested(turn, guard) => {
                check(turn, None)?;
                InputPurpose::Requested { guard }
            }
            Self::Append(turn) => { check(turn, None)?; InputPurpose::Append }
            Self::Report(turn, path) => { check(turn, Some(path))?; InputPurpose::Report }
        };
        if !valid_purpose(message, &purpose) {
            return Err(AgentMessageError::Invalid("the notice and its delivery disagree".to_owned()));
        }
        Ok(purpose)
    }
}

pub(super) fn valid_purpose(message: &AgentMessage, purpose: &InputPurpose) -> bool {
    match message.event {
        AgentMessageEvent::Message {} if message.is_append() => matches!(purpose, InputPurpose::Append),
        AgentMessageEvent::Completion { .. } => matches!(purpose, InputPurpose::Report | InputPurpose::Requested { .. }),
        AgentMessageEvent::Plugin { .. } => match purpose {
            InputPurpose::Message | InputPurpose::Requested { .. } => true,
            InputPurpose::Append => message.is_append(),
            InputPurpose::Report => false,
        },
        AgentMessageEvent::Message {} | AgentMessageEvent::Permission { .. } |
        AgentMessageEvent::Moved { .. } | AgentMessageEvent::MoveFailed { .. } |
        AgentMessageEvent::PluginNotice { .. } => matches!(purpose, InputPurpose::Message),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Input {
    /// A human steer, which the pending steers list shows.
    Steer(PendingSteer),
    /// A command report, kept in the checkpoint, and whether it opens a
    /// turn of its own.
    Report(CommandReport, Opens),
    /// A message from another agent of the tree, kept in the checkpoint.
    Agent(PendingAgentInput),
}

impl Input {
    fn is_scoped_reply(&self) -> bool {
        matches!(self, Self::Agent(input) if matches!(input.purpose, InputPurpose::Requested { guard: Some(_) }))
    }

    /// The id it waits under; a report has none.
    fn id(&self) -> Option<&str> {
        match self {
            Self::Steer(steer) => Some(steer.id.as_str()),
            Self::Report(..) => None,
            Self::Agent(input) => Some(input.message.id.as_str()),
        }
    }
}

/// Whether a waiting command report opens a turn of its own. Each joins a
/// running turn at its next boundary; the loss of a service and the end of a
/// command that ends with the node's work open none, and wait for the node's
/// next turn (`crates/agent-session/src/reports.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Opens {
    Turn,
    Nothing,
}

/// Which inputs a boundary writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Take {
    /// A model's turn writes all of it before its request.
    Everything,
    /// The boundary after a response's stream writes only the agent messages.
    ///
    /// The command reports wait until the response's tools have run, so a look
    /// among them that shows a command's end takes its report
    /// (`crates/agent-session/src/reports.rs`). The human steers wait for the
    /// request that carries them.
    AgentMessages,
    /// The boundary after a step of tool calls writes all but the human
    /// steers, which stay pending until the request that carries them. The
    /// user's Stop and a queued message sent now write the same, and the steers
    /// join the next turn.
    AllButSteers,
    /// Stop without a confirmed assignment. Keep each addressed reply in
    /// the queue for the next check, not in the stopped turn's history.
    Unscoped,
    /// A failed turn takes what would open a turn, and goes on with it once its
    /// failure has passed. The rest waits for the node's next turn.
    Opening,
}

impl Take {
    fn takes(self, input: &Input) -> bool {
        match self {
            Self::Everything => true,
            Self::AgentMessages => matches!(input, Input::Agent(_)),
            Self::AllButSteers => !matches!(input, Input::Steer(_)),
            Self::Unscoped => Self::AllButSteers.takes(input) && !input.is_scoped_reply(),
            Self::Opening => matches!(input, Input::Agent(_) | Input::Report(_, Opens::Turn)),
        }
    }
}

/// Only the assignment knows that a reply already opened a turn. After
/// a restart it identifies the opening again, after checking the queue.
#[derive(Debug, Default)]
enum Replies {
    #[default]
    Waiting,
    Opening(TurnId),
    /// A hold couldn't check these. A failed turn can't take them yet.
    Unchecked,
}

/// The inputs waiting, in the order they arrived.
#[derive(Debug, Default)]
pub(super) struct InputQueue {
    entries: Vec<Input>,
    replies: Replies,
    /// How many inputs arrived, less those withdrawn: a turn that sees it
    /// grow during a round asks the provider once more, and a withdrawn steer
    /// causes no request.
    arrivals: u64,
    /// When each steer and agent message that came while the session ran was
    /// admitted, by its id, for the line that says how long it waited; one a
    /// checkpoint restored has none. Live only.
    admitted: HashMap<String, Timestamp>,
}

impl InputQueue {
    /// A queue that starts with what a checkpoint kept.
    pub(super) fn restored(
        agent_inputs: Vec<PendingAgentInput>,
        reports: Vec<CommandReport>,
        next_turn_reports: Vec<CommandReport>,
    ) -> Self {
        let mut queue = Self::default();
        for input in agent_inputs {
            queue.add(Input::Agent(input));
        }
        for report in reports {
            queue.add(Input::Report(report, Opens::Turn));
        }
        for report in next_turn_reports {
            queue.add(Input::Report(report, Opens::Nothing));
        }
        queue
    }

    pub(super) fn add(&mut self, input: Input) {
        self.entries.push(input);
        self.arrivals += 1;
    }

    pub(super) fn arrivals(&self) -> u64 {
        self.arrivals
    }

    /// Notes when the input waiting under `id` was admitted.
    pub(super) fn note_admitted(&mut self, id: &str, at: Timestamp) {
        self.admitted.insert(id.to_owned(), at);
    }

    /// Takes the note of when the input under `id` was admitted.
    pub(super) fn take_admitted(&mut self, id: &str) -> Option<Timestamp> {
        self.admitted.remove(id)
    }

    /// Whether the human steer `id` is pending.
    pub(super) fn has_steer(&self, id: &BlockId) -> bool {
        self.pending_steers().any(|steer| &steer.id == id)
    }

    /// Whether any human steer waits to open the next turn.
    pub(super) fn has_any_steer(&self) -> bool {
        self.pending_steers().next().is_some()
    }

    /// Withdraws the pending human steer `id`.
    pub(super) fn cancel_steer(&mut self, id: &BlockId) -> Option<PendingSteer> {
        let index = self.entries.iter().position(|input| matches!(input, Input::Steer(steer) if &steer.id == id))?;
        let Input::Steer(steer) = self.entries.remove(index) else { unreachable!() };
        self.admitted.remove(id.as_str());
        self.arrivals = self.arrivals.saturating_sub(1);
        Some(steer)
    }

    /// The human steers, as the pending steers list shows them.
    pub(super) fn pending_steers(&self) -> impl Iterator<Item = &PendingSteer> + Clone {
        self.entries.iter().filter_map(|input| match input {
            Input::Steer(steer) => Some(steer),
            _ => None,
        })
    }

    /// The agent messages waiting, as the checkpoint keeps them.
    pub(super) fn agent_inputs(&self) -> impl Iterator<Item = &PendingAgentInput> + Clone {
        self.entries.iter().filter_map(|input| match input {
            Input::Agent(input) => Some(input),
            _ => None,
        })
    }

    /// The command reports waiting that open a turn, or with
    /// [`Opens::Nothing`] those that wait for the next, as the checkpoint
    /// keeps them.
    pub(super) fn reports(&self, which: Opens) -> impl Iterator<Item = &CommandReport> + Clone {
        self.entries.iter().filter_map(move |input| match input {
            Input::Report(report, opens) if *opens == which => Some(report),
            _ => None,
        })
    }

    /// The first wakeable message determines which work a continuation
    /// belongs to. An append or automatic report can only join that work.
    pub(super) fn wake_source(&self) -> Option<(TurnSource, &BlockId)> {
        self.entries.iter().find_map(|entry| {
            let Input::Agent(input) = entry else { return None };
            let source = match &input.purpose {
                InputPurpose::Requested { guard } => guard.clone().map_or(TurnSource::Wake, TurnSource::Reply),
                InputPurpose::Message => TurnSource::Wake,
                InputPurpose::Append | InputPurpose::Report => return None,
            };
            Some((source, &input.message.id))
        })
    }

    pub(super) fn reply_for(&self, turn: &TurnId) -> Option<InputGuard> {
        match self.wake_source() {
            Some((TurnSource::Reply(asked), id)) if id.as_str() == turn.as_str() => Some(asked),
            _ => None,
        }
    }

    pub(super) fn admit_opening(&mut self, turn: &TurnId) -> bool {
        if self.reply_for(turn).is_none() { return false }
        self.replies = Replies::Opening(turn.clone());
        true
    }

    pub(super) fn opening(&self) -> Option<&TurnId> {
        match &self.replies {
            Replies::Opening(turn) => Some(turn),
            _ => None,
        }
    }

    pub(super) fn unchecked_replies(&self) -> bool {
        matches!(self.replies, Replies::Unchecked)
    }

    pub(super) fn has_requested_reply(&self) -> bool {
        self.entries.iter().any(|entry| matches!(entry,
            Input::Agent(input) if matches!(input.purpose, InputPurpose::Requested { .. })))
    }

    pub(super) fn has_input_for(&self, take: Take) -> bool {
        self.entries.iter().any(|entry| take.takes(entry))
    }

    pub(super) fn has_scoped_reply(&self) -> bool {
        self.entries.iter().any(Input::is_scoped_reply)
    }

    /// Like a recalled steer, a withdrawn reply must not cause another
    /// request just because it arrived while the model was answering.
    pub(super) fn retain_replies(&mut self, policy: &InputPolicy) -> Result<(), String> {
        let mut revoked = std::collections::HashSet::new();
        for input in self.agent_inputs() {
            let InputPurpose::Requested { guard } = &input.purpose else { continue };
            match policy.decide(guard.as_ref()) {
                InputDecision::Write => {}
                InputDecision::Discard => { revoked.insert(input.message.id.clone()); }
                InputDecision::Defer => return Err("the input's owner is not ready".to_owned()),
            }
        }
        self.entries.retain(|entry| {
            let Input::Agent(input) = entry else { return true };
            if !revoked.contains(&input.message.id) { return true }
            tracing::info!(event = "wake.discarded", node = %input.message.recipient_id,
                notice = %input.message.id, reason = "address_revoked");
            self.admitted.remove(input.message.id.as_str());
            self.arrivals = self.arrivals.saturating_sub(1);
            false
        });
        if self.opening().is_none_or(|turn| self.reply_for(turn).is_none()) {
            self.replies = Replies::Waiting;
        }
        Ok(())
    }

    pub(super) fn has_agent_input(&self) -> bool {
        self.agent_inputs().next().is_some()
    }

    /// Whether a command report waits that opens a turn of its own: one
    /// that waits for the next turn is no work of the node's.
    pub(super) fn has_report(&self) -> bool {
        self.report_commands().next().is_some()
    }

    pub(super) fn report_commands(&self) -> impl Iterator<Item = &CommandId> {
        self.reports(Opens::Turn).map(|report| &report.command_id)
    }

    /// Whether any input waits under `id`.
    pub(super) fn contains(&self, id: &str) -> bool {
        self.entries.iter().any(|input| input.id() == Some(id))
    }

    pub(super) fn agent_message(&self, id: &BlockId) -> Option<&AgentMessage> {
        self.entries.iter().find_map(|input| match input {
            Input::Agent(input) if &input.message.id == id => Some(&input.message),
            _ => None,
        })
    }

    /// Takes the inputs a boundary writes, in arrival order.
    pub(super) fn take(&mut self, take: Take) -> Vec<Input> {
        let (taken, kept) = std::mem::take(&mut self.entries)
            .into_iter()
            .partition(|input| take.takes(input));
        self.entries = kept;
        if !matches!(take, Take::Unscoped) {
            self.replies = Replies::Waiting;
        } else if self.opening().is_none() && self.has_scoped_reply() {
            self.replies = Replies::Unchecked;
        }
        taken
    }

    /// The work can end between admission of a report and the boundary
    /// that writes it. Such a report must not wake the next assignment.
    pub(super) fn end_with_work(&mut self, ending: impl Fn(&CommandId) -> bool) {
        for input in &mut self.entries {
            if let Input::Report(report, opens) = input && ending(&report.command_id) {
                *opens = Opens::Nothing;
            }
        }
    }

    /// Withdraws the waiting command reports `keep` does not keep, as a
    /// withdrawn steer is: they cause no request. Returns them.
    pub(super) fn retain_reports(&mut self, mut keep: impl FnMut(&CommandReport) -> bool) -> Vec<CommandReport> {
        let withdrawn: Vec<CommandReport> = self
            .entries
            .extract_if(.., |input| matches!(input, Input::Report(report, _) if !keep(report)))
            .filter_map(|input| match input {
                Input::Report(report, _) => Some(report),
                _ => None,
            })
            .collect();
        let count = u64::try_from(withdrawn.len()).unwrap_or(u64::MAX);
        self.arrivals = self.arrivals.saturating_sub(count);
        withdrawn
    }

    /// Takes the command reports: the input a continuation opens with, those
    /// that open a turn first, each in the order they arrived, so the first
    /// names the labels of the turn's work (`Block::labels`).
    pub(super) fn take_reports(&mut self) -> Vec<CommandReport> {
        let mut taken: Vec<(CommandReport, Opens)> = self
            .entries
            .extract_if(.., |input| matches!(input, Input::Report(..)))
            .filter_map(|input| match input {
                Input::Report(report, opens) => Some((report, opens)),
                _ => None,
            })
            .collect();
        // A stable sort keeps each kind's order.
        taken.sort_by_key(|(_, opens)| *opens == Opens::Nothing);
        taken.into_iter().map(|(report, _)| report).collect()
    }

    /// Takes the first human steer that waits, which opens the next turn
    /// when no model's turn took it.
    pub(super) fn take_first_steer(&mut self) -> Option<PendingSteer> {
        let at = self.entries.iter().position(|input| matches!(input, Input::Steer(_)))?;
        match self.entries.remove(at) {
            Input::Steer(steer) => Some(steer),
            _ => unreachable!("the position is a steer's"),
        }
    }
}
