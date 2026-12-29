---
status: accepted
---

# A report belongs to the round that asked for it

Supersedes, in part: 0465 (Every subagent is a conversation) and 0466 (A
workflow can enable a project-wide worker pool), where the last conversation
that dispatched a worker determines who waits, who receives its report, and
who can continue it outside the pool.

## Problem

Alex asks a writer to draft a guide. The writer asks a researcher to check a
fact. Alex stops the writer in the project pool, and another conversation
borrows it to translate a menu. The translation ends. It waits for the fact,
then calls the model again and includes the reply in the translation report.
Doing those operations one at a time gives the same wrong answer.

There is a second problem. Alex can ask the writer a question directly. A
restart during the answer loses the fact that nobody asked for a report.
And if the server stops after closing a round but before recording a report,
a conversation that did ask for one can wait forever.

## Decision

A conversation keeps its number and history. Starting a new assignment in it
starts a new **round**. A round can span many turns. Only a new assignment
can make its caller wait. More input to an open round neither opens a round
nor changes the return address. In particular, adding a message to Alex's
direct conversation does not subscribe anyone to the answer.

```text
Guide -> Writer 1 -> Researcher 1       Menu -> Writer 2
              stopped
Guide <- Researcher 1                   Menu <- Writer 2
```

When a pool member is stopped alone, its peers keep working. A later report
returns to the nearest eligible caller in the original chain. A direct round
has no caller above it. Without an eligible caller the result stays in the
worker's history; looking for a recipient never starts a round. A report
already addressed to one round is never forwarded to another, even if its
acknowledgment was lost. Editing away the dispatch, losing access, archiving
or deleting the recipient cannot authorize delivery to a different branch.

Private children still stop with their parent. A pool switch cancels the
work that leaves the scope silently, including its outstanding handoffs;
Stop All in a pool reports the stops. An agent's explicit abort still needs
no second report. Entering a pool keeps work of the same workflow. Leaving
it restores private continuation rights, not the last borrower's rights.
No conversation, number, board, transcript or attachment changes ownership.
The ordinary Stop action, schedule triggers, command adoption and explicit
messages retain their own meanings. No new control or command is needed.

### Ownership and admission

The project determines scope. The shard's delegation module owns rounds,
waits and reports. The session owns input, execution and saved output. A
change in the session can request another check; the notification code owns
neither the check nor any decision about work.

```rust
struct RoundId { conversation: ConversationId, round: u64 }
// A top-level caller has no round. A direct assignment has no caller.
struct Caller {
    conversation: ConversationId,
    round: Option<u64>,
    origin: Option<BlockId>,
}
```

- `subagent_conversations` keeps the member's private parent and its original
  branch separately from the current assignment. The current round number and
  outcome stay there. `subagent_rounds` links a round to its caller, including
  that caller's round and call site. A later assignment cannot overwrite an
  edge still needed by a descendant. The live indexes are projections only.
- Creation and explicit continuation check scope, the caller's authority and
  round, the observed target and the live limit in the transaction that admits
  the work. The initial input has a stable identity and a recoverable record
  before execution. An unreadable prompt stays owed, not refused. An
  invocation ID identifies one dispatch, not the shell that can issue
  several. An old call with no replay identity cannot be
  retried as though it had one.
- A direct action of the user starts a round without a return address. A
  schedule or an explicit wake that may continue an ended member follows the
  existing wake policy. The session asks for admission before execution;
  seeing a busy tree is not a request. A rejected or repeated input creates
  no new assignment. An addition addressed to a running round is refused if
  that round ends before it arrives, not reinterpreted as a new assignment.
- A member waits only for work it started in this round and for the reports
  still on their way to it. Every waiting edge goes from an existing round to
  a newly accepted one. No ordering by time, number or row order is needed.
  A top-level conversation still waits for its private tree, not the pool.

### Closing a round

The session saves the input and the end it reached. Read the output of this
round on that path, not the last answer of whichever round lives there now.
An admission and a close of the same member are ordered. Recheck the round,
its unsettled work and its saved end before committing. A stop can end a
round without waiting for its children or a device to come online.

```text
working -> closed + report owed -> accepted input -> processed input
                 control DB       conversation DB
```

