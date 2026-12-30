---
status: accepted
---

# `jush agent move` changes who can assign work to a conversation

Supersedes in part: 0465 (Every subagent is a conversation), for membership
without work and deletion after adoption; 0466 (A workflow can enable a
project-wide worker pool), for individual transfers during an activation;
and 0035 (A resume may change the profile), as carried forward by 0394 (A
message goes on with a closed child), for how long an override lasts.

## Problem

Alex already has a conversation about maps. The editor needs it as a
private agent, then the atlas team needs it in its pool. A printer borrows
it to proofread a legend. Alex wants the editor to take it back without
closing the pool or starting another conversation. The printer still owns
its answer, not the map conversation or its future settings.

Today the project switch acts on a whole workflow. `spawn` starts new work,
`send` adds work and a fork copies a prefix of the history. None transfers
this conversation without doing something else.

## Decision

The editor uses one command. Name an existing conversation and **one
destination**, not a source type. All six changes are direct. The same
command can also replace a private parent or change a binding's default
profile. It never starts, stops or queues work.

```text
jush agent move <move-ref> --parent self [--profile <name>]
jush agent move <move-ref> --parent <parent-ref> [--profile <name>]
jush agent move <move-ref> --pool <pool-ref> --profile <name>
jush agent move <move-ref> --independent
```

Every form accepts `--json`. The atlas pool is open. The editor finds the
independent conversation with `jush conversation list maps`, copies its
`moveRef` and runs:

```bash
jush agent move d701ecf0-9000-41f3-86f5-7e04bf8c16dc@r4f03a1fc9b36453f8ac20d6758ee79ba.1 \
  --parent self --profile cartographer --json
```

```json
{
  "conversationId": "d701ecf0-9000-41f3-86f5-7e04bf8c16dc",
  "kind": "subagent",
  "moveRef": "d701ecf0-9000-41f3-86f5-7e04bf8c16dc@r4f03a1fc9b36453f8ac20d6758ee79ba.2",
  "changed": true
}
```

To share it, copy the returned `moveRef` and the active project's `poolRef`.
To make it independent later, use the reference the pool move returned:

```bash
jush agent move d701ecf0-9000-41f3-86f5-7e04bf8c16dc@r4f03a1fc9b36453f8ac20d6758ee79ba.2 \
  --pool 5819d90b-36e5-4c88-bb22-9b553a9ee48e@aa38a6e297a5845f5b618c65f27563588 --profile reviewer
jush agent move d701ecf0-9000-41f3-86f5-7e04bf8c16dc@r4f03a1fc9b36453f8ac20d6758ee79ba.3 --independent
```

Replacing the last `--independent` with `--parent self --profile cartographer`
would take just this worker private again. Closing the pool instead would
restore every worker's home. Use `jush agent send` separately to assign work.

```text
Destination      Where the conversation appears     Who can start a task
--parent         Parent's Agents window             Direct parent
--pool           Project's Worker Pool              Eligible pool peers
--independent    Conversation list                  No delegating parent
```

Keep the ID, URL, transcript, context, drafts, attachments, devices and
working directory. Keep the open conversation open. The new role uses the
**same history**, not a redacted copy. Published snapshots don't grow and
forks don't acquire membership. No conversion menu or new HTTP write.

### Find and use a reference

Extend both text and JSON results. Don't offer references outside the
caller's authority. A reference checks what the caller saw; it grants no
rights. Copy it as one argument. Never construct or increment it.

| Command | Result |
| --- | --- |
| `jush conversation list` | `moveRef` for an independent conversation, including a prospective parent. |
| `jush agent list --all`, `jush agent show` | ID, role and `moveRef` for an eligible member, including one that finished. |
| `jush conversation projects` | Workflow and `poolRef` for the caller's active pool. |
| `jush agent profiles list` | The caller's available profiles. Add `--parent <parent-ref>` to read another eligible parent's choices. |

