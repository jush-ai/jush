---
status: proposed
---

# A conversation may use the skills on its device

## Problem

Alex keeps his own skills on his build machine, `build-box`, in
`~/.agents/skills`, where Codex and other agents that follow the Agent Skills
convention find them. A Jush conversation that runs on `build-box` never
offers them to the model: Jush offers only the skills of the sources Alex
added in Settings › Skills and the skills of the project directory. To use
`~/.agents/skills/release-notes` in Jush, Alex has to push it to a Git
repository and add that repository as a source, then keep two copies in step.

The project search's design says it never reads the user's home, and the
instruction files' design says why: a home differs between the devices a
conversation moves to. This record changes that for skills alone, behind a
switch; instruction files still never come from a home.

## Decision

Settings › Skills gains one switch, **Use skills on devices**, off by default.
While it is on, each conversation is also offered the skills in
`~/.agents/skills` of its primary device, the device its commands run on, the
Cloud included. These are *device skills*.

```text
Skills
Packaged workflows the agent can follow.

Use skills on devices                                          [ off ]
Conversations also use the skills in ~/.agents/skills on the device
they run on.

Global                                                 [Add Source…]
...
```

* **Which skills.** Every skill below `~/.agents/skills` of the primary
  device, found by the same rules as a project's skills: symlinks followed, a
  directory with a `SKILL.md` is a skill, and a skill that sets
  `disable-model-invocation` is never offered. `~/.claude/skills`, and any
  other agent's own directory, is not read.
* **Where they stay.** Their files stay where they are, and the catalog names
  each `SKILL.md` at its own path, as it names a project skill's. Jush copies
  them to no other device and stores none of their files.
* **Another device.** A conversation that moves to another device is offered
  that device's skills from its next request, and no longer the first one's.
  An attached device's skills are never offered.
* **Names.** When two skills share a name, the nearer one is offered: a
  project skill over a device skill, and a device skill over a source's skill.
  A shadowed skill is logged, as today.
* **Changes.** A skill added to, changed in or removed from
  `~/.agents/skills` reaches the catalog of the next request, as a project
  skill's change does. On macOS, where a runner keeps at most 64 watches of
  single files and folders outside a watched tree, a device with more skills
  than that left keeps the catalog of its last search until the runner
  reconnects, as a project outside a working tree with as many skills does.
* **The switch.** Turning it on or off changes the catalog from the next
  request of every conversation. It is the user's, not a workspace's or a
  device's.
* **The agent.** The catalog lists a device skill as it lists a project
  skill, at its path. `jush skills` manages only sources, as it does not list
  a project's skills either; its summary says that a skill another tool
  installs reaches this conversation only from `~/.agents/skills` of its
  device while device skills are on.
* **The page.** Settings › Skills shows the switch, not the skills each
  device has, since no page state asks a device.

The design to build from:

* **Search.** The project search becomes the search of *local skills*, the
  skills read where they are on a device (`local.rs`, `LocalSkill`), and
  takes the skills directories it reads, in their order: `.agents/skills`
  and `.claude/skills` for a project, and `.agents/skills` alone for a home.
* **Request.** The manifest gains `home_search`, the key of the plugin's
  value that turns the search on for a user while it is `true`, and
  `Request` gains `HomeSearch { user, conversation, directory, paths }`,
  where `directory` is the primary device's home. `Reply::Project` becomes
  `Reply::Search`, the answer of both searches. The backend reads the switch
  before it searches, so while it is off no home is read, no device is
  watched for it and no request waits for it.
* **Keeping.** The backend keeps a plugin's home search in the same `Kept`
  as its project search, keyed by the plugin and what it searches, a project
  directory or the home, whose entries are already per device, so
  conversations on one device share one search of its home. A context request
  reads where its conversation works once and waits for both searches
  together. The home comes from `devices().home(device)`, known while the
  device's runner is connected; until then the search answers that the device
  is not running, and the device's coming online searches again. A search
  whose conversation moved to another device meanwhile is run again at once
  for another conversation that still uses the entry, since a search that
  failed watches nothing that would wake it.
* **Context.** `Request::Context` gains `home: Option<Value>`, what the home
  search last found, beside `project`.
* **The switch's value.** The plugin stores it as one value of its own,
  `device_skills`, beside the sources, under a key no source's id, which is
  hexadecimal, can take; none is off. A release before this one reads every
  value of the plugin as a source and would fail on it, so the control schema
  takes a step that rewrites nothing and only names the value in its text:
  an upgrade to it keeps a snapshot, and a rollback restores it. The page state gains `deviceSkills`, and
  the page the method `set_device_skills { enabled }`. A change asks the
  backend to forget every home it keeps for the plugin, through a new
  `PluginPort::home_searches_changed`, so the next request searches again
  instead of waiting for a file to change.
* **Older parts.** A runner meets nothing new: the search reads files and
  subscribes to them as a project search does. A stored state without the
  switch's value reads as off, and a rollback restores the snapshot the
  schema step kept.

## Spike

* **Whether a search of a home is cheap.** A home search reads the same way
  as a project search with one skills directory: one round lists
  `~/.agents/skills` and reads whether `~/.agents` is there, and the next
  reads every skill's `SKILL.md` in one request. On a development runner whose
  `~/.agents/skills` held 302 skills, the search took two rounds and 356 ms,
  and the turn that waited for it 546 ms. The catalog then listed 66 of them
  and said the others were not listed, as its 8,000-character budget does for
  any source.
* **What a search that changes no file is told.** `Kept` searches again on a
  watch or a device's return, and forgets its entries when the plugin is
  switched (`Kept::forget`). The switch takes the same `forget`, so no third
  reason to search is needed: the next request starts a new search.

## Prior art

* **Codex** reads `$HOME/.agents/skills` for the user, `.agents/skills` from
  the working directory up to the repository's root, and
  `/etc/codex/skills` for the machine, and offers them all, with no switch
  for the user's directory
  ([Build skills](https://learn.chatgpt.com/docs/build-skills)).
* **The Agent Skills client guide** names `~/.agents/skills` the
  cross-client user directory and says a project skill overrides a user
  skill of the same name
  ([Adding skills support](https://agentskills.io/client-implementation/adding-skills-support.md)).
* **Claude Code** reads `~/.claude/skills`, its own directory.
* **VS Code Remote** keeps settings that apply only on one remote machine.

Jush departs in two ways. A conversation can move between devices, so the
skills it is offered depend on where it runs, and the switch is off by default
so that nothing changes until the user asks for it. Jush reads only the
cross-client directory, not another agent's own.

## Alternatives

* **Import a device's skills as a source.** The device's skills would reach
  every device and the catalog would not change with the device, but they
  would be a copy to sync, which is the work the user wants to avoid.
* **A switch per device.** More control than one user needs to start with; a
  device can keep an empty `~/.agents/skills`. It can be added later without
  changing this design.
* **On by default.** Codex and Claude Code read the user's directory
  without asking, but there the directory is on the one machine the agent
  runs on. In Jush it would change, unasked, what every existing
  conversation is offered, differently on each device, so it starts off.
* **Read `~/.claude/skills` too.** Claude Code's skills may name Claude Code's
  tools, and the cross-client directory is the one meant for every agent.

## Open questions

* Whether a runner on macOS should watch a skills directory as one tree,
  which would lift the 64-watch limit for project and device skills alike.
  It is a runner change of its own.