One control transaction closes the named round at most once and records the
report under `CompletionId(child, round)` in `pending_wakes`, or closes it
without a report when the agreement says so. For a batch, decide all the
ends before resolving any address. A switch invalidates affected assignments
in the transaction that changes the scope. A late stop or a late result
cannot end the next round. No call to a recipient, device or model runs in a
transaction or while holding the sending member's gate.

The report keeps its address, the receiving round when there is one, the
call site and the text it must deliver. Carry attachments into that
conversation only after checking the dispatch on its current branch. Hold
that branch through acceptance and keep the final message before offering
it. Verify the address again at admission. A saved queue entry proves receipt; restore
that entry instead of offering a second copy. Keep the report until the
input is a saved transcript block, even for a top-level conversation that
nothing else would open on restart. Then forget the report and check the
receiver again. Deleting the worker also releases a caller waiting for the
work or its report. Neither check starts inference on its own. Failures to
read or save keep the obligation for another check, with backoff and a check
at startup. An invalidated target ends delivery with a reason. This says
nothing about exactly-once execution of a device command or a model call.

### Recovery and compatibility

- A clean shutdown preserves the same round and its return address. Without
  a shutdown mark, check the saved end, outstanding reports and commands
  before deciding what can finish. Do not retry an interrupted inference
  merely because the backend started. An unreadable database is not proof
  of an abandoned round. If a stop committed before the session saved its
  cancellation, discard the stopped input before restoring or reusing the
  member. A command or a watch from an earlier round cannot hold the next
  round open. Prefer the device job's recorded round to its start time.
- The control migration preserves numbers, outcomes, usage and job records.
  Convert provable links only. The previous format could not distinguish a
  direct reopening from a delegated one by the last caller alone. Retain
  ambiguous work for inspection without inventing a recipient, and identify
  it in the log. Preserve existing pending messages and their keys; do not
  manufacture reports for closed history. Legacy tree extraction supplies
  the links it knows. An upgrade should let ambiguous live work drain first.
- A project member with a workflow and more than one round may have changed
  hands in a pool. The previous format recorded no history of pool switches.
  Neither the last caller nor the private root proves the immediate private
  parent. Keep the old link for inspection, not as permission to continue or
  abort that member. This can deny a former parent even in a project that
  never actually used a pool. It does not erase the conversation.
- A page sends the observed round when stopping one member. Older pages can
  omit it: the server binds the first observation it can make, not an earlier
  click it cannot see. No runner upgrade is required. Existing `agent:N`
  links, profiles, attachment numbers and the two kinds of wakes still work.

## Spike

A local runner and scripted model varied the order of stopping, borrowing,
answering and restarting. The late report caused an extra inference. Reversing
who borrowed whom made two completed turns wait through a restart. In both
private and pool mode, a direct answer reached a previous caller only after
restart. Reversing the insertion order of two abandoned members changed who
received the abort. Rejecting a report insert and preventing immediate
delivery lost a completed answer. These checks distinguish the assignment,
the receiving round and the receipt; a lock on the conversation alone cannot.

## Prior art

- Temporal 1.12 keeps the parent execution and initiating event when it
  [hands off a child result](https://github.com/temporalio/temporal/blob/v1.12.0/service/history/transferQueueActiveTaskExecutor.go#L263-L335),
  [checks the outstanding child](https://github.com/temporalio/temporal/blob/v1.12.0/service/history/historyEngine.go#L2003-L2036)
  and [writes transfer tasks with state](https://github.com/temporalio/temporal/blob/v1.12.0/common/persistence/sql/execution_util.go#L43-L104).
  Here the pool can skip a stopped caller before handoff, and a conversation
  can take unrelated assignments without becoming a new conversation.
- Kubernetes 1.23's [work queue](https://github.com/kubernetes/kubernetes/blob/v1.23.0/staging/src/k8s.io/client-go/util/workqueue/queue.go#L111-L181)
  remembers a change that arrives during processing. Only requests to check
  again can coalesce here, never the messages themselves.

## Alternatives

- **Store the caller's current round only.** That rules out the translator
  but cannot find the guide once the writer has been reused.
- **Retain every execution tree or copy the entire chain on every dispatch.**
  Both make the cost of an outstanding result depend on unrelated history.
- **Send first or infer missing reports from closed rounds.** Neither tells
  an acknowledged report from a silent close after a crash.
- **Make all wakes reopen the recipient.** A completion then undoes Stop.
  Forbid all reopenings instead and a schedule can no longer do its job.

## Open questions

None.
