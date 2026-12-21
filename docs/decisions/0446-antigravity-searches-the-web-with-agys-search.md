---
status: accepted
---

# Antigravity searches the web with agy's search

Supersedes: 0176 (A subscription's model searches with its vendor's own
search), adding Antigravity beside Codex, Claude Code and Grok Build. 0352
(An Antigravity subscription runs through Jush's copy of Google's agy) and
0395 (Antigravity sees a tool result without read_file), the parts where
Jush's agent definition always passes `tools: []` and Jush allows permission
requests for its MCP server alone.

## Problem

Alex uses Gemini 4 Neon through an Antigravity subscription and asks about a
library release published yesterday. Codex, Claude Code and Grok Build each
search the web through their vendor's own search out of the box (0176), and
each shows a **Built-in Tools › Web Search** switch in Settings › Providers.
Antigravity does not: `AntigravityFamily` leaves `searches()` at the default
empty set, and `provider-antigravity` writes `tools: []` into
`.agents/agents/jush.md`, turning off `agy`'s built-in `search_web` tool.
Alex's Antigravity conversations therefore have no vendor web search and must
fall back to the separate Exa search plugin in Settings › Search.

## Decision

Antigravity joins Codex, Claude Code and Grok Build as a subscription whose
models search the web with their vendor's own search, on by default, through
`agy`'s built-in `search_web` tool.

### Settings and subagent profiles

Settings › Providers › Antigravity gains the existing **Built-in Tools** card
above the models, with one **Web Search** switch, on from the start:

```text
Built-in Tools
+------------------------------------------------------------+
| Web Search                                            [on] |
| The model searches the web with its vendor's own search.   |
+------------------------------------------------------------+
```

- Existing Antigravity provider entries already store `web_search = 1` in the
  control database (`providers.web_search`), so no schema migration is needed
  and existing entries gain Web Search immediately.
- Turning **Web Search** off on the Antigravity provider entry, or on a
  subagent or workflow profile (0402), disables `search_web` for those
  requests. Small internal requests (`Title`, `SuggestedReplies`, connection
  tests) already set `request.web_search = false` and never expose
  `search_web`.
- Only `search_web` is exposed. `agy`'s other built-in tools (`read_file`,
  `write_file`, `edit_file`, `run_command`, `generate_image`, subagents,
  browser) stay off: Jush owns device files, shell execution, media
  generation, subagents, browser control and `jush web fetch`.

### The conversation

Each `search_web` call appears as a vendor search step (`OpaqueView::Search`
with `SearchAction::Web`), identical in look and run-summary counting to
Codex, Claude Code and Grok Build:

```text
v Searched the web 1 time, for 4 s
    (globe) Web Search  Kestrel 4.2 release notes
      docs.example.com      vertexaisearch.cloud.google.com
      releases.example.com  vertexaisearch.cloud.google.com
  The latest Kestrel release is 4.2.1.
```

- While `search_web` runs (`tool_call` with `status: "in_progress"`), Jush
  emits `OpaqueStatus::Running` with the query from `rawInput` (or `args`).
  When `agy` also supplies a `domain` parameter, Jush displays
  `site:<domain> <query>` unless the query already includes `site:`.
- When `search_web` ends (`tool_call_update` with `status: "completed"`),
  Jush reads the finished `GENERIC` (132) step that `agy` has already written
  to the session SQLite database and extracts its deduplicated
  `SearchSource` list (title and URL) from `step_payload` field `140.2.6`
  (`type.googleapis.com/exa.cortex.core.tools.SearchWeb`, repeated
  `web_documents` field `3`: `url` field `3`, `title` field `4`), with a
  fallback for `CORTEX_STEP_TYPE_SEARCH_WEB` (33, field `42`). If the read
  fails or the row is absent, the completed step is still emitted with no
  sources rather than failing the turn.
- If `search_web` ends with `status: "failed"`, Jush emits
  `OpaqueStatus::Failed` with the query and no sources.

### History replay and process reuse

- **Kept process.** A kept `agy` process records whether it was started with
  `search_web` enabled (`Live.web_search`). If a later request on the same
  runtime changes `shared.searches.with_web(request.web_search).web` (for
  example after a live subagent profile edit), `Live::serves` declines reuse
  (`"web_search"`) and starts a fresh process whose `.agents/agents/jush.md`
  has the new `tools` list—unless the kept process is mid-turn holding an
  open MCP call with no following user message or steer (where a new `agy`
  process has no prompt input to start with), in which case the kept process
  finishes the in-flight turn and the new setting takes effect on the next
  turn.
