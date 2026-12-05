---
status: accepted
---

# A message goes on with a closed child

Supersedes: 0035 (A resume may change the profile), the part that names
`jush agent resume --profile`; 0040 (A subagent is not forked), 0112 (A
workflow spawns only its profiles) and 0388 (A subagent runs on its profile
as it is now), the parts that name `jush agent resume`. What each decided
holds, under `send`.

## Problem

An agent spawns subagent 3 to read a module, and sees it still running in
`jush agent list`. It runs `jush agent send 3` with a follow-up question. In
the moment between the two, subagent 3 finished its answer and closed, so the
send fails:

```text
no live agent "3" (see `jush agent list`; an archived child is revived only
by its parent via resume)
```

The agent runs the same message again as `jush agent resume 3`. The step is
wasted, and the agent had to learn two verbs for one intent, *tell my child
this*, and to know which state its child is in before it speaks to it. That
state changes on its own, at a moment the agent does not see.

## Decision

`jush agent send` is the one way to give an agent a message, whether it runs
or has ended. `jush agent resume` is removed.

- **A live agent** receives the message as today: a busy one at its next
  step, an idle one wakes. Any agent of the tree may send to it.
- **A child that has ended** goes on when its parent sends to it: it keeps its
  transcript, number and description, a new round starts with the message,
  and the parent receives what it wrote and how it ended when the round ends,
  as a resume did. Only its parent may do this, as only a resume's caller
  could: whoever spawns an agent owns its life. Another agent's send is
  refused: `agent 3 has ended; only its parent can go on with it`.
- **A child that is closing** as the message arrives, or that has left the
  directory with its notice still on the way: the send waits for the close to
  be saved and its notice to reach the parent, then goes on with it when it
  completed. The parent no longer sees the race above. One the user stopped,
  or that failed, as the message came does not go on, since the message was
  written before that: `agent 3 was stopped as your message came, which it
  did not take; send again to have it go on`. The parent reads the notice of
  the stop and decides.
- **A session that may not spawn subagents** cannot have an ended child go
  on either, since that makes a child live as a spawn does: `agent 3 has
  ended, and this session may not spawn subagents, so it cannot go on with
  it`. This happens when the user took the right from a profile after its
  agent spawned.
- **`--profile`** moves to `send`: `jush agent send 3 --profile reviewer`
  goes on with an ended child on another profile, with its whole history,
  as `resume --profile` did. On a live child it is refused, `agent 3 is
  running; --profile applies when it has ended`, since a running child does
  not change its profile mid-round today; on any other agent, `--profile
  applies to a child of yours that has ended`.
- **The answer** names what happened, so the agent knows to expect the
  notice of the new round:

  ```text
  sent to 3
  sent to 3, which had ended and goes on now
  ```

  `--json` answers `{"id": 3, "accepted": true, "reopened": true}`.

The help reads:

```text
send   Send a message to an agent of the tree, or to your parent: a busy one
       receives it at its next step, an idle one wakes, and one of your
       children that has ended goes on with its history, its texts coming
       back when it ends. --profile moves an ended child to another profile.
       Returns once it is accepted.
```

`list --all` describes the archived children as ones their parent can send
to, and the group's summary and index entry drop `resume`.

### Design

- `Tree::send` resolves the target once. A number that names one of the
  caller's stored children (`child_record_of`) takes the child's path; any
  other target is `send_message` as before, its refusal naming an agent that
  has ended as another's child.
- The child's path is a loop. A child in the directory and not closing takes
  the message through `send_message`; one that began closing while the
  message was on its way goes round again. A child closing in the directory,
  or in the tree's new `leaving` map, which holds a child from the step it
  leaves the directory until its close is complete, is awaited on its
  `closed` watch, as `abort_child` awaits it. A child in neither is reopened
  through `start`, which returns `StartError::Live` when another send
  reopened it first, and the loop delivers to it live.
- Two sends from one parent take turns at `starts`, which serializes each
  owner's starts, so an ended child is reopened once. The wait needs no lock
  of the parent: `close` takes a `Maintenance` lease of the parent's
  lifecycle, which waits only for a reservation, and a parent reserves its
  gate only for a transcript edit, with `try_reserve`, never while it has a
  child closing.
- `SendArgs` gains `profile: Option<String>`; `ResumeArgs`, the `resume` leaf
  and its handler go. `Sent` gains `reopened: bool`. `Tree::start` answers a
  `StartError`, `Live` or `Refused(reason)`.
- The concept keeps one name, *reopen*, across the code, since *resume* also
  names a turn going on after a cut (`ResumeBlock`, `session.resume`):
  `StartInput::Resume` becomes `StartInput::Reopen`, `SetupFor::Resume`
  becomes `SetupFor::Reopen`, and the comments say *reopen*.
- Nothing stored changes. An older transcript keeps its `jush agent resume`
  commands as the text they ran; a model that runs `resume` now meets the
  CLI's `unrecognized subcommand 'resume'`, and the group's help, which its
  system prompt holds, names `send`.

## Spike

- **The windows a send can fall into.** With a delay of 3 s put into `close`
  after the child leaves the directory, a parent's send 1.5 s after the
  child's answer failed with *the previous completion is not saved by the
  parent yet*. With a delay of 4 s put into `send_message` after it brings
  the recipient's setup current, a send to a child that finished meanwhile
  failed with *no agent "1"*. Both windows exist without the delays, only
  shorter. The `leaving` map closes the first, the loop the second; the same
  probes then answered `sent to 1, which had ended and goes on now`.
- **A deadlock.** None: `abort_child` already waits for `closed` from a
  parent's command, and `deliver` awaits the parent's `accept_agent_message`,
  which returns once the admission is saved and so marks the round
  delivered, before `close` turns the watch.

## Prior art

- **Claude Code** continues a spawned agent with `SendMessage`, the one verb
  for running and finished agents: "To continue a previously spawned agent,
  use SendMessage with the agent's ID or name as the `to` field — that
  resumes it with full context" (the Agent tool's description, CLI 2.1.296).
- **Codex** had `send_input` and `resume_agent` apart in its first
  multi-agent tools, and offers neither in its second, whose tools are
  `send_message`, `followup_task`, `interrupt_agent` and `list_agents`
  ([spec_plan.rs](https://github.com/openai/codex/blob/main/codex-rs/core/src/tools/spec_plan.rs)).
  `followup_task` "trigger[s] a turn if it is idle" and otherwise delivers at
  the next boundary
  ([multi_agents_spec.rs](https://github.com/openai/codex/blob/main/codex-rs/core/src/tools/handlers/multi_agents_spec.rs)).
  Its `send_message` delivers without starting a turn; Jush's send always
  wakes an idle agent, so it needs no second verb.
- Jush departs from both in authority: only the parent may make an ended
  child go on, where Claude Code and Codex let any caller that holds the id.

## Alternatives

- **Keep both, and make `send`'s error name `resume`.** The agent still
  needs the state before it speaks, and the race still costs a step.
- **Keep both, and let `resume` reach a live child.** The same merge under
  the less familiar name, with `send` still needed for any agent that is not
  one's child.
- **Let any agent make an ended agent go on.** That gives a sibling the
  parent's lifecycle authority, and a round whose notice goes to a parent
  that did not ask for it.

## Open questions

None.
