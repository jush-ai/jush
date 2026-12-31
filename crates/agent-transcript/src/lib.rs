//! A session's transcript.
//!
//! The crate holds the blocks, the patches that record every change to them,
//! the identities it gives blocks and turns, the points it is cut at, the
//! model's replay of them, and the token estimates compaction decides by.
//!
//! The crate runs no turn, calls no provider and stores nothing itself.

mod compaction;
mod cut;
mod earlier;
pub mod estimate;
mod ids;
mod journal;
mod log;
mod replay;
mod reply_markdown;
mod reports;
#[cfg(feature = "testing")]
pub mod testing;

pub use compaction::{
    COMPACTION_NOTE, Compaction, CompactionWindow, answered_ends, compaction_window, history_cut, kept_messages,
    summary_text, SwitchHistory, SwitchSummary,
};
pub use cut::{
    CutError, ForkEnd, ResumePoint, Rewind, before_input, ended_turn, ended_turn_answer,
    fork_prefix, is_leftover, last_answer, last_assistant_text, last_failure, last_turn,
    resume_point, resume_point_within, rewind, side_end, turn_record, unwind,
};
pub use jush_agent_store::{INTERRUPTED_CODE, turn_of};
pub use earlier::{Earlier, UserInput, user_input};
pub use ids::{IdSource, RandomIds};
pub use journal::{DirtyRows, PatchBatch};
pub use log::{AskedEnd, PendingCall, RequestTimes, TranscriptLog, kept};
pub use replay::{
    AudioEviction, REPLAY_CHARS, ReasoningWindow, Replay, ReplayedBlock, RequestView, TextBudget,
    agent_message_origin, bound_text, has_audio, reasoning_window, replay, tool_input, uncached_audio_blobs,
};
pub use reply_markdown::{PicturePlace, has_scheme, markdown_options, named_pictures, picture_place};
pub use reports::{duration, labelled_output, report_text, reports_text};

use jush_shared_types::{Block, GoneCause, ModelMediaKind, WakeupPlacement};

/// What the model receives for a tool's medium that is gone: `[<kind> not
/// stored: <reason>]`.
pub(crate) fn gone_text(kind: ModelMediaKind, cause: &GoneCause) -> String {
    let kind = kind.name();
    match cause {
        GoneCause::NotStored { error } => format!("[{kind} not stored: {error}]"),
    }
}

/// What the error record of a turn the session was shut down under says.
pub const INTERRUPTED_TURN_MESSAGE: &str =
    "The agent session was shut down while this turn was running.";

/// Whether `block` is the record that says why its turn is unfinished after
/// a shutdown or crash.
pub fn is_interruption(block: &Block) -> bool {
    matches!(block, Block::Error(error) if error.code.as_deref() == Some(INTERRUPTED_CODE))
}

/// Where replay starts in `blocks`: at the last `compaction_boundary` or
/// `clear`, or at the first block when there is none.
pub fn replay_start(blocks: &[Block]) -> usize {
    blocks
        .iter()
        .rposition(|block| matches!(block, Block::CompactionBoundary(_) | Block::Clear(_)))
        .unwrap_or(0)
}

/// What the model reads of a `clear`: the conversation goes on as a new one.
pub const CLEAR_NOTE: &str = "The user cleared the context here: what came before is left out. `jush conversation history` reads it.";

/// Whether the user has nothing to clear in `blocks`, a window: no block
/// but `context` blocks since the last `clear`, or none at all.
pub fn nothing_to_clear(blocks: &[Block]) -> bool {
    blocks
        .iter()
        .rev()
        .find(|block| !matches!(block, Block::Context(_) | Block::ReasoningUpdate(_)))
        .is_none_or(|block| matches!(block, Block::Clear(_)))
}

/// Where the answer to the session's latest answered request begins.
///
/// That request's `response` block comes last, after the last
/// `compaction_marker`, and its answer is the run of thinking, text and
/// tool-call blocks directly before that `response` block. What the blocks
/// before the answer replay is what the request carried. None when no request
/// was answered since the last compaction. A boundary whose marker an edit cut
/// counts as the last compaction.
pub(crate) fn latest_answer(blocks: &[Block]) -> Option<usize> {
    answered_ends(blocks).last().copied()
}

/// Whether a block is a compaction's boundary or marker.
pub(crate) fn is_compaction(block: &Block) -> bool {
    matches!(
        block,
        Block::CompactionBoundary(_) | Block::CompactionMarker(_)
    )
}

/// Whether the model's context before a block is gone after it: a
/// compaction's boundary or marker, or a `clear`.
pub(crate) fn cuts_context(block: &Block) -> bool {
    is_compaction(block) || matches!(block, Block::Clear(_))
}

/// Whether a block is part of a model's answer.
pub(crate) fn is_answer(block: &Block) -> bool {
    matches!(
        block,
        Block::Thinking(_) | Block::Opaque(_) | Block::Text(_) | Block::ToolCall(_)
    )
}

/// Whether a block opens an input turn: recovery treats it as the start of its
/// turn.
pub fn opens_input_turn(block: &Block) -> bool {
    match block {
        Block::User(_) | Block::Context(_) => true,
        Block::Wakeup(wakeup) => wakeup.placement == WakeupPlacement::NewTurn,
        _ => false,
    }
}
