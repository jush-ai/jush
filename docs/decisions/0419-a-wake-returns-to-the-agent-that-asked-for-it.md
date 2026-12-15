---
status: accepted
---

# A wake returns to the agent that asked for it

Supersedes: 0083 (A conversation has schedules, which the agent sets and
wake it), the part that says a schedule wakes the conversation's main agent
and that a change watch runs where the conversation runs; 0336 (A
conversation hears when another one finishes), the part that sends the
notice of a sender that has ended to the nearest agent above it.

## Problem

Alex's conversation *Ship the checkout* has a subagent, agent 3, *Time the
checkout tests*, which works on a Mac in its own directory. A nightly build
on the same Mac runs the same tests, so agent 3's timing is not clean. Agent
3 waits for the build:

```text
$ jush schedule create --name "Nightly tests ended" --every 1m \
    --watch "test -f build/nightly/times.jsonl && echo 1 || echo 0" <<'EOF'
The nightly build's tests ended. Time the checkout tests again.
EOF
```

It writes "A schedule wakes me when they end" and ends its turn, which ends
it: the main agent receives its report. Then three things go wrong:

1. The watch's command runs where the conversation runs, not in agent 3's
   directory or on its device, so `build/nightly/times.jsonl` names another
   file, or none.
2. When the schedule fires, its message goes to the main agent. The main
   agent works out that the message is agent 3's and sends it on with
   `jush agent send`, or does the timing itself, beside an agent that may
   be timing too.
3. The run ends with the main agent's turn, so the Schedules menu tells how
   the main agent's turn ended, not agent 3's.

`jush schedule` says it "wakes this conversation", which a subagent, in this
conversation, reads as "wakes me". `jush conversation send --wake-when-done`
fails the same way: a subagent that sends a message and ends its turn to
wait is gone when the work ends, and the notice goes to the main agent.

## Decision

A wake goes back to the agent that asked for it. A schedule wakes the agent
that created it, its watch runs where that agent works, and each run ends
with that agent's turn. The notice of `--wake-when-done` reaches its sender
the same way. A subagent that has ended goes on, as its parent's `jush agent
send` makes it go on.

### What the model reads

* The group: "This conversation's schedules, each of which wakes the agent
  that created it: …". Its entry in the system prompt: "Wakes you once, on a
  repeating cycle, every interval, by cron, when a command's output changes,
  on a URL call, or when another conversation finishes."
* `create` adds: "It wakes you, also after you end: a subagent goes on with
  the run's message, and its parent gets its next report."
* `--watch`: "A command whose output change triggers a run, run every
  --every where your commands run, in your directory, as your shell runs
  it."
* `list` adds a column, `AGENT`: the number of the agent it wakes, 0 for the
  main agent. Any agent of the conversation still lists, changes and deletes
  any of its schedules, as the user does in the menu.

### What the user sees

A subagent's schedule names its agent after the trigger, as the Agents
window names it; the main agent's rows are as today.

```text
Schedules menu of "Ship the checkout":

  ┌──────────────────────────────────────────────────────────────────┐
  │ ◷ Daily summary   Every day at 09:00                  In 17 h  ● │
  │ ◉ Nightly tests ended   When the output changes ·      In 1 min ● │
  │                         Time the checkout tests                  │
  └──────────────────────────────────────────────────────────────────┘
