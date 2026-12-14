---
status: accepted
---

# Compaction keeps running in long turns and reuses session cache

## Problem

Alex runs a long Persistent-mode turn on a Codex subscription model whose
catalog window is 272,000 tokens (auto-compaction threshold 239,000), while the
vendor backend accepts larger prompts without refusing the request. Three
defects compound during the run:

1. **Per-turn compaction cap stops compacting productive turns.**
   `MAX_AUTO_COMPACTIONS` (3) counts total in-turn compactions across the entire
   turn and never resets when a compaction brings usage back below the
   threshold. After three healthy compactions (240,000 down to 40,000 each
   time), the fourth time usage reaches 239,000 the turn logs `auto_limit` and
   keeps running without compacting.
2. **Over-window usage blinds both compaction and the usage anchor.**
   Once input crosses 272,000 tokens—either after hitting `auto_limit` or in a
   single step after a large tool output—`CompactionConfig::reached` discards
   the reported usage as `input_over_window` and triggers no compaction, even in
   subsequent turns. At the same time, `context_anchor` drops any reported usage
   above `model.context_window` and falls back to an unanchored static estimate,
   which undercounts encrypted reasoning and images. The next turn's preflight
   sees an underestimate below 239,000 and skips compaction too, letting the
   prompt grow past 600,000 tokens before the unanchored estimate crosses 400,000
   and finally compacts.
3. **Compaction copies drop Codex transport cache state and run uncapped
   Persistent reasoning.**
   `session_copy` builds its provider runtime with `fresh()`, which discards
   Codex's kept WebSocket, `previous_response_id` continuation baseline, and
   `x-codex-turn-state` sticky-routing token. Because Codex turns populate the
   server's WebSocket continuation cache rather than a full stateless replay
   cache, compaction copies frequently miss almost the entire prefix. In
   addition, `session_copy` inherits `effort = "persistent"` (`"disabled"` on
   the wire, which removes the per-turn effort cap), causing a single-shot
   summary request to think and write far longer than necessary.

## Decision

Four changes keep compaction active across arbitrarily long turns, accurate
above a model's declared window, and fast and cache-warm on Codex:

1. **Count consecutive in-turn compactions, not total compactions per turn.**
   `run_turn` resets `consecutive_auto_compactions` to zero whenever a response
   reports usage below the active threshold (`ThresholdCheck::Under`). A long
   or Persistent turn can compact as many times as its work needs, while a turn
   whose responses stay at or above the threshold across three consecutive
   compactions still stops auto-compacting to prevent an infinite loop.
   Responses without usage (`ThresholdCheck::None`) do not reset the counter.
2. **Trust reported usage above `model.context_window`.**
   - `CompactionConfig::check` replaces `reached` with a three-way
     `ThresholdCheck` (`None`, `Under`, `Reached(Trigger)`) computed once per
     response. When `input > model.context_window`, it logs a `warn` event
     (`compaction.input_over_window`) so anomalous vendor counts remain visible
     in logs, and still compares `input + output` against the threshold so
     compaction triggers immediately.
   - `context_anchor` no longer filters out reported usage above
     `model.context_window`. Context usage reporting, preflight compaction, and
     model-switch fitting all anchor on the vendor's actual count rather than
     falling back to an underestimated unanchored count.
