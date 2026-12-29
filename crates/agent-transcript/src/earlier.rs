//! What a session keeps of its path's blocks before its window: the few facts
//! its decisions read about the whole path, so that answering them never needs
//! the blocks.
//!
//! A block the window lets go of is folded in; a restore reads them from the
//! store.

use std::collections::HashSet;

use jush_agent_store::{EarlierRows, Kind, SessionStore, StoreError, Work, turn_of, work_of};
use jush_shared_types::{AgentMessageEvent, SentBy, Block, BlockId, ErrorBlock, Labels, TurnId};

use super::cut::turn_record;

/// The latest message the user or a plugin wrote, as
/// [`Earlier::user_input`] tells it: the plugin that sent it for a plugin's
/// message, none for the user's own.
pub type UserInput = Option<SentBy>;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Earlier {
    user_turns: HashSet<TurnId>,
    calls: HashSet<BlockId>,
    steers: HashSet<BlockId>,
    last_turn: Option<TurnId>,
    /// The record of the last turn there ([`turn_record`]): the failure that
    /// left it unfinished, or none for any other record.
    record: Option<Option<ErrorBlock>>,
    user_input: Option<UserInput>,
    /// Whether the last turn there is the user's to hear of ([`asked`]).
    asked: bool,
    /// The turn of the last `user` block there.
    last_request: Option<TurnId>,
    /// The labels of the agent's work there, as [`Block::labels`] tells them.
    labels: Labels,
    /// The assignment it worked in there, as [`Block::assignment_id`] tells it.
    assignment_id: Option<TurnId>,
}

impl Earlier {
    /// Adds what `blocks`, which follow the blocks it kept, tell.
    pub fn fold(&mut self, blocks: &[Block]) {
        for block in blocks {
            if let Some(turn) = turn_of(block) {
                self.asked = asked(block, self.last_turn.as_ref() == Some(turn), self.asked);
                self.last_turn = Some(turn.clone());
            }
            match block {
                Block::User(user) => {
                    self.user_turns.insert(user.turn_id.clone());
                }
                Block::ToolCall(call) => {
                    self.calls.insert(call.id.clone());
                }
                Block::Steer(steer) => {
                    self.steers.insert(steer.id.clone());
                }
                _ => {}
            }
        }
        if let Some(record) = turn_record(blocks) {
            self.record = Some(failure(record));
        }
        if let Some(input) = blocks.iter().rev().find_map(user_input) {
            self.user_input = Some(input);
        }
        if let Some(request) = last_request(blocks) {
            self.last_request = Some(request.clone());
        }
        if let Some(work) = blocks.iter().rev().find(|block| block.labels().is_some()) {
            self.labels = work.labels().cloned().unwrap_or_default();
            self.assignment_id = work.assignment_id().flatten().cloned();
        }
    }

    /// What the path's blocks before `end` tell, read from `store` in one
    /// read without holding them.
    pub async fn read(store: &dyn SessionStore, end: usize) -> Result<Self, StoreError> {
        Ok(Self::of(store.earlier(end).await?))
    }

    /// What `rows`, as the store read them of the blocks before a place,
    /// tell.
    pub fn of(rows: EarlierRows) -> Self {
        Self {
            last_request: rows.user_turns.last().cloned(),
            user_turns: rows.user_turns.into_iter().collect(),
            calls: rows.calls.into_iter().collect(),
            steers: rows.steers.into_iter().collect(),
            last_turn: rows.last_input.as_ref().and_then(turn_of).cloned(),
            record: rows.last_record.as_ref().map(failure),
            user_input: rows.last_user_input.as_ref().and_then(user_input),
            labels: rows.last_work.as_ref().and_then(Block::labels).cloned().unwrap_or_default(),
            assignment_id: rows.last_work.as_ref().and_then(Block::assignment_id).flatten().cloned(),
            asked: rows.asked,
        }
    }

    pub fn has_user_turn(&self, turn: &TurnId) -> bool {
        self.user_turns.contains(turn)
    }

    pub fn holds_call(&self, id: &BlockId) -> bool {
        self.calls.contains(id)
    }

    pub fn holds_steer(&self, id: &BlockId) -> bool {
        self.steers.contains(id)
    }

    /// Whether a message sent under `id` was written: a steer's block, or
    /// the `user` block of the turn it opened.
    pub fn holds_input(&self, id: &BlockId) -> bool {
        let turn = TurnId::try_from(id.as_str().to_owned()).expect("a block id is not empty");
        self.holds_steer(id) || self.has_user_turn(&turn)
    }

    /// The turn of the last block of a turn's input.
    pub fn last_turn(&self) -> Option<&TurnId> {
        self.last_turn.as_ref()
    }

    /// The record of the last turn: whether there is one, and the failure
    /// it is when it is an `error` block.
    pub fn record(&self) -> Option<Option<&ErrorBlock>> {
        self.record.as_ref().map(Option::as_ref)
    }

    /// The latest message the user or a plugin wrote, when there is
    /// one.
    pub fn user_input(&self) -> Option<&UserInput> {
        self.user_input.as_ref()
    }

    /// Whether the last turn is the user's to hear of.
    pub fn asked(&self) -> bool {
        self.asked
    }

    /// The turn of the last `user` block.
    pub fn last_request(&self) -> Option<&TurnId> {
        self.last_request.as_ref()
    }

    pub fn labels(&self) -> &Labels {
        &self.labels
    }

    pub fn assignment_id(&self) -> Option<&TurnId> {
        self.assignment_id.as_ref()
    }
}

/// The turn of the last `user` block of `blocks`.
pub fn last_request(blocks: &[Block]) -> Option<&TurnId> {
    blocks.iter().rev().find_map(|block| match block {
        Block::User(user) => Some(&user.turn_id),
        _ => None,
    })
}

/// The failure a turn's record is, when it is an `error` block.
fn failure(record: &Block) -> Option<ErrorBlock> {
    match record {
        Block::Error(error) => Some(error.clone()),
        _ => None,
    }
}

/// Whether the turn `block`, a block of its input, opens or joins is the
/// user's to hear of: as the block says ([`work_of`]), or else as `before`,
/// which the turn so far, or the turn before for one it opens, was. `joins`
/// tells whether the turn has input already.
pub(crate) fn asked(block: &Block, joins: bool, before: bool) -> bool {
    match work_of(block) {
        Some(Work::Is(asked)) => asked,
        Some(Work::OthersIfOpening) if !joins => false,
        _ => before,
    }
}

/// What a block of [`Kind::UserInput`] tells of who sent it; none for any
/// other.
pub fn user_input(block: &Block) -> Option<UserInput> {
    if !Kind::UserInput.holds(block) {
        return None;
    }
    match block {
        Block::User(user) => Some(user.sent_by.clone()),
        Block::AgentMessage(agent) => match &agent.message.event {
            AgentMessageEvent::Plugin { sent_by, .. } => Some(Some(sent_by.clone())),
            _ => None,
        },
        Block::Steer(steer) => Some(steer.sent_by.clone()),
        _ => None,
    }
}
