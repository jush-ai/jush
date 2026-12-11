---
status: accepted
---

# Codex reuses its WebSocket and keeps its turn routing state

## Problem

Alex's coding session on a Codex subscription reaches 200,000 tokens. The model
calls `shell` to read a file, receives the output a second later, and sends the
next request in the same turn. On that request, the prompt cache drops from
200,000 tokens to the base prefix (3,840 or 0 tokens), billing the entire
history as uncached input at 20x the cached rate. Shorter subagents see the
same drop between call 1 and call 2 seconds apart.

Today `CodexRuntime` holds no state between requests:

- Every request opens a new TLS and WebSocket connection, sends the full
  transcript, and sends a `CloseFrame` (`response_done`) as soon as the
  response completes.
- `provider-codex` ignores the `x-codex-turn-state` sticky-routing token that
  the Codex backend returns on SSE response headers and WebSocket
  `codex.response.metadata` events. Without an open socket or the turn's
  routing token, consecutive requests in the same turn can land on different
  inference replicas and miss the KV cache.
- `provider-codex` sends the same clamped key in both `session-id` and
  `thread-id`, conflating cache routing affinity with the session's own thread
  identity.

## Decision

`CodexRuntime` keeps per-session WebSocket state and per-turn routing state,
matching the Codex CLI's Responses v2 client lifecycle:

```text
turn T starts
  call 1: open WS (session-id = cache_session, thread-id = session_id)
          send response.create (full input)
          <- codex.response.metadata { x-codex-turn-state: S }
          <- response.completed { id: resp_1, output: [...] }
          keep WS open (background pump answers Ping with Pong)

  call 2 (same turn T):
          WS still open & non-input fields & prefix match?
            yes -> send response.create (previous_response_id: resp_1,
                   input: [delta items only]) on the SAME WS
            no  -> open fresh WS or SSE with x-codex-turn-state: S
                   and full input

turn T+1 starts (turn_id changes):
          clear x-codex-turn-state (never sent across different turns)
          reuse open WS if healthy (incremental when prefix matches, else full)

session closes / auth account changes:
          close WS cleanly, clear turn_state and continuation baseline
```

- **Sticky routing (`x-codex-turn-state`).**
  - `CodexRuntime` stores `turn_id: Option<String>` and
    `turn_state: Option<String>`. When `request.turn_id` differs from the
    stored `turn_id`, or when the active credential's account changes,
    `turn_state` is cleared before opening the request.
  - Capture `x-codex-turn-state` from three places: SSE HTTP response headers,
    WebSocket 101 upgrade response headers, and WebSocket
    `codex.response.metadata` events (`headers["x-codex-turn-state"]`). Once
    captured for a turn, hold it unchanged for retries, reconnects, and
    continuations in that turn; never send it on a subsequent turn.
  - Echo `x-codex-turn-state` on both HTTP SSE requests (including requests
    routed through a device) and WebSocket upgrade handshakes within the same
    turn.
- **Persistent WebSocket with keepalive pump.**
  - When `TransportMode` allows WebSockets and the request does not go through
    a device, `CodexRuntime` keeps the open WebSocket connection between calls
    instead of closing on `response.completed`.
  - A background pump task owns the socket between calls and during streams,
    replying to server `Ping` frames with `Pong` so long tool executions do not
    hit the server's `keepalive ping timeout`.
  - `CodexRuntime::close()` sends a clean WebSocket close frame and drops the
    pump task. Cancelling a stream mid-response, a stream error, an account
    change, or a server close drops the socket so the next call opens a fresh
    one.
  - `CodexRuntime::fresh()` returns an empty runtime with no shared socket or
    turn state.