`self` is the calling conversation, never the subject. A parent reference
is that parent's `moveRef`. Require a profile for a workflow and for a
pool. Otherwise omission under `--parent` means inherit where allowed.
`--independent` takes no profile. No prompt, stdin, force or batch option.

- **Exit 0:** print the ID, kind and resulting reference. JSON returns
  `AgentMoved`. An identical binding, including its default, is a no-op
  (`changed: false`), even when busy. Check authority and both references
  first. No-op means no change to the link, work or revision.
- **Exit 2:** reject malformed references, bare IDs, numbers, titles and
  invalid option combinations with usage. Never guess a destination.
- **Exit 1:** `role_busy` identifies unsettled work; `role_changed` asks
  the agent to read again; `role_invalid` explains a bad profile, cycle or
  depth; `role_unavailable` covers missing or inaccessible objects. Explain
  the refusal on stderr. Nothing changed. If the connection broke without
  an answer, inspect the lists before deciding whether to try again.

### Who may move what

Only an independent main agent allowed to delegate can move another
conversation. Limit all parties to one user, workspace and owning project,
or to unassigned conversations in one workspace. A member belongs to its
home project even when it runs elsewhere. A move never edits the target.
On independence the existing target determines the sidebar project.

- The caller can adopt another independent conversation with its settled
  private branch, reorganize its own tree or withdraw its own shared
  members. It can't take a child out of somebody else's tree. Any eligible
  main agent in the pool can withdraw a worker with an independent home.
  A missing record isn't proof of an independent home.
- The parent can be the caller, a member of its private tree allowed to
  have children, or another eligible independent conversation. After a
  handoff only the new tree controls that private link. Reorganizing a tree
  doesn't grant the root permission to dispatch to a private grandchild.
- Don't move the caller or use an archived subject or parent. Side questions,
  workers, subagents and watch jobs can't issue moves. A parent issuing a
  command may be working. Only the subject and affected private descendants
  must be settled. Unrelated siblings and future schedules don't block it.

### What survives a transfer

Store a **home** (independent or a private parent) and optionally an
**enrollment** in one activation of a pool. `backend-database` resolves
one role: an enrollment wins, otherwise use the home. A project's pool
mode alone says nothing about whether a particular conversation is a worker.

| Action | Home | Enrollment |
| --- | --- | --- |
| `--parent` | Named parent and private default | Remove |
| `--pool` | Unchanged | Active pool and pool default |
| `--independent` | Independent | Remove |
| Borrow for a task | Unchanged | Unchanged |

**Project switch.** Keep the human-confirmed `PUT /api/projects/{id}/pool`.
Opening a pool automatically enrolls matching private members of that
project and workflow. Keep their current work and use their private default
for the initial enrollment. `spawn` still enters the pool by default and
remembers its actual parent. An explicit private move is the exception for
this activation. Repeating the same enable, refreshing or restarting doesn't
undo it. A real close and reopen can enroll it again. A move never turns a
pool on or off or moves a board.

Unlike `move`, a confirmed close still stops departing pool work. In
`change_scope`, select assignments, job rights and pending deliveries by
the departing bindings. Don't stop a new private task after a withdrawal.
Remove the enrollments. Private members return to their parent, not the
last borrower. Independent conversations return to the sidebar. Switching
workflows still retires incompatible work, not the surviving branch. A
project merge or removal reconciles the same bindings and references.

**Families.** Private children stay attached. Recompute their root and
depth. Don't enroll them as a side effect of an individual move or withdraw
shared descendants. Check cycles and depth through dormant homes too.
Private stops follow private descendants. Pool Stop All selects enrolled
workers. Neither a shared board nor the right to borrow a worker grants
control over its private children.

**Deletion.** Preserve a native `spawn` link's existing private cascade.
Adopting a conversation doesn't grant the right to delete its history.
Distinguish a new adoption from a native link; changing only the profile
or sharing the same link changes neither. Never invent a spawn call site.
Deletion stops at the first adopted link on each branch: detach that
branch as independent with its children. If busy, refuse before any stop.
Archive and restore still include the private branch. An enrolled worker
survives either operation. Deletion clears its return link, not a borrower's
assignment. On close, a deleted parent means an independent conversation;
an archived parent means a return to its archive.

