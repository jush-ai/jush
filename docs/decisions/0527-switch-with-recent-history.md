---
status: accepted
---

# The selected model can finish a switch when the previous model can't summarize

Supersedes: nothing. Extends 0412 (Compaction keeps running in long turns
and reuses session cache) to a summary request with a different prefix.

## Problem

Alex switches from a large model to one with a smaller window. The history
won't fit, so Jush asks the old model to summarize it. Its account has run
out of quota. Resume asks it again. The model Alex chose never gets a request.
The same thing happens if the old model is no longer available.

## Decision

If the history fits, switch directly. With only unanswered input, use the
window itself, not the earlier threshold that reserves room to compact.
Otherwise, let the old model try the usual compaction first. If it can't
make the history fit, **ask the selected model to summarize as much of the
recent history as it can take**. Only then let it answer the outstanding
request, in the same turn. Alex doesn't need to resend anything. All
messages stay in the transcript and on the page.

This rule applies to a switch that needs a generated summary. It never
silently changes the compaction method. With Read History (0528), neither
model writes a summary. The rule doesn't change Clear, manual or idle
compaction, an effort change, or a target that manages its own context.

### When the selected model takes over

`agent-session` makes the decision in `apply_switch`, wherever the turn
reaches it, including Send, Resume and the end of a tool step. Judge the
outgoing attempt, not an error in the transcript: Resume can already have
removed it.

- After the usual request retries and account rotation, any failure to
  produce a usable summary qualifies, regardless of the provider error code.
  So do a missing old provider, a blank or incomplete response, no progress,
  or reaching the fit limit with too much history left. On restore,
  `agent-server` must preserve the fact that the old provider was unavailable
  instead of making this look like an ordinary same-model opening.
- Stop and shutdown cancel the work. A failed save, unreadable transcript or
  other failure outside the summarization attempt is not a reason to try a
  different model. Never catch every error from the whole pass.
- Check the latest selection before sending, after an attempt returns and
  before installing the result. If Alex picked another model, discard the
  obsolete attempt's result or error and reconsider the latest choice.

### Two different cuts

For example, if the transcript has 18 completed exchanges and an unanswered
message, the selected model might see these two requests:

```text
                     0..3        4..15       16..17       unanswered
Summary request      omitted     summarize   set aside    set aside
Answer request       indexed words + summary   original     original
```

`agent-transcript` finds the cuts in the active replay window, never before
Clear. Use the existing rules for answered requests, tool steps and kept
words. The plan is temporary. Both indices refer to the original path:

```rust
struct SwitchSummary {
    introduction: Option<usize>, // Previous boundary, when it fits.
    summarize_from: usize, // First block sent for summarization.
    keep_from: usize,      // First block replayed unchanged after the summary.
}
```

1. Choose `keep_from` first, using the target's recent-work budget. Keep
   unanswered messages, steers, reports and tool results the model hasn't
   consumed. Never split a tool step or cut through a pending call. Prefer
   complete exchanges; a long turn can split between completed steps. The
   recent-work budget is a preference. If the newest step fits the answer
   but not the summary request, keep it and summarize an earlier step.
2. Walk back from `keep_from` to find the earliest `summarize_from` that
   fits. Send that slice, not the raw tail or the unanswered input. Include
   the last summary as a separate introduction if it fits with the newest
   complete step to summarize. Don't let an oversized previous summary
   crowd out that step. A marker doesn't hide work an earlier pass kept.
3. Size the actual summary request using the target's `RequestView`, prompt,
   tools, instruction, media and effective window. Reserve room for the
   answer with the existing threshold. A usage count for the uncut history
   doesn't measure the slice. On an explicit input overflow, shorten the
   slice from the **oldest** end, keeping its newest step. Each retry must
   reduce the rejected request. Use the existing `MAX_FIT_PASSES` bound for
   this fitting loop so bad estimates can't cause unbounded paid requests.
   Don't trim on authentication, quota or other unrelated failures.
