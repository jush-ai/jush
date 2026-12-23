---
status: proposed
---

# A device in the core is an id whose runner the product brings

Supersedes in part:

- 0443 (The core runs agents; Jush's product is built on it): its Host contract
  is a channel to a `jush-runner`, and the word stays *device*.
- 0305 (A runner reaches its core over a channel whoever runs the core gives): a
  device is no longer created before its runner connects.
- 0327 (A core process runs on its own and several programs drive it): a runner
  that dials the process brings a token, and is not paired with a code.
- 0442 (Paired devices can be revoked, replaced, and marked ephemeral):
  replacing and ephemeral devices belong to Jush's server.

This is the first of three records for 0443's eighth package. 0459 takes the
agent's `jush device` commands out of the core, and 0460 the machines of
subscription accounts.

## Problem

A program gives each team's agent a container, which its platform keeps for 24
hours. In the morning somebody writes to the agent. Its first command waits for
the container to come back, and goes on waiting: the turn hangs until somebody
stops it.

The core knew that it needed the container, and told nobody. The program has to
watch each container, make a new device in time, move every conversation onto
it, and revoke the old one.

Jush's server has the same case and no such trouble: a stopped Cloud wakes when
a command needs it. The core does that for the Cloud alone, a kind of device
with an interface of 13 methods (`CloudDevice`) that a program cannot implement.

At the same time every core carries the parts of Jush's Devices page. A device's
record has 23 columns. Among them are the number that tells two devices with the
same logo apart, why the runner does not start with the computer, the proxy of a
subscription account's machine, and whether the device goes after 10 minutes
offline. A runner that dials a program's process prints a pairing code for a
person to type, which the program has to find in the container's output.

## Decision

A user of the web app sees no change.

For the core, a device is an id that the program chose. The program says how to
bring its runner, and the core asks for it when work needs the device:

```ts
const jush = await Jush.start({
  plugins: [chat],
  devices: {
    // Work needs this device, and no runner serves it.
    async start(device) {
      const box = await sandboxes.ensure(device.id)
      await device.spawn(['sandbox', 'exec', box.name, 'jush-runner', 'run', '--stdio'])
      if (box.isNew) {
        await device.announce('This is a new sandbox. Only the files under /data were kept.')
      }
    },
  },
})
const core = await jush.open('/srv/bot/cores/alex')
const desk = await core.conversations.create({
  model,
  target: { device: 'team-a', path: '/data/work' },
})
```

The morning's first command now calls `start`, waits for the container, and
runs. The conversation stays on its device, and the agent reads that the files
are new.

### The contract is a channel to a runner

0443 asks for a Host contract, and calls Jush's runner one adapter of it. The
contract is one level lower: how to start a `jush-runner` on a machine and carry
its standard input and output. `device.connect` and `device.spawn` are that
contract since 0305.

Anything that can run one program and carry its bytes is a device this way: a
container with `docker exec`, a machine over SSH, a sandbox behind an API. What
runs on it is the same everywhere: the shell, the record of changed files, the
`jush` commands inside a script, the browser, and commands that go on while a
connection is lost.

### What stays in the core

| Part | What it covers |
| --- | --- |
| A device | Its id, and three settings of the program: `name` and `about`, which the agent reads, and `route`, whether bytes between two devices may go direct |
| Its runner's last report | System, home, release, hardware, packages; kept as one document. The logo of its system, which a program's page draws, follows from it |
| Its connection | `connect`, `spawn`, a token for a runner that dials, the wait for a runner that dropped |
| Its work | Commands, files, `device.exec`, and the handover of commands to the next runner |

### What moves to the server

| Part | What it covers |
| --- | --- |
| Pairing | Codes, Add Device, the install command, replacing a device, ephemeral devices |
| Settings › Devices | When a device was paired, the number beside its logo, running as an administrator, starting with the computer, updates of the runner |
| The Cloud | That a device is the Cloud, when it booted, its reset, its session directories, its network policy |

Until 0459, the agent's `jush device` commands ask the server through the core's
starter for what only the server knows, such as which device is the Cloud. Until
0460, the core's record keeps the proxy and the storage report of the machines
that run subscription accounts.

### What the core gains

**A device needs no creation.** `core.devices.of('team-a')` is the device of
that id, and naming one in a target, running a script there, reading a file or
bringing its runner makes its record. `core.devices.list()` lists the devices
the core knows, and `device.remove()` forgets one: its commands are lost, its
token opens nothing, and a runner connected to it removes itself.

An id is letters, digits, `.`, `_` and `-`, and begins with a letter or a digit,
as a container's name does. The package's own runner keeps its state in a
directory of that name.

**The core asks for a device it needs.** `start(device)` is called when a
command, a file read or a script needs a device without a runner, after the
short wait for one that dropped. Work that needs the same device meanwhile waits
for the same call.

- When it returns and a runner serves the device, the work goes on.
- When it returns and none does, the device is away, as a paired laptop is that
  is closed. That is also the answer without a `start`, and the work waits or
  fails as it does today.
- When it throws, the work fails with the error's message, which the agent
  reads. A script of the program's own fails with `device_start_failed`.

A conversation's work waits for the end of `start` even when a runner serves the
device before that. The program's own `device.exec` and `device.files` do not:
`start` can so clone a repository on a new machine before an agent sees it.

A conversation that moves to another device meanwhile ends the wait of its
command, which says that it did not run.

**The core says when nobody uses a device.** A container costs money while it
runs. `stop(device)` is called once no command ran on the device and no
conversation there, nor a subagent that works there, did anything for
`stopAfter` milliseconds. Work that comes during the call waits for it, and then
`start` is called. The two are given together:

```ts
devices: { start, stop: (device) => sandboxes.pause(device.id), stopAfter: 600_000 }
```

**The calls outlive a connection.** The core asks again for a call that was not
answered before the program or its connection restarted. `start` may so be
called for a machine that starts already. In a process of its own that several
programs drive, the last program that connected says whether devices are started
and stopped, and one without `devices` leaves that as it is.

**The program tells agents about a device.** `device.announce(text)` reaches
each agent whose conversation reaches the device, before its next request. The
agent reads it once, and again only after its conversation was compacted, since
the summary may leave it out. Until now only a reset of the Cloud could say so,
in a text the core held. `about` is a standing sentence beside the device's
system, such as "It has no access to the internet." The Cloud's network policy
becomes one.

**A runner that dials brings a token.** The program asks for it, and gives it to
the container:

```ts
await docker.run('team-image', {
  command: ['jush-runner', 'run', '--backend', 'http://bot.example.com:4100'],
  env: { JUSH_DEVICE_TOKEN: await core.devices.of('team-a').token() },
})
```

Another `token()` ends the earlier one. A new container that takes the place of
the last one is this, and needs no `replace`. A runner paired before keeps the
token it has. `device.online()` resolves once a runner serves the device, which
a `start` whose runner dials waits for before it returns.

**A target is a device and a directory.** `{ device, path }` replaces the kinds
`cloud` and `device`. Without a `path`, work starts in the device's home. The
directory is made at its first use, as today, and a path from `~` is now also
taken before the device first reported its home.

### The server's part

```text
 Add Device, Settings › Devices, the Cloud's machine manager
                      |
                      v
 the server: product.sqlite     what kind a device is, when it was paired,
             pairing codes      its number, ephemeral, the Cloud's boot
             tokens
                      |
                      |  start, stop, a runner's connection,
                      |  name, about, route
                      v
 the core:   id, name, about, route, the runner's last report
```

- In Rust, `start` and `stop` are one method of the core's starter: it takes the
  id of a device and answers a hold, which lasts as long as the work. The
  Cloud's own rules, such as its lifetime and the server's capacity, count these
  holds. `core-api` implements the method over the program's two callbacks.
- The Cloud is a device like any other. A conversation on it has the target
  `~/sessions/<conversation>` there, which the server writes when it makes the
  conversation, and which the page still shows as the Cloud. Such a directory is
  in no project.
- A device's row is written before the core's record and goes before it. Opening
  the user's core finishes what a crash left between the two.
- The server joins its row with the core's facts for the page, as it does for
  the conversation list since 0454. The routes and what they answer stay.
- A user's name for a device is the core's `name`, kept once.

### What the SDK loses and changes

| Before | After |
| --- | --- |
| `core.devices.create()` | `core.devices.of(id)` |
| `core.devices.claim(code)` | `device.token()`, given to the runner |
| `claim(code, { replace })` | `device.token()` again |
| `claim(code, { ephemeral })` | `device.remove()` when the program ends the machine |
| `device.revoke()` | `device.remove()` |
| `device.elevate()` | None: only Jush's installer sets up a runner that can |
| `target: { kind: 'device', deviceId, path }` | `target: { device, path }` |
| `target: { kind: 'cloud' }` | None: a program never had one |
| A listed device's `kind`, `mark`, `claimedAt`, `startCommand`, `autostartUnavailable`, `elevation`, `ephemeral` | None |

### Data

- A core that a program made with an earlier version keeps its devices, their
  tokens and its conversations' targets. It drops what moves to the server.
- The split of the server's database, which no server has run yet, writes the
  server's part into each user's `product.sqlite`.
- The runner's protocol does not change. A runner that dials a program's process
  without a token is refused with a line that names `JUSH_DEVICE_TOKEN`. One
  whose token no open core holds loses its connection and keeps trying, since
  the program may open the core later.

## Spike

- **A new machine under the same id.** A conversation ran a command on a device,
  its runner was killed, and a runner with an empty home of its own connected as
  the same device. The next command ran there, with a new scratch directory. The
  agent was told nothing about the files that were gone, which `announce` adds.
- **No runner.** On a device that had been offline for 16 seconds, the agent's
  command was still waiting after 45 seconds, and ran as soon as a runner
  connected. A command sent within 2 seconds of the loss failed after 8.5
  seconds with "Device is offline", since the core waits 10 seconds for a runner
  that dropped and then gives up. The program saw only that the device's state
  became `offline`. With `start`, both cases are one: the core asks.
- **Read in the code:** a directory is stored as it was typed and made at its
  first use on any device (`crates/core-device-access/src/directories.rs`), so
  the Cloud's session directories need no kind of their own.

## Prior art

- The [OpenAI Agents
  SDK](https://openai.github.io/openai-agents-python/ref/sandbox/session/sandbox_client/)
  has a `SandboxClient` for each provider, with `create`, `resume` and `delete`,
  and a session with `exec`. `resume` first tries the sandbox that is still
  there. It is the shape of `start`: one call that answers a working machine,
  the old one or a new one.
- [Mutagen](https://pkg.go.dev/github.com/mutagen-io/mutagen/pkg/agent) starts
  its agent program on a remote machine through a `Transport` with the methods
  `Copy`, `Command` and `ClassifyError`, one for Docker and one for SSH. The
  contract is the start of the agent, and not the files and processes behind it.
- The [Claude Agent SDK](https://code.claude.com/docs/en/agent-sdk/typescript)
  runs on another machine through `spawnClaudeCodeProcess`: the program starts
  the process and gives its streams.
- Demi, on Jush's `legacy` branch, has a `Host` with about 20 methods for files
  and processes (`packages/shell/src/host.ts`). Its shell runs inside the
  program, so a Host needed no more than that.

Jush follows Mutagen and the Claude Agent SDK in where the contract lies, and
the OpenAI SDK in asking for the machine when work needs it.

## Alternatives

- **An abstract Host that a program implements, with the runner as one
  adapter.** This is 0443's wording. Jush's shell runs on the machine, and not
  in the program as Demi's does. The runner's protocol has 85 messages to a
  runner and 60 from it, for commands that outlive a connection, `jush` commands
  inside a script, changed files, Git, watches and the browser. A Host of files
  and processes alone would leave out most of that, and a full one would have
  the runner as its only implementation.
- **Keep creating a device first.** The program would keep a second id beside
  its own container's, and a crash between the two leaves a device nobody knows.
- **Only an event that a device is needed.** The core could not tell a program
  that is starting the machine from one that does nothing, so it could neither
  wait nor fail with a reason.
- **Leave out `stop`.** The server needs it for the Cloud, and a program that
  builds it from the outside cannot stop a machine without racing the next
  command.
- **Keep pairing codes for a process of its own.** A code exists for a person
  who carries it from one screen to another. A program starts the container
  itself, and can give it a token.

## Open questions

None.
