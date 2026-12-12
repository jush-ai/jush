---
status: accepted
---

# Persistent mode uses a separated reasoning choice, append-only turn budgets, and cache-preserving effort updates

Supersedes: 0403 (Codex supports Persistent reasoning and drops the CLI-only `ultra` alias), the parts where persistent-mode instructions sit in the leading developer prefix and where Persistent is available on subagent profiles or non-root runs.

## Problem

Alex is halfway through a long conversation on `gpt-6.3-astra` at `high` reasoning and switches to Persistent mode so the agent can spend hours iterating on a performance optimization. Three problems happen today:

1. **Prompt cache busting.** Toggling Persistent mode changes both the top-level `reasoning.effort` field (`"high"` to `"disabled"`) and inserts a leading `<persistent_mode>` developer message right after the system prompt. Both changes invalidate the cached conversation prefix and force Codex WebSocket sessions to drop incremental continuations and resend the entire transcript.
2. **Missing time budget and clock awareness.** GPT-6.3 Astra is trained to pace long-horizon work against an explicit task deadline and current time. Today Jush injects neither a turn time budget nor periodic mid-turn time updates (`user_time` fires only once at turn start), and its four-line persistent notice omits the model's core follow-through habits.
3. **Subagent risk and visual distinction.** Persistent is mutually exclusive with fixed reasoning levels, yet today it sits flush among the fixed notches and is exposed inside subagent profiles, small-model settings, side questions, and inherited child runs where spawning multiple multi-hour subagents would burn account quota unchecked.

## Decision

### Interaction and UI

```text
Composer chip:   GPT-6.3-Astra  Persistent  ⚡ ▾
                 (fixed effort: GPT-6.3-Astra  Extra High ▾)

Model menu (root conversation, model supports persistent):
┌────────────────────────────────────┐   ┌───────────────────────┐
│ ⚡ Fast Mode               [ ○ ]   │   │ 🔋 Low                │
│ 🧠 Reasoning        Persistent  ▸  ├──►│ 🔋 Medium             │
│ 📚 Context                272K  ▸  │   │ 🔋 High               │
├────────────────────────────────────┤   │ 🔋 Extra High         │
│ 💻 Model         GPT-6.3-Astra  ▸  │   │ 🔋 Max                │
└────────────────────────────────────┘   ├───────────────────────┤
                                         │ ∞  Persistent      ✓  │
                                         └───────────────────────┘
```

