---
status: accepted
---

# Every subagent is a conversation

Supersedes, in part: 0009 (Agent sessions and sync) and 0063 (The subagents a
user is likely to open next are read and followed before they are chosen), where
a conversation's subagents live as child nodes inside the parent conversation's
database and multiplex over the parent conversation's lane.

## Problem

Today, a top-level conversation and a subagent use two unrelated storage and
runtime models:

- A top-level conversation has its own row in `control.sqlite :: conversations`,
  its own SQLite database `conversations/<id>.sqlite`, its own `Tree` in
  `agent-server`, its own `/lanes/conversation/:id` WebSocket lane, and its own
  device bindings, wake records, and restart resume tracking.
- A subagent lives as a child row (`nodes.number > 0`) inside its parent
  conversation's SQLite database, shares the parent's `Tree` and conversation
  lane, and runs through a separate 3,000-line in-tree supervisor
  (`crates/agent-server/src/server/tree/supervisor.rs`) with separate wake
  delivery, placement overrides, and restart resume hooks.

That split creates three recurring costs:

1. **Duplicate machinery for one concept.** Any capability a conversation gains
   (device moves, restart resume, cross-conversation wakes, live streaming,
   direct opening by URL, or project-wide sharing) must either be reimplemented
   for in-tree subagents or duplicated beside the in-tree supervisor.
2. **Rigid ownership.** Because a subagent's blocks, attachments, and command
   outputs are physically entangled inside one parent conversation's SQLite
   database, a subagent cannot seamlessly change how it is surfaced (for
   example, between a conversation's `Agents` window and a project-wide Worker
   Pool) without copying data.
3. **Database contention and bloat.** Long-running subagents with heavy tool
   outputs grow the parent conversation's single SQLite file and share its write
   lock.

## Decision

Every subagent is a full conversation: one row in `control.sqlite ::
conversations` and one independent database `conversations/<id>.sqlite` holding
only its own root node and any side questions. A single control table,
`subagent_conversations`, records the subagent metadata linking it to its
originating conversation, spawner, project, and workflow.

Side questions (`side_questions`) stay inside their parent conversation's
database because they share the root's `path_runs` zero-copy and are not
independent agents.

### What the user and the model see

- **Unchanged conversation-mode UX:** In ordinary (non-pool) conversations, the
  user still views, switches, and stops subagents in the taskbar `Agents`
  window, follows `[label](agent:N)` links, reads history via `jush conversation
  history --agent N`, and sees combined parent + subagent cost in the context
  card and `jush conversation cost`.
- **Direct openability:** Because every subagent is a real conversation, it also
  has a canonical `/chat/<id>` address and its own `/lanes/conversation/<id>`
  lane. Opening a subagent tab inside the `Agents` window connects to that
  subagent's own conversation lane rather than multiplexing child transcripts
  over the parent's lane.
- **Hidden from top-level lists:** A conversation with a row in
  `subagent_conversations` does not appear in the top-level sidebar list,
  Archived list, unread counters, or global message search (unless surfaced by a
  higher-level view such as a Project Worker Pool in 0466).
- **Immutable numbers without renumbering:** Subagent numbers are unique per
  root conversation (`UNIQUE (root_conversation_id, number)`). Inside a
  project, new spawns take `MAX(projects.next_agent_number,
  conversations.next_agent_number)` and advance both counters so new spawns
  across conversations in the same project never collide, moving a root into or
  between projects never creates duplicate numbers under one root, and neither
  legacy migration nor project merges ever renumber existing subagents —
  keeping all existing `agent:N` links, board rows, and history commands valid.

### Architecture

```text
  control.sqlite
  ├── conversations               (top-level conversations AND subagents alike)
  ├── subagent_conversations      (metadata row present iff conversation is a subagent)
  │     ├── conversation_id       PK -> conversations(id) ON DELETE CASCADE
  │     ├── root_conversation_id  -> conversations(id) ON DELETE SET NULL
  │     ├── spawner_conversation_id -> conversations(id) ON DELETE SET NULL
  │     ├── project_id            -> projects(id) ON DELETE SET NULL
  │     ├── workflow_id           NULL for Global Workflow, else workflow id
  │     ├── number                1-based, unique per project (or per root outside projects)
  │     ├── started_by_block_id   parent call block for Edit/Regenerate branch filtering
  │     ├── profile, can_spawn, web_search, context_limit, instructions
  │     └── round, started_at, ended_at, outcome ('completed'|'aborted'|'error'), error
  ├── wakes                       (unified completion wakes for both conversation send and subagents)
  └── usage_ledger / usage_costs  (each subagent logs calls under its own conversation_id, agent = 0)

  conversations/<id>.sqlite
  └── nodes: root (parent_id IS NULL) + side_questions ONLY (no child agent nodes)
```

### Key behavioral rules

1. **Single orchestration layer (`backend-user-shard::conversation::agents`):**
   - `jush agent spawn / send / list / show / abort` are implemented once in the
     shard orchestrator over `conversations` + `subagent_conversations` +
     `wakes`, replacing `agent-server`'s in-tree supervisor (`supervisor.rs`,
     `wakes.rs`, `told.rs`, `live.rs`).
   - `AgentServer` and `Tree` manage only a single root session plus its side
     questions, with a `RootSetup` hook for profile instructions, `can_spawn`,
     `web_search`, and `context_limit`.
