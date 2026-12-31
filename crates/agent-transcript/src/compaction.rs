//! What a compaction pass reads of the blocks.
//!
//! A summary pass weighs the window and chooses the user's messages to keep
//! beside the summary. A history pass instead points to the last exchange,
//! without copying it into the next request. Both keep unanswered input.

mod switch;

pub use switch::{SwitchHistory, SwitchSummary};

use jush_agent_store::{Kind, SessionStore, StoreError};
use jush_shared_types::{Block, CompactionHistory, KeptMessage, ModelSelection, choose_kept, comments_content, is_blank, text_tokens};

use super::{
    cuts_context,
    estimate::{block_tokens, blocks_tokens},
    is_answer,
    replay::RequestView,
    replay_start,
};

/// What replaces the omitted prefix in replay.
#[derive(Clone)]
pub enum Compaction {
    Summary { text: String, kept: Vec<KeptMessage> },
    History(CompactionHistory),
}

impl Compaction {
    pub fn summary_tokens(&self) -> u64 {
        match self {
            Self::Summary { text, .. } => text_tokens(text),
            Self::History(_) => 0,
        }
    }
}

pub(crate) fn history_note(history: CompactionHistory) -> String {
    format!("Context was compacted without a summary. Before continuing, read `jush conversation history read {history}` for the task and recent work. If paged, check the end of the range too. Use `search` for earlier messages and `open` for details.")
}

/// Where a history pass cuts, in absolute positions, and the exchange the
/// agent can look up. `blocks` starts at `first` in the transcript.
pub async fn history_cut(
    blocks: &[Block],
    first: usize,
    store: &dyn SessionStore,
) -> Result<Option<(usize, CompactionHistory)>, StoreError> {
    let start = replay_start(blocks);
    let window = &blocks[start..];
    let base = first + start;
    let Some(cut) = history_end(window) else { return Ok(None) };
    let omitted = &window[..cut];
    // A kept tool step may still be last when another pass is requested.
    // Do not pile up notes without having an exchange to replace.
    let readable = omitted.iter().position(|block| match block {
        Block::CompactionBoundary(boundary) => boundary.history.is_none(),
        Block::Text(text) => !is_blank(&text.text),
        Block::User(_) | Block::Steer(_) | Block::AgentMessage(_)
        | Block::ToolCall(_) | Block::Wakeup(_) => true,
        _ => false,
    });
    let Some(readable) = readable else { return Ok(None) };
    let from = if let Some(user) = omitted.iter().rposition(|block| Kind::User.holds(block)) {
        (base + user) as u64
    } else if let Some(Block::CompactionBoundary(boundary)) = omitted.first() {
        if let Some(range) = boundary.history {
            range.from
        } else {
            // A summary can keep a steer but not its request, or no words at
            // all. Locate the request in the saved prefix without reading it.
            let user = store.last_of(Kind::User, base).await?.unwrap_or(0);
            let after_clear = store.last_of(Kind::Clear, base).await?.map_or(0, |at| at + 1);
            user.max(after_clear) as u64
        }
    } else {
        (base + readable) as u64
    };
    Ok(Some((base + cut, CompactionHistory { from, through: (base + cut - 1) as u64 })))
}

/// A fork ends at the completed text itself, before its response record.
/// Input after either kind of end still awaits an answer.
fn history_end(window: &[Block]) -> Option<usize> {
    let end = window.iter().rposition(|block| {
        Kind::Response.holds(block) || Kind::CompletedText.holds(block)
    });
    let Some(end) = end else {
        // With no answer, only a previous summary can be left out.
        return matches!(window.first(), Some(Block::CompactionBoundary(b)) if b.history.is_none()).then_some(1);
    };
    // Tools finish after the response was recorded. Only the next request
    // can have read their results. Keep the step whole.
    let answer = answer_start(&window[..end]);
    if window[answer..end].iter().any(|block| Kind::ToolCall.holds(block)) {
        Some(answer)
    } else {
        Some(end + 1)
    }
}

/// The run of answer blocks immediately before a response.
fn answer_start(before: &[Block]) -> usize {
    before.iter().rposition(|block| !is_answer(block)).map_or(0, |index| index + 1)
}

