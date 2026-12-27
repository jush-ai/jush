---
status: accepted
---

# Delegation controls one assignment at a time

## Problem

A writer asks a researcher for a date. The writer stops. A different
conversation borrows the writer to translate a menu. The researcher's
report must not reach the translation. A retry of a message to the writer
must not start a translation, either.

0477 identifies the assignments and records the report's address. But a
caller can still offer a prompt without taking the right member's turn
or decide for itself when a device job ended. Even a direct question to
the writer writes back a copy of its settings. A profile change made
since the read can disappear.

## Decision

Keep the contract of 0477. Change who can make each decision.

```text
command or accepted input -> delegation -> one target -> session
                                 |               |
                          control transaction    saved path and job evidence
                                 |
                          addressed report -> receiving target -> saved input
```

-   Put the rules for taking another assignment, stopping and addressing
    the first report in `delegation::policy`, next to the durable types.
    They take facts, not a connection, a shard or a clock. A command can
    check permission early. The control transaction checks it on current
    facts, ends the whole batch, then follows original callers and records
    the address before committing. A retry reads that address, never the
    rule for choosing it.
-   A pool is one project and one workflow. At admission, check the
    command's scope against both ends, even when two projects use the
    same workflow. A member belongs to its home project, not the directory
    where it executes a command. Private messages stay in their tree;
    sending to the caller follows the original assignment.
-   Only `Opening::Dispatch` carries new settings. A direct question or
    wake starts a round without writing the member's profile or model.
    A profile refresh can update only the running assignment it read.
    A pool switch can reclassify a surviving assignment in the live index,
    never register it again from an earlier list.
-   A user can stop a batch. A command stops one named assignment per
    receipt, even when the command line lists several. Both include private
    descendants outside a pool. Only a user stop reports the named stops.
-   A project merge and a workflow switch each select their own batch
    and withdraw wakes silently. A merge checks the current pools and live
    assignments together, including private descendants of displaced work.
    A switch already knows the whole batch. Expanding it could stop a
    worker the new workflow kept. Neither takes a list of earlier guesses.
-   The shard supplies the session operations and the effects of committed
    changes. Delegation owns admission, retries and recovery. Only a
    `Target` holding the turn for one conversation can offer its prompt,
    append to its current assignment or accept a report. The session
    requires a target for either kind of assignment message. An append cannot
    become a dispatch. Waiting to enter an accepted turn stays cancellable;
    once submitted, a write and its effects outlive the requesting call.
-   A stop commits before it waits for a session. Handing off a report
    never waits for the recipient while holding the sender's turn. The
    recipient releases its turn before waiting for its session to save
    the input. Otherwise that session could wait for the same turn.
-   Device access reconciles the job index with the saved commands and
    device replies, even on a restart that must keep the assignment for a
    pending report. If no saved command claims a job after reconnection,
    its end requests another check. Delegation sees whether all jobs have
    settled and what the same read proves about the answer. Neither an
    unconfirmed job nor a failed read proves rest.
-   Keep the existing queue, database and wire formats. Derive each
    message's kind from the same fields on arrival and restore. A schedule
    keeps its mark and a retry keeps its reason. Delegation needs to know
    whether the input can open a round, not which kind of wake it was.
    This does not change when subscriptions or requested wakes observe a
    reply. Older pages, runners and data need no change.

## Spike

In a temporary control database, both a direct question and a wake
replaced a newer context limit with the one they had read. Live and
restored queues with and without a cached message kind gave the same
wake decisions, including a report followed by an explicit message.

## Prior art

Temporal [identifies the parent execution and releases the child before
calling it](https://github.com/temporalio/temporal/blob/v1.12.0/service/history/transferQueueActiveTaskExecutor.go#L263-L335).
The [parent checks the pending child](https://github.com/temporalio/temporal/blob/v1.12.0/service/history/historyEngine.go#L2003-L2036).
Jush has one control transaction for the two assignments, but the
recipient's input is in a separate database. A saved receipt, not the
return from an in-memory call, ends the handoff.

Rust's [mutex guard](https://github.com/rust-lang/rust/blob/1.57.0/library/std/src/sync/mutex.rs#L164-L197)
ties access to possession of the guard. Jush uses an asynchronous permit
keyed by conversation, not a blocking mutex on a shard thread.

## Alternatives

-   Choose the caller outside the transaction. A stop or a loan could
    change the answer before the write.
-   Serialize the whole project. One blocked recipient would keep an
    unrelated member from accepting work or acknowledging a stop.
-   Add a service or a new store for delegation. Neither is needed to
    separate decisions from effects. Another store would add a handoff
    at the very point where the changes must commit together.

## Open questions

None.
