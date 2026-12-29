---
status: proposed
---

# Subagents are an optional built-in plugin

Supersedes in part:

- 0443 (The core runs agents; Jush's product is built on it) and 0461
  (A program adds the Jush plugins it wants): a bare core has no subagents.
- 0452 (Workflows and the task board are a plugin of Jush's server): who
  asks for profiles and decides which ones an agent can use.
- 0453 (Other conversations and a conversation's cost are a plugin of
  Jush's server): who resolves an agent number and combines histories and
  costs across conversations.
- 0465 (Every subagent is a conversation), 0466 (A workflow can enable a
  project-wide worker pool), 0477 (A report belongs to the round that asked
  for it) and 0478 (Delegation controls one assignment at a time): who
  implements delegation, not who may delegate, who waits or who gets a reply.

## Problem

Alex's editor runs one agent to explain a selection. It never asks for a
second agent. Yet the agent can run `jush agent spawn`, and the editor has
an API for profiles, a tree of agents and a combined bill.

A different program wants a writer and a researcher, but no projects or
workflows. Both programs can use the same conversation runtime. Since 0465,
the researcher has its own conversation. What makes it a subagent is the
agreement to do work for the writer and report back.

## Decision

Jush's server installs `subagents` and `workflows`. The web app, agent
commands, links, limits, notifications and costs work as before. A program
can add `subagents` without installing `workflows`. For example, to send a
follow-up to a researcher the writer already started:

```ts
import { Jush } from '@jush-agent/sdk'
import { subagents } from '@jush-agent/sdk/plugins'

const jush = await Jush.start({ plugins: [subagents] })
const core = await jush.open('/srv/editor/alex')

async function checkDate(writerId: string, researcherId: string) {
  const writer = core.conversations.open(writerId)
  const team = subagents.of(writer)
  await team.sendToAgent(researcherId, 'Check the date.')
}
```

This is an SDK change. `subagents.settings(core)` replaces `core.subagents`.
`team.agents` and `team.sendToAgent` replace `conversation.agents` and
`conversation.sendToAgent` for delegation. Use `team.events(id)` for a
member instead of `conversation.events(id)`. The plugin follows each
member's own conversation for events and history. The core still serves the
current conversation, including its side questions. The plugin resolves
numbers and combines usage from the original calls, not from a second ledger.

Without the plugin the model gets no `jush agent`, profile list or reminder
about subagents. The program can still create and run independent
conversations. A call to the missing plugin returns `plugin_disabled`.
`commands` can narrow the commands a conversation has, not install a plugin.
This is a built-in plugin, not another npm package.

### Who makes each decision

```text
server only      projects and workflows: membership, sharing, boards
                                      |
optional         subagents: profiles, numbers, assignments, waits, reports
                                      |
core             one conversation: admission, execution, storage, recovery
```

- `subagents` implements `jush agent` once. It owns the private parent,
  profile offers, limits, numbering, permission to direct a member and each
  assignment's caller, round and dispatch site. It asks for profile offers
  in registration order as in 0452. The first offer wins, with the plugin's
  settings as the fallback. A direct question has no caller. Adding input to
  an open round never changes its caller.
- The server supplies project membership and the project's number sequence.
  `workflows` owns the pool, loans, switches and boards. It supplies the
  sharing rules to `subagents`, including which work a switch displaces.
  The two check the current facts together. A directory the worker visits
  doesn't change its home. Without the server, numbering and permissions
  are private to the originating tree. Neither a group name nor a pool name
  crosses the core interface.
- The core runs a conversation, including its device jobs. It doesn't follow
  parent links. The conversation that asked for work can be busy after its
  last turn. The core asks whether it can rest, not which other conversations
  it should wait for. The plugin checks its outstanding work at startup and
  requests a new check after a change. The notification is a hint, never the
  record of the wait. Neither check needs a list of every member.

### What a built-in plugin needs from the host

`beforeRun` can refuse a message when it arrives. It can't decide whether
that message still belongs to this work when the session takes it. A node ID
from `send_message` doesn't say what survived a restart. Keep these public
hooks. Give the in-process implementation a narrower way to control a
conversation at the point of use:

```rust
// The address is opaque to the core. It isn't permission to deliver.
struct InputGuard { owner: PluginId, address: Value }
enum Admission { Local, Owned(PluginId) }
enum Take { Write, Discard, Defer }
enum SavedInput<'a> {
    Missing, Queued(Queued<'a>), Written(Written<'a>),
    Withdrawn(Withdrawal<'a>), Conflict,
}
enum Rest { Busy, Ready }

trait Control {
    fn admit(&self, tx: &mut ControlTx, input: &Opening) -> Result<Admission>;
    fn take(&self, tx: &mut ControlTx, input: &PendingInput) -> Result<Take>;
    fn rest(&self, tx: &mut ControlTx, evidence: &RestEvidence) -> Result<Rest>;
}
```

- `ControlTx` runs on the writer of the core's conversation index. The host
  can create a conversation and check a device job there. A built-in plugin
  can read and change its own records in the same transaction. The host
  joins only the owners involved in the operation. No SQL, transaction or
  unchecked authority goes over a plugin connection. No transaction waits
  for a device, another conversation, an external plugin or the model.
- The session owns the queue. Only the host can attach an `InputGuard`.
  Save it with the input, not just on a request the sender can delete.
  The owner checks the original address at admission and again when the
  session takes that input. The session applies `Take` under the same turn,
  with no intervening wait. A canceled action can't use a late check. A
  missing owner or a failed read defers the input. Only a proven revocation
  discards it. A local opening can't take an input that requires its owner.
  Save a required opening before inference. Retry the save, not the model.
- The store compares the intended recipient, message ID and prepared message
  with the saved queue and history. Only the store makes a receipt. It
  borrows the input it proves. An acknowledgment takes that receipt, not a
  second address. A receipt can be on another branch. Only the selected
  saved path proves a result. `RestEvidence` identifies the execution's
  terminal block, the input it answered and the outstanding jobs, not the
  last answer on screen. A failed read isn't evidence of rest.

### One decision, then a recoverable handoff

The plugin defines its own tables and indexes. The host installs them in
the database that holds the conversation index so one commit can cover both.
Track the plugin's schema version separately from the core's `user_version`.
A new core without the plugin needs none of those tables. The core crate
links no plugin. The process supplies the implementation, as in 0461.

1. Check the original job and invocation, current authority, caller, target
   and limits in one transaction. For a spawn, insert the conversation,
   allocate its number, record the round with its first input, and keep the
   command receipt together. While the job exists, a replay with the same
   invocation ID gets its first answer, even if the target was deleted. A
   command that stops a member uses the same rule. A usage label isn't
   authority. Don't grant an old command a replay ID it never had.
2. Deliver that input after commit. On restart, inspect outstanding work,
   not every transcript. Offer a missing input with the same identity,
   restore a queued one and don't repeat a written one. Keep a committed
   opening ahead of later input. Don't infer permission to rerun interrupted
   work from the absence of an answer. Retry failed handoffs with backoff
   even if nobody opens the conversation.
3. At a normal close, check the saved end, jobs, live children of this round
   and reports still owed to it. Close the round and record any addressed
   report in one transaction. A wait follows from the live round or the
   pending report. There's no separate waiting flag to clear between them.
   A top-level caller waits for private work, not the pool. A member waits
   for the work of its own round, not a previous borrower's.
4. Choose an eligible caller along the original chain only at close. Never
   redirect an addressed report. Check for saved input first. Only for a
   missing input, check the original dispatch on the held path, carry files
   once, save the prepared message and recheck the recipient before admission.
   Release the turn and path before waiting for the session to save. Confirm
   against the exact saved block, not its ID alone. Keep a queued report
   discoverable. Retire a stale address or an absent dispatch under the same
   protection that proved it stale. A conflict or a failed read isn't success.

A requested reply isn't an automatic report. The `conversations` plugin
keeps its request. For a member, `subagents` verifies the job that asked
and binds the reply to that job's round and reply generation. It checks
this address even after the job or request is gone. A stop can invalidate
an address within one round. A continuation for another reply can preserve
it across rounds. An old reply never wakes a parent. A schedule can
acknowledge its own saved queue entry, written input or withdrawal. Neither
rule shortens a report's wait.

An ordinary message from another conversation follows the session's own
acceptance rules, including a brief sent to a new conversation. Registering
an optional reply is a separate operation. The recipient knows the sender
asked, not that an answer will reach the sender. Neither a failed
registration nor a lost connection proves rejection. How a message joins
a turn doesn't identify which of these rules applies. Preserve its kind
across a restart. A plugin message ID alone can't establish a match.

### When a project changes

The server orders moves, archiving and workflow changes with admission.
Protect the affected conversations from the fresh membership read through
commit. Don't hold this protection while waiting for a recipient. A pool
change and the revocation of displaced work commit together in the index.

For a change that also touches `product.sqlite`, first record the unfinished
operation in the index. Defer affected admissions until the server has
applied the product change and committed the revocations with removal of
that record. Resume the same operation on recovery. The record protects a
restart. It can't replace the protection around the live read: by the time
an old read returns, the record may already be gone.

### Upgrades and disabled plugins

The host migrates existing profiles and settings, extracts older child nodes
as conversations, and imports existing conversations without extracting them
again. Keep IDs, numbers, paths, attachments, usage, job identities, pending
inputs and original return addresses. Resume an interrupted import before
running work. An unproven legacy address stays unproven. Don't infer a caller
from the last borrower or send a report for closed history.

Omitting or disabling the SDK plugin admits no new delegation. Preserve its
records. The built-in plugin's storage reader is available to the host even
when the program doesn't register its commands. Check for owned work before
startup recovery and before disabling the plugin. This is separate from
choosing No Subagents in Jush.

Don't release a wait, run a member as a free conversation or discard pending
input because the owner is missing. Keep affected work suspended until its
owner returns. Unrelated conversations can run. The server continues to
serve its existing page and runner protocols.

## Spike

A standalone SQLite model used a conversation index, two conversation files
and synthetic messages. It ran the existing wait and report queries with
plugin-owned tables, without project or workflow columns on a member.

- The process exited without cleanup at 23 points for each of two
  conversation schemas. For each schema, three exits before the dispatch
  commit left no member, wait or receipt. Recovery found all 20 committed
  dispatches. When no end was saved, the round stayed open until the test
  supplied an end. A second restart and replay left one first input and
  one report per dispatch.
- Splitting close and report registration exposed a caller ready to finish
  between writes. Acknowledging a saved queue left an unread report with
  nothing to reopen its recipient. With one close transaction and a check
  for a matching block, neither happened. A refused write or different
  content under the same ID kept the wait.
- An admission check alone let a queued reply enter a new assignment.
  Checking again at consumption rejected it and a reply after a stop in the
  same round. Another reply continuing the same work across rounds passed.
- A separate product database exposed a stale permission after a completed
  move. Ordering the read and commit with the move closed that window. At
  three reopen points, unfinished work deferred admission or the old job
  had already lost its permission.
- With 5,000 members and the existing indexes, a lookup by number took less
  than 0.01 ms. Reading every member took about 3.6 ms. For a caller with
  4,999 closed children, the wait query took about 1.3 ms before SQLite
  collected statistics and less than 0.01 ms when it used the index of live
  members. These are medians of 31 warm local reads, not command timings.

This checked transaction boundaries and ordering, not the Rust session,
SDK, real attachment copies, upgrade or running product. It makes no claim
about executing a model call or a device command exactly once.

## Prior art

[Deep Agents][middleware] installs the task tool and the available profiles
in middleware. Its [task tool][tool] returns a result to the calling tool
invocation. Here the caller can outlive that invocation, and the member can
work for another caller before a report arrives.

[Temporal's Go SDK][temporal] distinguishes a child's start from its
completion and matches history events to a pending command. Here the
completion and the recipient's saved message live in different databases.
The first can't prove the second.

[middleware]: https://github.com/langchain-ai/deepagents/blob/e01fa8682445afd1c7a383612f45fb20a25c6f33/libs/deepagents/deepagents/middleware/subagents.py#L1128-L1153
[tool]: https://github.com/langchain-ai/deepagents/blob/e01fa8682445afd1c7a383612f45fb20a25c6f33/libs/deepagents/deepagents/middleware/subagents.py#L947-L986
[temporal]: https://github.com/temporalio/sdk-go/blob/v1.33.0/internal/internal_event_handlers.go#L1795-L1824

## Alternatives

- **Put grouping or sharing in the core.** A name doesn't remove the rules
  for numbering, lending, waiting and ending a loan.
- **Keep private subagents in the core and build shared ones on the server.**
  Both would implement admission, limits, recovery and reporting.
- **Use only ordinary plugin messages and conditional writes.** A write to
  one key can't commit creation, authority and the receipt together. A
  revision can also be reused after a key is deleted and recreated.
- **Offer subagents only on the server.** A program would need to implement
  delegation to use a writer and a researcher.

## Open questions

None.
