---
status: accepted
---

# Only an unused, saved conversation can be unloaded

## Problem

Alex sees an answer, leaves, and comes back after ten minutes. The disk
refused the answer. The backend unloaded the conversation anyway. Alex's
next message reaches a new session that never saw the answer. When the old
session finally saves, it makes the first answer current again. After a
restart, the second exchange is missing from the selected history.

The same retry can recreate a deleted database or write to a new
conversation with the old ID. Waiting longer doesn't fix either mistake.
The retry belongs to one session, not to whatever has its name today.

## Decision

Keep one live writer until the conversation can be read back. Keep none
once the conversation is gone. Finishing a turn, saving it, and letting go
of the session are different events.

```text
page leaves -> idle window -> still unused and saved? -> stop -> release
                  ^                      |
                  +----- not yet --------+
```

-   The tree owns the idle watch. Keep the ten-minute window. A new
    attachment or work interrupts it, even if both begin and end before
    the watch runs again. At expiry, take the conversation's opening
    turn, check the same tree and its activity, and reserve admission
    without waiting for another user. A failed check leaves the watch
    running. Start disposal before yielding. Closing and opening still
    take the same turn. No second task receives a name to evict later.
    A session still watching a command isn't unused, even if the process
    has exited. The watch retries reading the result for both background
    commands and services. It doesn't need an open page.
-   The session owns the checkpoint. It can release an idle writer only
    if the save order is free and no changes remain. Preparing a save
    takes its rows, so looking at the rows alone can miss a write in
    progress. Once a caller starts a write, the session keeps the save
    order through the result, even if the caller leaves. On failure, put
    the changes back. A caller waiting to retry still uses this session
    but doesn't block another save. Give unsaved changes another chance
    through the existing writer. Don't hold up opening a page for a retry.
    Don't rerun a model, repurpose a busy indicator, or publish an unsaved
    result.
-   Explicit close, committed deletion, and shutdown still stop the
    session. Serialize the last save with all earlier writes. Once the
    writer has closed, no handle can write again. Stop retries waiting
    for that session, including a schedule's, without canceling a write
    in progress. A refused deletion leaves the writer alone. Cancel the
    deleted conversation's pending timers, not those of a later session.
-   The shard admits operations that can use trees across several steps,
    including a creation's first send and a notice's lookup of an older
    message. Drain admission, not the wait for an answer or the next
    retry. The agent server closes both ways to open a tree, with and
    without a page, and waits for admitted opens. As the shard takes its
    snapshot, stop idle root sessions. They have no turn to interrupt.
    Leave their watches in the checkpoint instead of starting a new turn
    after counting them as idle. Mark active work before interrupting it.
    Closing a listener alone doesn't drain a request inside the shard.
-   Keep runner connections for cleanup, not for new calls from scripts.
    Refuse a new call once the shard starts closing. The runner session
    already tracks the calls it admitted. Once a process has exited,
    Stop needn't wait for a signal the process can no longer take. That
    doesn't make the result available. If the backend is still fetching
    the command's output, edits, or media, detaching can
    give up those reads. Leave the job and its files for the next backend
    under the same job ID. Never release them instead of saving a result.
-   Device access owns the conversation slots. Before growing the lookup
    table, discard slots only when neither the slot nor its gates or
    transfers have another holder. Keep recent demand for the device idle
    window. Directory checks can be repeated. Ordering sends from a saved
    list needs a gate only while a sender holds or waits for it. A device's
    next connection still needs to know what the idle clock released.

No new stored state, timeout, or wire format. Existing pages, runners, and
conversation databases keep working. A crash or a failed final write at
shutdown can still lose unsaved changes. This does not change which work
restarts, which commands stay on a device, or which answers count.

## Spike

-   Refused one answer in a local database. At the real idle deadline the
    tree disappeared. A second request omitted the first answer. Lifting
    the refusal and restarting reproduced the history change above.
    Deleting instead also reproduced the late write, including after ID
    reuse. Refusing the deletion left the original answer recoverable.
