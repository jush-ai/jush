---
status: accepted
---

# A member's requested reply needs an assignment

## Problem

A writer is waiting to check whether a quote still belongs to its work.
Alex stops the writer. Even after the coordinator retires the request
and removes the quote, the session waits for the read to finish.

The same path interprets a request to save the opening as proof that the
coordinator admitted the turn. If a runtime reports a local turn instead,
the session finishes an empty turn and immediately tries the same quote
again.

## Decision

Keep the return address and intake rules of 0494 and 0495. Make the
runtime say who admitted the turn, not whether to save a message:

```rust
enum TurnAdmission {
    Local,
    Assignment,
}
```

`SessionRuntime::begin_turn` returns `Result<TurnAdmission, String>`.
Only `Assignment` can open a turn for a reply addressed to a member.
If a runtime reports `Local` instead, leave the reply pending and retry
admission with the existing backoff. Check the address on every attempt
and again after admission, before taking the input. A retired address
ends the attempt. Never retry the model to retry admission.

The session decides when an opening needs a save. An assignment still
requires one before inference. So does a schedule, even on a local turn.
A message already saved by a history rewrite needs no second write.

A canceled action doesn't apply a read result, even if both are ready.
Shutdown keeps queued replies for recovery. A member's Stop has already
withdrawn its replies. Neither waits for the read. Dropping a waiter
neither interrupts the database thread nor cancels a coordinator write.

What the stop itself can record is a separate decision. A device hold,
for example, can still have addressed replies. Only then, check the
remaining addresses once at the stop, not against an answer from before
cancellation. Retire stale replies and record eligible ones as before.
If the check fails, leave those replies in the queue with their addresses.
Don't delay the stop for retries or treat a read error as a receipt.

The next action must respect the same rule. An admitted opening still
waiting for its first input keeps its place ahead of later messages,
just as on restart. Only that reply can claim the opening. Losing its
address doesn't release an earlier failure. If a failed turn would take
unchecked replies, check them under the next action's lease first. That
check alone never admits a turn or asks the model.

Don't interrupt the first input save, even while it waits its turn.
An earlier checkpoint can still say the input is queued. Stop can still
interrupt backoff after a refused save. As before, Stop acknowledges the
in-memory record, not the closing save. A crash before a successful save
can lose the stop. There is no change to storage, pages or runners.

## Spike

Holding a runtime read blocked the session's Stop after withdrawal, both
before and after admission, after an answer and while recording a failure.
An independent session completed. A deliberately mismatched runtime
reported local admission four times without advancing a paused clock.
The normal member runtime didn't do that.

When shutdown and a stale result became ready together, applying the
result first removed a queued reply from the final checkpoint. A hold
while a read failed or waited to retry could instead write an unchecked
reply into history. Both experiments used a controlled runtime.

Leaving the reply queued at the stop wasn't enough. After a restart an
older failure could take it at once, or the next queued message could
take it in a different turn. A hold during compaction reproduced the
first problem without a restart. Treating the earlier failure as passed
let an unrelated message start work even after the reply expired.

In a separate experiment, letting Stop skip a queued input save left a
schedule in an idle checkpoint. Restoring a copy taken after the reply to
Stop but before the closing save ran the schedule. With the save in order,
recovery found an interrupted turn instead. Refusing both the opening and
closing writes reproduced the queued case even without changing the code.

## Prior art

[etcd's read waiter][etcd] can leave on cancellation without stopping
the shared read loop. [Go's database package][go] checks cancellation
before committing and then finishes the commit. Here even waiting for
the input save can matter to recovery. Only the obsolete read is safe
to abandon.

[etcd]: https://github.com/etcd-io/etcd/blob/v3.5.1/server/etcdserver/v3_server.go#L867-L887
[go]: https://github.com/golang/go/blob/go1.17.5/src/database/sql/sql.go#L2223-L2256

## Alternatives

- **Treat any successful call as admission.** A local turn proves nothing
  about the assignment that asked for the reply.
- **Cancel every handoff in progress.** This could drop a prepared write
  after the session has handed its changed rows to the store.

## Open questions

None.