3. **Reuse Codex session transport state for compaction copies.**
   - Add `ProviderRuntime::for_compaction(&self) -> Box<dyn ProviderRuntime>`,
     defaulting to `self.fresh()`.
   - `CodexRuntime` tracks `owns_session: bool` (`true` on `Provider::runtime`
     and `fresh`, `false` on `for_compaction`). `for_compaction` shares the
     session's `Session` handle (kept WebSocket, continuation baseline, and
     `x-codex-turn-state`), and `close()` closes the WebSocket only when
     `owns_session` is `true` (mid-stream cancellations still drop the socket
     through transport drop guards).
   - `MeteredRuntime`, `ConversationRuntime`, and the compaction fixture's
     `Recorded` wrapper forward `for_compaction()`. `ConversationRuntime`
     borrows `current.runtime.for_compaction()` while keeping `account: None`
     and `running: None`; `admit` resolves the account from `request.account`
     (copied from the parent session's `core.account`), reusing `current`
     whenever provider and model match.
   - `session_copy` calls `for_compaction()` instead of `fresh()` (copies
     already share the parent session's `SessionRuntime`, so subagent
     `affinity()` and in-turn `turn_id` are preserved).
4. **Clamp Persistent reasoning on compaction copies to `"low"`.**
   - `session_copy` initializes the copy's model with
     `core.model.clone().without_persistent_low()`. When the session is in
     Persistent mode, the summary request runs at `"low"` effort (falling back
     to the lowest non-persistent effort the model lists when `"low"` is
     absent); when the session uses a fixed effort (`"medium"`, `"high"`,
     `"xhigh"`, and so on), the selection is left untouched.
   - On models that advertise `reasoning_effort_updates` (such as Codex
     `gpt-6.3-astra`), `inference_request` pins top-level `baseline_thinking`
     to the window's first response (`"disabled"`) and appends an in-band
     `configuration_update` item (`"low"`), keeping `meta_json` byte-identical
     so the compaction request rides on Codex's incremental WebSocket
     `previous_response_id` continuation while keeping summary latency and
     output tokens low.
   - The parent session's own model remains on `persistent`, so the boundary
     and subsequent turn calls continue in Persistent mode uninterrupted.

```text
turn T (persistent, baseline reasoning.effort = "disabled"):
  call 47 -> WS previous_response_id = resp_46 -> usage 241K >= 239K
             consecutive_auto_compactions = 0 -> triggers compaction

  compaction copy (for_compaction, without_persistent_low() = "low"):
             same WS, same turn_state, same meta_json (effort = "disabled")
             send previous_response_id = resp_47
             input: [tool_result_47, user(summary instruction),
                     configuration_update(effort = "low")]
             -> incremental cache hit, fast low-effort summary
             copy.dispose() -> owns_session = false -> keeps WS open

  call 48 -> CompactionBoundary replaces history -> prefix differs
             send full response.create on kept WS -> usage 40K < 239K
             consecutive_auto_compactions resets to 0
```

### Design details

- `crates/shared-types/src/model.rs`: add
  `ModelSelection::without_persistent_low(self)` beside `without_persistent`,
  sharing one private `clamp_persistent` helper (`"xhigh"` / highest fallback
  for subagents and small models; `"low"` / lowest fallback for compaction).
- `crates/agent-transcript/src/estimate.rs`: `context_anchor(blocks: &[Block])`
  drops the `model: &Model` parameter and its `tokens <= window` filter.
- `crates/agent-session/src/compaction.rs`: `CompactionConfig::check` returns
  `ThresholdCheck`, warning and continuing when `input > model_window`;
  `session_copy` uses `core.model.clone().without_persistent_low()` and
  `.for_compaction()`.
- `crates/agent-session/src/turn.rs`: `read()` and `Streamed::Answered` return
  `ThresholdCheck` (`None`, `Under`, `Reached(Trigger)`) with `Reached` sticky
  across responses of one run; `run_turn` resets
  `consecutive_auto_compactions = 0` on `ThresholdCheck::Under` and increments
  it whenever a compaction pass ran (including `no_gain`).
- `crates/provider-common/src/contract.rs`: add
  `ProviderRuntime::for_compaction(&self)` defaulting to `self.fresh()`.
- `crates/provider-codex/src/lib.rs`: implement `for_compaction` sharing
  `self.session` with `owns_session: false`.
- `crates/backend-providers/src/usage/meter.rs` and
  `crates/backend-user-shard/src/conversation/providers.rs`: forward
  `for_compaction`.
- No stored schema or protocol frame changes. Existing sessions whose context
  already grew past `model.context_window` immediately anchor on their latest
  reported usage and compact on their next turn.
- Tradeoff on failed or cancelled compaction: if a compaction copy is cancelled
  mid-stream or hits a transport error, the shared WebSocket drop guard closes
  the socket and the parent's next call reconnects cleanly. If a compaction
  copy completes with an empty summary, Codex's server has already evicted the
  prior `previous_response_id` on that connection, so the parent's next call
  detects the prefix mismatch locally and sends a full `response.create` over
  the still-open kept WebSocket.

## Spike

Probed `wss://chatgpt.com/backend-api/codex/responses` with `gpt-6.3-astra`
(`openai-beta: responses_websockets=2026-02-06`) over synthetic prompts:

1. **Three-call compaction flow on one kept WebSocket (baseline
   `reasoning.effort = "disabled"`):**
   - Call 1 (parent turn, tool call): `input=6,005`, `cached=0` (0.0%),
     `ms=3,259`.
   - Call 2 (compaction copy via `previous_response_id = r1.id`,
     `input: [function_call_output, user(summary), configuration_update(low)]`):
     `input=6,062`, `cached=6,002` (**99.0%**), `reasoning=0`, `ms=2,852`.
   - Call 3 (post-compaction full `response.create` on the same kept WebSocket,
     no `previous_response_id`, baseline `"disabled"`): `input=6,034`,
     `cached=5,888` (**97.6%**), `ms=1,544`.
2. **Trailing `configuration_update(effort: "low")` effect on a multi-step
   reasoning prompt after a `"disabled"` baseline:**
   - With trailing `configuration_update(effort: "low")`: `input=3,323`,
     `cached=3,250` (97.8%), `reasoning=0`, `output=203`, `ms=5,896`.
   - Without `configuration_update` (`"disabled"`): `input=3,323`,
     `cached=3,250` (97.8%), `reasoning=62`, `output=262`, `ms=11,627`.
3. **Server-side eviction of earlier `previous_response_id`:**
   - Sending `previous_response_id = r1.id` after `r2` completed on the same
     WebSocket returned HTTP 400 `previous_response_not_found`, confirming the
     server keeps only the latest response ID per WebSocket.

Automated `agent-session` tests verify the session-side contract (`for_compaction`
dispatch, `turn_id` and `affinity` preservation, pinned `baseline_thinking`,
`without_persistent_low()` clamping and fallback, consecutive compaction cap
reset and `no_gain` counting, and over-window compaction and anchoring).

## Prior art

- [OpenAI Codex](https://github.com/openai/codex) separates
  `auto_compact_token_limit` from the full context window
  (`codex-rs/core/src/session/context_window.rs`) and triggers compaction
  whenever active token usage meets or exceeds the auto-compact threshold
  without discarding usage above the limit. For local compaction
  (`codex-rs/core/src/compact.rs`,
  `codex-rs/core/src/session/reasoning_effort.rs`), Codex preserves the
  window's pinned request-effort baseline across compaction so cache prefixes
  stay intact, and resets the baseline after compaction succeeds.
- Jush departs in two places:
  1. Jush clamps Persistent compaction copies to `"low"` via
     `without_persistent_low()` and an in-band `configuration_update` rather
     than running the summary request with uncapped Persistent reasoning,
     because Jush's compaction is a single non-tool summary call rather than an
     open-ended work step.
  2. Jush shares the session's live Codex `Session` (kept WebSocket and
     `previous_response_id` baseline) directly with the compaction copy via
     `for_compaction()`, rather than opening a fresh `ModelClientSession` for
     compaction as Codex's local compactor does.

## Alternatives

- **Keep the `input > model.context_window` guard, gate it on an unanchored
  estimate, or scope it to per-provider wire facts.** The original guard
  protected against summed-usage fallbacks (such as Antigravity's ACP fallback
  when its CLI transcript cannot be read). Keeping the guard—or adding a
  heuristic or per-provider opt-in—reopens unbounded prompt growth whenever any
  vendor backend accepts prompts past its catalog window, and static estimates
  undercount encrypted reasoning and images. Trusting reported usage with a
  `warn` log plus the three-pass consecutive compaction cap bounds worst-case
  damage from a misreporting fallback while never blinding real overflows.
- **Restore the parent's `previous_response_id` baseline when a compaction pass
  returns an empty summary.** The Spike proved Codex's WebSocket server evicts
  `r1.id` as soon as `r2` runs on that socket (`previous_response_not_found`).
  Keeping `commit_continuation` on `r2` lets the parent detect the prefix
  mismatch locally and send a clean full `response.create` on the already-open
  WebSocket without a failed round-trip or reconnect.
- **Borrow and move `core.provider` into `session_copy` for every provider.**
  Would also run compaction inside a live Claude Code or Antigravity CLI
  process, complicating cancellation, retry, and tool-only summary recovery on
  stateful subprocesses whose compaction cache hit rate is already high via
  `fresh()`. `ProviderRuntime::for_compaction()` lets transport-level WebSocket
  runtimes opt in without affecting CLI process runtimes.
- **Clamp Persistent compaction to `"xhigh"`, or lower effort for all
  sessions.** `"xhigh"` still spends minutes reasoning on a single summary
  checkpoint, whereas lowering effort for every session overrides an explicit
  fixed effort choice the user made. Clamping only `"persistent"` to `"low"`
  via `without_persistent_low()` keeps Persistent compactions fast while
  leaving non-persistent sessions untouched.

## Open questions

None.