-   Paused the database writer, requested a save, dropped the request,
    then let the database refuse it. The next save reported success but
    the database still held no answer.
-   Paused a page opening across a short idle deadline. Keeping the page
    attached through the recheck lost all later evictions. Detaching at
    once let the old deadline evict a newly used tree. Holding admission
    alone didn't protect it either.
-   Held a conversation database open exclusively while a first message
    arrived, then shut down. The shard finished disposing its agents
    before the open and send ran. The caller got a refusal, not a receipt.
    Waiting only for the open also failed: after a context clear, a
    notice checked the older history while shutdown took its snapshot.
    The sender got a receipt but the interrupted recipient had no mark.
-   Let a running script send a message after the shard closed its page
    channels but before it disconnected the runner. The target started a
    new turn even though the call ended as canceled. In a separate check,
    withheld the request to fetch an exited command's output or file
    copies. Shutdown waited inside agent disposal after marking the work.
    Stopping the turn first blocked shutdown even earlier: the page
    waited for a stop that could no longer reach the process.
-   Let a background job's result commit after the snapshot, while the
    shard recorded another turn's mark. The idle recipient started a turn,
    consumed the report, and was interrupted with no mark of its own.
    Restart restored neither the turn nor the consumed report.
-   Made a saved result unreadable across the idle deadline after a
    restart. The tree unloaded, canceling the watch. Restoring reads
    didn't deliver the result until a page opened the conversation.
    A service and a background command both lost their retries this way.
-   Looking up 20,000 distinct conversations with no continuing users left
    20,000 slots alive. Separate holds on a file, a transfer, a stream, or
    a settings change can outlive the caller's reference to the slot.
    Dropping only that reference is not evidence that the slot is free.

## Prior art

-   [Orleans](https://github.com/dotnet/orleans/blob/928c259db25f881c6766c29bf82c33a2f9c4b213/src/Orleans.Runtime/Catalog/ActivationCollector.cs#L190-L247)
    checks an activation under lock and either reschedules it or starts
    deactivation. Here each tree already has a watch and an opening order.
-   [SQLite](https://github.com/sqlite/sqlite/blob/315e3122c37b2dbe0fb7b3a4c3b9b6961e3bda96/src/pcache.c#L508-L523)
    can unpin a clean page on the last release, or [when it becomes
    clean](https://github.com/sqlite/sqlite/blob/315e3122c37b2dbe0fb7b3a4c3b9b6961e3bda96/src/pcache.c#L569-L584).
    Our unit is a session checkpoint, not a database page.
-   [nginx](https://github.com/nginx/nginx/blob/656597b6e248868d56ed25559846ab5c58f8f3ac/src/os/unix/ngx_process_cycle.c#L710-L737)
    closes listeners and idle connections, then waits for [timers that
    can't be canceled](https://github.com/nginx/nginx/blob/656597b6e248868d56ed25559846ab5c58f8f3ac/src/event/ngx_event_timer.c#L100-L120).
    We drain operations before taking a restart snapshot, not every timer.
-   [PostgreSQL](https://github.com/postgres/postgres/blob/0a455b8d61d8fc5a7d1fdc152667f9ba1fd27fda/src/backend/utils/mmgr/README#L116-L149)
    groups allocations by lifetime. Here the existing handles tell us
    which lifetimes overlap. We don't need another allocator.

## Alternatives

-   **Check whether the ID exists before retrying.** It can exist again.
    A list of deleted IDs would also outlive the work it guards.
-   **Make every cache weak.** A file lease can outlive the slot lookup.
    A second lookup must not hand out a different lock for the same file.
-   **Wait for every task before shutdown.** Some tasks need the final
    checkpoint or a device disconnect to finish. Drain in ownership order.

## Open questions

None.
