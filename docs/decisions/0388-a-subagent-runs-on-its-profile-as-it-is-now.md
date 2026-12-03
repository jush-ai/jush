---
status: proposed
---

# A subagent runs on its profile as it is now

Supersedes: 0035 (A resume may change the profile), the part that a child's
instructions and Context are its record's, and that a later change of its
parent's setup reaches it in no round.

## Problem

A user runs a conversation whose agent has spawned a subagent on the profile
*reviewer*, which uses Sonnet at medium effort. The user opens Settings ›
Subagents and moves *reviewer* to Opus at high effort. The subagent's row
still names Sonnet, medium, and so does its next answer: `jush agent send`
reaches it on what it was spawned with, and so does `jush agent resume`
without `--profile`. Only a new spawn, or `resume --profile reviewer`, runs
on Opus.

The conversation's own model works the other way: the model the user chooses
in the composer lands at the root's next request, in the turn that runs or in
the next one. A user who changes a profile expects the same of the agents that
run on it, and reads the panel's old model as the edit not having been saved.

## Decision

A child runs on its setup as it is now: its profile's model, effort, Context,
instructions and spawning right, or, for a child spawned without a profile,
its parent's. A change reaches it as the composer's choice reaches the root:
at its next request.

- **A running child.** Saving one of the user's profiles gives every live
  child whose record names it, in every open tree, the profile's setup. The
  model lands at the child's next request, compacting first when its history
  is over the new window, as any model switch does; the instructions are in
  the system prompt of that request; the spawning right holds from its next
  `jush agent spawn`. A child waiting for its next message runs its next
  request on the new setup.
- **A child that inherits.** A child spawned without a profile follows its
  parent: when the user switches the conversation's model, or the parent's
  own setup changes by any rule here, the child takes the parent's model,
  effort, Context and instructions at its next request, and so do its own
  inheriting children in turn.
- **A workflow's profile.** Its file lives on a device and is not watched, so
  a child on it reads the file again at each message that reaches it (`jush
  agent send`, a reply to its question, a resume) and when its tree opens,
  and takes what it finds at its next request. An edit of the file while the
  child works through a round reaches it at its next message, or when the
  user next saves a profile.
- **Which profile a name means.** A profile's name means what the
  conversation's Workflow menu means by it now, as `jush agent resume
  --profile` reads it today: a child of a workflow's profile, in a
  conversation that has since chosen another workflow, follows that
  workflow's profile of the name, or the user's when it offers them, and
  keeps its setup when neither has one.
- **An archived child.** `jush agent resume` without `--profile` reads its
  profile, as one with `--profile` does today, so it goes on, on the profile
  as it is when it is resumed.
- **A child of a conversation that is not open.** Opening its tree restores
  each live child on its profile as it is then.
- **What shows.** The child's bar in the Agents window, `jush agent list` and
  `jush agent show` name the model and effort its next request uses: the
  profile's, from the moment the edit is saved. `list` and `show` printed no
  model before; they gain a model and an effort column, and `list` names the
  root's too. Each earlier request keeps the model it ran on.
- **A profile that cannot be followed.** A child whose profile was deleted,
  or became unavailable (entry gone, model dropped, effort no longer offered),
  goes on with the setup it last took, which the user chose; only a spawn
  refuses an unavailable profile. Its bar shows the profile as a warning tag,
  whose tip says the profile is unavailable and the child keeps the settings
  it last used; `list` and `show` print the profile as `name (unavailable)`.

### Who owns what

The profile owns the setup of the children that run on it, and a parent owns
its inheriting children's. The child's record keeps the profile's name, and
its `model`, `context_limit`, `instructions` and `can_spawn_subagents` become
what it last resolved: the one fallback for a profile that cannot be
followed, never a second owner.

```text
Settings › Subagents          agent server (open trees)
  save "reviewer" ───────────► for each live child with profile "reviewer":
                                 record's setup = profile's
                                 session.update_model(switch)   // next request
                               then each inheriting child below, the same
composer switch (root) ──────► each inheriting child below the root, the same
send / resume / restore ─────► resolve the record's profile now (a workflow's
                                 from its file), else keep the record's setup
```

The settings path that creates, saves or deletes a profile, the page's and
`jush agent profiles` alike, tells the agent server; each open tree then
resolves each live child's profile in one pass, which runs on its own and
holds up neither the save nor the composer's switch. A pass that a message
starts looks at the recipient, and at a child below only when its parent's
setup changed. A node's instructions become its own state, read by the
system prompt at each request, rather than fixed when its session is
assembled.

### Performance

- The first request after a change of model or instructions reads the whole
  history uncached: one cache write of its size, as any model switch makes.
- A workflow child's message reads its workflow file from the device once,
  as a spawn on it does.

### What older data meets

A record from before has the profile's name and the setup it was spawned
with. It follows from its next message, resume or restore on, or at once if
it is live when its profile is next saved or its parent's model next
changes. Nothing is migrated.

## Spike

None. A live session takes a model switch today (`Session::update_model`),
and a child's Context is read from its record at each request
(`context_window` in `crates/agent-server/src/node/mod.rs`).

## Prior art

- The conversation's own model in Jush lands at the root's next request.
  This record gives a subagent the same rule.
- Claude Code reads a subagent's `model` from its definition file
  ([subagents](https://code.claude.com/docs/en/sub-agents)); its
  documentation does not say whether a running or resumed subagent follows an
  edit of that file.

## Alternatives

- **Keep the spawn's settings (today).** Predictable for the parent, but the
  user's edit seems lost, and the only way to apply it is a resume naming the
  profile again.
- **Apply at the child's next message rather than its next request.** A
  child working through a long round would stay on the old model until it
  ends, unlike the root, which switches at its next request.
- **Copy the edit into every child's record, open or not.** It would write
  into the store of every conversation the user has; resolving at resume and
  restore reaches the same result with no such write.
- **Watch a workflow's file for its live children.** It would switch them
  mid-round, but would hold a watch on a device for each workflow a live child
  runs on; a message is when the parent's direction to it changes anyway.

## Open questions

None.
