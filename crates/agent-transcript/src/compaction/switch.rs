//! A switch can send less history than it replaces. Only complete steps
//! can move between the omitted prefix, the summary request and the raw tail.
//! A retained response still counts even if an earlier pass put a marker
//! after it. The usage of that response doesn't measure any of these slices.

use jush_shared_types::Block;

use crate::{RequestView, estimate::blocks_tokens, replay_start};

/// The two cuts in a request's replayed blocks, relative to that view.
#[derive(Clone, Copy, Debug)]
pub struct SwitchSummary {
    /// An earlier boundary to send before the slice, if it fits.
    pub introduction: Option<usize>,
    pub summarize_from: usize,
    pub keep_from: usize,
}

/// A response closes a step. All calls in that step and their results
/// travel together, including parallel calls.
struct Step {
    start: usize,
    end: usize,
    tokens: u64,
    calls: bool,
}

/// The steps the selected model can summarize, in replay order. No step
/// contains input after the last response or results it hasn't consumed.
pub struct SwitchHistory {
    steps: Vec<Step>,
    introduction: Option<(usize, u64)>,
}

impl SwitchHistory {
    pub fn new(request: &RequestView) -> Self {
        let blocks = request.blocks();
        let mut start = replay_start(blocks);
        let introduction = match blocks.get(start) {
            Some(Block::CompactionBoundary(_)) => {
                let index = start;
                start += 1;
                Some((index, blocks_tokens(&blocks[index..start], request)))
            }
            Some(Block::Clear(_)) => {
                start += 1;
                None
            }
            _ => None,
        };
        let mut steps = Vec::new();
        for (index, block) in blocks.iter().enumerate().skip(start) {
            if !matches!(block, Block::Response(_)) {
                continue;
            }
            let end = index + 1;
            let step = &blocks[start..end];
            let calls = step.iter().any(|block| matches!(block, Block::ToolCall(_)));
            if !calls && !step.iter().any(|block| matches!(block,
                Block::User(_) | Block::Steer(_) | Block::Wakeup(_) | Block::AgentMessage(_)
                    | Block::Text(_)
            )) {
                continue;
            }
            steps.push(Step { start, end, tokens: blocks_tokens(step, request), calls });
            start = end;
        }
        if steps.last().is_some_and(|step| step.calls) {
            // A tool's output arrived after this response. Only a later
            // response could have consumed it.
            steps.pop();
        }
        Self { steps, introduction }
    }

    /// After the latest step the model consumed, before all required input.
    pub fn required_from(&self) -> usize {
        self.steps.last().map_or(0, |step| step.end)
    }

    /// Leave recent exchanges intact where possible, splitting a long
    /// exchange at a completed step. Always leave a step to summarize.
    fn keep_from(&self, mut budget: u64) -> Option<usize> {
        let mut keep = self.steps.len().checked_sub(1)?;
        let mut whole = None;
        while keep > 0 && self.steps[keep].tokens <= budget {
            budget -= self.steps[keep].tokens;
            keep -= 1;
            if !self.steps[keep].calls {
                whole = Some(keep);
            }
        }
        Some(self.steps[whole.unwrap_or(keep)].end)
    }

    /// Recent work has a preferred budget, not a hard limit. A large final
    /// step can fit in the answer even when the summary instruction leaves
    /// too little room for it. Try a cut before it in that case only.
    pub fn first(&self, budget: u64, spare: u64, room: u64) -> Option<SwitchSummary> {
        let cut = self.keep_from(budget.min(spare))?;
        if let Some(plan) = self.plan(cut, room) {
            return Some(plan);
        }
        let mut left = spare;
        for step in self.steps.iter().rev() {
            if step.end < cut && step.tokens <= room {
                return self.plan(step.end, room);
            }
            left = left.checked_sub(step.tokens)?;
        }
        None
    }

    /// Move at least one more optional step into the summary request.
    pub fn keep_less(&self, keep_from: usize, mut excess: u64) -> Option<usize> {
        for step in &self.steps {
            if step.start < keep_from {
                continue;
            }
            excess = excess.saturating_sub(step.tokens);
            if excess == 0 || step.end == self.steps.last()?.end {
                return Some(step.end);
            }
        }
        None
    }

    /// Spend the request's remaining room on its newest step first, then
    /// the previous summary and as many preceding steps as fit.
    pub fn plan(&self, keep_from: usize, room: u64) -> Option<SwitchSummary> {
        // An oversized step on the cut need not block the switch. Set
        // aside less optional work until its newest step fits.
        let newest = self.steps.iter().position(|step| step.end >= keep_from && step.tokens <= room)?;
        let mut steps = self.steps[..=newest].iter().rev();
        let newest = steps.next()?;
        let mut left = room - newest.tokens;
        let introduction = self.introduction.and_then(|(index, tokens)| {
            left = left.checked_sub(tokens)?;
            Some(index)
        });
        let mut summarize_from = newest.start;
        for step in steps {
            let Some(rest) = left.checked_sub(step.tokens) else { break };
            left = rest;
            summarize_from = step.start;
        }
        Some(SwitchSummary { introduction, summarize_from, keep_from: newest.end })
    }

    /// A rejected slice gets strictly shorter, never losing its newest
    /// step. Halving the number of steps bounds the cost of large misses.
    pub fn shorter(&self, plan: SwitchSummary) -> Option<SwitchSummary> {
        let start = self.steps.partition_point(|step| step.start < plan.summarize_from);
        let end = self.steps.partition_point(|step| step.end <= plan.keep_from);
        if end > start + 1 {
            let summarize_from = self.steps[(start + end) / 2].start;
            Some(SwitchSummary { summarize_from, ..plan })
        } else {
            plan.introduction.map(|_| SwitchSummary { introduction: None, ..plan })
        }
    }
}
