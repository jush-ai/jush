//! What a session keeps of its path's blocks before its window: the few facts
//! its decisions read about the whole path, so that answering them never needs
//! the blocks.
//!
//! A block the window lets go of is folded in; a restore reads them from the
//! store.

use std::collections::HashSet;

use jush_agent_store::{EarlierRows, SessionStore, StoreError, joined_for_schedule};
use jush_shared_types::{ScheduleMark, Block, BlockId, ErrorBlock, Timestamp, TurnId};

use super::cut::{turn_of, turn_record};

/// The latest message the user or a schedule wrote, as
/// [`Earlier::user_input`] tells it: the schedule's run and when it came
/// for a run's message, none for the user's own.
pub type UserInput = Option<(ScheduleMark, Timestamp)>;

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
    /// Whether the last input that says whose work it is, is the user's
    /// ([`asks`]).
    asked: Option<bool>,
    /// The turn of the last `user` block there.
    last_request: Option<TurnId>,
}

impl Earlier {
    /// Adds what `blocks`, which follow the blocks it kept, tell.
    pub fn fold(&mut self, blocks: &[Block]) {
        for block in blocks {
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
        if let Some(turn) = blocks.iter().rev().find_map(turn_of) {
            self.last_turn = Some(turn.clone());
        }
        if let Some(record) = turn_record(blocks) {
            self.record = Some(failure(record));
        }
        if let Some(input) = blocks.iter().rev().find_map(user_input) {
            self.user_input = Some(input);
        }
        if let Some(asked) = blocks.iter().rev().find_map(asks) {
            self.asked = Some(asked);
        }
        if let Some(request) = last_request(blocks) {
            self.last_request = Some(request.clone());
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
            asked: rows.last_asking.as_ref().and_then(asks),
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

    /// The turn of the last block of a turn's input.
    pub fn last_turn(&self) -> Option<&TurnId> {
        self.last_turn.as_ref()
    }

    /// The record of the last turn: whether there is one, and the failure
    /// it is when it is an `error` block.
    pub fn record(&self) -> Option<Option<&ErrorBlock>> {
        self.record.as_ref().map(Option::as_ref)
    }

    /// The latest message the user or a schedule wrote, when there is
    /// one.
    pub fn user_input(&self) -> Option<&UserInput> {
        self.user_input.as_ref()
    }

    /// Whether the last input that says whose work it is, is the user's.
    pub fn asked(&self) -> Option<bool> {
        self.asked
    }

    /// The turn of the last `user` block.
    pub fn last_request(&self) -> Option<&TurnId> {
        self.last_request.as_ref()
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

/// Whether the work from `block` on is the user's, for a block that says so:
/// a message, or a steer of the user's. A schedule's steer joined a turn that
/// ran, and leaves the work whose it was.
pub(crate) fn asks(block: &Block) -> Option<bool> {
    match block {
        Block::User(user) => Some(user.schedule.is_none()),
        Block::Steer(_) if !joined_for_schedule(block) => Some(true),
        _ => None,
    }
}

/// What a `user` block or a steer tells of who wrote it.
pub fn user_input(block: &Block) -> Option<UserInput> {
    match block {
        Block::User(user) => Some(user.schedule.clone().map(|mark| (mark, user.created_at))),
        Block::Steer(steer) => Some(steer.schedule.clone().map(|mark| (mark, steer.created_at))),
        _ => None,
    }
}