4. Check the projected answer request separately. Count the actual summary,
   lookup note, `kept_messages` from the entire replaced prefix under the
   target's `kept_words_budget`, recent work, pending input and returning
   context. Preview queued command output without advancing its read position
   or acknowledging an exit. If the new input alone fills the window, stop.
   Otherwise, move the oldest optional steps into the summary as needed and
   replan within the same bound. Never trim required input or send a request
   with nothing substantive to summarize.

Jush adds a short instruction **inside the generated summary** rather than
relying on the summarizer to remember it. When it omitted blocks, Jush names
their actual, inclusive history indices. For example:

```text
Blocks #0 through #11 were left out of the summary request. If you need
earlier details, look them up with `jush conversation history`.
```

The usual introduction already names `search`, `read` and `open`. Exclude a
previous summary sent separately from the omitted range. Without a gap,
keep just the lookup instruction. The instruction alone is never a summary.

### One summary path, one result

Reuse the session copy and the boundary writer. The old model can still
use `for_compaction()` with its cached prefix. The selected model uses a
fresh runtime from `switch_target`'s provider, the selected model's own
settings with the usual compaction effort, and its own account resolution.
It doesn't borrow the old continuation or account. Both copies run a single
`RequestPurpose::Compaction` request at a time, run no tool and save nothing.

Only a completed, nonblank summary and a fitting answer request can install
the fallback. In one session update, install the matching switch and the
ordinary boundary and marker, carry running work and release old media.
Save before answering. The original input stays in place, exactly once.
There is no intermediate trim to save or undo.

If the target can't summarize, report the model and account that failed.
Don't change the original session's account or repeat the old model's quota
error. If no safe slice fits, report the size problem.
Keep the input resumable and the last valid history intact. Don't install a
fallback boundary or run a normal turn. Keep actual attempts in the usage
ledger. No new stored block, migration, page field or runner protocol change
is needed.

## Spike

In-memory Jush sessions with scripted providers reproduced three failures:

- A quota failure on Send and an expired account on Resume both failed on
  the outgoing model. The selected provider received zero requests.
- Two whitespace-only summaries still let a normal request through without
  a boundary. A completed action alone doesn't prove a summary was written.
- Switching again to a model that fit during the first summary still let
  the old error end the turn. The latest model answered only after Resume.

A separate probe supplied both cuts and assembled the proposed replay outside
`apply_switch`. It used Jush's existing `compact()` on an isolated slice and
restored the projected transcript in another in-memory session. With the
invented exchanges above, a 40,000-token window gave a 20,000-token threshold.
The estimated summary request was 19,890 tokens. The restored context was
3,483. The target's scripted summary covered exchanges 4 through 15. Its
next request included the last two answers, one tool pair, the lookup note
and one copy of the pending message. An expired account, a blank answer,
interrupted output and Stop produced no candidate boundary and left the
source checkpoint unchanged.

Two forced overflows on the existing pass reduced exchanges 4 through 15
to 4 through 9, losing the newest material. That's why the target must not
reuse the pass's first-half retry. These probes didn't exercise a live model
or an implemented automatic handoff.

## Prior art

