---
status: proposed
---

# A notification marks its conversation unread, and a wake goes on with the work before it

Supersedes: 0310 (Only what the user asked for marks a conversation unread)
and 0137 (Only what the user asked for notifies when it ends), their rule
for a turn that a command's report, a subagent's message or another
conversation's notice woke, their rule for every schedule, and that
`jush notify send` marks nothing.

## Problem

Alex asked the conversation *Fix the flaky test* for something last week.
Today another conversation sends it a task. Its agent starts the tests in the
background, ends its turn, and answers once their end wakes it. That answer
turns the sidebar's dot green and notifies Alex's phone, although Alex asked
for nothing: a turn a command woke counts as Alex's as long as the last
message *Alex or a schedule* wrote is Alex's, and the other conversation's
message does not count. The same holds for the subagents that task spawns, and
for the notice that a conversation this one asked for work has finished.

The other way round, an agent that finds something Alex must know says so with
`jush notify send`. The phone shows it once. If Alex swipes it away, or has
notifications off, nothing in the sidebar says which conversation it was.

A schedule is all or nothing too: none of its runs marks anything, though
Alex wants the morning report marked like an answer, and the check that runs
every ten minutes not.

## Decision

Whether the end of a turn marks the conversation unread, and notifies, follows
whose work the turn does:

```text
  what started the turn                    its end
  ---------------------------------------  --------------------------------
  the user's message, or a steer joined    marks and notifies
  a schedule's message                     as the schedule says; off unless
                                           set
  another conversation's message           neither
  another conversation's notice of its end neither
  a command's end, a subagent's message    as the turn before it
```

* A wake goes on with the work of the turn before it. A command that Alex's
  request left running marks as the request does, also when it fails. One that
  another conversation's task left running does not.
* `jush schedule create` and `edit` take `--unread`, with which the ends of the
  schedule's runs mark and notify as answers to the user do, and `--quiet`,
  the default, with which they do not. `show` says which. The page's Schedules
  menu turns a schedule off and on and deletes it, as before; the agent sets
  the rest. A subagent's schedule takes no `--unread`: its turns end with a
  report to its parent.
* `jush notify send` marks the conversation unread, with the green dot, whatever
  started the turn, whether or not a browser takes the notification, the user
  clicks it, or a page shows the conversation. A subagent's marks the
  conversation it belongs to, whose row the sidebar shows; a pool worker's
  marks nothing, as pool workers are never unread.
* Reading is as before (0136): the dot goes once the user reads the
  conversation, not when they click or dismiss the notification.
* The agent's index of commands says that its answer marks the conversation by
  itself except after a wake by another conversation or a quiet schedule, so it
  knows when to notify.

A dot and the notification of a turn's end still never disagree.

### Design

The rule has one owner, which the running session and both stores read:

```rust
// crates/agent-store/src/lib.rs
/// What a block of a turn's input says of whose work its turn does.
pub enum Work {
    /// The turn it opens or joins is the user's to hear of, or is not.
    Is(bool),
    /// The turn is not, when the block opens it; one it joins stays.
    OthersIfOpening,
}
/// None for a block that leaves the work whose it was.
pub fn work_of(block: &Block) -> Option<Work>;
```

The transcript folds it over a turn's inputs in order, and carries the result
from turn to turn. `Earlier` keeps it for the blocks before the window, and a
restore reads the last block that decides it.

A run's message carries what its schedule said as it fired, so an edit of the
schedule changes later runs only:

```rust
pub struct ScheduleMark {
    // …
    /// The end of the turn it opens or joins marks the conversation unread.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unread: bool,
}
```

In the control database, schedules gain `unread`, 0 for the schedules there
are. A conversation's `asked_end_revision` and `asked_end_failed` become
`unread_revision` and `unread_failed`, since more than the end of a turn sets
them now, and it gains `notified`, how many notifications its agents sent.

A notification is sent in the middle of a turn, maybe by a script whose call
the user already saw on the page, so all output there is may be read. It
therefore counts by itself: the revision a page shows and acknowledges is the
output revision plus `notified`, and the notification marks the revision it
makes. What the user read or a page acknowledged before never reads it, also
when that acknowledgement arrives late. A failure the user has not read keeps
its red dot when a notification follows it.

A page whose user attends the conversation reads it at once, as it reads an
answer. Its code does not change, and the web contract only by the schedule's
field.

## Spike

None. While a command or a subagent of the user's request runs, the
conversation does not rest, and its ends are judged together at the rest after
it. So a task of another conversation that comes in between never hides the
end of the user's request.

## Prior art

* **Slack** shows a channel in bold until its messages are read, which opening
  the channel does
  ([Mark as Read](https://slack.com/help/articles/360043037853-Manage-your-Mark-as-Read-preference)).
  The mark follows the channel, not the notification.
* Coding agents such as Codex CLI notify at each turn's end and keep no unread
  state, and none lets another conversation start a turn.

## Alternatives

* **Only the user's own message marks; every wake is quiet.** The result of
  most long work comes after a command's end, so an agent that forgets to
  notify, or fails and cannot, leaves the user waiting.
* **Move the read revision back to before the newest output**, so that a
  notification needs no count. An acknowledgement of that output still on its
  way would clear the notification unseen.
* **Follow a command to the turn that started it.** Exact when works
  interleave, but the end of the user's request is judged with them at the same
  rest already.
* **A switch in the page's Schedules menu.** The agent writes the schedule and
  knows whether its runs answer the user; the menu stays what it is until
  someone misses it.

## Open questions

None.