- **Separated radio choice inside Reasoning.** Because Persistent is mutually exclusive with fixed reasoning efforts (unlike Fast Mode, which is orthogonal to every reasoning level), it lives in the **Reasoning** single-select submenu below a divider with the `Infinity` icon. The closed composer chip (`GPT-6.3-Astra Persistent`), the Reasoning row value (`Persistent`), the checked submenu item (`∞ Persistent ✓`), and the sole stored field (`thinking_effort = "persistent"`) stay 1:1 with zero hidden state.
- **Root-only capability.** `SubagentProfileDialog` and `SettingsAgent` (small model) pass `withoutPersistent` to `ModelMenu`, omitting the divided `Persistent` option from the Reasoning submenu. In the backend:
  - Profile creation, edits, and workflow profile definitions refuse `thinking_effort = "persistent"`.
  - Inherited child spawns, reopened legacy children, stored legacy profiles/small models, and side questions forked from a persistent root clamp transparently via `ModelSelection::without_persistent()` to `"xhigh"` when the model offers it (matching Codex's multi-agent effort), otherwise the last non-persistent effort in the catalog.
- **Provider details.** Settings › Providers › Model Details keeps naming `Persistent` in the model's capabilities so users can see which models offer it.
- **Gallery.** Synchronize interactive `ModelSelector` and `ModelMenu` specimens in `packages/web-gallery` showcasing `Persistent` below the divider inside the Reasoning submenu.

### Append-only persistent context, 24-hour budget, and periodic time reminders

Remove the leading `<persistent_mode>` developer prefix from `crates/provider-codex/src/request.rs` and remove `ProviderRuntime::prompt_prefix_addition` (returning `InferenceRequest::prompt_hashes` to hashing the system prompt alone).

Instead, deliver persistent-mode guidance and the turn deadline through Jush's existing append-only `ContextSource` pipeline:

```text
[0] developer: <system prompt>              (never mutated)
[1] user:      <shared instructions / exec> (before_opening = true)
[2] user:      <opening user message>
... earlier turns stay byte-identical ...
[k] configuration_update: { effort: "disabled" }          (if baseline != disabled)
[k+1] developer: <persistent_mode>...</persistent_mode>
                 <persistent_turn_budget>...</persistent_turn_budget>
[k+2] user:      Now: Saturday, ... (refreshed every 10m during persistent turns)
[k+3] user:      <next user message>
```

1. **Extend `NodeContext` and `SeenContext` / `SeenBlock`.**
   - `NodeContext` carries `thinking_effort: Option<&'a str>`, `persistent_budget_seconds: Option<u32>`, and `turn_started_at: Timestamp`.
   - `SeenContext` and `SeenBlock` carry `created_at: Timestamp`.
2. **Add `PERSISTENT_MODE_SOURCE` (`"persistent_mode"`).**
   - Registered in `crates/backend-user-shard/src/conversation/mod.rs` immediately before `UserTime`, and always stored with `before_opening = false` so shared workspace context prefixes remain aligned across root and subagents.
   - Activates only for root nodes (`node.node == node.root`); non-root nodes (such as side questions forked from a persistent root) always evaluate as inactive so fresh subagents emit nothing while forked side questions append the retirement notice.
   - **Activation:** When `node.node == node.root` and `node.thinking_effort == Some("persistent")`, emits a Jush-adapted `<persistent_mode>` block plus a fixed turn deadline (`turn_started_at + budget_seconds`, defaulting to `86400` seconds / 24 hours from Codex `/models`'s `model_messages.persistent_turn_budget.budget_seconds`) whenever the full instructions are not visible in `seen`, or a concise deadline update when the full instructions remain visible and a new turn's deadline differs.
   - **Compaction and resume preservation:** `ActionRun` latches the active turn's original start timestamp across mid-turn compaction (which releases pre-boundary blocks) and manual resume; `PersistentMode` checks whether full `<persistent_mode>` guidance is still visible in `seen` and re-emits it with the same `turn_started_at + budget_seconds` deadline if compaction dropped it, so compaction never silently drops the instructions or extends the budget.
   - **Mid-turn / mid-conversation deactivation:** When inactive and `seen`'s latest block is active, appends one short retirement notice (`<persistent_mode>Persistent mode is now disabled. The previously provided persistent-mode instructions and task deadline no longer apply.</persistent_mode>`) without altering earlier history.
   - **No silent infinite renewal:** Each persistent turn uses one 24-hour budget and does not auto-renew every 12 hours. Near the cutoff the model wraps up and reports progress; starting a new turn grants a fresh 24-hour window.
   - **Jush-native behavioral instructions:** Adapts Codex's `persistent_instructions` to Jush's architecture: treat a first passing result as a starting point, ask what next step would meaningfully improve or verify the result if the user simply replied "keep going", treat mid-turn user messages as additive unless the user redirects or stops, share routine progress in intermediate reply text and urgent blockers or milestones via `jush notify send` without ending the turn, and wait for long-running work or external events using Jush's background commands, subagents, or `jush schedule` rather than sleeping in loops.
   - **Developer authority on Responses API:** `agent-transcript/src/replay.rs` maps `Block::Context` with `source == PERSISTENT_MODE_SOURCE` to `InferenceItem::DeveloperContext { text }`. Responses providers encode `DeveloperContext` as `InputItem::developer(&text)`; providers without mid-transcript developer messages fall back to a user message.
3. **Periodic mid-turn time updates in `UserTime`.**
   - On normal turns (`thinking_effort != Some("persistent")`), `UserTime` keeps its exact current behavior (once per turn/resume).
   - On persistent turns, if at least 10 minutes have passed since the newest `current` `user_time` block in `seen`, `UserTime` appends a fresh `Now: ...` block before the next request, keeping the model aware of elapsed time against its deadline without invalidating incremental cache on every tool step.

### Cache-preserving reasoning effort updates (`configuration_update`)

Codex `/models` advertises `supports_reasoning_effort_updates: true` on all six current GPT-6.x models (`gpt-6.3-astra`, `gpt-6.2-astra`, `gpt-6.2-sol`, `gpt-6-astra`, `gpt-6.1-sol`, `gpt-6.1-terra`).

1. **Catalog and wire metadata.**
   - `crates/provider-codex/src/models.rs` reads `supports_reasoning_effort_updates` and `model_messages.persistent_turn_budget.budget_seconds` into `ProviderModel` / `ModelWire` (`reasoning_effort_updates: bool`, `persistent_budget_seconds: Option<u32>`).
   - Bump `CATALOG_FORMAT_VERSION` in `crates/provider-registry/src/catalog.rs` from `3` to `4` so cached catalogs refresh immediately.
2. **Transcript-recorded effort transitions.**
   - Add hidden `Block::ReasoningUpdate(ReasoningUpdateBlock)` (`id`, `turn_id`, `created_at`, `request`, `model`) to `crates/shared-types/src/block.rs` (omitted from user-facing transcript views, like `AccountSwitchBlock` and `ContextBlock`), deriving the selected effort from `model.thinking_effort()`.
   - Before each request on a model with `reasoning_effort_updates == true`, `agent-session` inspects the current compaction window from the last model switch forward:
     - **Window baseline effort:** the `thinking_effort` of the first answered `Block::Response` for the same `(provider_id, model_id)` in that span. When none exists yet (the first request with this model in the window), the current request's effort is the baseline and no update block is written.
     - **Tail effort:** the latest `Block::ReasoningUpdate` after that baseline for the same `(provider_id, model_id)`, or the baseline if none exists.
     - Whenever the current request's effort differs from the tail effort, `agent-session` appends one `Block::ReasoningUpdate` at the transcript tail before collecting the request and flushes it to disk.
3. **Deterministic replay and WebSocket preservation.**
   - `InferenceRequest` gains `baseline_thinking: Option<ThinkingConfig>` (derived from the window's baseline effort for both `Turn` and `Compaction` requests, so compaction also hits the cached prefix).
   - `replay.rs` emits each `Block::ReasoningUpdate` after the window baseline for the active model as `InferenceItem::ReasoningUpdate { effort }`.
   - `crates/provider-codex/src/request.rs` puts the resolved baseline effort (`"persistent"` -> `"disabled"`, legacy `"ultra"` -> `"xhigh"`) into top-level `meta.reasoning` and encodes each `InferenceItem::ReasoningUpdate` as `{"type":"configuration_update","reasoning":{"effort":"<resolved>"}}` (`SemanticItem::SentOnly`).
   - Because `meta_json` stays byte-identical across effort and Persistent toggles, live Codex WebSocket sessions keep incremental continuations (`previous_response_id`) and prompt cache stays hot across switches and restarts.
   - Other providers ignore `InferenceItem::ReasoningUpdate` and keep reading `request.thinking`.

### Older data and other providers

- Conversations created before this change with `thinking_effort = "persistent"` have no prior `PERSISTENT_MODE_SOURCE` block; on their next turn, `PersistentMode` injects the full guidance and deadline automatically.
- Older subagent profiles that stored `thinking_effort = "persistent"` clamp to `"xhigh"` (or the last non-persistent fixed effort) at spawn time and drop `"persistent"` when edited.
- Older conversations with legacy `thinking_effort = "ultra"` continue resolving `"ultra"` to `"xhigh"` in `provider-codex/src/request.rs`.
- OpenAI's public Responses API exposes persistent reasoning under a separate beta contract (`reasoning.experimental.persistent.deadline: "24h"`, hosted `clock` tool, `reasoning_deadline` items, and `background: true` / WebSocket transport) and `models.dev` does not advertise `"persistent"` for `openai/gpt-6.3-astra` yet. That public-API beta contract stays out of scope for this work package and can layer onto the same UI and `PersistentMode` architecture in a follow-up once stabilized or needed.

## Spike

Probed `chatgpt.com/backend-api/codex/responses` with `gpt-6.3-astra` (`client_version=0.177.1`) over a >2,300-token prompt prefix:

| Scenario | Call 1 (`low`) | Call 2 (`low` -> `disabled`) | Call 3 (`disabled` -> `high`) |
| --- | --- | --- | --- |
| Mutate top-level `reasoning.effort` | `input=2361, cached=0` | `input=2377, cached=0` (0% hit) | `input=2393, cached=0` (0% hit) |
| Pin top-level `reasoning.effort: "low"` + append `configuration_update` + developer `<persistent_mode>` | `input=2710, cached=0` | `input=2756, cached=2688` (97.5% hit) | `input=2774, cached=2688` (97.0% hit) |

Inspected `/backend-api/codex/models?client_version=0.177.1`: `gpt-6.3-astra` advertises `supports_reasoning_effort_updates: true` and `model_messages.persistent_turn_budget.budget_seconds: 86400`; five other listed GPT-6.x models also advertise `supports_reasoning_effort_updates: true`.

## Prior art

- [OpenAI Codex](https://github.com/openai/codex) implements persistent mode across five components: `PersistentModeState` and `PersistentTurnBudgetState` as append-only developer diffs (`codex-rs/core/src/context/world_state/persistent_mode.rs`), periodic `<current_time_reminder>` injection (`codex-rs/core/src/session/time_reminder.rs`), pinned window-baseline effort with `configuration_update` items (`codex-rs/core/src/session/reasoning_effort.rs`), `clock.curr_time` / `clock.sleep` / `send_message_to_user_async` tools, and a dedicated `/persistent` toggle in the TUI (`codex-rs/tui/src/chatwidget/model_command.rs`) with persistent turn budgets disabled on subagents (`!root_capabilities_restricted`).
- [OpenAI Persistent reasoning guide](https://developers.openai.com/api/docs/guides/persistent-reasoning) defines the separate public Responses API beta contract (`reasoning.experimental.persistent`, hosted `clock`, `reasoning_deadline`, `configuration_update`, and `background: true` / WebSocket).
- Jush departs in three deliberate places:
  1. **Event-driven waiting instead of `clock.sleep` and `update_up_next`.** Jush wakes conversations automatically from background shell commands, subagents, and `jush schedule`, so sleeping inside a turn wastes a turn slot and clashes with Jush's harness rules.
  2. **Native commentary and `jush notify send` instead of `send_message_to_user_async`.** Jush already renders mid-turn assistant replies live and delivers urgent notifications to desktop and phone via `jush notify send`.
  3. **Fixed 24-hour turn budget without silent 12-hour auto-renewal.** Prevents an unattended persistent turn from running indefinitely across days and exhausting user quota.

## Alternatives

- **Place Persistent Mode as a top-level Switch below Fast Mode.** Putting a mutually exclusive switch directly below the orthogonal Fast Mode switch implies the two controls behave alike, leaves the Reasoning submenu with no checked option while active, and requires extra remembered-effort state to guess which fixed effort turning the switch off should restore.
- **Keep `<persistent_mode>` in the leading developer prefix and mutate top-level `reasoning.effort`.** Confirmed by the live spike to produce 0% prompt cache hits on every toggle and break Codex WebSocket incremental continuations.
- **Auto-renew the 24-hour budget every 12 hours as Codex CLI does.** Allows multi-day unattended loops, at the cost of silent quota drain if a user forgets to stop a run.
- **Add a `clock.curr_time` tool for Codex.** Lets the model query exact seconds without running a shell command, but adds a Codex-specific tool when periodic 10-minute `user_time` reminders plus shell `date` already cover time checks.
- **Implement OpenAI public Responses API beta persistent mode in the same commit.** Couples stable Codex support to an explicitly unstable `experimental` schema that `models.dev` does not advertise yet and whose `background: true` transport conflicts with Jush's `store: false` stateless Responses replay.

## Open questions

None.
