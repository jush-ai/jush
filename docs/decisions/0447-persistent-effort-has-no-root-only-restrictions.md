---
status: accepted
---

# Persistent works wherever a model offers it, like every other thinking effort

Supersedes: 0405 (Persistent mode uses a separated reasoning choice, append-only
turn budgets, and cache-preserving effort updates), the parts that restrict
`persistent` to root conversations, omit it from subagent profiles and the small
model, and clamp non-root runs to a fixed effort.

## Problem

Alex configures a dedicated review subagent profile on Codex `gpt-6.3-astra`
with `effort: persistent` so it can audit a large change thoroughly across many
tool rounds. Today Jush blocks it in five separate places:

1. Creating or editing a user subagent profile rejects `persistent` with
   `The model does not offer the thinking effort "persistent"`, contradicting
   the provider catalog, which lists `persistent` right beside `max`.
2. A workflow profile file with `effort: persistent` passes syntax validation
   (`jush agent workflows check`) and then becomes unavailable at runtime with
   `persistent mode is available only on root conversations`.
3. Settings › Subagents (`SubagentProfileDialog`) and Settings › Agent (small
   model) hide `Persistent` from `ModelMenu` and rewrite any stored `persistent`
   selection to `xhigh`.
4. Inherited subagent spawns, reopened child nodes, side questions, and an
   explicitly chosen small model silently clamp `persistent` to `xhigh` via
   `ModelSelection::without_persistent()`.
5. `PersistentMode` gates its instructions and turn deadline on
   `node.node == node.root`, so a non-root node would not receive persistent
   guidance even if its selection kept `persistent`.

Because `persistent` is advertised in a model's catalog alongside `low`,
`medium`, `high`, `xhigh`, and `max`, treating it as a special forbidden effort
breaks user intent, forces explicit subagent profiles to fall back manually to
`max` (while inherited spawns silently clamp to `xhigh`), and produces
contradictory errors.

## Decision

### Interaction and UI

```text
Settings › Subagents › Edit Profile (same menu in Settings › Agent):
  Model:  [ GPT-6.3-Astra · Codex  Persistent ▾ ]

  ┌────────────────────────────────────┐   ┌───────────────────────┐
  │ ↰ Parent's Model                   │   │ 🔋 Low                │
  ├────────────────────────────────────┤   │ 🔋 Medium             │
  │ ⚡ Fast Mode               [ ○ ]   │   │ 🔋 High               │
  │ 🧠 Reasoning        Persistent  ▸  ├──►│ 🔋 Extra High         │
  ├────────────────────────────────────┤   │ 🔋 Max                │
  │ 💻 Model         GPT-6.3-Astra  ▸  │   ├───────────────────────┤
  └────────────────────────────────────┘   │ ∞  Persistent      ✓  │
                                           └───────────────────────┘
```

### Same rules as every other catalog effort

Treat `persistent` identically to every other effort a model lists in its
catalog:

- **Subagent profiles and workflows.** Remove the `PERSISTENT_EFFORT` rejection
  from `Shard::profile_model` (`crates/backend-user-shard/src/shard/subagents.rs`)
  and workflow profile resolution
  (`crates/backend-user-shard/src/conversation/workflows.rs`), and remove
  `ModelSelection::without_persistent` from
  `ConversationProviders::profile_selection`
  (`crates/backend-user-shard/src/conversation/providers.rs`). A profile naming
  `persistent` succeeds when its model lists `persistent` and fails with the
  ordinary `UnavailableSetting::Effort` error only when the model genuinely
  does not list it.
- **Inherited subagents, reopened children, side questions, and the small
  model.** Remove `ModelSelection::without_persistent()` from
  `parents_model` (`crates/agent-server/src/server/tree/profiles.rs`),
  `runtime_for` (`crates/agent-server/src/server/tree/supervisor.rs`),
  side-question forking (`crates/agent-server/src/server/tree/sides.rs`), and
  explicit small-model resolution
  (`crates/provider-registry/src/small_model.rs`). Remove the unused
  `ModelSelection::without_persistent()` method and `NON_PERSISTENT_FALLBACK`
  constant from `crates/shared-types/src/model.rs`.
- **Same-provider child wire metadata.** Require both `provider_id` and
  `model_id` to match in `AgentSession::fork_runtime_for`
  (`crates/agent-session/src/lib.rs`, called from
  `crates/agent-server/src/server/tree/supervisor.rs`) so a child using a
  different model on the parent's provider resolves its own cached `ModelWire`
  (`persistent_budget_seconds` and `reasoning_effort_updates`) before its first
  request.