- **Permissions.** `session/request_permission` allows Jush's own MCP tools
  and, only when `self.web_search` is true, `search_web`. When
  `self.web_search` is false, a `search_web` permission request is still
  denied.
- **Same vendor with Web Search on.** Recorded `PLANNER_RESPONSE` and
  `GENERIC` (`search_web`) steps replay verbatim into the new session
  database so the model keeps what it found and Google's prompt cache hits.
- **Web Search turned off.** `agy` re-exposes any tool present in loaded
  session steps even when the agent's frontmatter sets `tools: []` (measured
  in the spike below). Therefore, when `web_search` is false,
  `history::fill` strips recorded `search_web` steps before writing the
  database:
  - Any `PLANNER_RESPONSE` step whose `20.7` tool calls are all `search_web`
    and whose response text (`20.1`, `20.8`) is empty is dropped together
    with its `search_web` tool result steps (`step_tool_name == "search_web"`
    or `step_type == 33`), keeping surrounding recorded steps (such as the
    final answer or later MCP tool calls) verbatim.
  - If a recorded `PLANNER_RESPONSE` mixes `search_web` with non-empty text
    or another tool call, that block drops its recorded steps and falls back
    to synthesis from Jush's `InferenceItem`s (which keeps assistant text and
    Jush tool calls while ignoring `InferenceItem::Opaque`) while preserving
    any recorded tool-result image `USER_INPUT` steps attached to that block,
    without mutating signed protobufs.
- **Recorder linkage.** `Recorder::collect` tracks `response_calls` and
  `running_call_id` for Jush's MCP server tools (`tools::is_server_tool`)
  alone, so a `search_web` call emitted alongside an MCP call in one
  response never steals `CallLink`.

### Interfaces and files

- `crates/backend/src/families.rs`:
  - `AntigravityFamily::searches(&self)` returns
    `Searches { web: true, ..Searches::default() }`.
  - `AntigravityFamily::build` passes `searches: args.searches` into
    `AntigravityConfig`.
- `crates/provider-antigravity/src/lib.rs`:
  - `AntigravityConfig` gains `pub searches: Searches`.
  - `const WEB_SEARCH: &str = "search_web"`.
- `crates/provider-antigravity/src/run.rs`:
  - `AgyRuntime` implements `effective_searches(&self, request)` as
    `self.shared.searches.with_web(request.web_search)`.
- `crates/provider-antigravity/src/start.rs`:
  - `start::maker(site, system_prompt, web_search: bool)` and
    `start::turn(site, system_prompt, web_search: bool, session)` write
    `tools: [search_web]` when `web_search` is true and `tools: []` when
    false. Passing `web_search` to `maker` ensures the empty session's
    `executor_metadata` matches the process that loads it.
- `crates/provider-antigravity/src/live.rs`:
  - Tracks `web_search: bool` and per-step state (`name`, `status`, `query`).
  - Parses `search_web` ACP updates into `OpaqueView::Search` and queries the
    session database on `completed` to populate `sources`.
  - Allows `search_web` in `session/request_permission` when
    `self.web_search` is true.
- `crates/provider-antigravity/src/record.rs` and `history.rs`:
  - Add protobuf helpers `step_tool_name`, `planner_tool_calls` (with tool
    name), `planner_has_text`, `search_web_sources`, and `SEARCH_WEB` (`33`).
  - `history::fill` accepts `web_search: bool` and strips `search_web` steps
    when false.
- `packages/web-gallery/src/fixtures/settings.ts`:
  - Add `'antigravity'` beside `'codex'` and `'claude-code'` in
    `gallerySearch` so the gallery's Settings › Providers › Antigravity
    specimen matches the product.
- **Backward compatibility.** Existing control databases, conversation
  databases, older runners, and older web clients need no migration. Older
  recorded `antigravity:` steps remain readable.

## Spike

Measured against unmodified `agy` 1.6.1 over ACP (`agy acp --disable-telemetry
--agent jush`) with `excludeDefaultComponents: true` and an API key:

