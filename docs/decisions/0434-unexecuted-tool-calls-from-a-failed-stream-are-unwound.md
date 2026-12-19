---
status: accepted
---

# Unexecuted tool calls drafted during a failed stream are unwound

Supersedes: nothing. Refines the in-stream failure recovery path of
`agent-session` while keeping `agent-transcript`'s crash-recovery invariant in
`cut.rs` intact.

## Problem

Alex's conversation calls a Responses API model that begins streaming a `shell`
tool call (`response.output_item.done`), and 200 ms later—before
`response.completed` arrives—the vendor emits a mid-stream `server_error`
(classified as `overloaded`). Because `turn::read()` appended `Block::ToolCall`
as soon as `ProviderEvent::ToolCall` arrived, even though `run_tools()` has not
started and zero tools have executed:

1. `turn::stream()` delegates its unwindability check to
   `cut::resume_point_within()`, which treats every `Block::ToolCall` as
   non-leftover (a rule meant for crash recovery, where an executing tool may
   already have run on a device).
2. `unwindable` becomes `false`, so `turn::stream()` skips transient retries
   (`requests = 1`) and immediately fails the turn.
3. `core.fail()` marks the never-executed `Block::ToolCall` as
   `status: error` with `"Tool call aborted: <error>"` and leaves it in the
   transcript. Every manual Resume stacks another aborted `tool_call` block
   onto the transcript even though none of those commands ever ran.

## Decision

Distinguish in-process stream failures (before `run_tools()` has ever started)
from post-crash recovery on disk.

### 1. Treat drafted, unexecuted calls as unwindable inside `turn::stream()`

- Inside `crates/agent-session/src/turn.rs`, replace the `resume_point_within`
  unwindability check in `stream()` with a local check
  `attempt_unwindable(&blocks[local_start..])` over the blocks appended by the
  current attempt:
  - `Block::Thinking(_)` and `Block::Error(_)` are unwindable.
  - `Block::Opaque(step)` with `step.view == OpaqueView::Reasoning` is
    unwindable.
  - `Block::Text(text)` with `is_blank(&text.text)` is unwindable.
  - `Block::ToolCall(call)` with `call.status == ToolCallStatus::Executing` and
    `call.output.is_empty()` is unwindable, because inside `stream()` no tool
    in the current attempt has entered `run_tools()`.
  - Any other block (non-blank `Block::Text`, non-reasoning `Block::Opaque`,
    `Block::Response`, or an already-completed call) stops unwinding.
- When `attempt_unwindable` holds and the failure is retryable (transient
  `Overloaded` / `RateLimit` / `DeviceOffline`, reactive `AudioTooLarge`, or
  `ContextLengthExceeded` compaction), `drop_attempt(s, start)` drops the
  attempt cleanly—including its drafted `Block::ToolCall`—and retries.

### 2. Strip unexecuted drafted calls before recording a terminal stream failure

- When `stream()` ends in a terminal provider failure (retries exhausted,
  non-retryable error, or visible text already streamed earlier in the attempt),
  before calling `core.record_failure(&report)`, drop any unexecuted
  `Block::ToolCall` blocks (`status == ToolCallStatus::Executing &&
  output.is_empty()`) appended after the last `Block::Response` in
  `blocks[local_start..]` via `persist::commit_rewrite`, recomputing `run`
  identities on retained blocks in that tail via `changes::run_of` so no step
  references a stripped call. If persisting that cleanup rewrite fails, log the
  save error and still record and return the original provider failure so the
  underlying cause is never hidden by `save_failed`.
- If the attempt had only `[Thinking, ToolCall(unexecuted)]`, stripping the
  unexecuted call leaves `[Thinking, Error]`: no misleading failed command card
  appears for a command that never ran, and a later Resume unwinds `[Thinking,
  Error]` cleanly without stacking aborted tool calls.
- If visible text streamed before the drafted call (`[Text("Checking…"),
  ToolCall(unexecuted)]`), stripping the unexecuted call keeps the text the
  user saw and drops only the never-executed call.

### 3. Keep `cut.rs` crash-recovery safety unchanged

- `crates/agent-transcript/src/cut.rs::is_leftover` keeps returning `false` for
  `Block::ToolCall`. If the backend process crashes or restarts during
  `run_tools()`, an executing `Block::ToolCall` on disk may already have had
  external effects on a device, so crash recovery must still treat it as
  non-leftover and preserve it.
- Explicit user stops (`Stop`) and safety-filtered replies
  (`Streamed::Filtered`) keep their existing behavior.

```text
stream() attempt writes blocks[start..]
  └─ read() returns Err(failure)  (run_tools() has NOT started)
       ├─ attempt_unwindable(blocks[start..]) && retryable
       │    └─► drop_attempt(start) → retry cleanly
       └─ terminal stream failure
            └─► drop unexecuted ToolCalls in blocks[start..]
                → record_failure(report)
                → clean transcript, clean future Resume
```

### Older data and other providers

- No schema, wire, or UI change. Applies uniformly across all providers
  (Codex, OpenAI Responses, Anthropic, Google, Grok, Claude Code, Antigravity),
  since every provider yields `ProviderEvent::ToolCall` to `turn::read()`
  before `run_tools()` dispatches any execution.

## Spike

None. Every `ProviderEvent::ToolCall` emitter in the workspace was audited; no
provider executes Jush tools inside `turn::read()`.

## Prior art

- [OpenAI Codex](https://github.com/openai/codex) retries mid-stream
  `server_error` responses via `responses_retry::handle_response_stream_error`
  in `codex-rs/core/src/session/turn.rs`, and only synthesizes aborted tool
  outputs (`normalize::ensure_call_outputs_present`) when recovering a call
  that already entered history across a fork or restore.
- Jush keeps `cut.rs` conservative for disk/crash recovery (matching Codex's
  restore safety) while allowing in-process `stream()` failures before
  `run_tools()` to unwind drafted calls cleanly.

## Alternatives

- **Make `Block::ToolCall(Executing)` leftover in `cut.rs::is_leftover`.**
  Unsafe for crash recovery: a backend killed mid-execution leaves
  `status: Executing` on disk after the device may already have run the
  command, so unwinding it on restore could silently re-run side effects.
- **Buffer `ProviderEvent::ToolCall` until `ProviderEvent::Response` arrives.**
  Delays rendering completed tool calls in the live transcript when a model
  streams multiple tool calls in one response; unwinding on the rare stream
  failure preserves live streaming UX while keeping failed attempts spotless.

## Open questions

None.
