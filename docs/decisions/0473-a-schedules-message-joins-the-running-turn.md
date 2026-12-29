---
status: accepted
---

# A schedule's message joins the running turn

Supersedes: [0010](0010-automation-tasks-and-delivery.md) (automation tasks
and delivery), "Delivery to a busy conversation";
[0336](0336-a-conversation-hears-when-another-finishes.md) (a conversation
hears when another finishes), `--if-busy`.

## Problem

An agent is changing ten files when its schedule *Check the build* fires. The
message waits in the queue until the turn ends, which can take an hour, so the
agent goes on without knowing that the build broke. Everything else that wakes
an agent, a subagent's report, another conversation's message, a command's
end, reaches the running turn at its next step.

`--if-busy steer` was to be the way out, and is not what it says. Its help
says that it "reaches the running turn, as the composer's Steer does", but it
does what Send does on a queued message: it ends the running turn and starts
another. The agent stops at the fourth file and has to remember the other six.

## Decision

A schedule's message reaches a busy agent at the next step of its running
turn, and the turn goes on. An idle agent wakes with it, as before. This holds
for every trigger and every schedule that exists; there is no setting, and
`--if-busy` goes. A schedule that should wait for the work at hand says so in
its prompt.

What the user sees: the message waits and then stands in the transcript as a
steer does, under the line that names its schedule.

```text
  Changing the fourth file…
                       ┌─────────────────────────────┐
   Check the build ·   │ Schedule “Check the build”, │
   Oct 17 09:00        │ at 09:00 …                  │
                       └─────────────────────────────┘
  The build is red; I look at it, then go on with the files.
```

### The session

A schedule's message is a steer that names its schedule:

- `SteerBlock` and `PendingSteer` gain `schedule: Option<ScheduleMark>`, as
  `UserBlock` and `QueuedMessage` have it. A steer that opens a turn of its
  own keeps it on its `user` block.
- `AgentSession::steer_message(QueuedMessage)` takes one, and
  `Wake::Queued { message, steer }` becomes `Wake::Message(QueuedMessage)`:
  nothing outside the composer queues a message any more. A subagent's first
  message and the message that reopens one go this way too; their agents are
  idle, so nothing changes for them.

### Whose turn it is

- A turn the user asked for stays the user's when a schedule's message joins
  it: its end still notifies and marks the conversation unread, also when the
  turn compacts or goes on after a restart. A turn a schedule opened becomes
  the user's when the user steers it, as before.
- A run whose message was withdrawn, or whose agent was stopped, before the
  agent read it is skipped, as before.
- The run ends with the turn its message joined, with that turn's last answer
  after the message. Several runs may end with one turn.
- `jush notify send` counts for the run whose message came last, as before.

### Steers survive a crash

A queued message is in the checkpoint, and a waiting steer was not: a process
that died lost it, and a schedule that fires once would be lost with it. The
checkpoint now keeps the steers that wait at the front of its queue, where a
shutdown already moved them, so a restart runs them as messages. This holds
for the user's steers too.

### Stored data

- The control database drops `schedules.if_busy`; `ScheduleDto` and
  `SchedulePatch` lose `ifBusy`.
- The new field of a `steer` block is absent in every block written before,
  which reads as a steer of the user's.

## Spike

None.

## Prior art

- OpenClaw's queue ([queue.md](https://docs.openclaw.ai/concepts/queue.md))
  steers by default: a new message enters the active run, and waits for the
  run's end only where the run cannot be steered. It keeps `followup`,
  `collect` and `interrupt` as settings, which this drops.
- Jush's own composer: Steer waits for the next step, and only Send on a
  waiting message cuts the turn short.

## Alternatives

- Keep `--if-busy` with `steer` as the default: an option that nobody needs to
  understand is better gone, and a prompt says "when you are done with what
  you are doing" as well.
- Only watches, URLs and finished conversations join, and times wait: a
  schedule's time is when the user wants it to happen, not an hour later.
- Send it as an agent's message: it is durable, but every reader of a
  schedule's messages, the transcript's line, the runs, the notifications,
  would need a second case.

## Open questions

None.
