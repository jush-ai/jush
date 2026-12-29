---
status: accepted
---

# Stop confirms the save separately

Supersedes: none. Stop still answers before the closing save, as in 0509.

## Problem

A scheduled inventory check is queued on disk. The session takes it but
can't save the start of the check. Alex presses Stop. The turn stops, but
that change can't be saved either. The server restarts and runs the check
for the first time. The page got the same answer it would have received if
nothing were left to run.

## Decision

Keep Stop immediate. Give back an unanswered message as soon as the
session stops it. Confirm the save separately. If the page can't confirm
it, tell the person who stopped the work that it may run after a restart.
Don't suggest pressing Stop again. That would stop the next thing.

```text
page                     conversation                session
  | abort(saveId)             |                         |
  |-------------------------->| stop one thing          |
  |                           |------------------------>|
  |<-- abort_result ----------|<-- handled, draft? -----|
  |                           | join the save order     |
  |<-- abort_save ------------|<-- saved or unknown ----|
```

- `opened` advertises `confirmsStops`. A page on a server without it
  sends the old `abort`. An old page ignores the new field. Neither gets
  a new frame. The runner and stored data don't change.
- `abort` may include a `saveId` chosen by the client. It's a correlation
  ID on one connection, not a key for resending Stop. One `abort_result`
  or one refusal answers each Stop in order. A session error isn't an
  answer. Nothing stopped or a refusal means no save to confirm.
- For a stop with a target and an ID, only the requesting connection gets
  `abort_save { saveId, confirmed }`. The session numbers stops when it
  records them, including removals from the queue. A checkpoint covers
  exactly the stops recorded when the session prepared it. Only a
  successful write or a clean checkpoint advances the saved count. These
  counts live only in the session, not on disk or on the wire.
- The session gives the caller a `StopSave` for that position. Check it
  outside the frame handler's gates. A late check of an already saved
  stop does no work. Otherwise join the same session's save order. If
  the closing write failed, the changes are still due. Try to save them
  once. Don't wait for the session to go idle or the next turn to finish.
- Until its first block replaces it, a message starting a turn stays
  first in the checkpoint's queue, as a scheduled message already did.
  A save while the next message waits for admission mustn't turn it
  into an interrupted turn with no message to recover.
- The client returns the result with `saveConfirmed: Promise<boolean> |
  null`. No separate check means `null`. A failed check or a connection
  lost before confirmation means `false`, not proof that the write failed.
  A later save can still succeed. Neither answer promises to stop running
  device commands or cancel future occurrences of a schedule.

## Spike

With the conversation database refusing the opening and closing writes,
restarting after the stop ran the scheduled check once. Letting the stop
commit first yielded zero runs. Holding a write lock returned the draft
before the lock was released.

With a controlled store, requesting a flush after the first answer waited
for the closing write and wrote nothing extra when it succeeded. A refused
closing write cost one more attempt. Restoring the checkpoint ran the
check only when that attempt failed too.

With a second message waiting to open, the first stop's late flush
replaced a saved queue with an empty one. Restoring that checkpoint ran
the second message zero times instead of once. Refusing the extra write
misreported the first stop. A timer alone could lose the second message
the same way. Checking a stop and preserving the next input need both
rules: the check can still have a failed write to retry.

Delivering an unrelated save error before the draft rejected the client's
wait. Refusing the first of two stops rejected both. Both trials drove the
client with a scripted transport.

## Prior art

[PostgreSQL's cancellation request][postgres] doesn't report the query's
outcome. The client still reads the result. [VS Code][vscode] shares a
pending save of the same version and marks the file clean only if the
version still matches. Here the first answer already means the work
stopped. The second needs the session's save order, not a transcript
revision: a queue removal need not change the transcript.

[postgres]: https://github.com/postgres/postgres/blob/REL_14_1/src/interfaces/libpq/fe-connect.c#L4413-L4504
[vscode]: https://github.com/microsoft/vscode/blob/1.63.2/src/vs/workbench/services/textfile/common/textFileEditorModel.ts#L724-L917

## Alternatives

Waiting for the closing write before answering would hold the draft and
later requests behind a busy disk. Treating the first answer as durable
would leave a queued task free to run after a crash without warning.

## Open questions

None for this change.
