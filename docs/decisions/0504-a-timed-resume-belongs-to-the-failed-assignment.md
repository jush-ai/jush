---
status: accepted
---

# A timed resume belongs to the failed assignment

Supersedes, in part: 0494 (A requested reply cannot restart stopped or
reassigned work), where only a requested reply can continue closed work
without retiring its other requests, and 0501 (Model requests start with a
turn opening), where a timed resume rewrites history before admission.

## Problem

A writer asks two printers for quotes. Its provider refuses a request until
noon. The writer reports the failure, and the first quote arrives. Alex has
turned on automatic resume. At noon, the writer reads that quote and reports
back. The second printer finishes, but the writer never hears from it.
Resuming the writer counted as giving it a different job.

There's a second cost. If the project changes workflows during the wait,
the writer can lose the error from its current history before it learns
that it can't resume.

## Decision

A retry time gives Jush a chance to continue the **same work**, not the
right to start new work. It doesn't reserve a member. The failure can be
reported and the member borrowed in the meantime.

| At the retry time | What the member does |
| --- | --- |
| Still working on that round, for example waiting for a child | Continues in that round. |
| Already reported the failure, still on that assignment | Opens a new round to report the new result. Keeps the original caller and outstanding requests. |
| Stopped, reassigned, or no longer eligible | Doesn't resume or rewrite history. |

The second round doesn't replace the first report. A direct conversation
still has no caller. A loan can't turn into a report to the private parent
instead. The usual report rules still apply at close and delivery. An
answer already taken remains part of the shared history. A reply not yet
taken still needs its own address check.

This doesn't change when a failure passes, when a timer runs, what the
preference means, or what a user-initiated Resume, a restart, or an
unrelated wake does. There is no new control or waiting service.

### Ownership

```rust
enum TurnAdmission {
    Local,
    Assignment(ReplyAddress),
}

struct AssignmentProgress {
    address: ReplyAddress,
    first: TurnId,
    step: AssignmentStep,
}

enum AssignmentStep {
    Request,
    End(BlockId),
    QueueAfterRetry(BlockId),
}
```

- Delegation returns the round and reply generation it admitted. The
  session remembers the first turn that requested the model in that
  round, or wrote an end before it could ask. A turn can write text and
  yield to Send Now without writing an end. Its text still belongs in
  the report. Only an exact match on a saved error can authorize a timed
  resume. Use the address from admission, not a lookup at failure or at
  noon.
  A stop can invalidate replies without closing a round. Another reply
  can open a later round without changing the generation.
- A timer names the failure, not a turn source or an assignment. The
  session checks its idle state and the last failure. Its opening asks
  delegation to admit the saved address **before** unwinding the failure.
  A local opening can't admit a member's failure. Don't hold the session's
  save order while waiting for delegation, or the member while waiting
  for the provider.
- Check the exact round and generation, the outcome, the member's scope,
  and the original caller. Apply the same scope check as for a dispatch
  to both ends, without requiring the old shell job to be running.
  An archived or deleted caller, or a borrower now in a different pool,
  can't authorize the round. Don't substitute a different caller.
  Check again in the transaction that opens a round. Keep the generation
  and the original caller's round and call site. Give the new report its
  own completion ID. No pending reply is readdressed.
- Reopening commits admission. As for a dispatch, a subsequent failure
  to refresh commands leaves the refresh incomplete, not the admission.
  Record the failure for the existing command refresh mechanism.
- Saving mail during admission doesn't mean the turn started. Only the
  rewrite records the timed resume as running. Once a member has been
  admitted, the rewrite is an opening save. On refusal, retry that save,
  not admission or inference. Release the save order between attempts.
  Stop can interrupt the backoff, not a write in progress.
- A resume that runs again from the original input can reuse its turn
  ID. If the process dies between admission and the save, the old error
  isn't the new round's result. Exclude it by its recorded round.
- A queue saved while the timer waits for admission or a rewrite has
  already passed this failure's deadline. Keep that fact with the exact
  error in the checkpoint. Check the restored inbox against the current
  assignment before letting the old failure take anything. A matching
  queue needn't win a race with a new deadline lookup. This restores
  neither the timer nor permission to run. A reply still needs its own
  check and an expired reply can't release unrelated work.
- If the planned opening never reached storage, use the first turn that
  actually ran in the round.
  Require a match on both the round and the exact saved end. Keep the
  usual path check: an opening edited away isn't a missing opening.
  Without new work the usual interruption rules apply. This doesn't
  promise exactly one model request.

Older checkpoints lack this optional proof. Don't infer it, even if the
member hasn't changed numbers. Leave the failure for the user. A fork
copies no assignment. Top-level conversations need no assignment proof.
No page, runner, or control database schema changes.

## Spike

In an isolated backend, a provider refusal with a retry time followed by
a timed resume retired the second request in both a private tree and a
project pool. Without automatic resume, the second quote arrived. Switching
the pool's workflow prevented inference but removed the error from the
active path. Refusing the insert of the next round had the same effect.

Using the member's latest address as if it belonged to a requested reply
passed the two-quote example. Changing just the generation or just the
round in a test database exposed the mistake: both let the old failure
start work. In a separate trial, continuing directly from saved input
produced an answer without a second report.

Killing the process just after admission interrupted the new round.
Removing the proof in a test database made it report the old failure
again. Saving incoming mail while admission waited, then killing the
process, added a spurious interruption to the original error when the
mail save also marked the turn as running.

Refusing the rewrite after opening the round and treating the write as
an ordinary manual resume ended the round as stopped. The second quote
was lost even though the writer had made no new request. That's why the
member needs the usual opening save retry here, too. With two refusals,
mail could still commit between attempts. Restoring writes let the
writer read both quotes without opening the assignment twice.

Killing the process during backoff left a saved quote, an ordinary
message, or a user question to run after restart. Each got an answer,
but looking only for the timer's unsaved opening reported a stop. With
no pending input, there was no answer and reporting interruption was
correct.

Delaying the deadline lookup on restart made the old error take the
saved mail without a request. A user question still got an answer. In
another run, Send Now after the first saved text gave the caller only
the second answer. Both texts stayed on the member's path.

Moving the borrower to another project before the deadline let it start
the original project's member and receive a second report. It didn't
matter whether the new project used a workflow of the same name. The
same happened when the move came between the read and the transaction.
Refusing a command refresh just after commit instead reported a stop and
withdrew the second quote, even though the second printer answered.

## Prior art

[Temporal checks an activity retry](https://github.com/temporalio/temporal/blob/v1.10.0/service/history/timerQueueActiveTaskExecutor.go#L373-L457)
against the workflow run, scheduled activity, attempt, start, and version
before sending it back to the queue.
[Airflow records a reschedule](https://github.com/apache/airflow/blob/2.1.4/airflow/models/taskinstance.py#L1417-L1446)
without consuming a new try and
[checks the latest reschedule](https://github.com/apache/airflow/blob/2.1.4/airflow/ti_deps/deps/ready_to_reschedule.py#L35-L73)
before running again. Jush can already have delivered a failure. It needs
a distinct report for the next result without changing whose work it is.

## Alternatives

- **Keep the round open.** One provider's reset could keep a member and
  its caller waiting for hours.
- **Use a normal wake.** That retires other requests for the same work.
- **Treat the timer as a reply.** A reply can cross rounds of the same
  assignment. An old timer must not claim a later round's failure.

## Open questions

None.