**Settings.** Keep the conversation's own model and workflow separate from
the private and pool defaults. `move --profile` sets the destination's
default. `send --profile` selects just that assignment, including its
continuations. It no longer changes what the next borrower gets. Resolve
names using the destination's current workflow and permitted user profiles.
Refuse a new invalid binding. An automatic return must still succeed when
a profile disappeared: show the missing default, require a valid override
or rebind before dispatch, and never suggest omitting an already omitted
option. On independence remove member instructions and limits and restore
the conversation's own settings subject to the project's active workflow.

### Who gets an answer

A role says who can assign **future** work. Only admission starts a round.
A member without an assignment is `AgentRound::Available`, not running,
stopped or completed. Include it in `list` and in Agents or the expanded
Worker Pool, but not the running count or history of finished tasks.
`show` has no round, start time or outcome for it. `send` can start it.
`abort` has nothing to stop.

- Keep the round's caller, caller round and call site. `send parent` uses
  that address, not the home. An append never subscribes its sender or
  becomes a dispatch. A direct chat has no caller. On a fresh binding a
  message or schedule cannot borrow a previous caller to generate a report.
- An explicit transfer retires previous requested replies, timed resumes
  and job authority, including when starting from an independent role.
  A request for a possible future reply isn't an outstanding assignment
  report. Check its generation at admission and consumption. Stop can
  change it without changing roles. An automatic enrollment that keeps a
  running assignment keeps its right to finish and report.
- Schedules stay with the conversation. Keep a stopped assignment's hold
  across moves, including promotion to independent (0470). Release it on
  actual resumption, not on a role change. Don't alter the user's pause or
  replay missed triggers. Future runs must qualify under the current role.

### Command and transaction

```text
agent-server::commands -> AgentCoordinator::move_role
                                   |
                     backend-user-shard::delegation
                                   |
                 backend-database::delegation -> control.sqlite
                                   |
                         live state and page sync
```

The command summary says, "Change one idle conversation's role without
starting work. Choose exactly one of --parent, --pool or --independent."
The `agent` group has its own capability entry. Change it and the command
set together. `Full` and `PoolFull` alone aren't authority: members can
have either. Validate combinations in the typed handler too.

```rust
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MoveArgs {
    /// Copy moveRef from conversation list or agent list --all.
    #[serde(rename = "ref")]
    subject: String,
    /// Return to the sidebar as an independent conversation.
    independent: Option<bool>,
    /// Use self or the new parent's moveRef.
    parent: Option<String>,
    /// Use poolRef from conversation projects. Requires --profile.
    pool: Option<String>,
    /// Destination profile. Omit only for independent or inheritance.
    profile: Option<String>,
}

enum MoveTo {
    Independent,
    Parent { parent: String, profile: Option<String> },
    Pool { pool: String, profile: String },
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum AgentRoleKind { Conversation, Subagent, PoolWorker }

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct AgentMoved {
    conversation_id: String,
    kind: AgentRoleKind,
    move_ref: String,
    changed: bool,
}
```

`AgentCoordinator::move_role` takes the caller's `NodeId`, `AgentCall`,
subject and `MoveTo`. The shard resolves `ConversationId` and `ProjectId`.
Compare stored identities, not the supplied UUID spelling. Verify the
backend's live job, main node, originating shell turn and authority at
commit. Don't trust an environment variable, a command argument or a job
without a proven origin. The command is supplied to the runner through the
existing manifest, not a new runner operation.

1. Use `delegation::command` for invocation ordering and `delegation::run`
   for effects that must survive a lost pipe. Resolve the destination and
   prepare settings before taking exclusive gates. Check their versions
   again before writing. Don't wait for a device under a database lock.
