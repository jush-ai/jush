---
status: accepted
---

# A subagent's device move moves only it

Supersedes: 0287 (Each agent works on its own Host), the part that says only
a subagent's own `jush agent cwd` changes its placement afterwards, on the
same Host.

## Problem

In Alex's conversation *Ship the checkout*, which runs on the Cloud in
`/home/alex/shop`, agent 3, *Time the checkout tests*, needs a Mac:

```text
$ jush device move alex-mbp /Users/alex/src/shop
Moved to alex-mbp (/Users/alex/src/shop).
```

The command moved the conversation, not agent 3. The main agent's next
commands run on the Mac, and the sidebar, Files and Changes show the Mac's
directory to Alex, who asked for none of it. Agent 3 itself stays on the
Cloud, since a move of the conversation leaves every subagent where it is
(0287), and its next command runs where it ran before, though the answer
said it moved.

## Decision

`jush device move` moves the agent that runs it. The main agent's move moves
the conversation, as today; a subagent's moves only that subagent, the device
and the directory it works in from its next `shell` call, as `jush agent cwd`
moves its directory. The conversation, its main agent and its other agents
stay.

### What the model reads

* `move`: "Make another device where you work, or another directory there:
  `jush device move <device> <directory>`, … The main agent moves the
  conversation, and the device it leaves stays attached; a subagent moves
  only itself, and attaches nothing: a device only it works on is the
  conversation's while it works there. The move applies at once: commands
  already running finish where they are, every later command runs there."
* The group's entry in the capability index says "move where you work"
  instead of "move the conversation", and `attach` and `list` say that a
  subagent's move attaches no device.
* A subagent's answer names where it is now and where the conversation
  stays: "Moved you to alex-mbp (/Users/alex/src/shop); this conversation
  stays on the Cloud (/home/alex/shop)."
* Its working-directory context names the device when it is not the
  conversation's, as 0287 has it: "Your working directory is
  `/Users/alex/src/shop` on alex-mbp."
* A side question's move is refused, as its `jush agent cwd` is, before the
  device is looked at, so the refusal wakes no Cloud.

### What the user sees

Agent 3's directory changes where the page shows a subagent's directory,
such as the Files tab's directory menu, as `jush agent cwd` changes it. The
sidebar, Files and Changes of the conversation stay.

### The design to build from

* `move_to` takes the calling agent from the call
  (`Call::invocation.caller`): the main agent moves the conversation, as
  today. For a subagent it checks that the absolute directory exists on that
  device, admitted as a subagent's schedule watch is (0419), on any device
  the user owns, since the conversation reaches the device only once the
  subagent works there. Then `DeviceShard::move_agent` and
  `AgentServer::move_agent` write its `Placement { device, directory }`, as
  `change_cwd` does for a directory on its own device, and tell the pages
  and the device access.
* A device that only a subagent works on is reachable through that agent's
  placement, with the role `subagent` in `jush device list`, as one is
  today after a move of the conversation leaves a subagent behind; it is
  not attached to the conversation.
* A device that is not online fails the move, as a directory it does not
  have fails `jush agent cwd`.
* A subagent's job counts as that subagent's whether its call named the
  device or ran on its own device, so a detach spares the jobs of a
  subagent that works on the detached device, as `detach` says. A subagent
  that runs a call on a device and then moves there keeps one environment
  on it, which before held its jobs as named, so a detach stopped the
  commands of the subagent working there.
* A subagent that leaves a device only it worked on leaves the device
  unreached: commands it left running there go on, and their `jush` calls
  are refused, as after a subagent ends there.

## Spike

None: a subagent's placement on another device than the conversation's
already works, for one that a move of the conversation left behind.

## Prior art

* A process's `chdir` changes its own working directory, never its
  parent's or its siblings'
  ([chdir(2)](https://man7.org/linux/man-pages/man2/chdir.2.html)).
* tmux keeps a working directory for each pane, which `cd` in one pane does
  not change for the others
  ([tmux(1)](https://man7.org/linux/man-pages/man1/tmux.1.html)).

## Alternatives

* **Refuse a subagent's move**, as only the main agent pins. A subagent
  could still change its directory with `jush agent cwd`, so refusing the
  device alone would leave half of the same choice.
* **Move the conversation and its subagents with it**, as before 0287:
  agents in the middle of their work would go on somewhere their earlier
  steps did not happen.

## Open questions

None.