2. **Spawning and atomicity:**
   - Reserving a `max_live` slot, allocating `number`, inserting into
     `conversations` + `subagent_conversations`, and recording the initial wake
     happen atomically before the child's first turn starts.
   - Without `--cwd`, the subagent inherits the caller's target device,
     worktree, and directory; with `--cwd`, it resolves the directory against
     the caller's current device and working directory while preserving its
     Cloud or Project target association.
   - `max_live` is counted once across all running `subagent_conversations`
     rows (`ended_at IS NULL`) for the user, plus in-flight reservations.
   - `max_depth` is enforced by walking `spawner_conversation_id` up to
     `root_conversation_id`.
3. **Completion, nested waiting, and wakes:**
   - When a subagent conversation's turn and shell commands end, the shard
     checks whether any child with `spawner_conversation_id = self` is still
     running (`ended_at IS NULL`). While a child runs, the parent subagent stays
     running and does not settle early.
   - Once truly at rest, the shard sets `ended_at` and `outcome` (only while
     `ended_at IS NULL`, so a late Stop never overwrites `completed`), settles
     wakes to deliver the formatted completion notice and final reply to
     `spawner_conversation_id`, and cascade-checks whether an idle spawner
     subagent can now finish.
   - Stopping a subagent drops pending wakes for the stopped set first, loops
     `abort` to clear queued turns and terminates all running shells, then
     records `outcome = 'aborted'`.
4. **Parent conversation lifecycle and metadata:**
   - `ConversationMetadata.subagents` lists lightweight summaries of
     `subagent_conversations WHERE root_conversation_id = C`, including `onPath`
     computed from `started_by_block_id` against `C`'s active transcript path
     (`true` when `started_by_block_id` is `NULL`).
   - While any child of `C` is running (`ended_at IS NULL`), `C`'s sidebar
     status reflects `active` or `awaiting_commands`, editing/regenerating `C`
     is disabled, and archiving `C` is refused.
   - Deleting `C` aborts and deletes its private subagents through the standard
     `pending_deletions` pipeline so SQLite files, plugin state, and blobs are
     reclaimed reliably.
   - Archiving `C` keeps its finished subagents attached to `C` (hidden from the
     global Archived list) so restoring `C` restores its `Agents` history.
5. **Cost aggregation:**
   - Each subagent writes its own vendor calls to `usage_ledger` and
     `usage_costs` under `(subagent_conversation_id, agent = 0)`.
   - Reading cost for a top-level conversation `C` (context card, recent 1h/24h
     cost, `jush conversation cost`) aggregates `C` plus its
     `root_conversation_id = C` subagents from `usage_costs` / `usage_ledger`.
6. **Crash recovery:**
   - Because each running subagent is an ordinary conversation,
     `interrupted_turns` and runner device welcomes automatically hold and
     resume active subagents across server restarts.
   - A startup reconciliation step marks any `subagent_conversations` row still
     having `ended_at IS NULL` whose conversation is neither running nor marked
     for resume as `ended_at = now, outcome = 'aborted'`, preventing leaked
     `max_live` slots after crashes.

### Migration of existing data

An idempotent, crash-safe startup extraction step (`extract_legacy_subagents`)
runs before `interrupted_turns` and `stale_subagents`:

1. Scans existing `conversations/<parent_id>.sqlite` files for rows in `nodes`
   with `number > 0`.
2. For each legacy child node (ordered by `number ASC`), derives a deterministic
   `ConversationId` (parsing its 32-hex `NodeId` as a hyphenated UUID, or UUIDv5
   fallback for non-UUID test IDs).
3. Builds `conversations/<child_id>.sqlite.tmp` and atomically renames it into
   place (if absent), copying the child node as root (`parent_id = NULL, number
   = 0`) along with its `blocks`, `block_contents`, `contents`, `dictionaries`,
   `path_runs`, `block_blobs`, referenced `command_outputs`, and referenced
   `attachments`. Media blobs are already user-scoped by hash in
   `blobs/<userId>/` and need no copy.
4. In one `control.sqlite` transaction, inserts the `conversations` row and
   `subagent_conversations` row (`INSERT OR IGNORE`), preserving every legacy
   subagent's original number verbatim without renumbering, initializes both
   `projects.next_agent_number` and `conversations.next_agent_number` past the
   maximum existing number, remaps `usage_ledger`, `usage_costs`, `schedules`,
   `schedule_runs`, and `pending_wakes` rows to the extracted child
   conversation, and persists completion wakes for any running or undelivered
   legacy child.
5. Deletes the migrated child rows from `conversations/<parent_id>.sqlite` only
   after `control.sqlite` commits.

If the process crashes at any step, re-running on the next start completes
without duplicates or data loss.

## Spike

None. The storage separation matches `fork.rs`'s existing cross-database seed
pattern, and `ConversationCache` on the web already supports holding multiple
live `ConversationRuntime` connections simultaneously.

## Prior art

- **OpenCode** (`sst/opencode`): Every subagent spawned by the `task` tool is a
  standard `Session` entity stored identically to top-level sessions, linked to
  its originator via `parentID`.
- **OpenAI Codex** (`openai/codex`): Subagents run as full independent `Thread`
  instances with `parent_thread_id` and `thread_spawn_edges` in SQLite, sharing
  the same rollout storage and execution engine as root threads.

Jush follows the same isomorphic-conversation design while keeping side
questions inside the parent database because side questions reuse parent
transcript prefixes zero-copy via `path_runs`.

## Alternatives

- **Keep in-tree subagents and build a second engine for project-wide worker
  pools.** Rejected: it duplicates ~3,000 lines of spawn, wake, abort, profile,
  and quota logic, prevents seamless switching between conversation subagents
  and project pools, and violates single source of truth.
- **Move side questions out into separate databases too.** Rejected: side
  questions share parent `path_runs` zero-copy and have no independent agent
  lifecycle.

## Open questions

None.