```

On a computer the row stays one line, the agent's name after the trigger,
cut as the trigger is; on a phone it ends the trigger's line. The run's
message shows in agent 3's transcript with the schedule's tag, as it shows
in the main agent's today, and the Agents window shows agent 3 working
again.

### Where a wake goes

One rule takes a schedule's run and the notice of `--wake-when-done` to its
agent (and, by 0420, a message to an agent of another conversation):

1. **The agent is live**: the message joins it. A schedule's message waits
   behind its running turn, or steers it when the schedule steers, as for
   the main agent today; a notice steers it, as any agent message does. A
   resting agent starts a turn.
2. **The agent ended by itself**, finished or failed, and its parent is
   live: it goes on, a new round with the message first, on its own profile
   as it is now, as its parent's `jush agent send` makes it go on. When it
   ends again, its parent gets a new notice with its report.
3. **Otherwise** the nearest live agent above it takes the message, up to
   the main agent, with a line before it naming the agent it was for and why
   that agent did not take it:

   ```text
   For agent 3 (Time the checkout tests), which could not go on: this
   conversation runs as many agents as it may at once.
   ```

   An agent its parent aborted or the user stopped does not come back by
   itself: its parent takes the message, with the line "which was stopped",
   and may go on with it with `jush agent send` or delete the schedule. The
   other reasons are those that refuse a `jush agent send`: the parent may
   not start subagents, the live-agent limit, the parent closing, or the
   parent has ended too.

### What a run follows

* A run records the agent its message reached. It ends with the turn the
  message started there, read from that agent's transcript whether it is
  still live or has ended since, and as soon as that turn ends: a
  subagent's run does not wait for the conversation to rest.
* A change watch runs where its agent's commands run: a subagent's own
  placement (0287), the device and directory its spawn and `jush agent cwd`
  set and a move of the conversation leaves, and where it last worked once
  it has ended; the main agent's in the conversation's. An offline device
  skips the check, as today.
* `--when-done`, a URL call and `run` wake the schedule's agent like any
  other trigger.

### The design to build from

* The control database: `schedules.agent_id TEXT`, the node of the agent
  that created it, NULL for the main agent, whose node the conversation's id
  already names; `schedule_runs.agent_id TEXT`, the agent its message
  reached, NULL for the main agent. `StoredSchedule::agent` and
  `StoredRun::agent` are `Option<NodeId>`.
* `create` takes the calling agent from the call (`Call::invocation.caller`,
  as `jush conversation send` does). A side question's schedule wakes the
  main agent, whose aside it is, as its wake notice does today. No change,
  the page's or `edit`'s, moves a schedule to another agent: who it wakes
  is fixed by who created it.
* `ScheduleDto::agent` and `ConversationSchedule::agent`:
  `Option<ScheduleAgent>`, with
  `ScheduleAgent { number: u64, description: String }`, null for the main
  agent; the page names it with `agentName`, and `list` and `show` with
  its number.
* `AgentServer::wake(root, node, wake: Wake) -> Result<NodeId, String>` owns
  the rule and answers the agent that took the message, with
  `enum Wake { Queued { message: QueuedMessage, steer: bool }, Notice(&dyn Fn(&NodeId) -> AgentMessage) }`,
  the notice made for the agent that takes it. It replaces
  `admit_from_user`, whose two callers, a message from another conversation
  and the notice of `--wake-when-done`, it takes. The supervisor's reopen
  takes the first input of the new round as either kind, so a notice keeps
  the child open as a queued message does.
* A run settles when the phase of the agent its message reached changes, or
  it closes (`ServerDeps::subagent_phase_changed`), as well as when the
  tree does. `jush notify send` marks the run of the calling agent's own
  latest schedule message, else the main agent's.
* The watch's admission names the subagent's device with
  `Waits::for_ended_agent`, which takes any device the user owns, since a
  subagent that ended no longer makes the conversation reach its device. An
  agent's own jobs still reach only the devices the conversation reaches.
  A run is skipped while the device its agent works on is offline.
* Data from before reads NULL: its schedules wake the main agent, and its
  runs follow the main agent's turns, as today. An older page ignores
  `agent`.

## Spike

1. *Can an ended child go on with an agent message, not only a text?* The
   reopen queues a `QueuedMessage` in the commit that opens the round. The
   supervision closes a child only when it is quiescent, and a child still
   starting, or with an agent message waiting to be read, is not
   (`supervisor.rs`, `decide`), so the reopen admits the notice while the
   child starts. The acceptance on the running product confirms that a
   reopened child with a notice runs one turn and ends with a report.
2. *Can a run read the turn of an agent that has ended?* An ended child's
   transcript stays in the store, and `AgentSession::turn_blocks` already
   reads a turn behind the window from the store's index of block types; an
   ended child is read through the same index.

## Prior art

* Erlang/OTP: a timer from `erlang:send_after(Time, self(), Msg)` messages
  the process that set it
  ([erlang:send_after/3](https://www.erlang.org/doc/apps/erts/erlang.html#send_after/3)).
  Akka's timers are the actor's own and message it
  ([Timers](https://doc.akka.io/libraries/akka-core/current/typed/interaction-patterns.html#scheduling-messages-to-self)).
  Both cancel the timer when the process or actor stops; Jush departs, since
  an ended agent goes on as `jush agent send` already makes it.
* Linux hands an orphaned process to its nearest ancestor that asked for
  orphans, init at last (`PR_SET_CHILD_SUBREAPER`,
  [prctl(2)](https://man7.org/linux/man-pages/man2/prctl.2.html)), as case 3
  hands a message to the nearest live agent above.
* Codex's agents message one agent by its path, and `followup_task` gives an
  agent that has finished a new turn
  ([multi_agents_v2](https://github.com/openai/codex/tree/main/codex-rs/core/src/tools/handlers/multi_agents_v2)).
  Codex has no schedules: an agent waits in its own turn with `sleep`.

## Alternatives

* **Keep schedules the main agent's and say so.** The words would be right,
  but a subagent could not wait for anything outside its own commands, and
  the watch would still run where the subagent does not work.
* **Refuse `jush schedule create` to a subagent**, as only the main agent
  pins. The same loss, and a subagent's wait would fall to polling in its
  own turn.
* **Keep a subagent open while it has a schedule.** A repeating schedule
  never ends, so its parent would never get the report.
* **Delete or pause a subagent's schedules when it ends.** Waiting for
  something after its turn is what the schedule is for.

## Open questions

None.
