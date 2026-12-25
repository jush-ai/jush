---
status: accepted
---

# A workflow can enable a project-wide worker pool

Amends [0129](0129-hide-empty-projects-and-keep-the-open-conversation-visible.md)
(a project with an active worker pool stays listed in the sidebar even while it
holds no top-level conversation) and
[0424](0424-a-workflow-can-show-a-task-board.md) (task boards are isolated per
`workflow_id` and shared at the project level in Worker Pool mode, while
preserving 0424's paused read-only display whenever the active workflow's own
board is temporarily disabled or unreadable).

## Problem

When a user works on one codebase across several conversations in the same
project (for example, a planning lead, a debugging conversation, and a release
conversation), subagents and the task board stay siloed inside whichever
conversation spawned them:

- Another conversation in the project cannot see the running workers, check
  their progress, send them follow-ups, or share a single task board.
- Switching between conversations means opening each conversation's taskbar
  `Agents` window separately to find active workers.

## Decision

A workflow YAML file can declare `pool: true`. Enabling that workflow on any
conversation in a project (after explicit human confirmation) switches the whole
project into **Worker Pool mode** for that workflow.

Because every subagent is already an independent conversation carrying
`(project_id, workflow_id, root_conversation_id, spawner_conversation_id,
number)` (0465), entering or leaving Worker Pool mode requires **no data
migration, no manual per-item conversion menus, and no separate worker engine**:
it is a seamless change of scope and presentation over the exact same underlying
agent conversations.

### What the user sees

#### Sidebar

When a project has an active pool workflow, a pinned `Worker Pool` row sits at
the top of that project's conversation list:

```text
  v Project Name                                       [+]
    v Worker Pool                               ● 2   [↺]
      │ Refactor shader pipeline            implementer
      │ Audit frame allocator                  reviewer
      Engine Lead
      Debug Crash
```

- No folder-like icon: a left fold chevron sits in the standard `14px` dot slot,
  followed by a normal-weight `Worker Pool` title, a reserved-width breathing
  status dot + running count (`● 2`), and a Pool History popover trigger (`↺`).
- Collapsed by default; expanding shows only currently running pool workers
  (`ended_at IS NULL`) with a subtle left vertical guide line and profile tag.
- Finished workers disappear from the active pool list immediately when they
  rest and appear in the searchable **Pool History** popover (`#N`, title,
  profile tag, outcome badge if error/aborted, and relative end time).
- Pool workers are excluded from sidebar unread badges, project/tab attention
  dots, and the global Archived list, and cannot be renamed or archived by the
  user.
- Clicking any active or historical pool worker opens it as a full conversation
  at `/chat/<id>` with `#N` and profile tags in the header.

#### Taskbar & shared board

