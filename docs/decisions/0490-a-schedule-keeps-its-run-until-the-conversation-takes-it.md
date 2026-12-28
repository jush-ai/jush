---
status: accepted
---

# A schedule keeps its run until the conversation takes it

Supersedes: [0083](0083-a-conversation-has-schedules.md), when to delete
an appointment, and [0481](0481-only-a-saved-turn-can-answer-other-work.md),
where a subscription keeps an occurrence after it starts a run.

## Problem

Two tasks are due at 9 AM. Recording the first succeeds. Recording the
second fails. The scheduler sees that it already ran at 9 and never tries
again. Even the first task can disappear: a restart before the conversation
saves its message makes it look as though someone withdrew the message.

The opposite mistake is possible too. Alex withdraws a waiting message.
The conversation saves the removal, but the scheduler can't save the
acknowledgment. After a restart it sends the message again.

## Decision

Keep three things distinct: the schedule Alex can edit, a run it started,
and the turn that took the run's message. Editing tomorrow's appointment
while today's runs leaves tomorrow's in place. Running a schedule now
still works while it's paused. Report success only after recording the run.

```text
                 control database                 conversation database
             +----------------------+            +---------------------+
trigger ---->| run with input       |---same ID->| queue, then a block |
             |                      |            | or a withdrawal     |
             | run without input    |<--receipt--|                     |
             | result of this run   |<-----------| turn on saved path  |
             +----------------------+            +---------------------+
```

### Accept a trigger

The scheduler decides what's due. A trigger supplies an occurrence, not a
way to wake an agent. The control database checks the schedule and records
its runs and what they consumed in one transaction:

-   A clock advances once for the whole set of due tasks. Keep the latest
    missed time per task, as before. Retry a failed write without blocking
    another schedule.
-   A watch advances its comparison output with the run. Retry the save,
    not the command. A first or unchanged sample still starts no run.
-   A URL accepts each delivery ID once during its existing retention
    period. A burst claims the waiting calls for one run. Check all running
    runs, not a page of history, and check the day's limit when the burst
    starts too. Keep the bodies on the calls, not in a second copy.
-   A subscription still accepts the saved source end before registration.
    Register accepted ends in order, so a later end can't claim the day's
    last run while an earlier one waits for storage. Transfer the reference,
    not the answer, to the run at registration.
    A requested reply to a message is still a separate request, not a
    subscription or a schedule run.

Discard unclaimed calls in the transaction that pauses, replaces or holds
an active trigger. A delayed cleanup must not discard a call that came
after a restore. Check the URL secret, not the name or the last edit, at
acceptance. Reapply an edit to the current task list on a conflict.

A watch that starts over records a new baseline. Check the activation
before starting the command, not only before recording its result. A
stopped agent or an archived conversation doesn't accumulate missed
triggers.

### Hand off the run

A running row with a `RunInput` owes a message. Keep the schedule's
activation, name and notification choice, and the prepared text or the
prompt and references needed to finish it. The run ID names its input.
One schedule delivers in time order, breaking ties in task order. Other
schedules don't wait for it. After a crash, give the first batch due and
work already registered the same device reconnection window. A busy turn
takes the message at its next step as before, unless an earlier message
from that schedule is queued for a later turn. In that case, queue behind it.

After a restart, look for a saved receipt **before** starting work. A
queued message, a block on any branch or a saved withdrawal rules out
sending it again. Save a withdrawal's input ID with the checkpoint that
removes the message, not its contents. With a receipt, release the input
and any claimed bodies. Without one, retry the same input if it still
applies. Never resend a model request to reconstruct an answer.

Only the selected path supplies a result. Check saved work without opening
an archived conversation for execution. A pending input that still needs
an active session can resume in that session. Ending a run and deleting a
spent appointment are one conditional write. Only the appointment that
fired, not a new time or a manual run, can spend it. If another run of
that schedule is still outstanding, delete it with the last settlement.
Otherwise deletion could take back a manual run already promised.

Migrate the control and conversation databases. Keep earlier subscriptions
and running rows. Don't invent a missing input for a legacy run. Pages,
runner messages and the schedule commands keep their formats.

There is no transaction across the two databases. A crash before the first
save can still lose an observation or an unsaved withdrawal. A later
watch check can find a different value. Saving an input doesn't promise
that a device command, a file write or a model request executes exactly once.

## Spike

With a real backend and runner and a scripted model, refusing one insert
lost one of two due tasks. The same fault consumed a watch change and two
accepted URL calls. Killing the backend after registration lost a message
if the queue wasn't saved. With a saved queue the message arrived once.
Refusing the acknowledgment and withdrawing a subscription's queued
message reproduced the opposite failure. Changing a one-time schedule
from its own run lost the new appointment. An archived conversation with
a saved answer left its run open across a restart.

## Prior art

[Quartz][quartz] records a firing and advances the trigger together. At
completion it checks whether a job rescheduled itself. Here the clock
covers several tasks, so they advance it together. The [Kubernetes
CronJob controller][cron] uses a name derived from the scheduled time to
recognize an existing job after a crash. Here several tasks can share a
time. Keep the ID we recorded, not a name derived from the clock.
[RabbitMQ][rabbit] keeps a delivered message until acknowledgment. Our
receiver can also withdraw a waiting message or switch versions, so proof
of receipt and proof of an answer are different reads.

[quartz]: https://github.com/quartz-scheduler/quartz/blob/3533e4063644c0436ac5e873a75b647703aea6dd/quartz-core/src/main/java/org/quartz/impl/jdbcjobstore/JobStoreSupport.java#L3022-L3141
[cron]: https://github.com/kubernetes/kubernetes/blob/ab69524f795c42094a6630298ff53f3c3ebab7f4/pkg/controller/cronjob/cronjob_controllerv2.go#L576-L611
[rabbit]: https://github.com/rabbitmq/rabbitmq-server/blob/44036a2da3580b7c4f93cb2beb41ec41c0d9b78a/deps/rabbit/src/rabbit_variable_queue.erl#L675-L725

## Alternatives

-   Retry every running row without an answer. This repeats messages a
    user removed and work on another branch.
-   Keep a separate job queue. The run already names the work and its
    input. Another queue would need a second handoff to that same run.

## Open questions

None.
