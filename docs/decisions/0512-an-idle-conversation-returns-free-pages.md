---
status: accepted
---

# An idle conversation returns free pages to the disk

Supersedes: [0084](0084-a-conversation-keeps-each-content-once.md), when a
conversation returns the pages a deletion frees.

## Problem

After a user deletes a large share, SQLite can keep empty pages for later
writes. If no one opens that conversation again, the space can stay in its
file indefinitely. At the other extreme, a save that removes even one
unreferenced content can pay for returning *all* the file's free pages in
that save's transaction.

## Decision

Keep the transcript, its search results, and all the rules for what a
record names. Delete the last unreferenced content in the transaction that
removed its reference. Return space separately, without a new file format,
startup scan, or step for the user.

-   `ConversationStores` keeps one in-memory queue, with at most one entry
    per file. Check SQLite's free page count on the connections already
    reading a conversation or changing its rows. The background reads at
    startup cover archived conversations and subagents, too.
-   A live tree and each outstanding call hold the writer. Keep the call's
    `WriterHold` until the work ends on the writer thread, even when the
    caller stops waiting. Reclaim pages only after the last hold drops.
-   Let SQLite reuse small gaps. Start at 256 free pages, about 1 MiB, then
    finish the remainder. Give each eligible file at most one batch per
    round. Pause 100 ms between rounds to give foreground work a turn even
    when only one large file needs attention.
-   Take the file's opening turn for a batch. Use the existing writer if
    there is one. Otherwise open the existing file without creating or
    migrating it. Only a current database can be reclaimed.
-   Before each batch, ask SQLite whether it can reuse the write-ahead log
    (WAL). After the last batch, ask it to copy the changes back and
    truncate the WAL. Neither request waits for locks. A busy file yields
    until a later round. Stop if SQLite returns no pages.
-   Closing waits for the current batch, not the queue. After a restart,
    compare the main file's length with the size in the read snapshot, too.
    A shorter snapshot means a shrink still needs to reach the file, even
    with no free pages left. Otherwise the usual threshold applies.

## Spike

A synthetic database with 8,210 free 4 KiB pages before the retained rows
took 33 batches of up to 256 pages. The median batch including a restart
checkpoint took 39 ms and the WAL peaked at 1.05 MiB. At 2,000 pages the
median was 78 ms and the WAL peaked at 7.9 MiB. Smaller batches limit how
long a new writer can wait and how much extra space a shrink needs.

-   Evicting a writer after a transaction read but before it wrote let
    maintenance change its snapshot. The write failed with
    `SQLITE_BUSY_SNAPSHOT`. Holding the writer through the call let the
    transaction commit, even after canceling the caller.
-   With a new reader each round, a passive checkpoint reported every
    frame copied, yet the WAL grew to 14.5 MiB in 14 rounds. Checking for
    reuse instead kept it below 1.1 MiB.
-   Exiting with a reader blocking the last 256 pages left the free list
    empty and the file 1 MiB too long. A read after restart triggered the
    writeback. The same check recovered a batch with a smaller remainder.

## Prior art

[Chromium's SQL disk cache](https://chromium.googlesource.com/chromium/src/net/+/95e5618ea356a55f99bbfb2234cdb3b483623a61/disk_cache/sql/sql_persistent_store_backend.cc#3178)
checks the free list when the browser is idle and checks again between
batches whether to stop. Jush uses the individual conversation's writer,
not a quiet server, as the signal. [SQLite](https://github.com/sqlite/sqlite/blob/master/src/pragma.c#L826-L839)
returns a row for each step of an incremental vacuum. Read to the end and
check the free list for progress. SQLite's
[restart checkpoint](https://www.sqlite.org/c3ref/wal_checkpoint_v2.html)
checks that readers have released the WAL, not just that SQLite copied
its frames. Use it with a zero busy timeout.

## Alternatives

-   Rebuild a database with `VACUUM`: that needs room for another copy
    when disk space is already short.
-   Check every database on a timer: that opens files over and over even
    on a server where nothing changed.
-   Give back every loose page: the next save may allocate it again,
    writing the same pages twice for little gain.

## Open questions

None.