/// What the model reads first of a `compaction_boundary`, before the
/// messages it kept and its summary.
pub const COMPACTION_NOTE: &str = "The conversation before this point was compacted: the user's recent messages as they were written, each with its index, then a summary of the rest. `jush conversation history` (`search`, `read`, `open`) reads what the summary leaves out.";

/// The summary of a `compaction_boundary` as the model reads it: in
/// `<summary>` tags.
pub fn summary_text(summary: &str) -> String {
    format!("<summary>\n{summary}\n</summary>")
}

/// The blocks a pass summarizes: from the last `compaction_boundary` or
/// `clear`, or the first block, to the cut point, where the content of an
/// answered request ends.
///
/// With no request answered since the last compaction, the blocks end where the
/// input no request answered begins, which the pass keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactionWindow {
    pub start: usize,
    pub cut: usize,
}

/// The window of the next pass over the blocks of `request`, a request of
/// `model`, which keeps at least `budget` estimated tokens after its cut where
/// it can while never retaining an oversized response tail at or over
/// `max_tail`.
///
/// The cut is:
///
/// 1. when the latest answered response tail alone weighs at least `max_tail`,
///    right after the latest `response` block (before any unanswered trailing
///    `user` block), so one pass summarizes the oversized response;
/// 2. otherwise the latest end of a request `model` answered that leaves at
///    least `budget` tokens without stepping back onto an earlier response
///    that pushes the kept tail to `max_tail`;
/// 3. otherwise the latest end of a request `model` answered;
/// 4. when `model` answered none since the last compaction, as right after a
///    switch, the latest answered request's end (or past it when its response
///    tail alone reaches `max_tail`).
///
/// An end of a request's content never parts a call from its result: a
/// `tool_call` block holds both.
pub fn compaction_window(
    request: &RequestView,
    model: &ModelSelection,
    budget: u64,
    max_tail: Option<u64>,
) -> CompactionWindow {
    let blocks = request.blocks();
    let start = replay_start(blocks);
    let answered = answered_requests(blocks);
    let Some(latest) = answered.last().map(|(end, _)| *end) else {
        let base = unanswered_input(blocks).max(start);
        let cut = oversized_interrupted_end(blocks, base, request, max_tail).unwrap_or(base);
        return CompactionWindow { start, cut };
    };
    let ends: Vec<usize> = answered
        .iter()
        .filter(|(_, by)| same_model(by, model))
        .map(|(end, _)| *end)
        .collect();
    let Some(&current) = ends.last() else {
        let tail_end = unanswered_input(blocks).max(latest);
        if let Some(end) = oversized_interrupted_end(blocks, tail_end, request, max_tail) {
            return CompactionWindow { start, cut: end };
        }
        let cut = if max_tail
            .is_some_and(|cap| blocks_tokens(&blocks[latest..tail_end], request) >= cap)
        {
            tail_end
        } else {
            latest
        };
        return CompactionWindow { start, cut };
    };
    let tail_end = unanswered_input(blocks).max(current);
    if let Some(end) = oversized_interrupted_end(blocks, tail_end, request, max_tail) {
        return CompactionWindow { start, cut: end };
    }
    if max_tail.is_some_and(|cap| blocks_tokens(&blocks[current..tail_end], request) >= cap) {
        return CompactionWindow {
            start,
            cut: tail_end,
        };
    }
    // The estimates after each end, summed from the last block back.
    let mut after = 0;
    let mut from = blocks.len();
    let mut prev: Option<usize> = None;
    for &end in ends.iter().rev() {
        let next_after = after
            + blocks[end..from]
                .iter()
                .map(|block| block_tokens(block, request))
                .sum::<u64>();
        if let Some(later) = prev
            && max_tail.is_some_and(|cap| next_after >= cap)
        {
            return CompactionWindow { start, cut: later };
        }
        after = next_after;
        from = end;
        prev = Some(end);
        if after >= budget {
            return CompactionWindow { start, cut: end };
        }
    }
    CompactionWindow { start, cut: current }
}

