---
status: accepted
---

# Encrypted reasoning counts in context estimates, and compaction drops it on failure

Supersedes: nothing. Extends the compaction and context estimation pipeline of
0412 (Compaction keeps running in long turns and reuses Codex session cache).

## Problem

Alex runs a long task in Persistent mode on a Responses API model such as
`gpt-6.3-astra`. During one response, the model emits thousands of empty
encrypted `reasoning` items (`summary: []`, `content: []`, each carrying a
~3.8 KiB `encrypted_content` blob) totaling more than 20 MiB of encrypted
reasoning across nearly 6,000 blocks. Three failures then compound and lock
the conversation:

1. **Zero-token blind spot.** `estimate::block_estimate` weighs a signed
   `Block::Thinking` solely by its plaintext `thinking.text`. Empty encrypted
   reasoning blocks weigh zero tokens, and an anchored estimate starts from the
   vendor's last `usage` without weighing encrypted reasoning already accumulated
   in the active window. When vendor-reported tokens stay below the compaction
   threshold, auto-compaction never runs and manual Compact can even stay
   unavailable while every subsequent request replays 20+ MiB of encrypted
   reasoning and triggers a deterministic vendor `server_error`.
2. **Kept tail preserves the oversized response.** `compaction_window` cuts
   before the latest answered response (`current`). When that latest response
   alone holds thousands of encrypted reasoning blocks exceeding the compaction
   threshold, compacting earlier history leaves the oversized response intact
   after the new boundary.
3. **Summary requests cannot escape poisoned reasoning.** `session_copy` replays
   the active window's encrypted reasoning verbatim so healthy compactions keep
   their prompt cache warm. When the encrypted reasoning itself makes the vendor
   fail the summary request with `overloaded`, `request_too_large`,
   `context_length_exceeded`, or `audio_too_large`, compaction fails or halves
   the window while still replaying the offending reasoning blobs.

## Decision

Count encrypted reasoning in context estimation using the same byte-to-token
formula OpenAI Codex CLI uses, allow compaction to cut past an oversized latest
response, and let a failed summary request retry once without replaying signed
reasoning.

### 1. Weigh `encrypted_content` via the runtime's `ReasoningReplay` rule

- Keep Responses `ReasoningItem` JSON decoding in a single owner
  (`jush_provider_common::wire::responses::{parse_reasoning_signature,
  encrypted_reasoning_len}`), reused by both the Responses request encoder and
  `agent-transcript`'s estimator.
- Add `ReasoningReplay` (`SignatureTag(String)`, `EntryOwner(&'static str)`,
  `None`, `ProviderScoped`) and `ProviderRuntime::reasoning_replay(&self)` in
  `jush-provider-common`, wired through `RequestView::with_reasoning_replay`.
  Each runtime advertises the exact signature prefix or entry owner its wire
  replays (`"codex:"`, `"openai:"` / `"xai:"` / `"compatible:<entry_id>:"` on
  Responses and `None` on Chat Completions, `"grok-build:"`, `"anthropic:"`,
  `"google:"`, `EntryOwner("claude-code:")`, and `None` on Antigravity). Two
  API-key entries sharing a vendor tag (`"openai:"`) match each other's
  replayed reasoning accurately, while non-replaying wires ignore it.
- Add `estimate::encrypted_reasoning_tokens(signature: &str) -> u64`,
  `estimate::encrypted_reasoning_tokens_for_tag(signature: &str, tag: Option<&str>) -> u64`,
  and `estimate::encrypted_reasoning_tokens_in(blocks: &[Block], request: &RequestView) -> u64`.
- Only Responses-API signed reasoning payloads (`<tag>{...}` JSON objects
  carrying an `"encrypted_content"` string) matching the active runtime's
  `ReasoningReplay` produce a nonzero encrypted weight; Anthropic and Google
  cryptographic signatures have no `"encrypted_content"` field and keep
  weighing `thinking.text` alone.
- Use Codex CLI's byte-to-token approximation for each `"encrypted_content"`
  string of length `encoded_len`:

  ```rust
  let approx_bytes = encoded_len
      .saturating_mul(3)
      .checked_div(4)
      .unwrap_or(0)
      .saturating_sub(650);
  u64::try_from(approx_bytes).unwrap_or(u64::MAX).div_ceil(4)
  ```

