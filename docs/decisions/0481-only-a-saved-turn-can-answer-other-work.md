---
status: accepted
---

# Only a saved turn can answer other work

Supersedes: 0336 (A conversation hears when another one finishes), the
use of a live session's last answer to settle a wake or fire a schedule.

## Problem

A writer answers “The total is $12.” The page shows it, but the disk
refuses the save. A reviewer already acts on $12. After a restart the
writer has no such answer. Even with a healthy disk, switching back to an
older draft can send that draft to the reviewer as a new answer.

## Decision

Keep showing the stream. Stop still answers as soon as the session handles
it. Neither the page nor a waiting conversation has to finish anything for
Stop to return. A conversation that needs an answer gets the one the
session saved, not whatever the page shows when it looks.

```text
execution -> terminal block ID -----> rest after the work it waits for
                 |                                |
                 +--> saved path <----------------+
                          |
                    saved turn
                     /   |   \
             schedule   wake   assignment (also checks its input and jobs)
```

-   An execution supplies the `BlockId` of the response, in-turn error or
    stop it wrote. `AgentSession::take_execution_end` takes the last one
    since the previous rest. Rest groups successive turns while commands
    and private children finish. It creates no result. Loading a tree,
    selecting a version, clearing context and recording an interruption
    create none either. Returning an unanswered draft doesn't erase the
    preceding execution's end. Judge which replies an ACP client saw at
    rest, independently of delivery. That check needs request and block
    IDs, not a second copy of an answer in the session.
-   Look up that block on the saved path, with its outcome, text and
    error, in one read. A later answer cannot stand in for it. Readers
    that need an input check it in that read. An assignment still checks
    its own lower bound and outstanding jobs. A schedule run follows the
    turn its message opened or joined, including a continuation marked
    `resume`, not the next independent turn or the next rest. An empty
    answer has a terminal block; an unfinished turn does not.
-   Retry a failed save without repeating the execution. A requested wake
    keeps its original message key. Bind it to the qualifying end, then
    save the notice before sending it. Only the saved notice can be
    retried. Keep it while the sender has it only in the queue. At
    startup, check outstanding requests, not every conversation's
    history. With no binding, stop at the next independent question. A
    later answer doesn't settle an interrupted request. If recovery finds
    the bound end edited away, tell the sender the work changed instead
    of waiting for that version to return. Deletion tells a waiting
    sender about the deletion if no saved notice qualifies.
    This doesn't change who receives a requested wake or whether it can
    reopen a conversation.
-   A `--when-done` subscription accepts one occurrence in the control
    database. Keep its schedule and activation time, source, terminal
    block, time of rest and run ID, not a copy of the transcript. The
    occurrence survives a failed first insert into `schedule_runs`. Use
    the same run and input on recovery. Give an accepted occurrence the
    usual device reconnection window after a crash. Recheck the
    subscription, its daily limit and the saved path. A receipt for the
    input on any branch rules out sending it again. A storage failure
    opening the target is not a refused request. Before judging an input,
    wait for the session to take back its saved queue. Only the selected
    path supplies the result. A new subscription or one turned back
    on does not inherit an earlier occurrence. Do not replay turns that
    ended while the backend was down or before acceptance.
-   Only the transaction that moves a run out of `running` publishes its
    end. It preserves a notification made meanwhile. A failed write
    leaves work to retry, not a success to announce. Retry transient
    failures with backoff until shutdown. Recovery starts with outstanding
    requests, occurrences and running runs. It never asks a model to
    reconstruct a missing answer.

Only the control schema changes. Old wakes and runs retain their keys;
there are no pending subscription occurrences to infer from old answers.
Conversation databases, runners, pages and messages keep their formats.
The two databases do not commit together. A crash before the first
control record for a subscription occurrence can lose it. A saved turn
alone doesn't say the conversation ever reached rest with an active
subscriber. This is not an exactly-once guarantee for external effects.

## Spike

With an isolated backend, runner, scripted model and SQLite write
failures, a subscriber and a requested wake both received unsaved text.
Refusing the notice write still let the notice go. Refusing the first run
insert lost a trigger across restart. Refusing the subscriber's answer
save still left the run done. On an ordinary run two updates and two log
entries reported one end. A version switch with no new model call fired a
subscription. These were controlled experiments, not production counts.

## Prior art

Kubernetes [names a Job from the scheduled occurrence][job] so that a
controller interrupted between creation and recording progress can
recognize it. Its [work queue][queue] combines repeated requests to check
one object without losing a change during a check. Here the source is an
execution, not a clock. Checks can be combined; two accepted occurrences
cannot. Reuse the existing terminal, run and input identities instead of
adding a global sequence or a queue of transcript copies.

[job]: https://github.com/kubernetes/kubernetes/blob/v1.23.0/pkg/controller/cronjob/cronjob_controllerv2.go#L528-L628
[queue]: https://github.com/kubernetes/kubernetes/blob/v1.23.0/staging/src/k8s.io/client-go/util/workqueue/queue.go#L111-L184

## Alternatives

-   **Compare the visible answer before and after work.** A version
    switch changes it. A failed save doesn't.
-   **Wait for delivery in the worker.** One offline recipient could stop
    the writer from accepting the next question.
-   **Scan for the last saved answer on startup.** That would fire
    subscriptions that never saw the work and repeat old deliveries.

## Open questions

None for this change.