/// Whether two selections name the same model of the same provider entry,
/// whose vendor caches the requests of either.
fn same_model(one: &ModelSelection, other: &ModelSelection) -> bool {
    one.provider_id == other.provider_id && one.model.id == other.model.id
}

/// Where the content of each request answered since the last compaction ends,
/// in order.
///
/// Each `response` block after the last boundary and its marker, or the last
/// `clear`, closes an answer, the run of thinking, text and tool-call blocks
/// directly before it. What the blocks before that answer replay is what its
/// request carried. A boundary whose marker an edit cut counts as the last
/// compaction.
pub fn answered_ends(blocks: &[Block]) -> Vec<usize> {
    answered_requests(blocks)
        .into_iter()
        .map(|(end, _)| end)
        .collect()
}

/// The same, each with the model whose `response` block closed it.
fn answered_requests(blocks: &[Block]) -> Vec<(usize, &ModelSelection)> {
    let floor = blocks
        .iter()
        .rposition(cuts_context)
        .map_or(0, |cut| cut + 1);
    let mut answered: Vec<(usize, &ModelSelection)> = Vec::new();
    for (index, block) in blocks.iter().enumerate().skip(floor) {
        let Block::Response(response) = block else {
            continue;
        };
        let end = floor + answer_start(&blocks[floor..index]);
        if answered.last().map(|(last, _)| *last) != Some(end) {
            answered.push((end, &response.model));
        }
    }
    answered
}

/// If `blocks[from..]` holds an interrupted partial response (answer blocks
/// without a closing `Response`) whose answer blocks alone weigh at least
/// `max_tail`, returns the index immediately after its last answer block so
/// compaction can summarize it rather than leaving it uncompactable.
fn oversized_interrupted_end(
    blocks: &[Block],
    from: usize,
    request: &RequestView,
    max_tail: Option<u64>,
) -> Option<usize> {
    let cap = max_tail?;
    let last_answer = blocks[from..].iter().rposition(is_answer)?;
    let end = from + last_answer + 1;
    let answer_tokens: u64 = blocks[from..end]
        .iter()
        .filter(|block| is_answer(block))
        .map(|block| block_tokens(block, request))
        .sum();
    (answer_tokens >= cap).then_some(end)
}

/// Where the input no request has answered begins.
///
/// It is the last `user` block after the latest `response` block, or right
/// after that response when no `user` block follows it. Without a response, it
/// is the last `user` block, or the first block.
fn unanswered_input(blocks: &[Block]) -> usize {
    let answered = blocks
        .iter()
        .rposition(|block| matches!(block, Block::Response(_)))
        .map_or(0, |response| response + 1);
    blocks[answered..]
        .iter()
        .rposition(|block| matches!(block, Block::User(_)))
        .map_or(answered, |user| answered + user)
}

/// The user's own messages a pass over `window`, whose first block is at
/// `first` in the transcript, keeps beside its summary within `budget`,
/// oldest first ([`choose_kept`]).
///
/// They are chosen among, in order:
///
/// 1. the messages the boundary that opens the window kept, with their
///    indices;
/// 2. the window's `user` and `steer` blocks, each named by its index
///    ([`KeptMessage::of`]).
///
/// A receipt of the user's decision, an agent's message and a command report
/// are not the user's words.
pub fn kept_messages(window: &[Block], first: usize, budget: u64) -> Vec<KeptMessage> {
    let mut messages: Vec<KeptMessage> = Vec::new();
    for (offset, block) in window.iter().enumerate() {
        let index = u64::try_from(first + offset).expect("a transcript index fits in 64 bits");
        match block {
            Block::CompactionBoundary(boundary) => messages.extend(boundary.kept.iter().cloned()),
            Block::User(user) => {
                let content: Vec<_> = user.lead_content().into_iter().chain(user.content.iter().cloned()).collect();
                messages.push(KeptMessage::of(index, &content));
            }
            Block::Steer(steer) => {
                let content: Vec<_> =
                    comments_content(&steer.comments).into_iter().chain(steer.content.iter().cloned()).collect();
                messages.push(KeptMessage::of(index, &content));
            }
            _ => {}
        }
    }
    choose_kept(messages, budget)
}