- In Worker Pool mode, the taskbar omits the `Agents` window (workers live in
  the sidebar's Worker Pool and Pool History).
- The task board is shared across every conversation in the project and isolated
  by `(project_id, workflow_id)` in `project_boards`. Clicking a worker cell or
  `[label](agent:N)` link navigates straight to `/chat/<worker_id>`.

### Seamless mode switching (human-confirmed)

Pool mode transitions are controlled by `projects.pool_workflow_id` via
`PUT /api/projects/:id/pool` and always require explicit human confirmation in
the UI; agent-initiated switches into or out of a `pool: true` workflow are
refused (`409 pool_confirmation_required`).

- **Entering pool mode (workflow `W`):**
  - Every conversation in the project immediately runs under `W` without
    overwriting its stored `conversations.workflow_id`.
  - Any existing subagent conversations already belonging to `(project_id = P,
    workflow_id = W)` seamlessly appear in `W`'s Worker Pool and Pool History
    with their original `#N` numbers intact—no checkbox, no data copy.
  - If `project_boards(P, W)` does not yet exist and conversations in `P`
    already have `conversation_boards` rows under `W`, those rows carry over
    into `project_boards(P, W)` automatically.
  - Running subagents belonging to *other* workflows are aborted when switching
    the project into `W`; running subagents already belonging to `W` continue
    running seamlessly as live pool workers.
  - New conversations created while pool mode is active keep the project's
    pre-pool default workflow in `conversations.workflow_id` (not `W`).
- **Switching pool workflow (`W1` → `W2`):**
  - Confirmation warns that running `W1` pool workers will be stopped.
  - Pending wakes of stopped `W1` workers are dropped first; `W1` workers are
    aborted in reverse number order.
  - `W1`'s pool history and `project_boards(P, W1)` remain preserved under `W1`;
    the project switches to `W2`'s pool and `project_boards(P, W2)`.
- **Leaving pool mode (picking a non-pool workflow `X` from conversation `A`):**
  - Confirmation warns that all running pool workers will be stopped.
  - Stopped workers' pending wakes are dropped and workers are aborted cleanly.
  - `projects.pool_workflow_id` clears to `NULL`. Conversation `A` switches its
    own `workflow_id` to `X`; every other conversation in the project
    automatically restores its pre-pool `workflow_id`.
  - **Seamless return to originating conversations:** Every worker spawned
    during pool mode kept its `root_conversation_id` (the top-level conversation
    that spawned it, or whose worker spawned it). As soon as pool mode ends,
    those workers seamlessly appear back inside their originating conversation's
    taskbar `Agents` window—zero moving or copying—with the exact same `#N`
    numbers, transcripts, and ability to continue via `jush agent send`.
  - `project_boards(P, W)` stays preserved in the database so re-enabling `W`
    restores the board.

### Runtime & CLI behavior in Worker Pool mode

All `jush agent` commands reuse the single orchestrator from 0465 with only
scope-level rules differing when `projects.pool_workflow_id = Some(W)`:

- **Flat project scope:** `list`, `show`, `send`, and `abort` operate across all
  `subagent_conversations` matching `(project_id = P, workflow_id = W)`. Any
  conversation or pool worker in the project can inspect, message, reopen, or
  abort any worker in the pool (except self-abort); `max_depth` is not imposed
  (nested spawns land flat in the same pool while keeping `root_conversation_id`
  inherited from the spawning worker and `spawner_conversation_id = caller` for
  targeted completion wakes).
- **Non-blocking top-level peers:** Unlike conversation-scoped subagents, pool
  workers do not block top-level conversations from resting, editing messages,
  or being archived. Deleting a top-level conversation while in pool mode leaves
  shared pool workers intact (`root_conversation_id` becomes `NULL`); deleting
  the project aborts all of its live workers and clears `pool_workflow_id`.
- **Project awareness:**
  - Opening/system context informs every conversation in a pool-mode project of
    the active pool workflow, available profiles, shared board schema, and peer
    discovery commands.
  - `jush conversation list` supports `--project` (current project) and
    `--project-id <id>` (any project), combinable with `--archived`, returning
    top-level conversations with live status and summary.
  - Dynamic peer conversation changes append lightweight `<project_conversations>`
    / `<project_conversations_update>` context blocks without mutating the
    cached system prompt prefix.

### Data model & API additions (on top of 0465)

- `projects.pool_workflow_id TEXT` (`NULL` outside pool mode).
- `project_boards (project_id, workflow_id, schema_json, updated_at)` and
  `project_board_rows (project_id, workflow_id, row_key, position, cells_json,
  updated_at, updated_by_node)`.
- Project merge, worktree fold, and device home resolution preserve existing
  `subagent_conversations` numbers and merge `project_boards` + rows for each
  workflow into the surviving project.
- HTTP endpoints:
  - `PUT /api/projects/:id/pool` (`SetProjectPool { workflowId, initiating }`)
  - `GET /api/projects/:id/pool/history` (`PoolHistory`)
  - `POST /api/projects/:id/pool/stop-all` (`PoolStopAllAnswer`)
  - `POST /api/projects/:id/pool/:conversationId/stop` (`204 No Content`)
- `ProjectDto.pool: Option<ProjectPoolSummary>` enriched on `GET /api/state`,
  `Part::Projects` sync events, and project mutation responses.
- `ConversationSummary.pool: Option<PoolMemberSummary>` and
  `ConversationMetadata.{poolMode, poolMember, poolAgents}` carry live pool
  state; synced conversations without an open lane refresh metadata when their
  project's pool summary changes.

## Spike

None. The sidebar layout, confirmation dialogs, Pool History popover, Board pool
cells, and live product sync were already prototyped and validated.

## Prior art

- **OpenHands (`AgentDelegateAction` / multi-agent microagents) and CrewAI /
  AutoGen / LangGraph multi-agent pools:** Open-source agent frameworks run
  specialist workers under a shared crew, team, or graph state (`StateGraph`
  checkpoints / shared blackboard) rather than locking workers inside a single
  chat thread. They typically separate "crew/run" orchestration state from
  interactive chat threads, so switching between a single-thread subagent view
  and a shared team requires a different runtime and data model. Jush departs
  by making every subagent and pool worker an isomorphic `conversations` row
  backed by one `subagent_conversations` index: enabling or leaving pool mode
  merely changes scope and presentation with no separate pool runtime and no
  per-item migration.
- **OpenCode and Claude Code / Codex CLI subagent workflows:** Keep subagents
  siloed per parent session (often as nested tool runs or hidden child logs)
  and tie shared task lists to one session. Jush keeps that per-conversation
  default outside pool mode, and adds an opt-in, human-confirmed project pool
  mode when several peer conversations coordinate on the same repository.
- **Shared project boards (Linear / Plane / GitHub Projects):** Scope board
  state to a project rather than one thread, keeping work visible across all
  peers; Jush isolates boards by `workflow_id` so switching workflows never
  mixes incompatible schemas.

## Alternatives

- **Separate `pool_conversations` table and parallel pool runtime alongside
  in-tree subagents.** Rejected: requires duplicating spawn, wake, and quota
  logic and prevents seamless bidirectional switching between per-conversation
  subagents and project pools.
- **Manual per-item "Convert to Pool / Promote to Conversation" menus and a
  migration checkbox on enable.** Rejected: unnecessary UI complexity when
  underlying conversations are already isomorphic and view switching is
  seamless.

## Open questions

None.
