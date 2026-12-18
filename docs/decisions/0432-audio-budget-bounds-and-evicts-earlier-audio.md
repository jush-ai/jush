---
status: accepted
---

# Audio inputs stay within vendor duration and decoded-size bounds

## Problem

Alex inspects a folder of MP3 podcast clips with `jush file view` on an OpenAI
Responses or Codex model whose context window is 272,000 tokens. OpenAI
enforces two audio bounds separate from the token window:

- **20 minutes (1,200 s)** per recording (`Audio duration … exceeds maximum
  duration of 1200.0`, `"The audio input is too long."`).
- **64 MiB combined decoded audio** per request (hydrated at 24 kHz mono
  16-bit PCM = 48,000 B/s, ~23.3 minutes across all retained clips, enforced
  even over incremental WebSocket `previous_response_id` continuations:
  `code: "audio_too_large"`, `"The combined audio input is too large."`).

Four defects make audio-heavy sessions fail or loop today:

1. **Over-duration and over-budget recordings enter the transcript unguarded.**
   `jush file view` caps encoded size at 16 MiB, which still admits a
   25-minute 64 kbps MP3 (12 MiB) or a batch of clips totaling >64 MiB decoded
   PCM. Once written into an unanswered `tool_call` result, the vendor refuses
   every replay; neither Retry nor manual Compact removes an unanswered tool
   result, so the conversation is stuck until cleared.
2. **Combined-audio refusals are misclassified as token overflow and trigger
   premature summary compaction.** `crates/provider-common/src/failure.rs` has
   no audio-refusal classification, so `"too large"` and `"too long"` fall
   through to `ErrorCode::ContextLengthExceeded`. Combined refusals then run
   full summary compaction at 25–58% of the token window—destroying healthy
   text context, spending extra summary calls, and first repeating a doomed
   `whole = true` full-history upload—while single oversized clips futilely
   compact unrelated history.
3. **Audio weighs zero tokens in estimation.** `crates/agent-transcript/src/estimate.rs`
   counts recordings as `0` media tokens, so context usage estimates and
   compaction cuts ignore audio.
4. **Refusal compactions drop the vendor's reason from logs.**
   `Trigger::TokenRefusal::log` ignores `message` on `compaction.started`.

## Decision

Jush enforces declared vendor audio bounds proactively at tool admission and on
request replay—without mutating stored transcript blocks or triggering summary
compaction—and uses reactive audio eviction if a vendor still refuses a request
for combined audio.

- **Tool admission (`jush file view`).** When a model's wire declares
  `AudioLimits` (OpenAI Responses and Codex: 20 minutes per clip, 64 MiB
  combined 24 kHz mono PCM16), `jush file view` probes each recording's header
  duration without decoding. A recording over the per-clip duration cap, or one
  whose decoded bytes would push the tool result past the combined cap, is not
  attached; the tool returns `[audio N: not shown: …]` so the model splits or
  batches its work without failing the turn.
- **Replay-time user degradation.** A user-attached recording that exceeds the
  active model's per-clip limit, or overflows the combined cap within a single
  message, replays as a text omission notice beside its `<attachment />` tag
  instead of failing the turn. Switching to a model with no tight audio cap
  (such as Gemini) still replays the original stored audio bytes natively.
- **Cross-turn forward-epoch audio eviction.** Across turns, replay first omits
  any single recording that exceeds `max_clip_seconds` or `max_combined_bytes`
  on its own (so an inadmissible clip never evicts earlier valid recordings),
  then partitions remaining audio-bearing request steps forward into epochs
  under `max_combined_bytes`. Once a new step pushes the current epoch past
  64 MiB, all audio from earlier steps in the epoch replays as `[audio omitted
  to fit the provider's combined audio limit]`, while all text conversation
  stays intact. Signed `Block::Thinking` blocks, `OpaqueView::Reasoning`
  blocks, and `"type": "reasoning"` entries inside mixed `Block::Opaque` blocks
  in the invalidated prefix interval are retired so Responses API does not
  reject prefix-mismatched reasoning, while non-reasoning vendor work (such as
  `OpaqueView::Search` records) is preserved. Because the forward-epoch
  boundary stays fixed until the new epoch itself fills 64 MiB (~22 minutes
  later), prompt caches hit across turns within an epoch, WebSocket
  `previous_response_id` continuations hit on text and single-call turns within
  an epoch (parallel tool calls already differ in wire replay order from the
  server baseline independently of audio), and the pure-text prefix before the
  first audio block stays cached across epochs.
