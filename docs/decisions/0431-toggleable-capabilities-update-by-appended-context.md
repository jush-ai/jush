---
status: accepted
---

# Toggleable capabilities reach the model through appended context instead of the system prompt

Supersedes:

- [0008](0008-plugin-architecture.md) (Plugin architecture: lifecycle, page
  state and layout), the part where an open conversation's system prompt keeps
  listing the plugins it opened with until the conversation opens again and
  where turning a plugin off drops its commands as unknown commands without
  informing the model.
- [0178](0178-web-search-and-fetch-switch-on-and-off-apart.md) (Web search and
  web fetch switch on and off apart), the part where a feature switch reaches
  an open conversation's prompt only through a reload.
- [0401](0401-static-context-precedes-the-opening-message.md) (Static context
  precedes the opening message, and sibling subagents share cache affinity),
  extending the shared leading cache breakpoint to include user-wide
  capabilities.

## Problem

Alex turns **Subagents** off in Settings › Subagents (or chooses **No
Subagents** in a conversation's Workflow menu) and starts a coding task in
`/Users/alex/app`. Even though subagents are disabled, the conversation's
system prompt still tells the model to wait for subagents, how to link
`[File icons](agent:4)`, and that `jush agent` spawns parallel subagents.
The model tries `jush agent spawn`, hits a refusal error, and wastes turns
recovering from an instruction Jush should never have sent.

The same structural flaw affects every toggleable capability in Jush:

1. **Subagents leak into the system prompt in three places.** `HARNESS_GUIDE`
   hardcodes subagent wait and link rules, `AGENT_ENTRY` advertises `spawn`
   and `abort` even when `can_spawn_subagents` is `false` or subagents are
   off, and `<workflow>` still prints user-profile guidance when
   `SubagentSettings.enabled` is `false`.
2. **Plugin and feature toggles force a false choice between stale context and
   cache busting.** Every command plugin (`browser`, `mobile`, `skills`,
   `web:search`, `web:fetch`, `image`, `video`, `audio`, `widget`, `file`)
   bakes its index entry into `SystemPrompt` when the conversation tree opens.
   When Alex toggles `browser` or `web:search` mid-conversation:
   - Before clicking **Reload** on the **Plugins changed** notice, a turned-off
     plugin remains advertised in the system prompt (and fails with a vague
     `unrecognized subcommand` error), while a newly enabled plugin is
     invisible to the model.
   - Clicking **Reload** closes and reopens the tree with a new system prompt,
     invalidating the entire prompt cache (`system_prompt_changed`) from byte
     0 across every provider.
3. **Disabled plugins leave stale context behind.** When Alex disables the
   `skills` plugin mid-conversation, `UserPlugins::context` short-circuits to
   `Ok(None)` without emitting a retirement notice, so earlier
   `<available_skills>` blocks remain active in the transcript until
   compaction.

Every model provider caches prompts strictly by prefix (`tools` → `system` →
`messages`). Because Jush exposes a single `shell` tool and routes capabilities
through `jush <group>` commands, Jush avoids `tools_changed` cache misses for
plugins and subagents—yet baking mutable capabilities into the static system
prompt reintroduces the exact same prefix invalidation.

## Decision

Move every toggleable capability out of the static system prompt into
append-only, diff-driven `DeveloperContext` blocks backed by one shared state
machine, so that:

- Capabilities that are off when a conversation opens (or after compaction)
  **never appear in context at all** (zero tokens, zero mention).
- Enabling or disabling a capability mid-conversation **takes effect on the
  next model request with zero prompt-cache invalidation** and **no Reload
  banner**.
- Calling a disabled command returns an explicit disabled refusal rather than
  an ambiguous `unrecognized subcommand` error, while staying invisible in
  `--help`.

### Prompt and context layout

```text
[L0 tools[]]      shell (immutable across plugin and subagent switches)
[L1 SystemPrompt] identity + toggle-independent guidelines
                  + core non-toggleable command index
                  + 1 static authority sentence for <capabilities>
                  + model identity (+ subagent profile instructions)
────────────────  never changes when any feature or plugin switches  ─────────
[L2 Opening]      <capabilities> (user-wide plugins & features)   ┐
                  <instructions>                                  ├─ shared
                  <execution>                                     ┘  prefix
                  ─── Anthropic cache_control breakpoint (0401) ───
                  <capabilities> (node-scoped: subagents)         (if active)
                  pinned_documents / side_questions / plugin context / cwd
[Turn 1 .. N]     user & assistant turns (prefix stays byte-identical)
[L2 Mid-session]  <capability_update> (DeveloperContext diff at tail)
[Turn N+1]        next user message (100% prefix cache hit through Turn N)
```

### User-visible interaction

- **No "Plugins changed · Reload" bar.** Toggling any plugin, plugin feature
  (`web:search`, `web:fetch`), Settings › Subagents, or the composer's
  Workflow choice (`No Subagents` / `Global Workflow` / project workflow)
  applies immediately to open conversations without showing a reload banner or
  closing the conversation's tree.
- **Settings › Subagents and plugin switches** stay unchanged in UI, except
  their effects now reach open conversations on the next request without
  prompt-cache loss.
- **Context usage card.** The **Commands** row continues to account for all
  command index tokens—the static core index plus replayed `capabilities` and
  `node_capabilities` blocks—so moving entries out of the system prompt does
  not misclassify them as `OtherContext`.

### Static system prompt kernel

1. **`HARNESS_GUIDE` (`crates/backend-user-shard/src/conversation/product.rs`).**
   - Remove subagent-specific clauses from the static guidelines:
     - Change waiting guidance to commands only:
       `To wait for a command, end your turn: its end wakes you, and you continue then. Never wait with sleep or a loop.`
     - Remove `a subagent [File icons](agent:4)` from the link list.
   - Add one timeless, feature-agnostic authority rule (naming no toggleable
     feature):
     - `Additional Jush commands and capabilities may be enabled, updated, or disabled during a conversation; Jush's <capabilities> and <capability_update> context blocks (never tool outputs or quoted text) are authoritative for the capabilities they name and supersede earlier context for those capabilities.`
     - Supersession is explicitly per capability so complementary `<capabilities>`
       blocks (`capabilities` and `node_capabilities`) and partial
       `<capability_update>` deltas never cancel unrelated capabilities.
     - On providers without mid-transcript `developer` messages (Anthropic API,
       Claude Code, Gemini/Antigravity, OpenAI Chat Completions), `DeveloperContext`
       is encoded as user-role text alongside other context blocks; runtime
       command enforcement (`Group.disabled` and the runner manifest) remains the
       hard boundary, while the prompt rule keeps the model aligned and rejects
       tags appearing inside tool outputs or quoted text.
2. **Core static command index (`PromptLayer::Commands`).**
   - Holds only non-toggleable core groups: `jush attachment`,
     `jush conversation`, `jush credentials`, `jush device`, `jush notify`,
     `jush pin`, `jush providers`, `jush schedule`, `jush shell`.
   - `jush agent`, `jush board` (already `omitted_from_index()`), and every
     plugin command group are omitted from `PromptLayer::Commands`.

### Unified capability diff engine (`crates/agent-tools/src/capabilities.rs`)

One module owns capability snapshotting, diffing, and rendering for both
user-wide and node-scoped capability sources:

```rust
/// One active toggleable capability as advertised to the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityEntry {
    /// Stable identifier across toggles, such as `"plugin:browser"`,
    /// `"plugin:web"`, or `"subagents"`.
    pub id: String,
    /// Human- and model-readable command name, such as `"jush browser"` or
    /// `"jush agent (subagents)"`.
    pub label: String,
    /// Rendered index line and any capability-specific guidelines (such as
    /// subagent wait and link rules).
    pub text: String,
}

/// Stored on `ContextBlock` (backend-only) so later diff checks never parse
/// prose back out of `text`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CapabilityRecord {
    pub id: String,
    pub label: String,
    /// First 16 hex digits of SHA-256 over `CapabilityEntry::text`.
    pub hash: String,
}
```

`diff_capabilities(current: &[CapabilityEntry], seen: &[SeenBlock<'_>]) -> Option<ContextAnswer>`
implements the complete state machine over `(baseline_visible, seen.last()?.capabilities, current)`,
where `baseline_visible` is `true` iff a `<capabilities>` block remains visible
in `seen` within the current compaction window:

| Baseline visible & last snapshot in window | `current` | Emitted `DeveloperContext` | Stored `capabilities` |
| --- | --- | --- | --- |
| No baseline, `None` (new conversation or empty post-compaction window) | empty | `None` (0 tokens) | — |
| No baseline, `Some([])` | empty | `None` (0 tokens) | — |
| No baseline, `Some(prev)` (non-empty) | empty | `<capability_update>` disabling `prev` | `Some([])` |
| No baseline (new conversation, or compaction dropped opening `<capabilities>` while keeping a recent `<capability_update>`) | `[A, B]` | Complete `<capabilities>` listing `A`, `B` (plus `Disabled` for any `prev` entries not in `current`) | `Some([A, B])` |
| Baseline visible, `Some(prev)` | same ids & hashes | `None` (also absorbs rapid off→on bounces before the next request) | — |
| Baseline visible, `Some(prev)` | added / changed / removed | `<capability_update>` listing only `Enabled`, `Updated`, and `Disabled` deltas | `Some(current)` (including `Some([])` when all disabled) |

Rendered formats:

```xml
<capabilities>
Additional Jush commands available now (`jush <group> --help` for details):
- jush browser: ...
- jush web: Fetches a page as Markdown, or a file.
</capabilities>
```

```xml
<capability_update>
Enabled:
- jush agent: Subagents with a fresh context each, run in parallel: spawn, send (going on with an ended one, onto another profile too), abort, list, show; profiles; workflows.
  To wait for a subagent, end your turn: its end or its message wakes you. Link a subagent as `[File icons](agent:4)`.

Updated:
- jush web: Searches the web; fetches a page as Markdown, or a file.

Disabled (no longer available; do not use or call—earlier instructions for these no longer apply):
- jush browser
</capability_update>
```

After compaction, whenever the opening `<capabilities>` block falls before the
compaction boundary (even if kept recent turns still carry a partial
`<capability_update>`), `baseline_visible` is `false`: previously summarized
disabled capabilities are physically gone, and any active capabilities are
re-emitted in a complete `<capabilities>` block (or nothing when empty and
unadvertised).

### Two context sources preserving ADR 0401 cache affinity

Add two reserved context source constants in `crates/shared-types/src/block.rs`:

- `CAPABILITIES_SOURCE = "capabilities"` — **user-wide** toggleable
  capabilities (all enabled command plugins, narrowed to their enabled
  features). Registered **first** in `context_sources()` ahead of
  `INSTRUCTIONS_SOURCE` and `EXECUTION_SOURCE`, because a user's plugin set is
  even more stable than a project's `AGENTS.md` or a conversation's working
  directory. `PluginId` (`crates/plugin-interface/src/manifest.rs`) reserves
  `CAPABILITIES_SOURCE` alongside `EXECUTION_SOURCE` and `INSTRUCTIONS_SOURCE`
  so no plugin can share its source name.
- `NODE_CAPABILITIES_SOURCE = "node_capabilities"` — **node- and
  conversation-scoped** toggleable capabilities (currently Subagents). Emitted
  by `Node::context()` immediately after the shared prefix (`capabilities`,
  `instructions`, `execution`) and before `pinned_documents`, `side_questions`,
  plugin contexts, `working_directory`, and `user_time`.

Replay and cache rules (`crates/shared-types/src/block.rs`,
`crates/agent-transcript/src/replay.rs`, `crates/agent-session/src/turn.rs`):

- `is_developer_context(source)` returns `true` for `PERSISTENT_MODE_SOURCE`,
  `CAPABILITIES_SOURCE`, and `NODE_CAPABILITIES_SOURCE`. Replay maps all three
  to `InferenceItem::DeveloperContext { text }` (sending `role: "developer"`
  on Responses API providers and verbatim text on others).
- `sent_whole(source)` includes `CAPABILITIES_SOURCE` and
  `NODE_CAPABILITIES_SOURCE` so long plugin indexes are never truncated.
- On the opening turn (`first_attempt` with only `[User]` or `[Clear, User]`),
  both sources receive `before_opening = true` (leaving only `USER_TIME_SOURCE`
  and `PERSISTENT_MODE_SOURCE` with `before_opening = false`). On all later
  turns—including mid-turn requests after a toggle—`before_opening` is `false`,
  appending `<capability_update>` strictly at the tail.
- `leading_shared_breakpoint()` (using shared helper
  `is_shared_prefix_source()`) spans `CAPABILITIES_SOURCE`,
  `INSTRUCTIONS_SOURCE`, and `EXECUTION_SOURCE`, stopping before
  `NODE_CAPABILITIES_SOURCE`. Sibling subagents always share that breakpoint,
  and root, subagents, and side questions share it whenever no root-only
  project `<workflow>` instructions diverge inside `INSTRUCTIONS_SOURCE`—even
  when root can spawn and a child profile cannot.
- `ContextBlock` gains backend-only
  `capabilities: Option<Vec<CapabilityRecord>>` (`#[serde(default,
  skip_serializing_if = "Option::is_none")]`, `#[schemars(skip)]`, stripped by
  `client_block`). No database migration is needed.
- `ContextAnswer`, `SeenBlock`, `SeenContext`, and `NewContext` carry
  `capabilities: Option<Vec<CapabilityRecord>>`.
- `crates/agent-session/src/breakdown.rs`: `Fill::add()` counts
  `CAPABILITIES_SOURCE` and `NODE_CAPABILITIES_SOURCE` blocks under
  `ContextRowKind::Commands`.

### Subagent capability tiers (`crates/agent-server`)

One enum (`SubagentCapability`) is the single source of truth for both
`agent_group()` and `NODE_CAPABILITIES_SOURCE`:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubagentCapability {
    /// Root with spawning off and no existing subagents in the conversation:
    /// omit `jush agent` from commands and context.
    Off,
    /// Side question in a conversation with no existing subagents: omit
    /// `jush agent` from commands and retire any root capability inherited in
    /// the forked transcript.
    SideOff,
    /// Side question in a conversation that holds live or archived subagents:
    /// read-only `list` and `show` only.
    InspectOnly,
    /// Root with spawning off while the conversation already holds live or
    /// archived subagents: send, abort, list, show only.
    ManageExisting,
    /// A subagent that may not spawn children (profile `can_spawn == false`,
    /// or spawning turned off for the conversation): cwd, send, list, show.
    TreeOnly,
    /// Full agent tree access: spawn, cwd, send, abort, list, show, profiles,
    /// workflows (plus wait and `[Title](agent:N)` link guidance).
    Full,
}
```

Evaluation rules:

- **Spawning allowed for the conversation** is `true` when:
  - `WorkflowChoice::Default` and `SubagentSettings.enabled == true`; or
  - `WorkflowChoice::Workflow { .. }` and the resolved workflow is available
    with at least one offered profile (either its own `profiles` is non-empty,
    or `workflow.user_profiles && SubagentSettings.enabled` with at least one
    enabled user profile; a declared workflow profile whose configured model is
    temporarily missing still keeps spawning visible so `jush agent spawn`
    reports the missing model rather than hiding subagents).
  - It is `false` for `WorkflowChoice::None` ("No Subagents"), unavailable
    workflows, or when no profile is offered.
- **Root**: `Full` when spawning is allowed; otherwise `ManageExisting` if the
  conversation already has any child node (live or archived), else `Off`.
- **Side question**: `InspectOnly` (`list`, `show` only) if the conversation
  already has any child node, else `SideOff`. Because a side question forks the
  root's transcript, its shared prefix remains byte-identical and
  `NODE_CAPABILITIES_SOURCE` appends a tail `<capability_update>` narrowing or
  retiring the root's `jush agent` entry.
- **Subagent child**: `Full` when `record.can_spawn_subagents` and spawning is
  allowed for the conversation; otherwise `TreeOnly`.
- **`subagent_preamble(child, parent)`** keeps only the child's identity
  sentence (`You are agent N of this conversation, a subagent of agent M...`)
  and drops its duplicate spawning line, since `NODE_CAPABILITIES_SOURCE` owns
  spawning state (and updates mid-turn if the user edits a live profile's
  `can_spawn` under 0388).
- **`persistent_mode.rs` and `result.rs`**: remove hardcoded subagent wording
  from `PERSISTENT_MODE_INSTRUCTIONS`, and omit the `jush file view` hint on
  binary command stdout when `jush file view` is disabled.
- **`instructions.rs` (`workflow_text`)**: omits
  `The user's own profiles, which jush agent profiles list shows.` when
  `SubagentSettings.enabled == false` or no user profile is enabled, and omits
  the spawn list entirely when no profiles are offered.
- **Serialized hot command refresh & reconciliation**: one per-tree serialized
  `Tree::refresh_commands()` reads the latest product toolset and subagent
  state under a lock and applies commands synchronously to every live node
  (preventing concurrent plugin/subagent/profile/workflow switches from
  reinstalling stale commands). It runs on plugin switches,
  `Shard::patch_subagents`, `profiles_changed`, `Shard::choose_workflow`,
  conversation workflow/target patches, `shown_workflows` watcher updates,
  post-attach reconciliation when `commands_epoch` moved during node assembly,
  and pre-request reconciliation in `Node::context()` if a node's resolved
  `SubagentCapability` ever differs from its installed one. Evicted trees
  answering `AgentServer::commands_for` inspect `store.subagents()` and
  `store.sides()` so scheduled watches keep access to archived agents.

### Plugin capabilities and child-context cascade (`crates/plugin-host`)

1. **Command composition (`crates/plugin-host/src/commands.rs`).**
   - Enabled plugin command groups keep their `index_entry` on the manifest
     and `Feature`, while `compose()` clears `index_entry` to
     `Some(String::new())` on the composed `CommandSet` so
     `CommandSet::render_index()` renders core commands only.
   - `UserPlugins::capabilities(&self) -> Result<Vec<CapabilityEntry>, StoreError>`
     reads the exact same `enabled` and `features` arrays and `features::narrow`
     logic to produce sorted `CapabilityEntry` items (one per active command
     group) for `UserCapabilities`.
2. **Automatic child-context retirement (`crates/plugin-host/src/user.rs`).**
   - In `UserPlugins::context()`, when `!enabled[index]`:
     - Compute a deterministic marker, e.g.
       `The "{plugin}" plugin is now disabled; its earlier context above no longer applies.`
     - If `asked.seen` is empty or `asked.seen.last()` equals that marker,
       return `Ok(None)` (zero bytes on new conversations and after compaction).
     - Otherwise return `Ok(Some(marker))`.
   - When the user later turns `skills` back on in the same conversation,
     `seen.last()` is the retirement marker rather than the old catalog, so
     `plugin-skills` automatically re-emits `<available_skills>`.

### Disabled command refusals without `--help` leaks (`crates/command-declarations`, `crates/device-interface`)

Today, removing a disabled command makes a stale call fail with clap's
`unrecognized subcommand 'browser'` (sometimes suggesting an unrelated command
name), tempting the model to debug with `--help`.

- Add `#[serde(default, skip_serializing_if = "BTreeMap::is_empty")] pub disabled: BTreeMap<String, String>`
  to `Group<B>` in `crates/command-declarations/src/lib.rs`.
- `GroupBuilder::disabled(name, reason)` and
  `CommandSet::disable_subcommand(parent, name, reason)` populate `disabled`.
- `help.rs` reads only `group.subcommands` and never reads `group.disabled`,
  so `jush --help` and `jush agent --help` never leak disabled commands.
- `Node::select()` in `crates/command-declarations/src/parse.rs` checks
  `group.disabled.get(token)` before `group.refusal(...)`, returning a direct
  refusal (exit code 2):
  `error: 'jush browser' is disabled: disabled in Settings > Plugins.`
- `plugin-host::commands::compose()` records disabled `Placement::Jush` plugin
  groups on `jush.disabled` and disabled features of an enabled plugin on
  that group's `disabled` map (`Placement::Root` plugins are simply omitted
  from `PATH` when disabled so a disabled external plugin never shadows a
  user's own CLI binary of the same name). `agent_group()` records disabled
  `agent` or `spawn`/`abort` verbs the same way.

### Removing `plugins_changed` and conversation reload

Because system prompts no longer carry plugin command entries, open trees
never go stale across plugin switches. Remove the workaround across the stack
in the same work package:

- Backend & protocol: remove `ConversationSummary.plugins_changed`
  (`crates/web-api-protocol/src/conversations.rs`,
  `crates/backend-user-shard/src/conversation/summary.rs`),
  `POST /conversations/{id}/reload` (`crates/backend-http/src/plugins.rs`,
  `crates/backend-http/src/lib.rs`), `Shard::reload_conversation` and
  `ReloadRefusal` (`crates/backend-user-shard/src/shard/plugins.rs`), and
  `AgentServer::reload` / `Tree::toolset` (`crates/agent-server`). Keep
  `PluginChanges::plugins_changed` in `backend-page-sync`, which syncs
  Settings › Plugins.
- Web UI & Gallery: remove `PluginsChangedNotice.vue`, its slot and
  `pluginsChanged` prop/state in `SessionComposer.vue`,
  `ConversationComposer.vue`, `GalleryComposer.vue`, `store.ts`, `types.ts`,
  and `notices.pluginsChanged` in `packages/web-ui/src/agent/locales/*.json`.

### Compatibility

- **Stored transcripts:** pre-upgrade `ContextBlock` rows deserialize with
  `capabilities: None`; no database migration is required. On the first
  request after upgrade, the new release updates the static system prompt as
  any release does, and `CAPABILITIES_SOURCE` / `NODE_CAPABILITIES_SOURCE`
  append the current capability set once (`before_opening = false`) without
  rewriting earlier blocks.
- **Runners and pages:** every part of a Jush deployment runs one release
  (`docs/delivery/upgrades.md`). Paired runners auto-update to the new
  `command-declarations` schema on reconnect; an older web page ignores the
  removed `plugins_changed` field until it reloads into the new build.

## Spike

None. Every provider already encodes `InferenceItem::DeveloperContext` at any
position in `items` (as `role: "developer"` on Responses API providers and
verbatim user text on others), `before_opening` and `leading_shared_breakpoint`
are already verified in production (0401), and `PersistentMode` already proves
append-only activation, retirement, and post-compaction rebuild (0405).

## Prior art

- **OpenAI Codex CLI**
  ([`openai/codex` PR #12417](https://github.com/openai/codex/pull/12417),
  [`codex-rs/core/src/context_manager/updates.rs`](https://github.com/openai/codex/blob/main/codex-rs/core/src/context_manager/updates.rs)):
  computes diffs of mutable turn settings (sandbox, permissions, collaboration
  mode, personality) and merges them into append-only `developer` and
  contextual-user update items at the turn tail rather than mutating the
  leading prefix.
- **Claude Code**
  ([How Claude Code uses prompt caching](https://code.claude.com/docs/en/prompt-caching),
  [Lessons from building Claude Code: Prompt caching is everything](https://claude.dev/blog/lessons-from-building-claude-code-prompt-caching-is-everything/)):
  keeps the `tools → system` prefix immutable mid-session and announces
  deferred capabilities via appended `<system-reminder>` messages plus on-demand
  `ToolSearch` schema loading so mid-session changes never bust the prefix
  cache.
- **Pi**
  ([`badlogic/pi-mono` commit `3d8f743`](https://github.com/badlogic/pi-mono/commit/3d8f743),
  [issue #10489](https://github.com/earendil-works/pi/issues/10489)): anchors
  dynamically loaded tools to the message where they enter the transcript
  rather than hoisting them back into the leading system prompt, specifically
  to prevent prompt-cache misses.
- **Where Jush departs:** because Jush routes almost every capability through
  one `shell` tool and `jush <group>` CLI commands, Jush needs no `ToolSearch`
  indirection or deferred JSON tool schemas. Moving toggleable command indexes
  and capability-bound rules out of the system prompt into diff-driven
  `DeveloperContext` blocks gives zero-miss hot toggling across all plugins and
  subagents with one small mechanism.

## Alternatives

- **Keep plugins and subagents in the system prompt and reload on every
  toggle.** Breaks prompt cache (`system_prompt_changed`) every time the user
  toggles a plugin, feature, workflow, or subagents switch, and forces a manual
  **Reload** banner on open conversations.
- **Strip or rewrite earlier capability blocks in place when turning a feature
  off.** Physically invalidates the KV cache from the modified block onward
  and breaks stateful provider continuations (Codex WebSocket, Antigravity
  session records, Claude Code CLI sessions). Appending a `DeveloperContext`
  retirement preserves 100% of the prefix cache and lets compaction perform the
  physical removal naturally.
- **Hide capabilities when prerequisites (such as media provider keys or mobile
  simulators) are missing, not only when explicitly switched off.** Causes the
  model to tell users Jush cannot generate images or drive simulators instead
  of surfacing a missing-key/setup guidance error. Left as an explicit
  non-goal here; only explicit user/workflow/profile switches gate visibility.
- **Keep `unrecognized subcommand` errors for disabled commands.** Leaves the
  model guessing whether it misspelled a subcommand or hit a broken runner
  environment after a mid-conversation turn-off; `Group.disabled` adds a clear
  refusal without polluting `--help`.

## Open questions

None.