- **Runtime context on roots and subagents; scoped side questions.** Add
  `is_side: bool` to `NodeContext` (`crates/agent-tools/src/product.rs`, set in
  `NodeRuntime::context_in`). `PersistentMode`
  (`crates/backend-user-shard/src/conversation/persistent_mode.rs`) and periodic
  `user_time` refreshes
  (`crates/backend-user-shard/src/conversation/user_time.rs`) activate whenever
  `!node.is_side && node.thinking_effort == Some(PERSISTENT_EFFORT)`. Root
  conversations and subagents receive the append-only `<persistent_mode>`
  instructions, turn deadline, and 10-minute clock updates. Brief read-only side
  questions forked from a persistent root keep `thinking_effort = "persistent"`
  on the wire (preserving the forked prompt cache without clamping) while
  appending the retirement notice so the inherited root instructions do not tell
  the side question to resume the main task or schedule follow-ups.
- **Internal compaction summaries stay fast.** Keep
  `ModelSelection::without_persistent_low()` solely for `compaction.rs`'s
  internal one-request summary copy (`one_request: true`, which declares the
  session's tools for prefix-cache parity without executing any). A compaction
  checkpoint is an internal plumbing pass rather than a user-facing thinking
  choice, and clamping it to `low` via in-band `configuration_update` lets both
  root and subagent persistent turns compact without burning uncapped reasoning
  on a summary call while keeping prompt caches hot.
- **Settings UI and Gallery.** Remove the `withoutPersistent` prop from
  `ModelMenu` (`packages/web-ui/src/agent/ModelMenu.vue`), remove the
  `withoutPersistent` option from `modelMenuRows`, `buildReasoningState`, and
  `modelSwitch`, remove `nonPersistentEffort` and the `firstEffort` persistent
  skip from `model-selection.ts` (matching `crates/shared-types/src/catalog.rs`),
  and remove persistent clamping from `SubagentProfileDialog.vue`,
  `SettingsAgent.vue`, and `model-choice.ts`. Keep the divided `Infinity`
  presentation of `Persistent` in the Reasoning submenu everywhere a model
  offers it. Synchronize `packages/web-gallery` (`SessionSection.vue` note and
  a persistent subagent profile specimen in `subagent-profiles.ts`).

### Stored data and compatibility

No schema migration is needed. Existing stored `thinking_effort = "persistent"`
values in user profiles, workflow files, or small-model preferences work as
written without clamping. Older web builds clamped stored `persistent` choices
in `modelChoiceLabel` and `SubagentProfileDialog` to `xhigh` (or the last fixed
effort) until the page reloads the upgraded bundle, after which they display
and edit `Persistent` directly.

## Spike

None. Every runtime piece needed by non-root persistent turns (in-band
`configuration_update`, `user_time` periodic refresh, per-node `turn_started_at`
and `persistent_budget_seconds`, and compaction's `without_persistent_low()`) is
already node-agnostic once the root-only guards and `without_persistent()`
clamps are removed.

## Prior art

- [OpenAI Codex](https://github.com/openai/codex) gates persistent turn budgets
  on `!root_capabilities_restricted` in
  `codex-rs/core/src/context/world_state/persistent_mode.rs`, keeping persistent
  budgets off on subagent sessions.
- Jush departs deliberately: a user who configures a subagent profile, workflow
  profile, or small model with `persistent` (or spawns an inherited child from a
  persistent parent) gets `persistent` and its turn budget uniformly, just as
  every other catalog effort works. Only brief read-only side questions retire
  the inherited persistent instructions so they do not resume the main task.

## Alternatives

- **Allow `persistent` only on explicit profiles while still clamping inherited
  subagents, side questions, and the small model.** Rejected because it keeps
  asymmetric hidden rules for one effort level and violates the expectation that
  `persistent` behaves like any other thinking effort.
- **Leave `<persistent_mode>` instructions active inside read-only side
  questions.** Rejected because a side question inherits the root's developer
  block telling it to resume remaining work after answering a question and to
  wait on `jush schedule`, which contradicts `side_instruction` (brief read-only
  aside) and routes schedules back to the main agent.
- **Also remove `without_persistent_low()` from internal compaction summaries.**
  Rejected because compaction is an internal single-request checkpoint that
  executes no tools; sending uncapped persistent reasoning stalls compaction
  passes during long root or subagent turns.

## Open questions

None.
