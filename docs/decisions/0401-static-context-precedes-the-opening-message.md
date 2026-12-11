---
status: accepted
---

# Static context precedes the opening message, and sibling subagents share cache affinity

## Problem

Alex spawns forty `reviewer` subagents across `/Users/alex/app` and worktrees
`/Users/alex/app-wt/1` through `/Users/alex/app-wt/4`. The project's
`AGENTS.md` is 20 KB (~7,500 tokens), and the execution context is ~520 tokens.
Every subagent pays full uncached input (or cache-write cost) for those ~8,000
static tokens on its first call—across Claude, Gemini, and Codex alike.

Three separate choices cause this cold-start penalty:

1. **Opening block order.** When a turn starts, Jush writes `Block::User` (the
   unique subagent brief) first, then appends `Block::Context` blocks in the
   order `user_time` (changes every minute), `execution`, `instructions`, and
   `working_directory`. Replay sends blocks in transcript order, so the unique
   brief and minute timestamp sit ahead of the ~8,000-token `instructions` and
   `execution` blocks. No two subagents share a prefix past the system prompt.
2. **Worktree paths in `<project_instructions>`.** `InstructionEntry::File`
   renders `<project_instructions path="/Users/alex/app-wt/3/AGENTS.md">` on
   line 1 of the block. Identical `AGENTS.md` files in different worktrees (or
   different operating systems) diverge at byte 50.
3. **Subagent cache routing on Codex.** Every subagent uses its own `node_id`
   as `session-id` and `prompt_cache_key`. Even identical leading `developer`
   messages miss across subagents on the Codex backend when `session-id`
   differs.

## Decision

Replayed opening turns place stable context before the unique opening message,
normalize in-tree instruction paths, mark the shared boundary for explicit-cache
vendors, and group sibling subagents of the same profile under a shared cache
affinity key:

```text
Before (Call 1 prefix diverges at item 1):
  [developer/system] -> [user: unique brief] -> [user_time] -> [execution] -> [instructions (~8k)]

After (Call 1 prefix shared across siblings up to unique brief):
  [developer/system] -> [instructions (~8k, relative path)] -> [execution]
    (* Anthropic cache_control breakpoint *)
    -> [pins / side_questions / plugins / working_directory]
    -> [user: unique brief] -> [user_time]
```

- **Context source stability order.**
  - `context_sources()` in `crates/backend-user-shard/src/conversation/mod.rs`
    queries and emits sources from most stable and largest to most volatile:
    `instructions`, `execution`, `pinned_documents`, `side_questions`, plugins,
    and `user_time` last.
  - `Node::context()` appends a child's `working_directory` after the
    non-time sources and before `user_time`, so `instructions` and `execution`
    stay ahead of per-worktree directory text.
