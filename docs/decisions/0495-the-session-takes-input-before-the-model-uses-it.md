---
status: accepted
---

# The session takes input before the model uses it

## Problem

A reply from a print shop can join a writer's turn or open the next one.
While the writer waits to start, Alex can give the writer a different
assignment. The reply must still belong to the writer's work when the
session takes it. A crash after the model sees it must not leave the only
copy in the queue.

The turn loop and the action worker assemble that operation separately.
Both check and save today. Removing either step at the call site still
compiles. Fixing only the turn loop would leave the second path open.

## Decision

Keep the same messages, order, wake policy and Stop behavior. Change who
can take input from a live session. The worker asks to open a message or
continue. The turn loop names a boundary, not a queue filter, a log label
or a save policy.

```text
open_message ----------> admit and write the opening message ----+
                                                               |
open_continuation -----> admit the work --+                     |
                                         v                     v
take_input(boundary) ----------------> check and take --> save if needed
                                                               |
                                                  return to the caller
```

`SessionShared` owns the waits. `SessionCore` owns the mutable queue and
changes the transcript synchronously. Its input operations are private to
the core and its intake module. No borrow of session state spans a wait.

- `open_message` saves before returning if admission requires it or the
  message is a schedule run. It doesn't take other waiting input.
- `open_continuation` returns `Ok(false)` if there's no work left to run.
  A requested reply can lose its assignment during admission. Check again
  **after** admission. If command reports open the turn, write those first,
  not the waiting messages too.
- `take_input` takes `BeforeRequest`, `AfterStream`, `AfterStep` or `Yield`.
  It and `open_continuation` share the check, synchronous write and required
  save. Skip the lookup when no queued reply has an assignment address.
  Taking an ordinary human steer doesn't require an immediate save. That
  isn't the same as taking nothing. Retry a failed input save, not the model.

Closing a turn isn't preparing a request. The worker calls `conclude`
instead of checking replies and recording a failure separately. The
session resolves cancellation, including during the check, before it
records the end. Shutdown leaves the final checkpoint to disposal. A
rejected edit leaves no turn to close. For an ordinary end, the worker
still acknowledges Stop before the closing save.

Recovery checks the stored queue and honors an already admitted opening.
History rewrites retain their own commit order. There is no new lock,
transaction across stores, stored value, protocol or migration.

## Spike

With a private live queue and a complete operation next to the core, all
five turn-loop calls compiled. Four deliberate changes failed to compile:
skipping the check, skipping the save, draining the queue directly and
draining it through a shared reference. Removing the separate continuation
check still compiled. Sharing the operation closed that gap but still let
the worker skip the check when recording a failure. That's why the session
also owns the final check and the write it protects. These were changes to
temporary source, not observed message loss. The compiler can't prove the
implementation of the operation itself correct.

## Prior art

[Akka's persistent behavior][akka] counts successful writes for the current
writer before it runs the command's follow-up effects. [etcd's Raft
loop][etcd] lets the leader replicate during a disk write but signals a
saved snapshot only after syncing the log. Here the dependent operation is
using input in a model request. There's no need for an event journal or a
barrier in front of every acknowledgment.

[akka]: https://github.com/akka/akka/blob/v2.6.17/akka-persistence-typed/src/main/scala/akka/persistence/typed/internal/Running.scala#L699-L755
[etcd]: https://github.com/etcd-io/etcd/blob/v3.5.1/server/etcdserver/raft.go#L226-L273

## Alternatives

- **Give each caller a checked batch to save.** It could still use the
  batch without saving it or keep it across another wait.
- **Save every change before returning.** That would put a disk write in
  the path of ordinary steers and make Stop wait for storage.

## Open questions

None.
