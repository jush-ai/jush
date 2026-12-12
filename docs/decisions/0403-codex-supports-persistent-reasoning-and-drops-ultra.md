---
status: accepted
---

# Codex supports Persistent reasoning and drops the CLI-only `ultra` alias

## Problem

Alex picks a Codex model in the composer or in Settings › Subagents. The Codex
backend's `/models` catalog advertises `ultra` on every recent model and
`persistent` on GPT-6.3 Astra (`gpt-6.3-astra`), and Jush lists both efforts
verbatim and forwards the chosen effort string straight into
`reasoning.effort`.

Both choices fail immediately with HTTP 400 (`invalid_value` on
`reasoning.effort`): the Codex Responses endpoint rejects both `"ultra"` and
`"persistent"`. In OpenAI's Codex CLI, `"ultra"` is a local UI alias that turns
on Codex's own multi-agent delegation while resolving the wire effort to
`xhigh`, and `"persistent"` is a local setting that maps to `"disabled"` on the
wire (lifting the single-turn reasoning cap) paired with persistent-mode
developer guidance. Meanwhile, the provider's offline fallback version in
`CodexReleases` (`0.162.1`) is older than newer models' `minimal_client_version`
(`0.166.0` and `0.177.0`), hiding those models if npm is unreachable at startup.

## Decision

### Drop `ultra` and translate `persistent` in `provider-codex`

- `crates/provider-codex/src/models.rs` drops `"ultra"` when reading
  `supported_reasoning_levels`. Jush already has its own subagent system, so a
  Codex-CLI-only multi-agent alias has no distinct behavior to offer. All other
  listed efforts, including `"persistent"` when a model advertises it, remain
  in `supported_thinking_efforts`.
- `crates/provider-codex/src/request.rs` translates `"persistent"` to
  `"disabled"` in `reasoning.effort` while keeping `reasoning.summary` as
  requested (defaulting to `"auto"`).
- When `"persistent"` is selected on a session request (`Turn` or `Compaction`,
  so compaction keeps the session's cached prefix while one-shot title and
  suggested-reply requests omit it), `crates/provider-codex/src/request.rs`
  inserts a concise, cache-stable `<persistent_mode>` developer message right
  after the leading system prompt developer message. The text instructs the
  model to work thoroughly end-to-end, verify results, and check for remaining
  gaps within the user's scope rather than stopping at partial progress,
  without naming Codex-CLI-only tools (`update_up_next`,
  `send_message_to_user_async`, `clock.curr_time`) or contradicting Jush's own
  waiting and scheduling rules.
- `ProviderRuntime::prompt_prefix_addition` exposes any provider-injected
  developer prefix (returning the `<persistent_mode>` text on Codex session
  requests) so `InferenceRequest::prompt_hashes` hashes it into `system_hash`
  and classifies mid-conversation toggles between fixed effort and Persistent
  as `SystemPromptChanged`.
- `crates/provider-registry/src/catalog.rs` includes a `CATALOG_FORMAT_VERSION`
  in `catalog_key` so persisted `model_catalogs` rows refresh immediately after
  upgrade rather than serving stale pre-filter entries.
- `crates/provider-codex/src/releases.rs` raises `built_in` from `"0.162.1"` to
  `"0.177.1"`, the current stable `@openai/codex` release.

```text
Composer / Settings selection ("persistent")
  └─▶ provider-codex request encoder
        ├─ reasoning: { effort: "disabled", summary: "auto" }
        └─ input prefix:
             [0] developer: <system prompt>
             [1] developer: <persistent_mode>...</persistent_mode>
```

### Present Persistent in the UI and gallery

- `packages/web-ui/src/agent/reasoning.ts` maps `persistent` to the Lucide
  `Infinity` icon.
- `packages/web-ui/src/agent/locales/*.json` (`models.effort.persistent`) and
  `packages/web-ui/src/settings/locales/*.json` (`efforts.persistent`, plus
  `efforts.xhigh`) localize the effort across all nine languages, and
  `packages/web-ui/src/settings/efforts.ts` reads both so Settings › Providers
  and the composer name every Codex effort consistently.
- `packages/web-gallery/src/fixtures/catalog.ts` and
  `packages/web-gallery/src/fixtures/settings.ts` include a model with
  `persistent` so both surfaces demonstrate the option and its icon.

### Older data and other providers

- Conversations or restored subagents created before this change that still
  carry `thinking_effort = "ultra"` in storage resolve `"ultra"` to `"xhigh"`
  in `provider-codex/src/request.rs` (matching Codex CLI's own wire fallback)
  so sending succeeds immediately instead of returning HTTP 400, while
  `"ultra"` can no longer be chosen for new selections and Settings › Subagents
  flags profiles that still reference it.
- OpenAI's public Responses API (`provider-openai-api`) exposes persistent
  reasoning under a separate beta contract (`reasoning.experimental.persistent`,
  a hosted `clock` tool, `configuration_update` deadline renewals, and
  `background: true` polling) and `models.dev` does not advertise `"persistent"`
  there yet. That beta API contract is left out of scope until it stabilizes.

## Spike

Probed `chatgpt.com/backend-api/codex/responses` with `gpt-6.3-astra` and
`client_version=0.177.1`:

| Request `reasoning.effort` | HTTP status | Observed result |
| --- | --- | --- |
| `"ultra"` | 400 | `invalid_value`: supported values are `none`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max` |
| `"persistent"` | 400 | `invalid_value`: same message |
| `"disabled"` (`summary: "auto"`) | 200 | Answered `"3920"` on an arithmetic check with 45 `reasoning_tokens` and a 23-character reasoning summary |

The live `/backend-api/codex/models?client_version=0.177.1` response lists
`gpt-6.3-astra` as priority 1 with `supported_reasoning_levels` containing
`low`, `medium`, `high`, `xhigh`, `max`, `ultra`, and `persistent`.

## Prior art

- [OpenAI Codex](https://github.com/openai/codex)
  (`codex-rs/protocol/src/openai_models/reasoning_effort.rs`) resolves
  `ReasoningEffort::Ultra` locally to `multi_agent_reasoning_effort` (`xhigh`)
  for its own multi-agent mode, and translates `ReasoningEffort::Persistent` to
  `"disabled"` on the wire while injecting `<persistent_mode>` developer
  instructions and a rolling 24-hour deadline reminder.
- Jush departs in two places: it omits `ultra` instead of aliasing it to
  `xhigh` (Jush owns subagent spawning independently of reasoning effort), and
  it replaces Codex's tool-specific persistent prompt and wall-clock deadline
  reminder with a concise, cache-stable `<persistent_mode>` developer message
  compatible with Jush's own tools and prompt-cache prefix reuse.

## Alternatives

- **Filter out `persistent` alongside `ultra`.** Avoids the HTTP 400, but leaves
  GPT-6.3 Astra's signature long-horizon reasoning mode unreachable in Jush.
- **Forward Codex's raw `model_messages.persistent_instructions` and 24-hour
  deadline.** Instructs the model to call tools Jush does not provide
  (`update_up_next`, `send_message_to_user_async`, `clock.curr_time`), tells it
  to sleep in loops instead of using Jush's scheduler, and adds a volatile
  timestamp to the developer prefix.
- **Keep `ultra` and silently map it to `xhigh`.** Exposes two picker entries
  that send identical requests in Jush.

## Open questions

None.