- **Relative paths inside `<project_instructions>`.**
  - In `crates/agent-server/src/instructions.rs`, when a project instruction
    file lives inside the node's working directory, `<project_instructions
    path="...">` renders its path relative to the working directory with `/`
    separators (for example `AGENTS.md` or `packages/web/AGENTS.md`). Ancestor
    files outside the working directory keep their full path.
  - `InstructionEntry::File { path }` stored on `ContextBlock.instructions`
    keeps the full path on the device, so UI links, tooltips, and file watches
    are unchanged.
- **Opening-turn replay order (`crates/agent-transcript/src/replay.rs`).**
  - Transcript storage order does not change: `Block::User` is still written
    immediately when a message is sent (never blocked waiting on remote device
    reads of `AGENTS.md`), and Stop-and-edit (`give_back`) works unchanged.
  - `ContextBlock` carries an internal backend-only `before_opening: bool`
    flag (default `false`, omitted from client serialization). When a window's
    opening `Block::User` first collects context on its first attempt (before
    any prior context block, retry, or answer), non-`user_time` blocks are
    marked `before_opening = true`.
  - At the start of a replay window (`start = replay_start(blocks)`), when the
    opening user block is followed by a contiguous run of `Block::Context`
    blocks, replay emits the blocks marked `before_opening` ahead of the
    opening `Block::User` and leaves unmarked blocks (such as `user_time`, any
    context collected on a retry, and all blocks from pre-upgrade transcripts)
    after it.
  - `Replay::blocks` (`ReplayedBlock`) is emitted in the same order so each
    block's `items` range remains a contiguous partition of `0..items.len()`.
  - Because `before_opening` is only set once on the opening collection, a live
    session's replayed prefix stays strictly append-only across retries and
    later turns.
- **Explicit cache breakpoint for Anthropic API.**
  - Extend `PromptCache::Session` in `crates/provider-common/src/contract.rs`:
    ```rust
    pub enum PromptCache {
        Off,
        Session {
            answered_items: usize,
            shared_context_items: usize,
        },
    }
    ```
  - `shared_context_items` is the count of items through the leading
    node-independent context prefix (`instructions`, `execution`) emitted
    before the opening `Block::User` (`0` when none), stopping before
    root-only `pinned_documents`, `side_questions`, plugins, and per-worktree
    `working_directory`.
  - `provider-anthropic-api` marks the end of `shared_context_items` with
    `cache_control` alongside `system`, `answered_end`, and `request_end`
    (4 breakpoints total, within Anthropic's limit of 4), so root, subagents,
    and sibling worktrees share the exact same breakpoint on Anthropic API.
- **Sibling subagent cache affinity (`crates/agent-server/src/node/mod.rs`).**
  - `Node::affinity()` returns:
    - `None` for the root (uses its own conversation ID);
    - `Some(self.root.to_string())` for side questions and inherit-profile
      subagents (`profile.is_none()`), so inherit subagents share the root's
      cache routing;
    - `Some(format!("{}:profile:{name}", self.root))` for named-profile
      subagents (`profile = Some(name)`), grouping sibling subagents that share
      the same profile system prompt onto one cache routing key while keeping
      distinct profiles on separate shards.
  - Providers that maintain per-session CLI state (`provider-claude-code`,
    `provider-antigravity`) continue to ignore `affinity` and key by
    `request.session_id`. Providers that route prompt caches by
    `request.cache_session()` (`provider-codex`, `provider-openai-api`,
    `provider-grok-build`) use the shared affinity key for routing while Codex
    keeps `thread-id` distinct per subagent (0400).
- **Compatibility.**
  - No database migration is required. Pre-upgrade `ContextBlock` records
    deserialize with `before_opening = false` and replay in their original
    order, preserving signed reasoning blocks and recorded vendor session
    entries across upgrades.

## Spike

Tested live on `chatgpt.com/backend-api/codex/responses` with synthetic
9,530-token prompts (~1,200-token `developer` + ~4,500-token static
`AGENTS.md` + ~180-token unique brief):

| Experiment | `gpt-6-astra` (`cached / total`) | `gpt-6.1-sol` (`cached / total`) |
| --- | --- | --- |
| Warm key `K1` (static before brief) | `0 / 9,530` | `0 / 9,530` |
| Same `K1`, old order (brief before static) | `2,048 / 9,530` | `0 / 9,530` |
| Same `K1`, new order (static before brief) | **`9,344 / 9,530` (98.0%)** | **`9,344 / 9,530` (98.0%)** |
| 4 distinct `session-id` + `prompt_cache_key`, new order | 2/4 hit (`0, 0, 9344, 9344`) | **0/4 hit (`0, 0, 0, 0`)** |
| Same `session-id = K1`, different `prompt_cache_key` | **`9,344 / 9,531` (98.0%)** | **`9,344 / 9,531` (98.0%)** |
| Different `session-id`, same `prompt_cache_key = K1` | `0 / 9,531` | `0 / 9,531` |
| 4 concurrent subagents sharing `session-id`, distinct `thread-id`, 3 calls each on `gpt-6.1-sol` | — | **4/4 hit `9,344 / 9,532` on Call 1; 4/4 hit `10,752 / 12,288` on Call 3 (zero branch eviction)** |

This settles two points:

1. Static-first ordering alone is necessary but insufficient on Codex: without
   shared `session-id`, distinct subagents missed 4/4 times on `gpt-6.1-sol`.
2. Sharing `session-id` (with distinct `thread-id` and persistent WebSockets)
   delivered 98% Call-1 hits across 4 concurrent subagents with zero
   cross-branch cache eviction on Call 2 and Call 3.

## Prior art

- Anthropic prompt caching guide and Claude Code place static project
  instructions and system context ahead of per-turn user messages and
  timestamps so prefix caches survive across turns and sessions.
- OpenAI Codex CLI [PR #44862](https://github.com/openai/codex/pull/44862)
  routes ephemeral forks through the parent's `session-id` header while
  retaining distinct thread identity, confirming that the ChatGPT Codex backend
  derives cache affinity from `session-id`.
- Where this departs: OpenAI's PR #44862 limits inherited `session-id` to
  ephemeral root forks and leaves non-root subagents ungrouped. Jush groups
  named-profile siblings by `(conversation, profile)` rather than putting all
  subagents on the root's key, so different profiles do not share a single
  routing shard while siblings with identical system prompts share Call-1
  prefixes.

## Alternatives

- **Write static `Block::Context` before `Block::User` in the transcript.**
  Delays displaying the user's sent message until remote device reads of
  `AGENTS.md` finish, and breaks Stop-and-edit (`give_back`), which expects
  `Block::User` at the start of the pending turn. Reordering in `replay.rs`
  preserves UI responsiveness and transcript semantics while producing the
  exact same wire prefix.
- **Share one global `session-id` across all profiles and conversations.**
  Risks exceeding OpenAI's documented ~15 req/min per-key soft limit on busy
  accounts and causes unrelated system prompts to share a shard with no prefix
  overlap. Grouping by `(conversation, profile)` bounds concurrency per key to
  one profile's siblings that actually share the same prefix.

## Open questions

None.