- In `block_tokens` for `Block::Thinking(thinking)`:
  - When retired (`request.retires_reasoning(&thinking.id)`): `0`.
  - When signed: `text_tokens(&thinking.text).max(encrypted_tokens)` where
    `encrypted_tokens` uses the request's `ReasoningReplay` rule.
- In `context_tokens(request, system_prompt)` and `SessionCore::context_estimate`:
  - Unanchored estimates automatically include `block_tokens` for encrypted
    reasoning.
  - Anchored estimates take `anchored_total.max(active_encrypted_tokens)` where
    `active_encrypted_tokens` sums `encrypted_reasoning_tokens` over active
    non-retired `Block::Thinking` blocks in the current compaction window.
    Because healthy turns keep `active_encrypted_tokens <= anchored_total` while
    degenerate reasoning bursts jump an order of magnitude past the context
    window, this avoids premature compaction on normal turns while immediately
    crossing the compaction threshold after a burst.
- In `turn::stream()`, when `read()` finishes below threshold (or without
  usage), also check active encrypted reasoning tokens against the active
  threshold and promote to `ThresholdCheck::Reached` when at or over it. In
  `turn::run_turn()`, act on `ThresholdCheck::Reached` whenever the turn
  continues—whether via pending tool calls or arrived input such as a command
  report or steer—while still leaving a finishing answered turn to preflight
  compaction on the next turn. If no tools ran and the user recalls the only
  pending steer while compaction runs, re-checking `arrived_since` after
  compaction ends the turn cleanly without appending a spurious `Resume`.

### 2. Bound the kept tail of `compaction_window` with `max_tail` and finish multi-pass preflight

- Extend `compaction_window(request, model, budget, max_tail: Option<u64>)` so
  a compaction pass never leaves an oversized response intact after the new
  boundary:
  - If an interrupted partial response (answer blocks after `tail_end` with no
    closing `Block::Response`, such as `[User, Thinking*N, visible Text, Error]`)
    holds answer blocks weighing at least `cap`, cut immediately after its last
    answer block so `Resume` and manual `Compact` can summarize it instead of
    finding an empty window.
  - Let `tail_end = unanswered_input(blocks).max(current)` (immediately after
    the latest `Block::Response` and before any unanswered trailing
    `Block::User`). If `max_tail` is `Some(cap)` and the latest answered
    response tail `blocks[current..tail_end]` weighs at least `cap`, advance
    `cut` to `tail_end` so the oversized response is summarized in one pass
    while keeping any unanswered trailing input.
  - When walking earlier answered ends backward to satisfy `budget`, if
    including an earlier response would push the kept tail to `cap` or more,
    stop at the later end instead so an oversized earlier response is
    summarized rather than retained in the kept tail.
- `compaction::pass` passes the model's compaction threshold as `max_tail`.
- `compaction::preflight` loops up to `MAX_FIT_PASSES` while the estimate
  stays at or above threshold and each pass reduces the estimate, so a halved
  first pass that leaves an oversized response after its boundary is followed
  immediately by a second pass clearing the remaining oversized tail before
  sending the next turn's request.

### 3. Retire reasoning on compaction summary failure

- Extend `RequestView<'a>` with `retire_all_reasoning: bool` (builder
  `.with_retire_all_reasoning(bool)`), wired through `SessionCore` so a
  compaction `session_copy` can omit all `Block::Thinking` and reasoning
  entries inside `Block::Opaque` while preserving non-reasoning `Opaque`
  entries (such as hosted search records) and leaving the parent session's
  transcript untouched.
- Keep Attempt 1 of `compaction::pass` unchanged (`whole = true`,
  `retire_reasoning = false`, borrowing the session's transport via
  `for_compaction()`) so healthy compactions keep their full prompt cache and
  WebSocket continuation state.
- If a summary attempt fails with `ContextLengthExceeded`, `AudioTooLarge`,
  `RequestTooLarge`, or `Overloaded` while `!retire_reasoning` and the history
  being summarized contains active signed reasoning matching the runtime's
  `ReasoningReplay` rule:
  - Preserve any vendor `Retry-After` constraint: if `retry_after` exceeds
    `retry.max_delay`, keep the failure terminal rather than violating vendor
    backoff; if within `max_delay`, wait before retrying.
  - Otherwise flip `retire_reasoning = true`, build the retry copy with a fresh
    provider runtime (`provider.fresh()`, dropping any poisoned WebSocket
    continuation baseline), and retry summarizing without replaying signed
    reasoning.
  - For `ContextLengthExceeded` and `AudioTooLarge`, if the retry without
    reasoning still overflows, proceed into the existing `whole = false` and
    window-halving loop with `retire_reasoning = true`.
  - For `Overloaded` and `RequestTooLarge`, retry at most once via reasoning
    retirement; histories with no active signed reasoning keep failing
    immediately without shrinking the window.

