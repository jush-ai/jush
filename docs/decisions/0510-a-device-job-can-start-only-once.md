---
status: accepted
---

# A device job can start only once

## Problem

Alex asks a laptop to append a line to a file. The laptop is offline.
When it returns, the backend sends the command even though it couldn't
save that it sent it. The laptop writes the line. After both machines
restart, the backend sends the same command again. The new runner has no
record of the first write. The file now has two lines.

The reverse can happen at exit. The runner gives the backend the output
and exit code. The backend can't save the result but tells the model and
releases the runner's copy. After a restart the command looks lost.

## Decision

Wait for an offline primary device as before. A disconnect is not an exit.
An accepted Stop survives a backend restart. It asks for a stop, not for a
particular exit code. If the script had already exited, keep its exit
code instead of calling it stopped. A command that might have run never
starts over to find out what happened. If the device lost it, report the
loss.

```text
    waiting -- Stop --> cancelled (never sent) ------+
       |                                            |
       | consume permission                         v
       v                       device end      save result --> release
      sent ------------------------+----------------^           device
       |                           |                |
       +---- Stop --> stopping ----+                v
                                         hand off any report
                                                    |
                                                    v
                                              remove index entry
```

-   The device owns execution. The control database owns permission to
    start and the request to stop. The conversation owns the command,
    its readers' positions and its result. An assignment uses the same
    job evidence as any other caller. No session, schedule or assignment
    can issue another start to recover an answer.
-   Replace `running_jobs.sent` and `running_commands.unsent` with one
    `JobDispatch` in the job index: `Waiting { cwd, viewable }`, `Sent`,
    `Cancelled` or `Stopping`. Keep the script only with the command.
    Register the job by device and assignment, then save the command
    and its number on the executing call in one transaction. Use the
    call's block ID. A model can reuse a call ID on its next request.
    Refuse the start if either write fails. Only the caller that changes
    `Waiting` to `Sent` can send the job. Do that before sending, not on
    receipt. Check cancellation again after the write. Never recreate a
    missing permission. A crash between consuming it and sending can lose
    the command. Losing it is safer than repeating its effects.
-   Stop consumes a waiting permission or asks to stop a sent job.
    Acknowledge Stop for a command or a turn only after each affected
    command has a recorded stop or has ended. Take up a sent job by its
    existing ID, even when stopping. The runner reports its end or its
    loss. Letting go on shutdown isn't Stop. In either case, wait for
    registration to name the command, not for it to finish. Retry a
    send only when the same live runner proves it never got a start,
    with no pipes and no stop pending.
-   A runner can report an exit before the conversation opens. Keep that
    exit through reconnects, even while catching up on output. If the
    runner loses its copy, say how many bytes are missing. End device
    admission at exit. A late claim can name the owner of an execution
    context the runner still holds, never reopen one the runner ended.
    Stop a job a returning device still runs after losing the assignment
    to run it, even if the conversation hasn't saved the loss yet.
-   Save the end in place of the running command in one conversation
    transaction. Don't release the device's copy or publish a terminal
    result before that commit. Retry the write, not the command, the
    file edits or the attachments. A failed blob write still has an
    explicit missing-output reason. Retry a failed restore without
    waiting for another connection or a page. Release the file gate
    between attempts and leave recoverable work on shutdown.
-   A saved result proves the job ended. Keep the index entry while the
    saved call awaits a result, the session watches the command, or a
    saved report still needs to wake it. A returning runner can then
    reopen the session without a page. A command can
    finish before its call returns or during the next model response.
    Restore its report, not the interrupted response. Retry a failed
    result read rather than reporting empty output. Save the report
    before the model reads it, whether it starts a turn or joins one.
    Don't wake a new assignment for a previous one's result. Remove the
    entry after handoff. On shutdown check once more after the sessions'
    final saves. Neither the report nor cleanup holds the device.
-   Check indexed jobs, not all transcripts. An unreadable database isn't
    an empty one. An old job can have neither a command nor a result. If
    it might have run, wait for device evidence. Commit index removal
    before discarding that evidence or closing the assignment.
-   Deleting a conversation waits for device work to end, not for a
    result the user is deleting to become writable. Keep the owner until
    the deletion commits. A refused deletion can still save the result.
    Only a committed deletion can discard it instead of saving it.

No page, runner or shell protocol changes. A job from an older database
can still be followed by ID. Neither old marker proves a start is safe:
even **both** saying it was waiting can mean it ran. Don't grant another
start on upgrade. A genuinely unsent old command the runner can't account
for is lost and must be requested again. New waiting commands survive a
restart. This is not an exactly-once guarantee for a program's external
operations, or for a new command that asks to run the same script.

## Spike

With a real backend, runner, independent shell and scripted model, a
normal reconnect, a backend restart and a runner restart each left one
line. Refusing either write on the way out of the offline wait, then
killing the backend, runner and shell, left two. Keeping the original
runner instead caught the second start. Refusing the result insert let
the model see exit code 7 but left a lost command after restart. Refusing
index deletion left a completed job indexed. Restarting after the page
showed a stop while offline let the script finish normally. An exclusive
lock during restore left a confirmed exit uncollected after the lock
cleared. Refusing the stop write and restarting after a turn's Stop
acknowledgment let a waiting command run. Killing the backend after it
saved a background result but before it saved the report left the agent
waiting until someone opened the page. This also happened during the
next model response, both before and after a scheduled save queued the
report. A shutdown during registration left a command with no call to
report to. Disconnecting during output recovery could block deletion or
lose an exit code the runner had already given. These were fault
injections, not production incidents.

## Prior art

[containerd reconnects][shim] to the existing shim from its saved
bootstrap parameters. Jenkins [publishes the exit code][exit] by renaming
a file and [resumes observation][resume] of the existing task; its
[polling path][collect] collects the output before cleanup. Jush already
has independent shells. Keep them and the runner's reconnect protocol.
Unlike a shared workspace, a paired device can be unreachable when Stop
arrives. Keep that request with the backend's permission to send.

[shim]: https://github.com/containerd/containerd/blob/v2.0.0/core/runtime/v2/shim.go#L69-L113
[exit]: https://github.com/jenkinsci/durable-task-plugin/blob/durable-task-1.39/src/main/java/org/jenkinsci/plugins/durabletask/BourneShellScript.java#L230-L251
[resume]: https://github.com/jenkinsci/workflow-durable-task-step-plugin/blob/workflow-durable-task-step-2.40/src/main/java/org/jenkinsci/plugins/workflow/steps/durable_task/DurableTaskStep.java#L671-L681
[collect]: https://github.com/jenkinsci/workflow-durable-task-step-plugin/blob/workflow-durable-task-step-2.40/src/main/java/org/jenkinsci/plugins/workflow/steps/durable_task/DurableTaskStep.java#L591-L614

## Alternatives

-   **Trust the runner to reject duplicate starts.** A new process can't
    remember a job whose shell and records are gone.
-   **Retry until a start is acknowledged.** A lost acknowledgment says
    nothing about what the script did. The two databases and the device
    don't share a transaction.
-   **Add a second job queue.** The job index already identifies each
    outstanding command. Another queue needs the same reconciliation.

## Open questions

None.
