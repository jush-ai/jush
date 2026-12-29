//! The parts of a hosted Persistent response with no transcript block of
//! their own. A clock check is already answered. It must go back in place,
//! but is neither a step to show nor a tool for the agent to run.

use jush_shared_types::Entry;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::{EntriesOf, InferenceRequest, OutputBlocks, ProviderEvent};

use super::{Received, ResponsesEvent, ResponsesItem};

/// A separate owner keeps these private records out of an opaque step's
/// ordinary, verbatim replay, even at another effort on the same endpoint.
pub(crate) fn owner(tag: &str, model: &str) -> String {
    format!("{tag}persistent:{model}:")
}

/// In entry order: timing before a block, the messages of a text block
/// (which Jush coalesces), and any trailing timing before the tool results.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Record<'a> {
    Before(#[serde(borrow)] &'a RawValue),
    After(#[serde(borrow)] &'a RawValue),
    Message { bytes: usize, phase: Option<&'a str> },
    /// The result of the first call waits for the last block of the
    /// response. That block may be text, not another call.
    HoldResults,
    ReleaseResults,
}

/// The two Persistent protocols. A hosted deadline also identifies the
/// protocol, even when a summary replaced the initial choice.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    Hosted,
    Codex,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State<'a> {
    Chosen(Protocol),
    Deadline(#[serde(borrow)] &'a RawValue),
}

impl Protocol {
    pub fn chosen(tag: &str, request: &InferenceRequest) -> Option<Self> {
        let owner = owner(tag, &request.model_id);
        request.blocks.iter().rev().flat_map(|block| block.entries.iter().rev()).find_map(|entry| {
            let state = entry.turn()?;
            if state.owner != owner || state.turn != request.turn_id {
                return None;
            }
            match serde_json::from_str(state.value.get()).ok()? {
                State::Chosen(protocol) => Some(protocol),
                State::Deadline(_) => Some(Self::Hosted),
            }
        })
    }

    pub fn remember(self, tag: &str, request: &InferenceRequest) -> Option<ProviderEvent> {
        let owner = owner(tag, &request.model_id);
        Some(on_input(&owner, &request.turn_id, request.items.len().checked_sub(1)?, State::Chosen(self)))
    }
}

/// The input survives a discarded attempt. No output block need have
/// arrived by the time the hosted clock starts.
fn on_input(owner: &str, turn: &str, last: usize, state: State<'_>) -> ProviderEvent {
    ProviderEvent::Entries {
        of: EntriesOf::Item(last),
        entries: vec![Entry::for_turn(owner, turn, &state).expect("a protocol record serializes")],
    }
}

/// One response on the hosted clock wire. A refusal after activation
/// alone never creates a fake step.
pub struct Recorder {
    owner: String,
    turn: String,
    last_input: usize,
    blocks: OutputBlocks,
    pending: Vec<serde_json::Value>,
    text_bytes: usize,
    first_call: Option<usize>,
}

impl Recorder {
    pub fn new(tag: &str, model: &str, turn: &str, last_input: usize) -> Self {
        Self {
            owner: owner(tag, model),
            turn: turn.to_owned(),
            last_input,
            blocks: OutputBlocks::default(),
            pending: Vec::new(),
            text_bytes: 0,
            first_call: None,
        }
    }

    /// Takes the four hosted items before the ordinary mapper would turn
    /// them into opaque vendor steps. Only the completed item is replayable.
    pub(super) fn take(&mut self, received: &Received, out: &mut Vec<ProviderEvent>) -> bool {
        let done = match &received.event {
            ResponsesEvent::ItemAdded(added) if added.item.as_ref().is_some_and(|i| i.0.is_none()) => false,
            ResponsesEvent::ItemDone(done) if done.item.as_ref().is_some_and(|i| i.0.is_none()) => true,
            _ => return false,
        };
        let Some(item) = super::unknown_item(&received.text) else { return false };
        if !matches!(item["type"].as_str(), Some("reasoning_deadline" | "current_time_reminder" | "clock_call" | "clock_call_output")) {
            return false;
        }
        if done && item["type"] == "reasoning_deadline" {
            let raw = serde_json::value::to_raw_value(&item).expect("a deadline serializes");
            out.push(on_input(&self.owner, &self.turn, self.last_input, State::Deadline(&raw)));
        } else if done {
            self.pending.push(item);
        }
        true
    }

    /// Emits a record only after the block it names. The phase can arrive
    /// after the last text delta, including in a frame with no text at all.
    pub(super) fn record(&mut self, phase: Option<Option<String>>, ended: bool, out: &mut Vec<ProviderEvent>) {
        let mut wrote = false;
        for event in &*out {
            if let Some(index) = self.blocks.observe(event) {
                wrote = true;
                if matches!(event, ProviderEvent::ToolCall(_)) {
                    self.first_call.get_or_insert(index);
                }
            }
            if let ProviderEvent::TextDelta(text) = event {
                self.text_bytes += text.len();
                wrote = true;
            }
        }
        let Some(index) = self.blocks.last() else { return };
        let mut entries = Vec::new();
        if ended && let Some(first) = self.first_call && first != index {
            out.insert(0, ProviderEvent::Entries {
                of: EntriesOf::Output(first),
                entries: vec![Entry::new(&self.owner, &Record::HoldResults).expect("a marker serializes")],
            });
            entries.push(Entry::new(&self.owner, &Record::ReleaseResults).expect("a marker serializes"));
        }
        if wrote || ended {
            for item in self.pending.drain(..) {
                let raw = serde_json::value::to_raw_value(&item).expect("a timing item serializes");
                let record = if ended {
                    Record::After(&raw)
                } else {
                    Record::Before(&raw)
                };
                entries.push(Entry::new(&self.owner, &record).expect("a timing record serializes"));
            }
        }
        if let Some(phase) = phase && self.text_bytes != 0 {
            let record = Record::Message { bytes: std::mem::take(&mut self.text_bytes), phase: phase.as_deref() };
            entries.push(Entry::new(&self.owner, &record).expect("a message record serializes"));
        }
        if !entries.is_empty() {
            let event = ProviderEvent::Entries { of: EntriesOf::Output(index), entries };
            out.insert(if ended { 0 } else { out.len() }, event);
        }
    }
}

/// `Some(None)` closes a message without a phase. It still gives the
/// boundary before a neighboring message or timing item.
pub(super) fn message_phase(event: &ResponsesEvent) -> Option<Option<String>> {
    let ResponsesEvent::ItemDone(done) = event else { return None };
    let ResponsesItem::Message(message) = done.item.as_ref()?.0.as_ref()? else { return None };
    Some(message.phase.clone())
}
