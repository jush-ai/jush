---
status: accepted
---

# Listing conversations again reads only the databases that changed

## Problem

Alex opens a list of 4,000 conversations, runs a task in one, then opens the
list from a second client. The server opens 4,000 SQLite files again. Even
with all their pages in memory, it parses each schema and walks back through
blocks to find the last turn. The list needs the outcome, not the answer.

## Decision

Every client still receives the full list in order and can follow it from
its version. The server reads the index, work, devices, and live state each
time. It asks the live tree before taking the checkpoint facts, as before.
Only the following part of each entry comes from a previous read:

```rust
struct ListFacts {
    phase: SessionPhase,
    revision: u64,
    last: Option<Terminal>,
}
```

`ConversationStores::list_facts` takes these fields from the same summary
read that supplies the details. The store keeps neither text nor a database
connection for the list. Reads of details, attachment cursors, and decisions
about work still go to the database. An unreadable conversation still shows
without its facts, and the next read tries again.

The store owns one `Arc<OnceCell<_>>` per file read for the list, under the
same key and lock as the writer. Readers share the first read without
holding that lock across I/O. They also share a failure, so one locked file
costs the group one timeout. The store removes a missing or failed read
before returning it, unless a newer cell already took its place.

The writer drops the file's entry on its own thread before it reports a
change, even if the caller stopped waiting or a later step failed.
A read already in progress may finish with its snapshot,
but can fill only its old cell. A later request cannot join it. Removing a
file drops its entry before releasing the file's opening turn. Closing the
store discards all entries. Evicting an idle writer discards none.

The first list after a start still reads each database. Building and sending
all entries still takes time proportional to the list's length. The storage
format, the API, and the runner protocol don't change.

## Spike

With 4,085 synthetic completed conversations, a trace after the startup
search pass showed exactly 4,085 database opens on each of two new client
connections to one process. A separate run read about 240 MiB per connection
with no physical disk reads. Reusing a client skipped the request entirely.

With the same data and a warm store, the two connections opened no
conversation files. The lists matched in every field and in order. Across
100 new connections per build, the median open took 27 ms instead of
458 ms. The 95th percentile fell from 702 ms to 33 ms. Median CPU time
per open fell from 3,305 ms to 20 ms. A cold list still opened all 4,085
files.

In another run, eight clients shared one cold read per file. A turn in
one of 64 conversations opened none of the other 63 files. A read held
back until after a second write and read could not replace the second
result. With one file locked, three clients all returned after 5 seconds
instead of taking 5, 10, and 15 seconds in turn. The next connection after
unlocking the file showed its saved outcome.

## Prior art

- [Go's singleflight](https://github.com/golang/sync/blob/master/singleflight/singleflight.go)
  shares an in-progress call by key. `Forget` lets a new call start while
  the old one finishes. Here the key also keeps the successful result.
- [Tokio's OnceCell](https://github.com/tokio-rs/tokio/blob/master/tokio/src/sync/once_cell.rs)
  lets another reader try after a canceled initialization. The store uses
  `get_or_init` with a `Result`, not `get_or_try_init`, which would make
  each waiting reader retry the same failed read in turn.
- [SQLite's change count](https://www.sqlite.org/c3ref/total_changes.html)
  counts row changes on one connection. All changes to the serving tree go
  through the store's writer calls. Comparing counts across a call can also
  discard an entry after rollback or a change unrelated to the list. That
  costs one extra read of that file, not a stale entry.

## Alternatives

- Saving the outcome in the index would speed up a cold start but require
  recovery when a crash separates writes to two databases.
- Keeping whole entries until a timeout would hide a change in a live tree
  or device, even when the conversation database hasn't changed.
- A smaller response would require every client to fetch the rest and to
  follow changes from the right version while it did so.

## Open questions

None.