2. Try to reserve affected `Target`s, file activity and live tree admission
   without waiting on another member. Use the existing lifecycle ordering
   for deletion and the project switch ordering for enrollment. Don't call
   `hold_for_transition`: it can shut down transfers before refusing.
   Refuse an active turn, queued input, unsettled command, pending stop,
   open assignment, outstanding child, undelivered assignment report in
   either direction or incomplete recovery. Check saved work too.
   Unreadable isn't idle. An open page alone isn't busy.
3. In one control transaction recheck the affected set, references,
   authority, profile, limits and work. Commit bindings, number allocation,
   revisions, retired rights and receipt together. A dispatch that won
   makes the move busy. A move that won invalidates a dispatch resolved
   against the previous binding. Check the exact round on append and stop.
4. Invalidate old runtime authority before admitting more input. A stale
   `Tree::is_subagent` can otherwise admit a local turn without delegation.
   Refresh root setup, model, command set, capability entry and `$JUSH_AGENT`
   for new jobs, including cached shells, attached devices, forwards and
   watches. A failed refresh blocks stale execution. Retry the refresh, not
   the transfer. Don't close the conversation or reset its shell directory.

Extend `delegation_receipts` with a move result, not a fake number or round.
For the life of the job, the same invocation and normalized arguments
return the committed result, even after later moves. Reject conflicts and
unproven resumptions. Job deletion reclaims the receipt. Don't promise a
new runner session will retry a command or that a new invocation is a
replay. A stale reference cannot repeat a write.

### Storage, readers and upgrades

- `control.sqlite` owns the parent link, enrollment, conversation lifetime,
  role revision, round counter and reply generation. A `moveRef` carries
  the ID, a fresh lifetime nonce and role revision. A `poolRef` carries
  the project ID and a fresh activation nonce. Split at the last `@`.
  Compare the entire reference. A real change of binding or authority
  advances the revision, including in a subtree. Roster changes alone
  don't. Reusing an ID or reactivating a pool never revives a reference.
- A round belongs to a conversation, not a removable membership row. Keep
  the counter and last stop evidence even while independent. Retain return
  edges until `release_chain` can collect them. Preserve pending deliveries
  and their IDs. Distinguish new completion IDs across conversation
  lifetimes, not across role changes. Never rewrite old transcripts.
- Use one resolved role in the index, archive, deletion, recovery,
  `SubagentRuntime`, dispatch and stop checks. Never infer independence
  from a missing round. `list` distinguishes visible
  private and pool members. `--all` also finds the caller's inactive private
  history, without permitting dispatch into a displaced workflow. `show`,
  `send` and `abort` accept conversation IDs in both scopes. Resolve the
  target's role, not the caller's default `spawn` destination.
- Keep usage on the same conversation. Record the then-current home and
  effective profile with new usage. A transfer doesn't move earlier calls
  into a new parent's totals. Bind new board entries and agent links to
  the conversation they name. Preserve unambiguous numbers in their own
  scope. Never resolve a collision by choosing whoever is still running.
- Publish one `ConversationMetadata.role` instead of competing `subagent`
  and `poolMember` identities. Return the kind and revision, plus the
  parent and default for a private member or the pool, default and home
  for a worker. Keep assignment data separate. Refresh both rosters, search
  and open details even at the same running count. Removal isn't deletion:
  retain the open item by ID until authoritative detail or deletion arrives.
  Order updates by sync versions, not opaque references. Show Agents in
  pool mode only for an explicitly private team. Update Web and gallery
  together. Older pages that require a round must reload before acting.
- Before admission, upgrade the control index once from proven homes,
  active pools, counters, settings and pending work. Preserve in-flight
  addresses and stop holds. For a legacy member with no separate earlier
  model use its saved selection, not a guessed original. Don't fabricate
  a parent, lost cost attribution or permission to resume. Preserve 0515's
  protection for unproven work. Expire unversioned continuations on first
  transfer; never match them again after a round trip.

## Spike

**Existing behavior.** Isolated backend and runner processes used invented
projects, a loopback model, real commands, HTTP, conversation lanes and ACP.
These were tests of the existing paths, not live moves.