```text
Attempt 1: whole history, reasoning kept, borrowed WebSocket (cache-warm)
  ├─ Ok(summary) ─────────────────────────────────► insert boundary & done
  └─ Err(ContextLength | AudioTooLarge | RequestTooLarge | Overloaded)
       │
       ├─ !retire_reasoning && has_signed_reasoning
       │    └─► Attempt 2: retire_reasoning = true, fresh runtime
       │          ├─ Ok(summary) ─────────────────► insert boundary & done
       │          └─ Err(ContextLength | AudioTooLarge)
       │               └─► whole = false → halve cut (reasoning stays retired)
       └─ otherwise
            ├─ ContextLength | AudioTooLarge ─────► whole = false → halve cut
            └─ RequestTooLarge | Overloaded ──────► fail pass
```

### Older data and other providers

- No schema or wire-protocol change. Existing transcripts with thousands of
  encrypted reasoning blocks immediately report their encrypted weight, trigger
  compaction on the next turn or manual Compact, cut past the oversized
  response, and recover through the reasoning-retirement fallback.
- Anthropic, Google, and other providers whose `Block::Thinking.signature` is
  not a Responses JSON object with `"encrypted_content"` keep their existing
  token estimates unchanged.

## Spike

Measured 34 sample compaction windows (33 healthy Persistent and fixed-effort
windows reaching ~240K tokens and 1 poisoned window containing 5,877 encrypted
reasoning blocks totaling 21.3 MiB) on a Responses API model (`gpt-6.3-astra`):

| Metric | 33 healthy windows | Poisoned window |
| --- | --- | --- |
| Last reported usage (`input + cache + output`) | 192K – 247K | 178K |
| Active encrypted reasoning blocks | 27 – 104 | 5,877 |
| Active `encrypted_content` size | 0.18 – 1.30 MiB | 21.30 MiB |
| Codex formula (`active_encrypted_tokens`) | 27K – 238.6K | 3,236K |
| `anchored_total + active_encrypted_tokens` | 243K – 479K (over-compacts) | 3,414K |
| `max(anchored_total, active_encrypted_tokens)` | 192K – 247K (0 early passes) | 3,236K (triggers at once) |

Adding `active_encrypted_tokens` linearly on top of `anchored_total` would
double-count reasoning already reflected in Responses usage and cut healthy
Persistent windows nearly in half; taking `max(anchored_total,
active_encrypted_tokens)` caused zero premature compactions across all 33
healthy windows while exceeding the 239K compaction threshold by 13.5x on the
poisoned window.

## Prior art

- [OpenAI Codex](https://github.com/openai/codex) weighs encrypted reasoning
  in `codex-rs/core/src/context_manager/history.rs` via
  `estimate_reasoning_length(encoded_len)` (`encoded_len * 3 / 4 - 650` bytes
  at 4 bytes/token) and adds prior-turn encrypted reasoning when server usage
  does not include reasoning (`!last_usage_includes_reasoning`).
- Jush adopts Codex's exact `estimate_reasoning_length` formula, uses
  `max(anchored_total, active_encrypted_tokens)` so normal single-turn and
  Persistent usage never double-counts when server usage already includes
  reasoning while still catching degenerate reasoning bursts before any new
  user boundary, and adds a cache-preserving compaction fallback that drops
  signed reasoning only when the cache-warm summary attempt fails.

## Alternatives

- **Always add `active_encrypted_tokens` to `anchored_total`.** Measured in the
  spike to reach 400K–479K on healthy 240K Persistent windows, forcing
  compaction roughly twice as often.
- **Always drop reasoning on every compaction request.** Breaks prompt cache
  hits and Codex WebSocket incremental continuations on healthy compactions
  (regressing 0412).
- **Add a fixed cap on reasoning block count or bytes.** Arbitrary limit
  against project principles; weighing encrypted reasoning through the existing
  token budget and compaction threshold avoids inventing a second unrelated
  limit.

## Open questions

None.
