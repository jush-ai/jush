//! What fills the context: the rows of the context card, one figure each,
//! computed from what the session holds, with no request to count.
//!
//! Messages is the rest of the estimate after the rows above it, so the rows
//! add up to the estimate by construction.

use std::collections::HashSet;

use jush_agent_store::media::{ModelView, references};
use jush_agent_transcript::estimate::{block_tokens, prompt_tokens, text_tokens};
use jush_provider_common::ContextKeeper;
use jush_shared_types::{
    Block, CAPABILITIES_SOURCE, ContextRow, ContextRowKind, NODE_CAPABILITIES_SOURCE,
};

use super::{
    compaction::token_threshold,
    core::SessionCore,
    runtime::{PromptLayer, SystemPrompt},
};

/// The rows of `core`'s next request, in the order of `ContextRowKind`.
///
/// The request is built with `prompt`, whose text is `prompt_text`, and whose
/// estimate is `estimate`, in `window`, the window in use. The rows with no
/// tokens are left out. A replayed block whose media the session holds nothing
/// for, as after a restore, cannot be weighed: what it weighs stays in
/// Messages.
pub(super) fn rows(
    core: &SessionCore,
    prompt: &SystemPrompt,
    prompt_text: &str,
    estimate: u64,
    window: Option<u64>,
) -> Vec<ContextRow> {
    let view = weighable_view(core);
    let request = core.request_view(&view);
    let mut fill = Fill {
        prompt_tokens: prompt_tokens(prompt_text, &core.tools),
        static_commands: prompt
            .layers
            .iter()
            .filter_map(|layer| match layer {
                PromptLayer::Commands(text) => Some(text_tokens(text)),
                PromptLayer::Text(_) => None,
            })
            .sum(),
        ..Fill::default()
    };
    for block in &view.blocks {
        fill.add(block, block_tokens(block, &request));
    }
    let buffered = core.context_keeper() == ContextKeeper::Jush;
    fill.rows(
        estimate,
        window.map(|window| {
            let threshold = if buffered { token_threshold(window, core.model.model.output_limit) } else { window };
            (window, threshold)
        }),
    )
}

/// The view of the replayed blocks the session can weigh: all of them, or
/// without those that reference a medium it holds nothing for.
fn weighable_view(core: &SessionCore) -> ModelView {
    let start = core.transcript.replay_start();
    let replayed = core.replayed();
    match ModelView::of(start, replayed, &core.media) {
        Ok(view) => view,
        Err(unheld) => {
            let unheld: HashSet<_> = unheld.into_iter().collect();
            let weighable: Vec<Block> = replayed
                .iter()
                .filter(|block| !references(block).any(|blob| unheld.contains(blob)))
                .cloned()
                .collect();
            ModelView::of(start, &weighable, &core.media)
                .expect("the session holds every medium these blocks reference")
        }
    }
}

/// The rows' tokens found so far.
#[derive(Default)]
struct Fill {
    /// The estimate of the whole system prompt and the tools, which the
    /// System prompt and Commands rows share, as the estimate without an
    /// anchor counts them.
    prompt_tokens: u64,
    /// The static capability index inside the system prompt.
    static_commands: u64,
    /// Dynamic capability context blocks (`capabilities`, `node_capabilities`).
    dynamic_commands: u64,
    /// The other context blocks', by source, in the order their first blocks
    /// come.
    sources: Vec<(String, u64)>,
    summary: u64,
}

impl Fill {
    /// Counts `block`, which weighs `tokens`. Every block no row above
    /// Messages names is in Messages, the rest of the estimate.
    fn add(&mut self, block: &Block, tokens: u64) {
        match block {
            Block::Context(context)
                if context.source == CAPABILITIES_SOURCE
                    || context.source == NODE_CAPABILITIES_SOURCE =>
            {
                self.dynamic_commands += tokens;
            }
            Block::Context(context) => match self.sources.iter_mut().find(|(source, _)| *source == context.source) {
                Some((_, counted)) => *counted += tokens,
                None => self.sources.push((context.source.clone(), tokens)),
            },
            Block::CompactionBoundary(_) => self.summary += tokens,
            _ => {}
        }
    }

    /// The rows for an estimate of `estimate`, in a window in use with the
    /// threshold its context keeper uses.
    fn rows(self, estimate: u64, window: Option<(u64, u64)>) -> Vec<ContextRow> {
        let row = |kind, tokens, estimated| ContextRow {
            kind,
            source: None,
            tokens,
            estimated,
        };
        let mut carried = vec![
            row(
                ContextRowKind::SystemPrompt,
                self.prompt_tokens.saturating_sub(self.static_commands),
                true,
            ),
            row(
                ContextRowKind::Commands,
                self.static_commands + self.dynamic_commands,
                true,
            ),
        ];
        carried.extend(self.sources.into_iter().map(|(source, tokens)| ContextRow {
            source: Some(source),
            ..row(ContextRowKind::Context, tokens, true)
        }));
        carried.push(row(ContextRowKind::Summary, self.summary, true));
        let above: u64 = carried.iter().map(|row| row.tokens).sum();
        let messages = estimate.saturating_sub(above);
        let mut rows = vec![row(ContextRowKind::Messages, messages, true)];
        rows.extend(carried);
        if let Some((window, threshold)) = window {
            let buffer = window - threshold;
            let filled = above + messages;
            rows.push(row(ContextRowKind::CompactionBuffer, buffer, false));
            rows.push(row(
                ContextRowKind::FreeSpace,
                window.saturating_sub(filled + buffer),
                false,
            ));
        }
        rows.retain(|row| row.tokens > 0);
        rows
    }
}