| Observation | What it rules out |
| --- | --- |
| Enabling the same workflow twice during private work kept one request, one round and one delivery. A loan returned its two answers to the two callers and the worker to its creator. | Restarting work on enrollment or making the last borrower the owner. |
| The root couldn't reopen a private grandchild. Stopping the branch, including through ACP, stopped both members with one outer report. | Treating visibility as authority. |
| A direct chat had no caller. An ordinary message after a loan woke the returned worker and reported to its home, not the sender. | Treating a message as a dispatch or copying the old caller into a new role. |
| A forced crash after accepting a report but before confirming it left one receipt in each recipient's history after restart. | Rebuilding pending answers from today's tree. |
| Deleting a private root deleted its native child. Deleting a shared worker's home mid-loan preserved the borrower's answer. After close and restart, lists and search omitted it. Its ID still opened its history. Reopening the same pool let the borrower assign it another task. | Extending the native cascade to adopted history or hiding a worker with no home. |
| A returned worker appeared at home but `send` failed on a missing profile. In a separate test the model saw `worker`, `checker`, `checker`, `worker` even though the third dispatch omitted `--profile`. A two-call cost report labeled both calls `checker`. | One profile for the home, current assignment and earlier calls. |
| Stop held a schedule through reactivation and restart without pausing it. A changed execution project didn't change pool membership. A deleted conversation ID could be created again. | Deriving holds from current membership, ownership from the directory or freshness from the ID alone. |

**Targeted probes.** Changing only the number in a temporary database made
one real shell show 9 in `agent list` but 1 in `$JUSH_AGENT` until restart.
Replaying the Web store's Vue watchers with synthetic inputs kept an open
item if metadata came first but marked it deleted if the list came first.
A history-only change triggered no detail refresh. This wasn't a browser
acceptance test.

With the current SQL, changing a worker's parent and root didn't take it
out of the pool. Closing would stop a new private job. Removing membership
deletes return edges. Adding it without a round can count work the roster
omits. A number shared after a project merge could select a different
member after one finished. A local reply without a generation could become
eligible again after a round trip.

**Proposed behavior.** A temporary command used the real `CommandSet`,
manifest, argument parser and `TypedRpc` with a stand-in SQLite coordinator.
It exercised the examples, six directions, no-ops, 26 rejected inputs,
recreated IDs, stale references, permissions and receipt expiry. Separate
SQLite experiments produced one winner in 48 pairs of moves and 64 races
against dispatch, and recovered the expected state on either side of
commit. They didn't test live admission. Before shipping, repeat all six
through real jobs, including hot and cold reads, old commands, pool
switches, parent deletion, recovery and both page update orders.

## Prior art

- [Reminders](https://support.apple.com/guide/reminders/remn32a9622b/mac)
  changes an existing item's parent without replacing its contents.
  [GitHub](https://docs.github.com/en/rest/issues/sub-issues#add-sub-issue)
  can replace a parent in one request. Jush also needs a reversible share.
- [Kubernetes](https://github.com/kubernetes/kubernetes/blob/v1.34.0/pkg/controller/controller_ref_manager.go#L64-L118)
  checks the controlling object's identity before adopting or releasing
  another object. Jush permits a deliberate transfer between live owners
  and checks both references at commit.
- [Temporal](https://github.com/temporalio/temporal/blob/v1.28.0/service/history/workflow/mutable_state_impl.go#L4930-L4986)
  ties child execution to the event that initiated it and
  [closes it by that event](https://github.com/temporalio/temporal/blob/v1.28.0/service/history/workflow/mutable_state_impl.go#L5038-L5072).
  Jush keeps that distinction without making a conversation a single run.

## Alternatives

- One role flag loses the home of a borrowed worker. Inferring membership
  from the active workflow alone undoes a deliberate withdrawal.
- Six verbs repeat policy. Detach then attach can strand a conversation.
  A per-item HTTP write has no calling agent and duplicates the command.
- A queued move needs cancellation and recovery rules. Silently stopping
  work to make it movable is worse. Refuse instead.

## Open questions

None.