- **Incremental `previous_response_id` continuation.**
  - Alongside the open WebSocket, `CodexRuntime` keeps the last completed
    response's continuation baseline on that socket:
    ```rust
    struct Continuation {
        response_id: String,
        meta: RequestSignature,
        /// Items already held by the server for `response_id`: the logical
        /// input baseline sent so far plus the items the server emitted in
        /// `response_id`.
        baseline: Vec<BaselineItem>,
    }
    ```
  - `RequestSignature` compares every non-input request property that affects
    server context: `account_id`, `model`, `tools`, `tool_choice`,
    `parallel_tool_calls`, `reasoning`, `store`, `stream`, `include`,
    `service_tier`, `prompt_cache_key`, `text`, and `session_id`.
  - When reusing the same live socket and `RequestSignature` matches, compare
    the current request's `input` items against `baseline` (matching previously
    sent items verbatim and server-emitted output items by kind and semantic
    content so content-derived assistant message IDs match server-assigned IDs).
    If `input` extends `baseline`, send `response.create` with
    `previous_response_id` set to `response_id` and `input` containing only the
    new suffix items. Otherwise send the full `input` without
    `previous_response_id`.
  - **Transparent recovery.** If an incremental or reused-socket request fails
    before its first streamed output event, or returns a server error with code
    `previous_response_not_found` or `websocket_connection_limit_reached` (the
    backend's 60-minute socket limit), `provider-codex` drops the continuation
    (and the socket on socket error or connection limit), opens a fresh
    WebSocket carrying the current `x-codex-turn-state`, and retries once with
    the full `input`. If the fresh WebSocket also fails before its first event
    in `TransportMode::Auto`, it falls back to SSE carrying `x-codex-turn-state`
    and full `input`.
- **Distinct `session-id` and `thread-id` headers.**
  - `inference_headers` sets `session-id` from `request.cache_session()` (the
    cache routing affinity key) and `thread-id` from `request.session_id` (the
    node's own identity, clamped to the backend's 64-character header limit),
    matching the Codex CLI.
- **Storage and compatibility.**
  - All new state lives in memory inside `CodexRuntime`; no database schema,
    wire protocol between Jush components, or replay format changes.

## Spike

Tested live against `https://chatgpt.com/backend-api/codex/responses` and
`wss://chatgpt.com/backend-api/codex/responses` (`responses_websockets=2026-02-06`)
with synthetic 9,500-token prompts on `gpt-6.1-terra`, `gpt-6-astra`, and
`gpt-6.1-sol`:

- **Turn state presence:** SSE HTTP 200 responses returned `x-codex-turn-state`
  in response headers; WebSocket responses returned `x-codex-turn-state` in a
  `codex.response.metadata` event on every call across all three models.
- **Persistent WebSocket + `previous_response_id`:** With `store: false`,
  sending Call 2 and Call 3 over the same WebSocket with `previous_response_id`
  and only the incremental suffix items succeeded on all three models and
  cached the full prior prefix (e.g. `gpt-6.1-sol`: Call 1 `tot=9531 cr=0`,
  Call 2 after 2 s `tot=9607 cr=9344`).
- **Sticky routing across reconnect:** Closing WebSocket #1 after Call 1
  (`tot=9532 cr=0`) and opening WebSocket #2 carrying the captured
  `x-codex-turn-state` with full `input` hit `cr=9344` of `9649` on Call 2.
- **Keepalive requirement:** An unpumped idle WebSocket was closed by the
  backend with `keepalive ping timeout`, confirming the need for a background
  Ping/Pong pump while tools execute.

## Prior art

- OpenAI Codex CLI (`openai/codex`):
  - [`codex-rs/core/src/client.rs`](https://github.com/openai/codex/blob/main/codex-rs/core/src/client.rs)
    holds a per-turn `turn_state` (`x-codex-turn-state`), keeps a session-level
    WebSocket connection, and computes incremental `input` deltas via
    `get_incremental_items` + `previous_response_id`.
  - [`codex-rs/codex-api/src/endpoint/responses_websocket.rs`](https://github.com/openai/codex/blob/main/codex-rs/codex-api/src/endpoint/responses_websocket.rs)
    runs a `WsPump` task that answers `Ping` frames with `Pong`, captures
    `x-codex-turn-state` from both the 101 handshake and
    `codex.response.metadata`, and handles `previous_response_not_found` and
    `websocket_connection_limit_reached`.
  - [`codex-rs/core/tests/suite/turn_state.rs`](https://github.com/openai/codex/blob/main/codex-rs/core/tests/suite/turn_state.rs)
    documents the exact contract: persist `x-codex-turn-state` within a turn
    and clear it on the next turn.
  - [PR #44862](https://github.com/openai/codex/pull/44862) separates
    `session-id` (cache affinity) from the actual thread identity.
- Where this departs: Jush omits WebSocket prewarm (`generate: false` before
  the first user prompt) to keep connection setup simple; Call 1 opens the
  socket lazily as today.

## Alternatives

- **Send `x-codex-turn-state` only, closing the WebSocket on every call.**
  Simpler, and covers SSE fallbacks, but pays a TLS + WebSocket handshake and
  re-uploads the full transcript on every tool call instead of the incremental
  delta, and forfeits server-side in-connection affinity.
- **Keep a single global WebSocket pool shared across sessions.** The Responses
  v2 WebSocket binds `session-id`, `thread-id`, and `x-codex-turn-state` at
  handshake time, so one socket per `CodexRuntime` matches the backend's model
  and isolates failures and cancellations to one agent.

## Open questions

None.
