---
status: proposed
---

# An agent reaches only the devices the product gives it

Supersedes in part:

- 0443 (The core runs agents; Jush's product is built on it): the mechanism of a
  port forward stays in the core.
- 0298 (An agent sees every device and is allowed one at a time) and 0334 (A
  shell runs on any attached device): they hold for Jush's server, and no longer
  for every core.
- 0368 (A program's page shows one conversation, through the program's own
  address): the attached devices in the device menu of a program's page.

This is the second of three records for 0443's eighth package, and builds on
0458.

## Problem

A program runs two teams' agents in one core, each in a container of its own. It
gives them no Jush command at all, with `commands: []`. The agent of the first
team can still write this `shell` call:

```json
{ "script": "cat /data/work/invoices.csv", "device": "Device (2)" }
```

It runs in the second team's container. The name is easy to guess: it is the one
Jush gives a second device. The program has no way to forbid it, since
`beforeCommand` hears of `jush` commands only, and the README does not say that
the shell reaches every device of the core.

In Jush's server this is right. Every device of a core belongs to one user,
whose agent may use the laptop and the build machine side by side. The rule that
an agent reaches all of them is the product's, and the core applies it to
everybody.

The commands of `jush device` are the same. An agent of a program that names no
`commands` can revoke the other team's device, forward a port to it and move its
conversation there, none of which the program asked for.

## Decision

A user of the web app sees no change. The agent reads a few words otherwise (see
"What the agent reads").

In the core, an agent works on the device of its conversation. It reaches
another one only when a plugin gives it:

```ts
const machines = definePlugin({
  id: 'machines',
  name: 'Machines',
  description: 'The build machine of each team.',
  // A shell call named the device `name`.
  shellDevice({ conversation, name }) {
    if (name !== 'build') {
      return { refuse: 'There is one other device, `build`.' }
    }
    return { device: `${teamOf(conversation)}-build`, directory: '/work' }
  },
})
```

Without such a plugin the `shell` tool has no field `device`, and its
description no word of it. A call that still passes one is refused as having
an unknown field.

### What the core gains

**`shellDevice` answers the device a call names.** It gives a device with the
directory the script starts in, a refusal that the agent reads, or nothing,
which passes the question to the next plugin. An error or no answer in 10
seconds refuses. The device is brought by 0458's `start` when it has no runner,
also one the core has not heard of, as for `conversation.update`. Without a
directory the script starts in the device's home, or where the agent works when
the device is its own. A conversation that names a version of the plugin is
answered by that version.

**A plugin command runs a script on a device**, with its own standard input,
output and exit code as the script's:

```ts
await call.runOn({ device: 'team-a-build', directory: '/work', script: 'tar c dist' })
```

The bytes go between the two devices and not through the plugin, as those of
`jush device shell` do today. The script stops with the command.

**A plugin moves an agent.** `call.move({ target })` moves the conversation, as
`conversation.update({ target })` does, and with `agent` a subagent alone.

**A plugin takes a device back.** `call.leaveDevice({ device })` stops what the
conversation runs there and closes its browser there. The files it wrote there
stay, its scratch files too, as they do when a user detaches a device.

The core remembers, for each conversation, on which devices it left something:
a command, or a file a message refers to. It uses that to let go of them when a
conversation is released or deleted, and a move keeps the device it left among
them. A fork starts with none.

**A plugin hears where a move came from.** `conversationMoved` gains `fromDevice`
and `fromDirectory`, so the server's plugin attaches the device the move left.

### What stays in the core

| Part | What it covers |
| --- | --- |
| The device of an agent | The conversation's target, and `jush agent cwd` for a subagent's directory |
| What the agent reads of it | Its name, system, `about` and directory, and that a move moved no files |
| Port forwards while they run | `core.portForwards.set(list)`: the runners' listeners, the way between two devices and its state. The core stores none; the list holds until the core closes. A forward that failed is tried again on the server's Retry, which stays a method of the core for the server and is not in the SDK |

Port forwards stay as a mechanism because a program cannot build one: both ends
are in the runners, and the core holds their connections.

### What moves to the server

| Part | What it covers |
| --- | --- |
| `jush device` | `list`, `show`, `current`, `shell`, `attach`, `detach`, `move`, `pair`, `revoke`, `install-command` and `forward` |
| Attached devices | Which devices a conversation has beside its own, their names, order and directories |
| Port forwards | The list, whether each is on, Settings › Port Forwarding |
| What the agent reads of them | The attached devices, and that the device a move left stays attached |

### The server's plugin

`devices` is a plugin of Jush's server, `fixed` as `instructions` is.

```text
 jush device shell --device build "make"
        |
        v
 plugin `devices`  -- attached devices, in the plugin's values
        |          -- pair, revoke, forward: the server, through the starter
        |
        |  shellDevice, runOn, move, leaveDevice
        v
 the core
```

- Attached devices are values of the plugin, and reach the page as its state, as
  pins do since 0451. The page's device menu stays, and its Detach is a call of
  the plugin's.
- What the agent reads of attached devices becomes a block of the plugin's,
  right after the core's block about the device. It says the same, but for the
  word *online* or *offline*: that was true only when the block was written, and
  `jush device list` tells it now. An earlier conversation keeps the blocks it
  has.
- Two of a conversation's devices never go by one name to its agent: a second
  `build` is `build-2`, as before. The page shows each by its own name and mark.
- Port forwards are in the server's `product.sqlite`. The server gives the core
  the list when it opens and at each change.

### What the agent reads

- The block of attached devices no longer says *online* or *offline*.
- The `shell` tool's field `device` reads "Another device to run on, by its
  name; the conversation's own when left out.", since a program's plugin decides
  what the name means.
- `jush device list` shows a device's role as `primary`, `attached` or none.
  The role `subagent`, for a device only a subagent works on, is gone: the
  plugin does not see where a live subagent works.
- The block names `jush device list` in every conversation, also in one whose
  list of commands leaves it out: the plugin does not see the list.
- A file on another device that a user's message refers to no longer attaches
  that device. The page lists it once the agent uses it.
- The guide says that `device:<id>/abs/path` links a file "on another device",
  not "on an attached device".
- The main agent that asks `jush agent cwd` for another directory reads that its
  directory "changes only as the conversation moves", and no longer how to move
  it, which the guide says.
- In a program's core, the guide no longer names `jush device move`. A file that
  a message refers to comes with the command `cat`, which reads it, in place of
  `jush device shell`, and with none when it is on another device than the
  conversation's.

### A program's page

`<jush-conversation>` keeps the menu that shows the conversation's device, and
Move in it for a program that gives its page the operation `choose_device`.
The attached devices, with Detach, are gone from it.

### What the SDK loses

- The commands `jush device *` for a program's agents, also in a conversation
  without `commands`.
- The field `device` of the `shell` tool, unless a plugin has `shellDevice`.
- `core.portForwards.list`, `create`, `update`, `remove` and `retry`; `set` and
  the state `core.state.portForwards` take their place.
- `attachedDevices` in a conversation's metadata.

### Data

- The split of the server's database, which no server has run yet, writes
  attached devices into the plugin's values and port forwards into
  `product.sqlite`.
- A core that a program made with an earlier version drops both as it opens. The
  devices a conversation had attached stay remembered as ones to let go of.

## Spike

- **The problem above.** With the published SDK 0.3.6551, a conversation created
  with `commands: []` ran a script on the other conversation's device by its
  name, `Device (2)`. It does the same on this branch, where the agent had just
  read `Attached devices: none.`
- **Read in the code:** a `shell` call already asks the product for the device
  it names (`DeviceResolver::named_device` in `crates/agent-tools`), so
  `shellDevice` answers a question that exists. A script on another device takes
  the calling command's own pipes (`run_on_device` in
  `crates/core-device-access/src/device_commands.rs`), so `runOn` moves no bytes
  through a plugin.

## Prior art

- The [OpenAI Agents
  SDK](https://openai.github.io/openai-agents-python/sandbox/guide/) gives a run
  one sandbox session, and an agent has no way to name another one.
- The [Claude Agent SDK](https://code.claude.com/docs/en/agent-sdk/typescript)
  runs an agent on one machine. A second one is a tool that the program writes.
- Demi, on Jush's `legacy` branch, asks the application for the Host of every
  action, and knows no list of Hosts.

Jush departs from the first two by giving a program the field in the `shell`
tool rather than a second tool, since a command on another machine is watched,
stopped and paged as any other is.

## Alternatives

- **Check the attached devices in the core.** The core would keep the list, the
  rule for who attaches, and the words for it, for a feature that Jush alone
  has.
- **A setting that turns the field off.** It would stay on for every program
  that does not know of it, and the problem above is one that nobody notices.
- **Let `beforeCommand` hear of a `shell` call's device.** A program would have
  to forbid what it never offered.
- **Only a core for each team.** It separates them, and is still the way to keep
  apart what must never meet. A rule that one agent reaches all devices should
  not be what a program finds out about later.
- **Move port forwards out whole.** The server would need the core's connections
  to the runners, a wider interface than a list.

## Open questions

None.
