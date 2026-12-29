---
status: accepted
---

# Streaming an answer skips untouched queues

## Problem

A long note arrives while a writer is answering. Each piece of the
answer copies the waiting note, including its text and model, to find out
whether its **ID** changed. The same update copies pending steers and
command reports, and checks every queued send and command watch. None of
that work helps the writer finish the answer.

## Decision

Keep one synchronous session update and one publication at its end. In
`SessionCore`, keep the waiting actions, input, command watches and calls
being written each in an `Observed<T>`. Getting mutable access makes the
collection due for comparison. A reader doesn't. Only the core can finish
the comparison. No caller has to declare what its update might change.

```text
read only ---------> keep the last publication
mutable access ----> compare the final view ----> same: no effect
                                           '----> different: publish
```

Compare what mattered before: send order, agent message IDs, the two
lists of reports, watch modes, full steers and the calls visible so far.
Borrow input for comparison. A checkpoint still takes its own copy. A
change in which commands the session awaits can affect status without
changing a watch on disk. A report can stop opening a turn without leaving
the queue. Don't use one of those signals for the other.

On restore, keep the last watch for each command in the order of those
last occurrences. Add a watch from an interrupted call only for a command
not already listed. Use a set just while reading the checkpoint. Resume
the tasks in one pass in watch order.

When a tool leaves a command running, register its watch and install its
task in the same update as the result. Keep the task with its
`CommandWatch`, outside the value compared for a save. A new command
starts only its own watch. Keep one task per command and cancel it when
its watch goes away. Never wait for a command while holding the session.

Seed the last publication from the same parts of a restored checkpoint
as before. Keep the order of events, worker and save notifications, and
the rules for recording an opening schedule. Nothing changes on disk,
on the wire or in what a page or a model receives.

## Spike

In a session with a scripted model, 256 pieces of text with 16 agent
messages waiting requested about 260 MiB more heap space in total than
with none. Each message held about 64 KiB of text. Changing only the
length of that text changed the total by the difference times 16 times
256. This measures allocation traffic during updates, not live memory,
storage time or latency on a user's machine.

Replacing a steer in one update kept the arrival count. Changing its
content required an event and a save. Putting it back unchanged required
neither. Ending a command's work with a report waiting kept the same
count too, but moved the report to the next turn and required a save.

Starting watches also caused repeated publication. With 512 watches,
`AgentSession::wake` requested about 11 MB in 264,708 allocations, with
no change to save. That stress case counts installing the tasks, not
taking up the commands on their devices or waiting for them to end.

## Prior art

[Bevy][bevy] marks a resource on mutable access, not on a read.
[Vue][vue] distinguishes invalidating a value from comparing what a
watcher sees. Here there is one consumer of the comparisons, at the end
of the update. No change clock, dependency graph or asynchronous flush
is necessary. A mutable borrow alone never authorizes a notification.

[bevy]: https://github.com/bevyengine/bevy/blob/v0.5.0/crates/bevy_ecs/src/system/system_param.rs#L322-L335
[vue]: https://github.com/vuejs/vue/blob/v2.6.14/src/core/observer/watcher.js#L165-L195

## Alternatives

- **Borrow on every update.** This avoids copies but still walks unrelated
  queues and can compare long strings for each piece of text.
- **Skip checks for text events.** This makes each new event handler
  responsible for proving that it can't affect a queue. An update can
  also do more than apply one event.

## Open questions

None.