| Question | Result |
| --- | --- |
| Does `tools: [search_web]` with `excludeDefaultComponents: true` expose `search_web`? | Yes. The model sees `search_web(query: string, domain?: string)` (plus `agy`'s unremovable `manage_task`) and calls it without error. |
| Does `search_web` trigger `session/request_permission`? | No permission prompt fired in 4 runs (including alongside a Jush MCP tool). Because upstream issue #2557 reports prompts for `tool:search_web` under some modes, Jush still allows `search_web` when `self.web_search` is true. |
| What does ACP `tool_call` / `tool_call_update` contain? | `name: "search_web"`, `kind: "search"`, `status: "in_progress"` then `"completed"`, `args` and `rawInput` carrying `{"query": ..., "domain"?: ...}`. Neither update includes `rawOutput` or source URLs. |
| Where are the returned sources, and are they flushed before `tool_call_update(completed)`? | `agy` writes a `GENERIC` (`step_type = 132`, `status = 3`) row to `steps` *before* emitting `tool_call_update(completed)`. Its `step_payload` holds `5.4.1` (`call_id`), `5.4.2` (`"search_web"`), and `140.2.6` (`Any` of `exa.cortex.core.tools.SearchWeb`) with `query` (`1`), `domain` (`2`), and repeated `web_documents` (`3`, `KnowledgeBaseItem` with `url` in `3` and `title` in `4`; duplicate URLs can appear and must be deduplicated). |
| What happens when `tools: []` loads a session containing recorded `search_web` steps? | Loading those steps verbatim caused `agy` to re-expose `default_api:search_web` to the model even though `jush.md` specified `tools: []`. Loading the same session with the `search_web` call and result steps stripped left only `manage_task` while preserving the prior answer verbatim. |
| Does `tools: [search_web, read_url_content]` expose `read_url_content` in `agy` 1.6.1 ACP? | No. The model reported only `search_web` and `manage_task`. |
| Does `search_web` work in the same turn as a Jush MCP tool? | Yes. `search_web` ran (`idx=2`, `type=132`), then `mcp_jush_shell` prompted for permission, ran over MCP (`idx=4`, `type=132`), and returned cleanly (`end_turn`). |

## Prior art

- **Claude Code in Jush** (`crates/provider-claude-code`): exposes only the
  CLI's `WebSearch` tool (`--tools WebSearch` when enabled, `--tools ""`
  otherwise), keeps `web_search` in the process reuse key, maps search calls
  to `OpaqueView::Search`, and strips recorded `WebSearch` entries via
  `without_web_searches` when search is turned off. This decision mirrors
  that design for Antigravity, reading completed sources from `agy`'s SQLite
  `steps` table because `agy` omits outputs from ACP `tool_call_update`.
- **[`opencode-antigravity-acp`](https://github.com/system1970/opencode-antigravity-acp)**
  and **[AFK's Antigravity ACP integration](https://github.com/phuryn/grok-build-vscode/blob/main/research/antigravity-acp.md)**:
  drive `agy acp` with `agy`'s full built-in toolset and normalize ACP
  `tool_call` fields (`name`, `kind`, `rawInput`) into host UI cards. Jush
  departs by exposing only `search_web` under `excludeDefaultComponents: true`
  (keeping device tools in Jush) and reading structured sources from `steps`.

## Alternatives

- **Also enable `read_url_content`.** Measured in the spike to be absent from
  the model's declared tools in `agy` 1.6.1 ACP even when listed in `tools:`.
  Jush also already owns page fetching on the user's device via
  `jush web fetch` (0178), matching Claude Code (which enables `WebSearch`
  without `WebFetch`).
- **Also enable `agy`'s `browser` subagent.** In `agy` CLI, `/browser` drives
  a local Chrome instance on the Subscriptions machine via Chrome DevTools
  MCP rather than a cloud browser; Jush already has `jush browser` on the
  user's devices.
- **Show `search_web` without sources (reading ACP notifications alone).**
  Simpler, because it skips one ~0.2 ms SQLite read per completed search, but
  leaves Antigravity search steps without expandable source links—breaking
  parity with Codex, Claude Code and Grok Build (0176).
- **Keep recorded `search_web` steps when Web Search is turned off.**
  Measured to leak `search_web` back to the model despite `tools: []`.

## Open questions

None.