- [Codex](https://github.com/openai/codex/blob/cfbdbdcc4a6308425c91e70d30fca332f1bdd530/codex-rs/core/src/compact_remote_v2_installation.rs#L165-L207)
  retries eligible remote compactions with the selected model. Its
  [tests](https://github.com/openai/codex/blob/cfbdbdcc4a6308425c91e70d30fca332f1bdd530/codex-rs/core/tests/suite/compact.rs#L3755-L3861)
  check the order. Its [eligibility rules](https://github.com/openai/codex/blob/cfbdbdcc4a6308425c91e70d30fca332f1bdd530/codex-rs/core/src/compact_model_fallback.rs#L9-L35)
  limit the providers and failures. Jush supports switches across providers.
  Codex's [local path](https://github.com/openai/codex/blob/cfbdbdcc4a6308425c91e70d30fca332f1bdd530/codex-rs/core/src/compact.rs#L396-L408)
  drops the oldest item on overflow. Its [remote path](https://github.com/openai/codex/blob/cfbdbdcc4a6308425c91e70d30fca332f1bdd530/codex-rs/core/src/compact_remote_history.rs#L135-L164)
  instead shortens eligible trailing tool outputs.
- [OpenCode](https://github.com/anomalyco/opencode/blob/7daf7e7199f6a716636d9d0b8df023229cc12de8/packages/core/src/session/compaction.ts#L728-L842)
  shortens older exchanges first, preserves the latest exchange and retries
  against smaller budgets. [Pi](https://github.com/earendil-works/pi/blob/58ac65df2476a35430267a9d0c77fb9f9cb9a5a4/packages/coding-agent/src/core/compaction/compaction.ts#L390-L480)
  walks back from recent work without cutting at a tool result. Jush keeps
  intact steps rather than flattening the history to text.
- [OpenClaw](https://github.com/openclaw/openclaw/blob/9362f57074e0862a7bc1a03e4815b3ab73dcf61d/src/agents/embedded-agent-runner/run/attempt-recovery.ts#L434-L460)
  can use a pending choice in safe recovery. Its [selection helper](https://github.com/openclaw/openclaw/blob/9362f57074e0862a7bc1a03e4815b3ab73dcf61d/src/agents/embedded-agent-runner/run/compaction-live-model-selection.ts#L13-L31)
  doesn't carry a stale account across providers.
- [Hermes](https://github.com/NousResearch/hermes-agent/blob/32b4a8826913f47c9a3f46480f50dd10ce4f44e0/agent/compaction/summary.py#L1108-L1125)
  adds a [history lookup hint](https://github.com/NousResearch/hermes-agent/blob/32b4a8826913f47c9a3f46480f50dd10ce4f44e0/agent/compaction/skills.py#L315-L335)
  in lean mode. Its [retry](https://github.com/NousResearch/hermes-agent/blob/32b4a8826913f47c9a3f46480f50dd10ce4f44e0/agent/compaction/summary.py#L1571-L1588)
  goes from an auxiliary model to the main model. [Aider](https://github.com/Aider-AI/aider/blob/5dc9490bb35f9729ef2c95d00a19ccd30c26339c/aider/history.py#L98-L123)
  tries a list. [Zed](https://github.com/zed-industries/zed/blob/a83ce67129ca2ba66addf5f5707cd2aa775f9f5b/crates/agent/src/thread.rs#L4917-L4948)
  uses the thread model if the configured one doesn't resolve. These are
  different from retrying a failed switch on the user's chosen target.
- [Goose](https://github.com/aaif-goose/goose/blob/250d77def390b48065d22aa8841e1404361b69d8/crates/oi-kit-context-management/src/summarize.rs#L156-L189)
  rejects blank and output-limited summaries. [Gemini CLI](https://github.com/google-gemini/gemini-cli/blob/4b0312ccb8e66991d2d927894b1baf2eaf4c3268/packages/core/src/context/chatCompressionService.ts#L741-L806)
  can truncate without another summary after an earlier failure.
  [Cline](https://github.com/cline/cline/blob/9989d14323e87ca176c90916100e9437751b9129/sdk/packages/core/src/extensions/context/compaction.ts#L566-L585)
  can fall back to basic compaction. Jush requires a real summary here.

## Alternatives

- Continue with a local note alone. It doesn't tell the new model what the
  work established and silently changes the requested compaction method.
- Summarize the entire history in chunks. It delays the answer and charges
  for reading every exchange, including the oldest ones.
- Always use the new model. The old one may cover the whole history from
  its cache without omitting anything.

## Open questions

None.