- **Reactive fallback.** If a vendor still returns `ErrorCode::AudioTooLarge`
  (for example, a container-probe discrepancy or a compatible provider with an
  undocumented lower audio cap), the turn records an `AudioEviction` boundary
  that omits earlier audio before the latest audio-bearing step and retires
  pre-eviction reasoning through the transcript position at refusal, then
  retries immediately (up to `MAX_AUDIO_EVICTIONS = 3`) without running summary
  compaction. Only when no earlier audio remains to evict does the turn fail
  with `audio_too_large` ("The audio in this conversation is too large for the
  provider."), which unlocks manual Compact at any context share.
- **Single-clip refusals and invalid audio.** A single recording refused by the
  vendor for size or duration maps to `request_too_large` without compacting.
  Invalid/unsupported audio codes (`invalid_audio*`, `unsupported_audio*`,
  `audio_too_short`, `missing_audio_sample_rate`) are never classified as size
  or context errors.

### Design

#### 1. Header-only audio duration probing (`crates/shared-types/src/{audio.rs, mp4.rs}`)

- `mp4::audio_seconds(bytes: &[u8]) -> Option<f64>` reads the longest
  `TrackType::Audio` duration from MP4/M4A headers via existing `mp4parse`.
- `audio::duration_seconds(media_type: &str, bytes: &bytes::Bytes) -> Option<f64>`
  shares one packet-reading core with `audio::read` to probe MP3, WAV
  (including short-RIFF PCM16 recovery), FLAC, OGG (Opus/Vorbis), and MP4/M4A
  without decoding audio samples:
  - MP3 streams are opened through a non-seekable `MediaSource` wrapper
    (`NonSeekableBytes`) so Symphonia reads Xing/Info/VBRI headers in O(1) when
    present and counts exact frame durations instead of guessing VBR length
    from the first 16 frames when absent.
  - Chained Ogg streams accumulate across `SymphoniaError::ResetRequired` link
    boundaries, and non-EOF packet-read errors fail the probe instead of
    returning a partial duration.
- `audio::cached_duration_seconds(blob: &BlobRef, media_type: &str, bytes: &bytes::Bytes) -> Option<f64>`
  and `audio::is_duration_cached` cache results by `(BlobRef, ProbeKind)` in a
  FIFO-bounded map (`AUDIO_DURATION_CACHE_MAX = 1_024`, keeping long-lived
  memory bounded without whole-map thrashing or cross-MIME collisions) so
  repeated replays and estimates probe each recording at most once.
- `audio::CodecClass`, `audio::codec_class`, `audio::format_duration`,
  `audio::format_limit`, and `audio::fallback_duration_seconds` provide the
  single shared owner for compression-class fallback duration and model-facing
  duration formatting.

#### 2. Vendor audio limits (`crates/provider-common/src/contract.rs`)

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct AudioLimits {
    pub max_clip_seconds: u64,
    pub max_combined_bytes: u64,
    pub sample_rate: u64,
}

impl AudioLimits {
    pub const OPENAI_RESPONSES: Self = Self {
        max_clip_seconds: 20 * 60,
        max_combined_bytes: 64 * 1024 * 1024,
        sample_rate: 24_000,
    };

    pub fn hydrated_bytes(self, seconds: f64) -> u64;
}
```

`RequestLimits` gains `#[serde(default)] pub audio: Option<AudioLimits>`.
`CodexRuntime::request_limits` and `OpenAiRuntime::request_limits` (on
`WireApi::Responses`) set `audio: Some(AudioLimits::OPENAI_RESPONSES)`; all
other providers leave `audio: None`.

#### 3. Error classification (`crates/provider-common/src/failure.rs`)

Add `ErrorCode::AudioTooLarge` (`"audio_too_large"`). Both `from_http(400, …)`
and `classify(code, message)` check in order:

1. Unified `is_invalid_audio_code` guard (`invalid_audio*`,
   `unsupported_audio*`, `audio_too_short`, `missing_audio_sample_rate`) ->
   `None` (HTTP) / `Vendor(code)` (stream).
2. Combined/total audio size or duration phrasing -> `AudioTooLarge`.
3. Remaining `audio_too_large` code or single-clip audio size/duration wording
   plus existing image/payload patterns -> `RequestTooLarge`.
4. Token overflow (`TOO_LONG` / `ContextLengthExceeded`) -> unchanged.

`crates/provider-relay/src/borrow.rs` words `ErrorCode::AudioTooLarge` for
borrowed providers.

#### 4. Tool budget (`crates/agent-tools/src/result.rs`)

`Budget::take_audio` probes container duration off the shard thread via
`tokio::task::spawn_blocking` (populating the shared content-addressed cache so
subsequent replay and estimation stay O(1)). When `limits.audio` is
`Some(audio_limits)`, it atomically checks base64 body budget, per-clip
duration (`max_clip_seconds`), and combined decoded PCM budget
(`max_combined_bytes`), returning `[audio N: not shown: …]` before mutating
budget state when a recording does not fit.

#### 5. Replay audio plan and token estimation (`crates/agent-transcript/src/{replay.rs, estimate.rs}`)

`RequestView` computes a deterministic `AudioPlan` once over `view.blocks` in
wire `replay_order`, shared by both `replay()` and `estimate.rs`, using one
`for_each_audio_part` helper across `User`, `Steer`, `Wakeup`, and declared
`ToolCall` blocks:

- Groups audio-bearing blocks by request step (each `User` / `Steer` / `Wakeup`
  block is its own group; all `ToolCall` blocks before one `Response` share a
  group so parallel tool calls are never split across epochs).
- Single clips with probed duration > `max_clip_seconds` omit as `ClipTooLong`,
  and single clips whose hydrated size alone exceeds `max_combined_bytes` omit
  as `SingleStepOverflow` before epoch partitioning so an inadmissible clip
  never evicts earlier valid recordings.
- When a reactive `AudioEviction { omit_before, retire_reasoning_before }` is
  active, remaining clips at transcript index `< omit_before` omit as
  `CombinedLimit`.
- Forward-epoch scan over remaining groups under `max_combined_bytes`: when
  adding group `g` would push `used > 0` past `max_combined_bytes`, all earlier
  groups in the epoch omit as `CombinedLimit` and a new epoch begins at `g`.
  Overflow clips within a single multi-clip group omit as `SingleStepOverflow`.
- Retires signed `Block::Thinking`, `OpaqueView::Reasoning`, and
  `"type": "reasoning"` entries inside mixed `Block::Opaque` blocks (preserving
  `OpaqueView::Search` and other non-reasoning vendor work) strictly between
  the first `CombinedLimit`-omitted audio block and `max(kept_boundary,
  reactive_boundary)`, where `kept_boundary` advances past the emitting
  `Block::Response` when the first kept clip is a `Block::ToolCall` (since the
  tool's audio output was populated after that `Response`). `Block::Response`
  anchors in that same interval are recorded in `invalidated_anchors`.
- Exposes `RequestView::next_audio_eviction_cut(&self) -> Option<usize>`: when
  at least two groups still carry kept audio, returns the absolute transcript
  index of the latest kept audio group.
- `estimate.rs` reads audio through `RequestView::user_audio` / `tool_audio`
  (skipping undeclared tool calls), weighs kept clips at `ceil(seconds * 20)`
  tokens (1,200 tokens/min, between OpenAI's 10–20 tok/s and Gemini's 32 tok/s)
  when probed or by `CodecClass` bytes per token (`750` compressed / `2,500`
  FLAC / `4,000` PCM, floor `300` tokens) when unprobed or fetched by URL,
  weighs completed tool outputs emitted by the anchor `Response`
  (`unanswered_tool_outputs_tokens`), and drops stale `Response` usage anchors
  invalidated by `RequestView::audio_evicted_across`.

#### 6. Reactive eviction and off-thread warming in session (`crates/agent-session/src/{media.rs, core.rs, worker.rs, turn.rs, compaction.rs}`)

- `media::{model_view, held, warm_held_audio}` probe any uncached audio blobs
  in the replayed window off the shard thread via `tokio::task::spawn_blocking`
  before replay or context estimation runs.
- `SessionCore` holds `audio_eviction: Option<AudioEviction>` (live session
  state, reset to `None` on `Clear`, user-initiated `Retry` / `Resume` rewinds,
  compaction boundary insertion, user edits, transcript version switch, and
  model switch; clamped on failed-attempt unwinds). `context_estimate` weighs
  against the full replayed window whenever reactive eviction is active or new
  audio (after the anchor or in unanswered tool results) may trigger epoch
  eviction, preserving zero-blob `held_context_usage` on restored sessions
  whose media all lie before the anchor.
- `turn.rs` intercepts `ErrorCode::AudioTooLarge` when `unwindable` and
  `audio_evictions < MAX_AUDIO_EVICTIONS` (3, bounded independently of
  transport retries so a provider that keeps refusing a shrinking window cannot
  loop indefinitely): if `next_audio_eviction_cut()` returns `Some(cut)`, it
  drops the failed attempt, records `AudioEviction { omit_before: cut,
  retire_reasoning_before: start }`, logs `audio.evicted`, and retries
  immediately without calling compaction.
- `compaction.rs` stays pure token compaction: `Trigger::TokenRefusal` logs
  `reason = message` on `compaction.started`, `ask_copy` treats `AudioTooLarge`
  as `Summary::TooLong` as a safety net for summary copies, and `size_refused`
  / `refusedForSize` unlock manual Compact on both `request_too_large` and
  `audio_too_large`.

#### 7. Localization, gallery, and compatibility

- Add `errors.audio_too_large` across all nine locale files in
  `packages/web-ui/src/locales/*.json` and an `audio_too_large` specimen in
  `packages/web-gallery/src/components/GalleryErrorMessages.vue`.
- `RequestLimits` is hashed into `provider-relay`'s `wire::version()`, so relay
  lenders and borrowers agree on `audio` limits cleanly. No stored transcript
  or database migration is required.

## Spike

Verified OpenAI Responses API's audio limits across consecutive MP3 tool
results on a Codex WebSocket session:

- Cumulative decoded audio is capped at 64 MiB (24 kHz mono 16-bit PCM,
  ~23.3 minutes) across all retained recordings even over incremental
  `previous_response_id` continuations; crossing 64 MiB returns
  `code: "audio_too_large"`, `"The combined audio input is too large."` while
  prompt tokens remain well under the context window.

## Prior art

- [OpenAI Codex](https://github.com/openai/codex)
  ([`codex-rs/core/src/compact_audio.rs`](https://github.com/openai/codex/blob/main/codex-rs/core/src/compact_audio.rs),
  [`codex-rs/core/src/compact_audio/retry.rs`](https://github.com/openai/codex/blob/main/codex-rs/core/src/compact_audio/retry.rs),
  [`codex-rs/utils/audio/src/lib.rs`](https://github.com/openai/codex/blob/main/codex-rs/utils/audio/src/lib.rs),
  [`codex-rs/codex-api/src/sse/responses_error_tests.rs`](https://github.com/openai/codex/blob/main/codex-rs/codex-api/src/sse/responses_error_tests.rs)):
  probes recording durations with `symphonia` (cached by content hash), budgets
  decoded 24 kHz mono PCM16 bytes against `MAX_HYDRATED_AUDIO_BYTES = 64 MiB`
  and `MAX_AUDIO_SECONDS = 1200`, replaces excess oldest audio parts with
  `"[Audio omitted to fit the combined audio limit.]"` while keeping text
  intact, retires `ResponseItem::Reasoning` items after the first edited item
  to avoid prefix mismatch, and retries up to 3 times on aggregate vendor
  rejection (`MAX_AUDIO_RETRIES = 3`).
- [term-llm](https://github.com/term-llm/term-llm)
  ([`internal/llm/providers/responses/responses_audio.go`](https://github.com/term-llm/term-llm/blob/v0.9.147/internal/llm/providers/responses/responses_audio.go)):
  enforces an audio byte budget across retained messages before each request,
  reserving space for the current turn and stripping older recordings.
- **Where Jush departs:**
  1. **Forward-epoch batch eviction instead of per-turn sliding eviction.**
     Codex evicts only the minimum oldest clips needed to stay under 64 MiB,
     which mutates the prompt prefix—breaking prompt caching and WebSocket
     `previous_response_id` continuations—on almost every subsequent audio turn
     once 64 MiB is full. Jush's forward-epoch partitioning clears earlier
     audio in one batch when 64 MiB fills, keeping the prefix byte-identical
     (and prompt caches—plus single-call/text WebSocket continuations—hot) for
     the entire next ~22-minute epoch while still retiring only stale reasoning
     from the evicted epoch.
  2. **Immutable transcript projection instead of mutating stored history.**
     Omission happens in `RequestView` on replay, so stored blocks stay intact
     and switching to a higher-limit model (such as Gemini) still hears the
     original recordings.

## Alternatives

- **Run full summary compaction on `audio_too_large`.** Spends an extra
  summarization call, compresses healthy text context when token usage is only
  25–50%, rebuilds cache from token 0, and cannot prevent single oversized
  recordings or single-step batches from breaking the session.
- **Fail fast with `request_too_large` and require manual Compact.** Stalls
  long audio workflows every ~20 minutes and leaves unanswered oversized tool
  results unrecoverable without clearing context.

## Open questions

None.
