# @jush-agent/sdk

Jush's agents in your program. The SDK starts `jush-core`, the process your
program's cores run in, and gives your program the cores, their
conversations, providers and devices, and plugins whose commands the agents
run: Jush's, such as the browser, and your own, under `jush` or by names of
their own.

A core is one Jush: its conversations, provider entries, devices and
settings, kept in a directory you choose. A team bot, for example, opens one
core for each team it serves.

## Install

```sh
npm install @jush-agent/sdk zod
```

The package installs the executables of your machine's platform, macOS,
Linux or Windows on x86-64 or ARM64, from its optional platform packages,
such as `@jush-agent/sdk-linux-x64`. It runs on Node.js 22 or later, Bun and
Deno. `zod` defines your plugins' command arguments.

## Quick start

The following program opens a core whose agents edit files and read web
pages, gives it an Anthropic API key and a device on your machine, and runs
one turn:

```ts
import { Jush } from '@jush-agent/sdk'
import { file, web } from '@jush-agent/sdk/plugins'

const jush = await Jush.start({ plugins: [file, web] })
const core = await jush.open('./data/team-a')

const provider = await core.providers.create({
  source: 'vendor',
  vendorId: 'anthropic',
  apiKey: process.env.ANTHROPIC_API_KEY,
})
await core.devices.of('here').spawn()

const conversation = await core.conversations.create({
  model: { providerId: provider.id, modelId: 'claude-sonnet-4-5' },
  target: { device: 'here', path: '/srv/work' },
})
const turn = await conversation.run('Draft the notes for this week from the git log')
console.log(turn.outcome, turn.text)

await jush.close()
```

`turn.outcome` is `finished`, `failed` or `stopped`; `turn.text` is the text
the agent wrote after your message, and `turn.blocks` everything it did.
Blocks read back as a page, as after a dropped connection, come in the light
form the app's list holds: a tool call without its output's text, and with
only the description of a long input, and thinking without its text. The
answer's text is whole.

## Cores

`Jush.start()` starts one `jush-core` process for your program, and
`jush.open(dir)` opens a core in it, creating the core when `dir` is absent
or empty. A process holds any number of cores. Open the same directory again
later, and the core has everything it had: conversations, provider entries,
devices and settings.

A core is open in one process at a time; opening it in a second fails with a
`JushError` whose `code` is `core_open`.

`core.close()` closes one core, and `jush.close()` closes every core and ends
the process. A turn still running when its core closes stops there, and Jush
takes it up again when the core opens again.

`jush-core` and the runners the SDK starts write their logs to your
program's standard error.

## A process of its own

`Jush.start()` ties the process to your program: when your program stops,
for example to deploy a new version, every core closes, and a running turn
stops until the core opens again. To keep the cores running while your
program restarts, or to share them between several services, run
`jush-core` on its own, as a server:

```sh
export JUSH_CORE_TOKEN=7f3c9e2a51d84b06
export JUSH_RELEASE=node_modules/@jush-agent/sdk/release:node_modules/@jush-agent/sdk-linux-x64/release
node_modules/@jush-agent/sdk-linux-x64/bin/jush-core serve --listen 127.0.0.1:4100
```

`jush-core` is in your platform's package. `JUSH_RELEASE` lists the
`release` directories of the SDK and of each platform package, as `PATH`
does, so the cores' devices run Jush's commands. Each of your services
connects with the same token:

```ts
const jush = await Jush.connect({ url: 'http://127.0.0.1:4100', token, plugins: [chat] })
const core = await jush.open('/srv/bot/data/team-a')
```

- Opening a directory the process holds already answers the same core, with
  its conversations and turns as they went on while your program was away.
- `jush.close()` disconnects and closes nothing; `core.close()` closes the
  core for every service.
- Each connection declares its plugins again, and the last declaration of a
  plugin's id stands: a new version of your program changes the commands
  of every conversation at once. A connection that passes `addresses`
  declares them in place of those before; one without them keeps them.
- [Jush's plugins](#jushs-plugins) are shared: every core has each one that
  any of your services adds, until the process ends.
- `SIGTERM` or Ctrl-C stops the process, which closes every core. Your
  program connects again by itself once the process is back, declares its
  addresses and plugins and opens its cores again, and goes on.

The process answers only your services and its runners. A call from
outside, such as a plugin's sign-in return, reaches your server at an
address of yours, which hands it on: see
[Your server's addresses](#your-servers-addresses).

A runner reaches a process of its own over the network, with a token your
program makes for its device: see
[Runners that dial the process](#runners-that-dial-the-process).

## Providers

A provider entry is what a core's agents call models with. Create one with
an API key of a vendor, such as `anthropic`, `openai` or `google`:

```ts
const openai = await core.providers.create({ source: 'vendor', vendorId: 'openai', apiKey: process.env.OPENAI_API_KEY })
```

Or with an endpoint that speaks a vendor's protocol, such as a gateway or a
model server of your own; `providerType` is the protocol, `anthropic` when
absent:

```ts
const gateway = await core.providers.create({
  source: 'compatible',
  providerType: 'openai',
  label: 'Team Gateway',
  baseUrl: 'https://gateway.example.com/v1',
  apiKey: process.env.GATEWAY_KEY,
})
```

The models each entry offers are in the core's state, as
`core.state.models.providers`, each with its `providerId` and `models`.
`core.providers` also lists, updates and removes entries.

### Subscriptions

A subscription entry signs in with an account instead of a key: `codex` for
ChatGPT, `claude-code` for Claude, or `grok-build` for Grok. The user
confirms the sign-in in a browser. Its stages are in `core.state.logins`:

```ts
const signIn = await core.providers.signIn({ providerType: 'codex' })
const stop = core.on('state', (state) => {
  const login = state.logins.find((each) => each.id === signIn.id)?.login
  if (login?.status === 'pending' && login.verificationUrl !== null) {
    showToUser(`Open ${login.verificationUrl} and enter ${login.userCode}`)
  } else if (login !== undefined && login.status !== 'pending') {
    stop()
  }
})
```

When a login's `needsCode` is true, the user signs in at the address
instead, and you hand the code the page shows to `signIn.submitCode(code)`.
`signIn.cancel()` stops it.

`claude-code` works through its vendor's own command-line tool, Claude Code,
which runs on a device. Name one, and Jush installs the tool there, signs in
with it, and runs every request of the account there:

```ts
await core.devices.of('claude').spawn()
const signIn = await core.providers.signIn({ providerType: 'claude-code', device: 'claude' })
```

- The account's sign-in is kept on that device, in the directory of its
  runner, and whoever has a shell there can read it: use a device no
  conversation works on, so no agent reaches it. On a Mac, Claude Code keeps it
  in the login keychain, where it stays when you remove the account.
- The device is one like any other: [start it when work needs it](#starting-a-device-when-work-needs-it),
  and keep the runner's `--home` as long as the account.
- `core.providers.accounts(id).signIn({ device })` signs in another account, on
  the same device or on one of its own.

An entry can hold several accounts: `core.providers.accounts(id)` signs in
another one, and lists, activates, orders and removes them. Once an entry
holds two or more, its `rotation` says which account each agent uses:
`manual` the active one, `in_order` the first in their order that is not used
up, and `smart` first the one whose quota resets soonest, since what is left
at a reset is lost:

```ts
await core.providers.update(entry.id, { rotation: 'smart' })
```

## Devices

A device is a machine the agents run commands on, served by a
`jush-runner`. You choose its id, such as your container's name, and nothing
is created first: `core.devices.of('team-a')` is the device of that id, and
the core knows it once you use it. An id is letters, digits, `.`, `_` and `-`,
and begins with a letter or a digit.

`device.spawn()` starts the package's own runner on your program's machine.
Give it a command to start a runner elsewhere, such as in a container; each
device's runner keeps its state in a directory of its own, `--home`:

```ts
const box = core.devices.of('box-7')
await box.spawn(['docker', 'exec', '-i', 'box-7', 'jush-runner', 'run', '--stdio', '--home', '/var/lib/jush'])
```

`spawn()` resolves once the runner serves the device, and answers the
runner's child process. It fails when the command exits before, or when no
runner comes on its channel within 30 seconds, and then ends the command.

A runner that reaches the core some other way, such as over SSH or a socket,
connects with `device.connect({ readable, writable })`, the standard output
and input of a runner already started. It resolves as `spawn()` does, with
`ended`, which resolves once either end closed.

### Starting a device when work needs it

A core keeps its devices, but not their runners, and a container may be gone
by the time somebody writes to its agent again. Tell Jush how to bring a
device, and the core asks for it when a command, a file or a script needs
one that no runner serves:

```ts
const jush = await Jush.start({
  plugins: [chat],
  devices: {
    async start(device) {
      const box = await sandboxes.ensure(device.id)
      await device.spawn(['sandbox', 'exec', box.name, 'jush-runner', 'run', '--stdio', '--home', '/var/lib/jush'])
      if (box.isNew) {
        await device.announce('This is a new sandbox. Only the files under /data were kept.')
      }
    },
    stop: (device) => sandboxes.pause(device.id),
    stopAfter: 600_000,
  },
})
```

- `start(device)` is one call for all the work that waits for the device.
  Once it resolved, the work goes on. When it throws, the work fails with the
  error's message, which the agent reads.
- `start` may set the machine up after `spawn()`: your own `device.exec` and
  `device.files` run once a runner serves the device, while the agents wait
  for the end of `start`. Do not wait in it for a turn of a conversation on
  the device, which waits for `start` itself.
- When it resolves and no runner serves the device, the device is away, as
  every device without a runner is when you give no `start`: an agent's
  command waits until a runner comes, and `device.exec` and the file methods
  fail with `device_offline`.
- `stop(device)` is called once no command ran on the device and no
  conversation there worked for `stopAfter` milliseconds. Work that comes
  meanwhile waits for it, and then `start` is called. Leave out both to stop
  devices yourself.
- After a restart of your program or its connection the core asks again for
  what was not answered, so `start` may be called for a machine that is
  starting already.
- A runner that drops, as when the network breaks, has 10 seconds to come
  back before the core asks for the device, and one that was connected when
  the core closed has 30 seconds after the core opens.

With `Jush.connect`, give every program of the process the same `devices`: the
last one that connected says whether devices are started and stopped and which
rules [their files](#files-jush-keeps-on-a-device) follow, and the last one
that opened a core starts and stops that core's.

### Files Jush keeps on a device

Each conversation has a scratch directory on its device, and its browser a
profile and recordings. A runner removes a file that nobody used for 30 days,
and the ones used longest ago first while the scratch directories hold more
than 20 GB, or the browsers' files more than 10 GB. `devices.storage` sets other
rules, where `null` sets no limit:

```ts
const GB = 1024 ** 3
const jush = await Jush.start({
  devices: {
    storage: {
      temporary: { unusedDays: 7, maxBytes: 5 * GB },
      cache: { unusedDays: 7, maxBytes: null },
    },
  },
})
```

### What agents read about a device

An agent reads its device's name and system. `device.update({ name, about })`
sets the name, which is the id until then, and a sentence of your own beside
the system:

```ts
await device.update({ name: 'Team A', about: 'It has no access to the internet.' })
```

`device.announce(text)` tells the agents of each conversation that reaches the
device something that happened to it, before their next request. They read it
once, and again only after their conversation was compacted. Announce what an
agent cannot see by itself, such as that its files are new.

`route` in `device.update` is `automatic`, `direct` or `server`: whether bytes
between this device and another may go from one to the other without passing
through the core.

### Forwarding a port to another device

`core.portForwards.set` lets the programs of one device reach a port of
another, such as a database from the container an agent works in:

```ts
await core.portForwards.set([
  { id: 'team-a-db', listenDevice: 'team-a', listenPort: 5432, connectDevice: 'db-host', connectAddress: 'localhost:5432' },
])
```

- `team-a`'s runner listens on `127.0.0.1:5432`, for the programs of that device
  only, and each connection reaches `localhost:5432` as `db-host` sees it.
- The list takes the place of the one before, and an empty one ends every
  forward. The core keeps it until it closes, so set it each time you open the
  core.
- `core.state.portForwards` says what each forward does now, by its `id`:
  `listening` with its open connections, or `portInUse` while another program
  holds the port. A forward whose runner said nothing yet is not in it.
- A core an earlier release made kept its forwards itself, and drops them when
  it opens.

### Runners that dial the process

A runner that your program cannot reach, such as one in a container on
another host, dials a [process of its own](#a-process-of-its-own) instead. Give
it the address and the token of its device:

```ts
const device = core.devices.of('team-a')
await docker.run('team-image', {
  command: ['jush-runner', 'run', '--backend', 'http://bot.example.com:4100'],
  env: { JUSH_DEVICE_TOKEN: await device.token() },
})
await device.online({ signal: AbortSignal.timeout(60_000) })
```

- The runner connects again by itself after it or the process restarts.
- A token opens the core that made it, while that core is open. Until then the
  runner keeps trying.
- `token()` makes a new token each time, and the one before opens nothing from
  then on: a new container takes the place of the last one.
- `device.online()` resolves once a runner serves the device. In `start`, wait
  with it for a runner that dials, since the work goes on once `start`
  resolved. It rejects once you close the core.

### Updating a runner

A runner that gets `SIGTERM`, or whose channel ends, leaves the commands it
runs to the next runner of its device, as when your program or a service
manager restarts it for an update. They go on meanwhile, and the next
runner, of the same release or a later one, takes them over and reports
their output and exit; a command's own `jush` calls wait up to 30 seconds
for it. Signal the runner's process alone: a service manager that signals
every process of the service, as systemd does unless the unit says
`KillMode=process`, stops the commands too. `SIGINT`, as Ctrl-C sends, stops
the commands with the runner, and so does removing the device.

### The language and time zone of the agents' work

`commandLocale` names the time zone and languages of the agents' work, which
are UTC and `en-US` until you set it. Each turn tells the model the time in
that zone, and a day that an agent names, as in
`jush history search --after 2026-10-14 README`, is a day there. A
conversation's browser starts in both: a site shows its text in that language,
and a page its times in that zone. A script itself keeps the device's own time
zone and language:

```ts
await core.updatePreferences({ commandLocale: { timeZone: 'Asia/Shanghai', languages: ['zh-CN'] } })
// Back to UTC and en-US:
await core.updatePreferences({ commandLocale: null })
```

A conversation's browser takes them as it starts, as it takes the color
scheme: one already open keeps its own until it starts again, after its
last tab closed.

### Scripts outside a conversation

`device.exec(script, options)` runs a script on a device as the agent's shell
runs a command, for work that is no conversation's, such as a filter a
chat message goes through before the agent hears of it. No transcript holds
it, and no model reads it:

```ts
const { exitCode, stdout } = await device.exec('bun filter.js', {
  cwd: '/work/filters/release-notes',
  env: { CHAT_TOKEN: token },
  stdin: JSON.stringify(event),
  timeout: 10_000,
})
```

- It starts in `cwd`, the home directory of the device's runner by default,
  with `env` above the device's environment; `env` reaches the script's
  process and no file on the device.
- It resolves once the script exited, whatever its status, with its
  `exitCode`, `stdout` and `stderr` read as UTF-8. A device keeps 16 MiB of a
  script's output and leaves out the middle of more, and a read of it that
  failed keeps only its first and newest bytes; `leftOutBytes` counts what is
  missing.
- Each run is a job of its own, so runs on one device go side by side.
- The request, the script and `stdin` with it, is JSON of at most 1 MiB.
- A device whose runner drops keeps running the script, and the result comes
  once the runner is back. `timeout`, in milliseconds, bounds the wait; 0, the
  default, sets no limit. A script past its time gets `SIGTERM`, and
  `SIGKILL` 5 seconds later if it is still running.
- A runner that ends, or whose connection breaks, after the core sent it the
  whole of `stdin` but before the script read all of it, loses the rest: the
  script reads the input's end there, as a program whose `ssh` client went
  does.
- `signal` stops the script, and the promise rejects with its reason, as a
  `fetch`'s does. The end of your program's connection to the core stops it
  too.

It rejects with a `JushError` only when the script has no exit status:

- `device_offline`: no runner served the device, and the script never ran.
- `device_start_failed`: your `start` threw, and the script never ran.
- `command_timed_out`: it ran past `timeout` and was stopped; what it printed
  is in `error.body.output`.
- `device_lost`: the device lost it; its runner was away when it was to be
  stopped; or the runner's connection broke before the core sent it the
  whole of `stdin`.
- `backend_closing`: the core closed while it ran. The device stops the
  script when it connects to the core again.

### Removing a device

`device.remove()` forgets a device: its token opens nothing from then on, the
commands running on it are lost, and the commands of a conversation whose
target it is fail until `update({ target })` names another. A runner connected
to it exits and removes its `--home`, or only its own files there when
`--home` is the home directory, holds it, or is a filesystem's root, such as a
volume's mount point.

### Sandboxes that expire

A sandbox that your platform keeps for a while, such as a container that lives
for 24 hours, needs no device of its own. The device stays, and each sandbox
is the machine behind it for its time: when the next command finds no runner,
`start` makes a new sandbox, starts a runner in it for the same device, and
announces that the files are new. The conversations stay where they are.

What has to outlive a sandbox lives on a volume your platform keeps across
sandboxes. What the old one held besides, its files, the agents' scratch files
and the browser profiles on it among them, went with it.

## Conversations

`core.conversations.create()` takes the conversation's `model` and `target`,
the device its commands run on and the directory they start in, such as
`{ device: 'team-a', path: '/data/work' }`. The directory is made at its first
use. Without a `path`, or with one from `~`, work starts in the home of the
device's runner. `core.conversations.open(id)` takes a conversation created
earlier, and `conversation.update(patch)` changes the
same fields later.

A core keeps what an agent needs of a conversation, and your program the
rest: its title, whose it is, whether it is closed. The `id` ties the two
together. Name one of your own, a UUID, and write your record first: a
creation repeated with it, as after a crash, answers the conversation it made.

```ts
const ticket = await db.tickets.insert({ id: randomUUID(), title: 'Refund of order 1042' })
const desk = await core.conversations.create({ id: ticket.id, model, target })
```

`core.conversations.list()` answers every conversation of the core, the one
last active first: its `id`, `target`, `model`, times, its `status`, such as
`running`, `completed` or `error`, and `waitsForUser`, how many of its commands
wait for the user.

A conversation at rest still holds something on its devices: a browser, with
its sign-ins, and scratch files. `conversation.release()` frees them, such as
when a ticket closes. A device that is away does so once it is back, unless the
conversation went on by then. The history stays, and the next message goes on as
usual. A conversation that runs is refused with `turn_in_flight`.

A core an earlier release made kept titles, workspaces, projects, archives,
pins, drafts and suggested replies. It drops them when it opens, so read what
you want of them first, with that release: `core.conversations.list()`, and once
more with `{ archived: true }`, answers each conversation with its title,
workspace, project and pin, and `core.workspaces` and `core.projects` list
those. No method answers a draft or a message saved for later. A conversation in
a project works in the project's directory from then on, and an archived one is
released.

Each conversation's browser has a profile of its own, so a sign-in made in
one conversation is not seen in another. Conversations that name the same
`browserProfile` on one device share its browser instead: a site one of them
signs in to is signed in for the others, and each keeps its own tabs. The
profile is the directory `~/.jush/browser-profiles/<name>` on the device,
made at its first use; list, copy or remove it as any directory.

```ts
const triage = await core.conversations.create({ model, target, browserProfile: 'support' })
const refunds = await core.conversations.create({ model, target, browserProfile: 'support' })
// Back to a profile of its own, from its next browser command on:
await refunds.update({ browserProfile: null })
```

Every agent of a conversation, its subagents included, reads Jush's system
prompt unless the conversation names a `systemPrompt`, your whole text in
its place. After it, Jush writes the index of the conversation's commands
and the line naming the model that serves it, and a subagent's profile's
instructions after those. A change made with `update` reaches each agent
from its next request, and `systemPrompt: null` gives Jush's back.

`commands` lists the commands the conversation's agents have, Jush's and
your plugins' alike, each by its path without `jush`: a group, such as
`browser`, names every command under it, and a leaf, such as `file view`,
names that one. Your plugin's commands are named by their group's name, not by
the plugin's id. A command the list does not name is not in the agent's
prompt, and running it answers as for a command that does not exist; a plugin
the list names no command of gives no context either. `jush shell`, which
reads what the shell tool cut short, stays whatever the list says. Without a
list the agents have every command, those of [the plugins you
added](#plugins) included; with one, a command added later reaches the
conversation only once its list names it, and a name that no command has yet
gives nothing. A command still follows the core's own switches. A change of
the list reaches each agent from its next command.

```ts
const desk = await core.conversations.create({
  model,
  target,
  systemPrompt: "You are the help desk's assistant. You answer the team's questions about their accounts, in the team's chat: plain text, no links.",
  commands: ['browser', 'web', 'tickets'],
})
// Try the next version of the commands in this conversation alone:
await desk.update({ commands: ['browser', 'web', 'tickets-next'] })
```

A core an earlier release made kept a list of plugin ids, `plugins`, which
opens as `commands`: Jush's groups of then and those ids, each taken for its
plugin's group name. Name again a plugin whose group is named otherwise. A
conversation's `identity`, which opened Jush's system prompt, opens as the
`systemPrompt` its agents read then: the identity, and Jush's rules for
running commands and replying after it.

A core reads no instruction files, such as `AGENTS.md`: what your agents read
apart from the system prompt, a plugin of yours gives them ([Context
blocks](#context-blocks)). A core an earlier release made kept instructions,
pinned documents and `projectInstructions`; it drops them when it opens, so
read the instructions first, with `core.instructions.get()` of that release.

`contextLimit` is the size of the context window, in tokens, that the
conversation's agents use: Jush compacts the history as it nears that size,
and not the model's own window. It takes the place of the limit
`core.updatePreferences` sets on the model for every conversation, whether
it is lower or higher; a subagent whose profile has a Context keeps that. A
limit at or above the model's window means the full window. A change made
with `update` counts from the next time Jush checks the history, before a
turn and after each answer of the model, and a history already too long is
compacted then; `contextLimit: null` returns to the model's limit. A fork,
and a conversation an agent starts, keep the limit of the one they come
from.

```ts
// Every conversation on a model with a window of 1,000,000 tokens:
await core.updatePreferences({ contextLimit: { ...model, tokens: 272_000 } })
// One that needs more, and later less:
const research = await core.conversations.create({ model, target, contextLimit: 600_000 })
await research.update({ contextLimit: 120_000 })
```

`conversation.run(input, options?)` sends a message and resolves once the
turn it starts ended, with that turn's blocks and outcome, also when your
program's connection to the process dropped while the turn ended. It fails
when the message leaves the queue without running, as an abort that clears
the queue or gives the message back makes it, or when the conversation
closes first. `options.labels` are your own key-value pairs for the
message, such as `{ sender: 'alex', scene: 'review' }`: the message's `user`
block keeps them as `labels`, so a page can show who wrote what, the model
does not read them, and [Usage](#usage) says what they count. At most 16; a
key is 1 to 64 letters, digits, `.`, `_` and `-`, the first a letter or a
digit, and a value 1 to 512 characters. `options.assignmentId` names the
earlier work the message continues ([Usage](#usage)). The other actions are
the ones the app has:

| Method | What it does |
| --- | --- |
| `send(input, messageId?, options?)` | Sends a message, queued behind a running turn; resolves once the conversation holds it; `options` as `run` takes them |
| `steer(input, steerId?, options?)` | Hands a message to the running turn; resolves once the turn took it; `options` as `run` takes them |
| `abort()` | Stops the current work and returns the draft without waiting for the save |
| `retry()` | Runs the latest turn again from your message |
| `resume()` | Finishes a turn that did not finish |
| `compact()` | Summarizes the conversation so far, to free its context |

The result of `await conversation.abort()` includes `saveConfirmed`. It is
`null` if nothing stopped or the server doesn't support confirmations.
Otherwise, `await result.saveConfirmed` is `true` once the stop is saved.
`false` means the save wasn't confirmed, not necessarily that it failed.
Don't repeat `abort()` to check: it could stop the next turn.

A model request that fails in a way waiting can fix, such as a gateway that
refuses connections while it restarts, an HTTP 5xx or throttling, is sent
again until it has spent 3 minutes failing, after random waits below a cap
that doubles from 1 second to 30. A service still away then fails the turn,
also one a plugin's message started: the conversation's `status` in
`core.state` becomes `error`, its `error` block's `code` says why, such as
`overloaded`, and `resume()` finishes the turn once the service is back.

`send` and `steer` take an id after the input. Give one when you may send
the same message again, such as after a lost answer: while the conversation
holds input under an id, queued, waiting or in its history, anything sent
under it again, as a message or a steer, is acknowledged and not taken a
second time. Input that leaves it, such as a message taken out of the queue,
frees its id. Make each id your own, such as a ticket's number with a
prefix: a steer under the id of one of the conversation's blocks is refused.

```ts
await conversation.steer('Use the staging database instead.', 'steer-ticket-42')
```

`conversation.fork` starts a new conversation with this one's history,
under `id` when you name one, which a retry repeats. `before` takes a turn
by its message's id, `turn.id` as `run` answers it or the id you sent it
under, and keeps everything before that message, the turn before it whole,
its commands' output and its reply among it. `through` keeps everything
through a completed text of the main agent, by its block's id.

```ts
const turn = await conversation.run('Draft the reply to the customer.')
const retry = await conversation.fork({ before: turn.id })
await retry.run('Draft the reply, in a warmer tone.')
```

A message is text, or content blocks, such as a file on one of the core's
devices:

```ts
await conversation.run([
  { type: 'text', text: 'Summarize this report' },
  { type: 'remote_file', deviceId: 'team-a', path: '/srv/work/report.md' },
])
```

The agent reads the file from its device when it needs it. A file of another
device than the conversation's takes a plugin that gives the agent [that
device](#a-second-device).

A file your program holds, such as a photo a user sent you, goes up with
`core.upload`. The upload answers a block, which sends the file in a
message, a steer or a run:

```ts
const photo = await core.upload({ name: 'receipt.png', bytes, mediaType: 'image/png' })
await conversation.run([{ type: 'text', text: 'What does this receipt total?' }, photo])
```

- A file holds from 1 byte to 25 MiB. `bytes` is a `Uint8Array`, an
  `ArrayBuffer` or a `Blob`; a `Blob`'s own type serves when `mediaType` is
  absent.
- The agent sees the file as an attachment of the conversation, such as
  `<attachment id="a1" name="receipt.png" … />`. Nothing is written to the
  device: the agent fetches the file with `jush attachment download`, which
  the plugin [`attachments`](#jushs-plugins) gives, or with a command of yours
  that [saves an attachment](#sending-files-to-your-chat).
- The core keeps an upload while a message holds it, so the same block can
  go in more messages. An upload no message holds may be removed once a day
  has passed since it was made, and a message that sends it after that
  tells the model `[attachment … is not available]`: send an upload within
  the day, or upload the file again.

The model is shown the file itself, as an image, a PDF or another medium,
when the model's `acceptedExtensions` list the file's type and the
provider's API carries that medium. A vendor entry's types come from
models.dev. A compatible entry's are yours to list among its `models`:

```ts
const gateway = await core.providers.create({
  source: 'compatible',
  providerType: 'openai',
  label: 'Team Gateway',
  baseUrl: 'https://gateway.example.com/v1',
  apiKey: process.env.GATEWAY_KEY,
  models: [{
    id: 'vision-large',
    displayName: 'Vision Large',
    contextWindow: 128_000,
    outputLimit: null,
    thinkingEfforts: [],
    acceptedExtensions: ['png', 'jpg', 'jpeg', 'gif', 'webp'],
    fastTier: null,
  }],
})
```

`acceptedExtensions: null` means the types are unknown, and the model is
told only that a file came; `[]` means the model reads none.

`conversation.blocks` is what the conversation holds, oldest first.
`conversation.events()` yields what the conversation holds now, its agents
(`agents`) and the latest page of its transcript (`transcript_reset`), then
everything that happens in it; a `transcript_patch` event says the blocks
changed, such as while the agent writes:

```ts
for await (const event of conversation.events()) {
  if (event.type === 'transcript_reset' || event.type === 'transcript_patch') {
    render(conversation.blocks)
  }
}
```

The loop ends when you leave it or the conversation closes. Each loop starts
with what the conversation holds, however late it joins, and every event is
plain JSON, which your server can [send to a page](#your-own-pages) as it is.

A conversation whose provider was removed, or that has no model yet, cannot
run: its loop tells what it holds and, as an `error` event, why, and goes on
once you chose a model with `update` and sent a message.

With the `subagents` plugin, a `subagents` event lists the targets of the
transcript's agent links. These are separate conversations, not nodes of
this one. Use `subagents.of(conversation).events(id)` to read one.

`conversation.sideQuestions.events(id)` follows a side question.
`conversation.close()` stops following the conversation. Its work goes on in
the core, and the next action follows it again.

### Delegating work

Install `subagents` to give an agent `jush agent`. For example, when a build
finishes, tell the tester the writer started:

```ts
import { Jush } from '@jush-agent/sdk'
import { subagents } from '@jush-agent/sdk/plugins'

const jush = await Jush.start({ plugins: [subagents] })
const core = await jush.open('/srv/editor/alex')
const writer = core.conversations.open(writerId)
const team = subagents.of(writer)
await writer.get()
const tester = team.agents.find((agent) => agent.profile === 'tester')
if (tester) {
  await team.sendToAgent(tester.id, 'The build finished.', 'reminder-7')
}
```

`team.agents` lists the members below the writer, by number. It is empty
until you read the writer with `get()` or open its lane. The lane follows
changes to the list. Each member has a conversation of its own. Use
`team.events(id)` for its transcript and commands, and `await team.history(id)`
for its history. The member's id is the root node of that history.

A private member at any depth reads `systemPrompt`, `commands` and
`pluginVersions` from the main conversation. Change them there, even for a
member that is already working or will reopen later. Its next model request
and next command use the new settings. A command already sent finishes where
it started. The member keeps its profile's model and instructions.

A member's `get()` shows the settings it inherits. Trying to change one of
those settings on the member throws a `JushError` with status `409`, code
`setting_unavailable` and the ID of the conversation to update. With several
fields in a patch, `update()` reports that error for each inherited field in
`results` and applies the others as usual. On upgrade, old values on private
members no longer override the main conversation, even if you set them
separately.

`team.sendToAgent(id, text, messageId?, options?)` steers a member at work
or starts a turn for one at rest. Reuse the message id to retry a send whose
answer you lost. `options` names the labels and assignment as for `run`.

Without the plugin, an agent can't delegate, even if its `commands` name
`agent`. Calling the plugin returns `plugin_disabled`. Opening a core without
it leaves its pending assignments and reports on hold. Finish or stop the work
before turning it off in a running core.

### A conversation with the history it had before

A program that moves its agents to Jush from elsewhere creates each
conversation with the history its agent had there. `history` takes the main
agent's transcript blocks, oldest first, in Jush's own form, the one
`history.block` answers, and the agent reads them as its own earlier
history from its first turn on. Converting another system's records into
that form is the program's part.

```ts
const planning = await core.conversations.create({
  id: planned.id,
  model,
  target,
  systemPrompt,
  commands,
  history: readBlocks('/data/release-planning.ndjson'), // an array or an async iterable
})
```

- The blocks are sent as they are read, and the core stores them in
  batches, so a history of any length takes little memory on either side.
- The conversation appears once its whole history is stored. A refused or
  failed creation leaves nothing, nor does one a crash cut short, and
  creating the same id again answers the conversation it made, its history
  untouched, so an import that stopped runs again from its start. While
  the history is stored, another creation of the id answers
  `id_unavailable`.
- Each block keeps its id, its time and its place. Jush works out the
  request and the run each one belongs to; the values given are not read.
- The model reads the history from its last compaction boundary or clear
  on, as it reads its own; the blocks before it are there to read, search
  and fork. A call of a tool the conversation's agent does not have, such
  as another system's, reaches the model as text:
  `[called fetch_page {"url":"https://example.com"}: …]`.
- A medium a block holds, a message's image or a tool result's, is named
  by the SHA-256 of its bytes, `{ type: 'ref', ref: sha256, mediaType }`:
  put the bytes with `core.upload` within the day before the creation,
  which an upload keeps them for. A file a message carries,
  `{ type: 'attachment', id: 'a7', ... }`, is the conversation's attachment
  `a7`, and the numbers the history names are not given again.
- The history ran elsewhere: it adds nothing to `core.usage.report` or
  `core.commands.history`.

`blockSchema`, which the SDK exports, checks a block's form before it is
sent, the first of the reasons below: `blockSchema.safeParse(block)`. The
core checks the others, which a block alone does not tell.

A block Jush does not take refuses the creation with `invalid_body`,
naming its place in the history and why:

- a field Jush's form does not have, or a value it does not take, such as
  text with an unpaired UTF-16 surrogate, which `text.toWellFormed()`
  replaces;
- an id another block has;
- a tool call, a vendor's step or a picture's copy still under way: end
  it, such as a call as an `error`;
- a medium whose bytes the core does not hold;
- a number past `Number.MAX_SAFE_INTEGER`, such as a command's;
- a thinking block in a page's light form, `textLength` in place of its
  text: read it whole with `history.block`;
- two files under one attachment number.

## Plugins

A core has no plugin until your program adds it. Without any, its agents
have `jush history` and `jush shell`. Add Jush's plugins and
your own in one list:

```ts
import { Jush } from '@jush-agent/sdk'
import { browser, file, web } from '@jush-agent/sdk/plugins'

const jush = await Jush.start({ plugins: [browser, file, web, chat] })
```

Every core of the process has them. `core.plugins.enable(plugin, false)` turns
one off in one core, by its id, except `attachments`, which has no switch, and
a conversation's [`commands`](#conversations) narrow what its agents have.

### Jush's plugins

`@jush-agent/sdk/plugins` exports the following:

| Import | What it gives |
| --- | --- |
| `subagents` | `jush agent`: [delegates work and receives reports](#delegating-work) |
| `file` | `jush file edit` and `jush file view`: changes files, and shows the agent media |
| `web` | `jush web`: fetches pages, and searches the web once you turn that on |
| `browser` | `jush browser`: a browser on the device |
| `mobile` | `jush mobile`: iOS simulators and Android emulators |
| `image`, `video`, `audio` | `jush image`, `jush video`, `jush audio`: media, made with the core's providers |
| `skills` | `jush skills`, and the skills an agent reads of |
| `attachments` | `jush attachment`: copies files between the device and the conversation |
| `widget` | `jush widget`: charts and small pages in a reply, and [`widget.of(conversation)`](#your-own-pages) |
| `changes` | [`changes.of(conversation)`](#everything-else-a-core-does): what the agents changed in their working tree |

- Add `file` beside `browser` and `mobile`: an agent looks at its screenshots
  with `jush file view`.
- The search of `web` is off in a new core. Turn it on with
  `core.plugins.enableFeature('web', 'search', true)`.

A core that an earlier version made had every one of them. To keep what its
agents had, add the ten plugins with commands:

```ts
import { attachments, audio, browser, file, image, mobile, skills, video, web, widget } from '@jush-agent/sdk/plugins'

const jush = await Jush.start({
  plugins: [attachments, audio, browser, file, image, mobile, skills, video, web, widget],
})
```

A core keeps what a plugin stored while your program does not add it, such as
the skills a user added, and has it again once you do.

### Your own plugins

Your own plugin gives the agents commands that your program runs. The following
plugin adds `jush chat send`, which posts to the chat a conversation answers
in:

```ts
import { Jush, definePlugin, leaf } from '@jush-agent/sdk'
import { z } from 'zod'

const chat = definePlugin({
  id: 'chat',
  name: 'Chat Commands',
  description: 'Gives the agent `jush chat send`, which posts to the chat.',
  commands: {
    chat: {
      summary: 'The chat this conversation answers in',
      index: 'Posts to the chat this conversation answers in.',
      commands: {
        send: leaf({
          summary: 'Posts a message to the chat',
          input: z.object({ text: z.string().describe('The message, in Markdown') }),
          positionals: ['text'],
          output: 'the id of the message posted',
          async run({ text }, call) {
            const id = await postToChat(call.invocation.context.conversation, text)
            await call.stdout(`${id}\n`)
          },
        }),
      },
    },
  },
})

const jush = await Jush.start({ plugins: [chat] })
```

The agent learns the commands as it learns those of Jush's plugins: `index`
is the group's entry in the index of capabilities the agent reads, which says
what the group is for, and each command's `summary`, input and `output` are
its `--help`.

- Each field of `input` is an option of the same name, such as `--text`, and
  its `describe` text is the option's help; `positionals` lists the fields
  given by their place, in order. Arguments that do not fit the schema fail
  before `run` is called.
- `run(input, call)` writes the command's output with `call.stdout()` and
  `call.stderr()`, and reads its standard input with `call.readStdin()` when
  the leaf names a `stdin` field. What it returns is the exit status, 0 when
  it returns nothing; a failure writes why to standard error and returns a
  status other than 0, as a shell command does.
- `call.signal` aborts when the agent stops the command.
- `jsonOutput` declares what the command's `--json` writes.

A group is under `jush` unless it says `placement: 'root'`, which makes it a
command of the shell, run by its own name: with the plugin above at the
root, the agent and every process its commands start run `chat send`, and
`chat --help` shows it, as `jush` shows its own. Name it after your program:
the core refuses `jush`, a name another plugin takes, and the names of shell
words and common tools, such as `ls`, `git` or `node`; a device leaves out a
command whose name its own shell answers, such as `history`, and keeps the
rest. A group of yours may be `jush browser` while you do not add Jush's, but
your plugin's `id` is never one of Jush's plugins', since what the core stores
of a plugin is kept by its id.

```ts
commands: {
  acme: {
    placement: 'root',
    summary: "Acme's tickets",
    index: 'Files and reads Acme tickets.',
    commands: { ticket: { summary: 'Tickets', commands: { create: leaf({ /* … */ }) } } },
  },
},
```

A plugin can also add context blocks to the agents' requests (`context`,
[Context blocks](#context-blocks)), give a conversation its subagents
(`subagents`, [Subagents](#the-subagents-of-a-conversation)), let it work on
another device (`shellDevice`, [A second device](#a-second-device)), decide
whether a message is taken (`beforeRun`, [Deciding whether a conversation
runs](#deciding-whether-a-conversation-runs)), follow
conversations being created, deleted, forked or moved to another directory
(`onConversationMoved`), hear a conversation start or stop running with its
latest ended turn (`onConversationRunning`), and work while a core runs:
`opened` is called each time a core opens, and its `port.signal` aborts as
the core closes. `fixed: true` keeps a plugin on for everyone, with no switch
to turn it off.
A command that waits for the user says so with
`call.ask({ type: 'wait_for_user', title: 'Approve the deploy' })`: the
conversation's summary counts it in `waitsForUser` until the command ends
or sends the title `null`.

A core notifies no one: your program tells your users what they should hear.
What an agent has to say is a command of your own, such as `jush chat send`
above. `onConversationRunning` reports live changes without `saved`. A
separate call with `saved` confirms the end on disk, even if another turn
has started. Use only live changes to start and stop timers. The next
confirmation for this conversation waits for this call to return.

On a confirmation, `askedTurn` is the turn the user asked for that ended
before the conversation stopped, with its `outcome`, its `answer` and its
`error`. It is absent when a plugin's message started the turn or the user
stopped the last turn.
When your program stops during a call, the call comes again with `port.resent`
true; `port.request` is its number, as for a command:

```ts
async onConversationRunning({ conversation, askedTurn }) {
  if (askedTurn?.outcome === 'failed') {
    await postToChat(conversation, 'The answer failed. Try again.')
  }
},
```

A command your program runs outlives your program's restart. If your
program stops while `run` is under way, the command waits, and once your
program serves the plugin again, `run` is called again for the same call,
with `call.resent` true. `call.request` is the call's number, which no other
call ever takes: use it to do the work once, for example when the command
posts a message. What the command already wrote stays in its output, and
what `run` writes now follows it; input the earlier call read is not read
again. While no program serves the plugin, a new command waits 10 seconds
for one, and then fails, telling the agent that the plugin's program is
unreachable. A `context` call does not wait: when your program stops
during one, the agent goes on without its block.

### Context blocks

A plugin with `context` is asked before each request of an agent, and adds a
text the agent reads from then on. The following plugin gives each agent the
`RULES.md` of the directory it works in:

```ts
const rules = definePlugin({
  id: 'rules',
  name: 'Team Rules',
  description: 'Gives each agent the RULES.md of the directory it works in.',
  fixed: true,
  contextBlock: { role: 'user', whole: true, place: 'shared' },
  async workingDirectorySearch({ directory }, port) {
    const path = `${directory}/RULES.md`
    const answer = await port.ask({ type: 'read_device_files', reads: [{ path, limit: 64 * 1024 }] })
    const file = answer.type === 'device_files' ? answer.files[0] : undefined
    return {
      type: 'search',
      found: file?.type === 'file' ? new TextDecoder().decode(file.bytes) : null,
      watch: [{ kind: 'file', path }],
    }
  },
  async context({ workingDirectory, seen }) {
    const text = typeof workingDirectory === 'string' ? workingDirectory : 'This directory has no team rules.'
    return text === seen.at(-1) ? undefined : text
  },
})
```

- `context` answers a text, or nothing to add none. A block stays in the
  history, so answer one only when it says something new: `seen` holds the
  plugin's blocks the agent has already, oldest first, and is empty again
  after a compaction.
- `contextBlock` says how a request sends the plugin's blocks. `role` is who
  speaks: `user`, `product`, which it is unless you say, or `developer`, a
  developer message where the provider has one. `whole: true` sends a long
  text whole, where only its start and its end go otherwise. `place` orders a
  request's new blocks: `shared` first, for a text that is the same for every
  agent of a conversation, then `agent`, which it is unless you say, then
  `turn`, for a text of one turn. A block keeps what it was written with.
- The request names the `agent` as `beforeCommand` does, and gives its
  `turnStartedAt`, its `thinkingEffort`, and `side` for a side question.
- `workingDirectorySearch` is called for each directory an agent works in, on
  the device it works on, and again once something in `watch` changes; the
  agent's `context` requests carry what it `found` as `workingDirectory`.
  `projectSearch` does the same for the directory the conversation works in
  on its primary device, as `project`, unless that is the home directory.
  Until a search answered, the field is absent. Any
  other request, such as a command, reads what the search found for the main
  agent's directory with `port.ask({ type: 'working_directory' })`.
- An answer `{ text, facts }` also tells the page of the block: a transcript
  page's `contextFacts` holds the facts of each plugin's newest block, which
  the agent does not see.

### The subagents of a conversation

With `subagents` installed, an agent can choose a profile with
`jush agent spawn --profile billing`.
`subagents.settings(core)` holds the profiles that every conversation of the core has. A
plugin with `subagents` gives a conversation profiles of its own. The
following plugin gives the finance team's chats one, and leaves the others as
they are:

```ts
const financeChats = new Set<string>()

const team = definePlugin({
  id: 'team',
  name: 'Team Subagents',
  description: 'Gives each chat the subagents of its team.',
  fixed: true,
  async onConversationCreated({ conversation, options }) {
    if (z.object({ team: z.literal('finance') }).safeParse(options).success) {
      financeChats.add(conversation) // Keep it in your own database.
    }
  },
  subagents({ conversation }) {
    if (!financeChats.has(conversation)) {
      return // The profiles of `subagents.settings(core)`.
    }
    return {
      type: 'profiles',
      name: 'Finance',
      profiles: [{
        name: 'billing',
        description: 'Use for a question about an invoice.',
        instructions: 'Look the invoice up before you answer.',
        model: { id: 'claude-haiku-4-5' },
      }],
    }
  },
})

const chat = await core.conversations.create({ model, target, pluginOptions: { team: { team: 'finance' } } })
```

- `subagents` answers one of three offers, or nothing. `profiles` are the ones
  an agent can start. `off` means the conversation has no subagents.
  `unavailable`, with a `name` and a `reason`, fails a start with the reason,
  for example when a file your plugin reads is missing. With nothing, the next
  plugin that has `subagents` is asked, and `subagents.settings(core)` decides after the
  last.
- `withSettings: true` puts the enabled profiles of `subagents.settings(core)` after
  yours. `instructions` beside `profiles` is what every subagent of the
  conversation reads before its profile's own.
- A profile without a `model` uses its parent's. `model.provider` is the name
  or the id of a provider entry; without it, the first entry that offers the
  model serves the subagent. A profile whose model no entry offers is listed as
  unavailable, with the reason. `canSpawn` lets a subagent start its own, and
  `webSearch` lets it use its vendor's hosted search.
- Your function is called when an agent starts a subagent or lists the
  profiles, and before each request, which waits for the answer. A change of
  the answer therefore holds from the next start. A subagent that runs takes
  its profile as it is then when it gets its next message. A command of yours
  that changes the answer calls `call.ask({ type: 'subagents_changed' })`, and
  the next line of the agent's script starts one of the new profiles. An agent
  that had no subagents before has `jush agent spawn` from its next command on.
- It is called in every conversation, whatever its `commands` names, in the
  version its `pluginVersions` names.
- When it throws, or the plugins asked take longer than 10 seconds together,
  the start fails with the error, so an agent never starts a subagent you would
  not have given. A request goes on without the answer.
- `pluginOptions` gives each plugin, by its id, any JSON value as the
  conversation is created. `onConversationCreated` reads its plugin's value as
  `options` before the first message. When you create the conversation for an
  agent, such as in a command of your own, name the agent's conversation as
  `startedBy`: the plugins read it as `startedBy` and can give the new one the
  same. An error it throws refuses the creation, and no conversation remains.

### A second device

An agent works on the device of its conversation, and reaches no other device of
the core unless a plugin of yours gives it one. The following plugin gives each
team's agents their team's build machine:

```ts
const machines = definePlugin({
  id: 'machines',
  name: 'Build Machines',
  description: 'Gives each agent its team\'s build machine.',
  fixed: true,
  shellDevice({ conversation, name }) {
    if (name !== 'build') {
      return { refuse: 'There is one other device, `build`.' }
    }
    return { device: `${teamOf(conversation)}-build`, directory: '/work' }
  },
  async context({ seen }) {
    return seen.length === 0 ? 'A `shell` call with `device: build` runs on your team\'s build machine.' : undefined
  },
})
```

- The agents' `shell` tool has the field `device` while a plugin has
  `shellDevice`. A call that names one asks your plugin, which answers the
  device's id and the directory the script starts in; or `{ refuse }`, whose
  words the agent reads; or nothing, which leaves the call to the next plugin. A
  call no plugin answers is refused.
- Without a `directory`, the script starts in the device's home, or where the
  agent works when the device is its own.
- What the names mean is yours, so tell the agents of them, as `context` does
  above. No agent learns the core's other devices from Jush.
- Your `start` is called for the device when no runner serves it, as for the
  conversation's own.
- An error your function throws, and no answer within 10 seconds, refuse the
  call.

A command of yours works with another device too:

```ts
fetch: leaf({
  summary: 'Unpacks the last build here, from the build machine',
  async run(_, call) {
    return await call.runOn({ device: 'team-a-build', directory: '/work', script: 'cat dist.tar', stdin: false })
  },
}),
```

- `call.runOn` runs a script on the device with your command's own standard input
  and output, so `jush build fetch | tar x` unpacks here what the build machine
  sends. The bytes go between the two devices, not through your program. It
  answers the script's exit status, and the script stops with the command.
- `call.move({ target })` moves the conversation, as
  `conversation.update({ target })` does, and with `agent`, the caller's id, a
  subagent alone.
- `call.leaveDevice({ device })` takes a device back: what the conversation runs
  there stops, and its browser there closes. The files it wrote there stay.
- `onConversationMoved` hears each move, with the `fromDevice` and
  `fromDirectory` it left.

### Reading another conversation's history

An agent reads the history of its own conversation with `jush history`, also
what a compaction summarized. It reads another conversation's only when a
plugin of yours allows it. The following plugin lets the chats of one team read
each other:

```ts
const team = definePlugin({
  id: 'team',
  name: 'Team',
  description: 'Lets the chats of one team read each other.',
  fixed: true,
  readableHistory: ({ conversation, other }) => sameTeam(conversation, other),
})
```

The agent then has `jush history read --conversation <id> 0..`, and each use
asks your plugin, also about an ID no conversation has, so `other` may name none.
One plugin that answers true is enough. On false, on an error, or without an
answer within 10 seconds, the agent reads what it reads for an ID that does not
exist, so it does not learn that the conversation is there. How the agent learns
of an ID is up to you, such as from a command of your own that lists the team's
chats with `core.conversations.list()`.

### Sending an agent a message

`port.ask({ type: 'send', … })` gives an agent a message from your plugin. This
one carries a note from one chat to another:

```ts
await port.ask({
  type: 'send',
  conversation: other,
  id: `note-${note.id}`,
  text: note.text,
  delivery: { type: 'join', lead: `A note from the chat ${note.from}. Answer with \`acme note ${note.from}\`.` },
  facts: { from: note.from },
})
```

- `delivery` says when it arrives. `queue`, the default, waits behind the
  running turn and opens a turn of its own. `now` ends the running turn at its
  next step and opens the next one. `join` joins the running turn at its next
  step and cuts nothing short. Each opens a turn at once when none runs, except
  that `join` waits in a failed turn until your user goes on with it.
- `lead` is what the model reads before the text, and a page does not show it.
- `facts` are for your page, and the agent never sees them. The block of a
  message that joins has them as `message.event.sentBy.facts`, a `user` block as
  `sentBy.facts`.
- `continues: true` beside `type: 'join'` says that the message tells the end
  of something the agent waited for. The turn it opens then ends as one your
  user asked for (`askedTurn`) when the work that waited was. The turn any other
  message of a plugin opens does not.
- The conversation takes an `id` once, so sending it again after a lost answer
  is safe.
- `port.ask({ type: 'turn', conversation, turn: id })` answers where the turn
  stands that the message opened or joined: `queued`, `running`, or `ended`
  with its `outcome`, its `answer` and its `error`. It answers no `turn` once
  the conversation no longer holds the message, such as after an edit.
- `port.ask({ type: 'running', conversation })` answers whether the conversation
  still runs, a command it left running included, and how its main agent's last
  turn ended (`lastTurn`). A message can end its turn while work it started goes
  on.

### Sending files to your chat

An agent works with files of its device. A plugin takes one from there with
`attach_file`, which copies it into the conversation. The following command
posts a file to the chat:

```ts
'send-file': leaf({
  summary: 'Posts a file of this device to the chat',
  input: z.object({ file: z.string().describe('The file, relative to the current directory or absolute') }),
  positionals: ['file'],
  async run({ file }, call) {
    const answer = await call.ask({ type: 'attach_file', path: file })
    if (answer.type !== 'attachment') {
      const why = answer.type === 'refused' && answer.refusal.type === 'attachment' ? answer.refusal.message : 'not read'
      await call.stderr(`${file}: ${why}\n`)
      return 1
    }
    const { name, blob } = answer.attachment
    await postFileToChat(call.invocation.context.conversation, name, await core.blob(blob))
  },
}),
```

`save_attachment` is the way back: it writes an attachment of the
conversation, such as a file your user sent, on the device.

```ts
const answer = await call.ask({ type: 'save_attachment', id: 'a1', directory: '.' })
// { type: 'saved_attachment', path: 'orders.csv' }
```

- A relative path starts at the command's working directory. In any other
  request, and with a `device` other than the command's, the path is absolute.
  `device` names a device the conversation reaches; without it, the file is on
  the device the request is of, a command's own.
- Neither has a size limit. `core.blob` holds the whole file in your program's
  memory.
- An attachment is a copy: a later change of the file leaves it as it is. The
  same bytes keep one attachment, so asking again after a lost answer is safe.
- `save_attachment` never replaces a file. It takes the first free name, or the
  name of a file with the same bytes that is there already, and answers the
  path.
- A file that cannot be read or written answers
  `{ type: 'refused', refusal: { type: 'attachment', message } }`, as in the
  example, and so do an empty file, an attachment that does not exist and a
  device that is away. A request outside a command, in a conversation that has
  no device yet, answers `{ type: 'refused', refusal: { type: 'not_running' } }`.

With the plugin [`attachments`](#jushs-plugins), the agents have `jush
attachment upload` and `download` for the same. A reply shows an uploaded
file with a line such as `<attachment id="a3" />`, which `<jush-transcript>`
draws on [your own pages](#your-own-pages). For a chat that draws no such line,
do not add the plugin, and give the agents commands of your own.

### Deciding whether a command runs

A plugin with `beforeCommand` is asked before each command of an agent runs,
and lets it run or refuses it with a reason. The following plugin keeps the
subagents of two profiles from writing, and the subagents they start:

```ts
const READERS = new Set(['review', 'verify'])
const WRITES = new Set(['acme post', 'acme wiki edit'])

const guard = definePlugin({
  id: 'guard',
  name: 'Guard',
  description: 'Keeps the agents that only read from writing.',
  fixed: true,
  async beforeCommand({ agent, command }) {
    const reads = [agent, ...agent.ancestors].some(({ profile }) => profile !== null && READERS.has(profile))
    if (reads && WRITES.has(command)) {
      return { refuse: 'You only read. Put what you found in your reply; the main agent posts it.' }
    }
  },
})
```

The agent reads the reason as the command's failure, with exit status 1:

```text
$ acme post "Two problems found"
acme post: You only read. Put what you found in your reply; the main agent posts it.
```

- `command` is the command's path, such as `acme post` or
  `jush browser open`, and `args` its arguments, which already fit its input.
- `agent` has the agent's `id`, its `number`, 0 for the main agent, its
  `profile`, null for the main agent and for a subagent started without one,
  its `description`, and its `ancestors`: the same facts of the agents above
  it, nearest first. They are the agents' facts as the command starts: once
  `jush agent send --profile` gives a subagent another profile, work it left
  running counts as the new profile's too.
- `conversation`, `labels` and `assignmentId` are those of the work the
  command is part of.

Jush asks about every `jush` command and every plugin's command an agent's
work runs, whichever process runs it: the agent's shell, a script, a program
the script starts, a background command, or a script on [a second
device](#a-second-device). It asks before the command starts, and not about
`--help` or arguments that do not fit. It asks once, and again only when a
dropped connection lost the question or its answer. Other programs, such as
`curl` or `git`, never reach Jush: to stop those, keep their credentials off the
device or use a sandbox.

A command is refused when your program does not answer within 10 seconds, a
restart of it included, and when `beforeCommand` throws, with the error's
message. When several plugins have a `beforeCommand`, all are asked at once,
and the agent reads the first refusal in the order of the plugins. The
plugin is asked in every conversation, whatever its `commands` names, in the
version its `pluginVersions` names; while no connection declares that version
and another version of the plugin has a `beforeCommand`, the commands are
refused. Your function decides at each call, so a new rule holds from the
next command, also of a job that runs already. A process that starts anew
knows a plugin only once your program declares it: declare the plugin that
decides in the same connection that opens the core.

### Deciding whether a conversation runs

A plugin with `beforeRun` is asked before work starts in a conversation, and
lets it start or refuses it with a reason. The following plugin takes no
messages for a closed ticket:

```ts
const tickets = definePlugin({
  id: 'tickets',
  name: 'Tickets',
  description: 'Closed tickets take no messages.',
  fixed: true,
  async beforeRun({ conversation, action, agent, message }) {
    const ticket = await db.tickets.get(conversation)
    if (ticket.closed) {
      return { refuse: 'The ticket is closed. Open it again first.' }
    }
  },
})
```

- `action` is what starts: a `message`, new, edited or answered again, to any
  agent of the conversation; a `resume` of a stopped turn; a `retry` of a failed
  one; a `compact`; or a `side_question`.
- `agent` is the ID of the subagent a message is for, absent for the main agent.
- `message` has the message's `text` and, for a plugin's, its `sentBy`.
  `labels` and `assignmentId` are the message's.
- Jush asks wherever the message comes from: a page, your program's `run`,
  `send` and `steer`, or a plugin's `send`. Whoever sent it is refused with
  `run_refused` and reads the reason; a plugin's `port.ask` answers
  `{ type: 'refused', refusal: { type: 'run_refused', message } }`.
- A message is asked about once, as it comes, and not again when it leaves the
  queue.
- What a conversation does of its own while it works, such as going on after a
  background command ended, is not asked about.
- An error, no answer within 10 seconds, several plugins and the versions of
  one count as for `beforeCommand`.

### Asking a small model

`core.models.ask` asks a small model one question beside a conversation,
without tools or history, such as for a title of its first message:

```ts
const title = await core.models.ask({
  conversation: desk.id,
  purpose: 'title',
  instructions: 'Name this conversation in at most six words. Answer with the name alone.',
  input: firstMessage,
})
```

Jush picks the model beside the conversation's own, unless the core's
preferences name one, so the conversation needs a model. The answer has at most
4,096 tokens. `core.usage` counts the call under its `purpose`, a name of yours
in lowercase letters, digits and `_`. A model that does not answer is a
`small_request_failed`. A plugin asks the same with
`port.ask({ type: 'ask_model', conversation, ask: { purpose, instructions, input } })`.

What to ask about is often in the transcript, which a plugin reads a page at a
time: `port.ask({ type: 'transcript', conversation })` answers the main agent's
latest `page`, as `history.transcript` does, `agent` names another agent, and
`at` another page, such as `{ type: 'around', block: id }`.

### Versions

Several builds of your program can serve its plugins at once, such as a
production node and a canary node connected to one process, each
conversation running on one of them. A connection with `pluginVersion`
declares its own plugins as that version; one without it, as their current
versions. Jush's plugins have no versions: each is the process's:

```ts
// The canary node.
const jush = await Jush.connect({ url, token, plugins: [acme], pluginVersion: 'canary-1126' })

// A conversation moves to the canary, and back to the current versions.
await conversation.update({ pluginVersions: { acme: 'canary-1126' } })
await conversation.update({ pluginVersions: {} })
```

A conversation's agents run the commands of the version it names of the
plugin, with their `--help`, the index of its system prompt, its context,
its `beforeCommand`, its `beforeRun` and its `shellDevice`; a plugin it names
none of runs on its current version. Everything
else of a plugin is its current version's: what it keeps of a conversation
as it is forked or deleted, a project's search, and its sign-ins. A change
of `pluginVersions` gives its agents their commands at once; a command
already running goes on where it is. The core refuses versions whose
commands take a name another plugin's take, and a version of one of Jush's
plugins. A version no connection declares leaves the conversation without
that plugin's commands, and while no connection of a version is open, its
commands wait 10 seconds and fail, as above. A plugin's store, secrets and
sign-ins, and the user's switches of it, are the plugin's, whichever
version reads them. A process of a release before versions refuses a
connection with `pluginVersion`.

## Product state

`core.state` is the core's product state: its provider entries and their
models, its devices, its conversations as `core.conversations.list()` answers
them, its port forwards and its sign-ins. `core.on('state', listener)` calls the
listener at each change, and answers a function that stops it.

## Usage

`core.usage.report` sums the calls of a period by minute, hour or day of a
time zone, grouped by any of `conversation`, `agent`, `model`, `provider`,
`account`, `turn`, `assignment` and `purpose`, and by the labels your
messages carry, each as `label:<key>`:

```ts
const report = await core.usage.report({
  from: new Date('2026-11-01T00:00:00+08:00'),
  to: new Date('2026-12-01T00:00:00+08:00'),
  bucket: 'day',
  timeZone: 'Asia/Shanghai',
  groupBy: ['conversation', 'label:sender', 'model'],
})
for (const bucket of report.buckets) {
  for (const group of bucket.groups) {
    console.log(bucket.start, group.labels?.sender, group.model, group.calls, group.cost.usd, group.apiPrice)
  }
}
```

A group names the value of each label it is grouped by in `labels`, null
for calls without it, such as `{ sender: 'alex' }` or `{ sender: null }`.
Jush gives a label no meaning: group by as many as your program counts by.
A group counts its calls and their tokens, `cost` is what the vendors said
the calls cost, by currency and never converted, and `apiPrice` what their
tokens would cost on the vendors' APIs in dollars, leaving out the
`unpricedCalls` whose model has no price. A bucket holds only the groups that
made calls, and a period without calls has no bucket; the first and the last
bucket start and end with the period, so two reports of adjoining periods
never hold the same bucket.

`conversations` keeps the calls of the conversations it names, and
`agents` those of the agents of them it names; an empty list keeps none.
An agent is the number its conversation knows it by: 0 for the main agent,
and a subagent's `number` in `subagents.of(conversation).agents`, whose `spawnerId` names
the agent that started it, once the conversation is open
(`await conversation.open()`). To count what a subagent did, name it and
the subagents below it; a call in a minute bucket falls in the minute it
ended:

```ts
// Agent 3 and every subagent below it, by number.
const agents = subagents.of(conversation).agents
const below = (parent: string): number[] => agents.flatMap((each) =>
  each.spawnerId === parent ? [each.number, ...below(each.id)] : [])
const reviewer = agents.find((each) => each.number === 3)!
const review = await core.usage.report({
  from: startedAt,
  to: new Date(),
  bucket: 'minute',
  conversations: [conversation.id],
  agents: [3, ...below(reviewer.id)],
  groupBy: ['agent', 'model'],
})
```

`agent` is null for a side question's call and for one no agent made, such
as a title's, and `agents` keeps neither.

`core.usage.calls` answers a conversation's calls one by one, in the order they
ended, for sums of your own:

```ts
let after: string | undefined
do {
  const page = await core.usage.calls({ conversation: desk.id, after })
  for (const call of page.calls) {
    // call.agent, 0 for the main agent; call.turn; call.purpose, such as
    // 'turn', 'compaction' or 'title'; call.model; call.outcome, 'answered',
    // 'cancelled' or a failure's code; call.cacheMiss, why a turn's call
    // missed the cache.
    console.log(call.endedAt, call.model, call.tokens?.outputTokens, call.apiPrice)
  }
  after = page.next ?? undefined
} while (after !== undefined)
```

It answers for a deleted conversation too, whose calls the core keeps.

A call carries the labels of the latest message that handed its agent
work: a message, a steer, a side question, or another agent's message; or
those of the work whose end opened its turn.

- A message labeled `{ sender: 'alice' }` starts a turn: the turn's calls
  carry its labels, and so do those of the turn that continues once a
  command it started ends.
- A subagent the agent starts during that work carries Alice's labels, and
  so do its calls and the commands it runs. So does the work of a subagent
  the agent sends a message to then.
- A steer labeled `{ sender: 'bob' }` reaches the running turn: the calls
  after the agent read it carry Bob's labels, in place of Alice's rather
  than merged with them, so a `scene` Alice's message named is gone. A
  steer that names no labels leaves the calls after it none.
- A turn that Alice's work wakes once it ends carries her labels, even
  after Bob's message: a command started in her turn, or a subagent of her
  work. What ends while Bob's turn runs joins that turn, which keeps Bob's.
- A plugin's message carries the `labels` your plugin sends it with. With
  `continues`, it joins a running turn without changing that turn's.

After a message that names no labels, as one from the app, the calls carry
none, and neither does a turn that the end of work it started opens. Nor
do the calls
outside an agent's work, such as those of `core.models.ask`.

A call's `assignment` is the id of the message that handed its agent the
work: the id you sent the message under, a side question's or its
follow-up's (`sideQuestions.followUp(side, input, messageId)`). The turns
that continue that work share it, as they share its labels: those a
background command's end or a subagent's end opens, a retry, a resume or a
compaction. A steer joins the running
turn's assignment. What continues work that names no assignment, such as
work begun before assignments were kept, names none either. So a report
grouped by `assignment` sums each piece of work, and a program that names
its messages by what started them, such as `listener:ops-alerts:8812`,
sums the cost of each kind:

```ts
await conversation.send('Summarize the incident', 'listener:ops-alerts:8812')
const report = await core.usage.report({ from, to, bucket: 'day', timeZone: 'Asia/Shanghai', groupBy: ['conversation', 'assignment', 'model'] })
```

A message your program sends to continue earlier work names that work's
assignment with `assignmentId`, and its labels with `labels`. A plugin's
command call names the assignment and the labels of the work it was part
of; a program that follows something for the conversation keeps them, and
wakes it within that work:

```ts
// In the command that starts following a merge request.
const caller = call.invocation.caller
// Hours later, as a commit lands.
await conversation.send('A commit landed on !42; review it again.', 'acme:review-42:3', {
  labels: caller?.labels,
  assignmentId: caller?.assignmentId,
})
```

The turn it opens, its commands and the work that continues it are counted
in that assignment, in `usage.report` and in `commands.history`. A steer the
running turn reads joins that turn's whatever it names, and so does a
message to a running subagent.

## Commands your agents ran

`core.commands.history` reads the core's command history, in the order its
rows were written, which is the order their commands ended. Each command
an agent's `shell` call started has a row once it ends, however long after
the call: it exited with its code, was stopped, or was lost. A call that
returned an error before its command started, such as one that named a
device that is offline, has a row too, `not_started` with the error.

```ts
let page = await core.commands.history({ from: new Date(Date.now() - 30 * 86_400_000), limit: 500 })
for (const command of page.commands) {
  // command.conversation, command.agent (0 for the main agent, null for a
  // side question), command.command, command.device, command.turn,
  // command.labels, command.assignment, command.title, command.script,
  // command.startedAt (a wait for its device included), command.endedAt,
  // and command.end:
  // { kind: 'exited', exitCode } | { kind: 'stopped' } | { kind: 'lost', reason } | { kind: 'not_started', reason }
}
// Later, from where the last page ended:
page = await core.commands.history({ after: page.next })
```

`after` reads on after a page's `next`; `from` starts at the first row
written of those that ended at or after a moment; with neither, the first
row. A page holds `limit` rows, 1 to 1,000 and 100 by default, and `more`
says rows wait after it. `next` is always where to read on from, also for
an empty page, so a reader that keeps it and follows it reads each row
once, also rows written while it reads. It is opaque: keep it as it is. A
cursor past every row this core's history wrote, such as one of another
core, is refused.

A row can be read a moment before `conversation.history.commandOutput` has
its command's output. A conversation's deletion removes its rows, which
hold its scripts. Commands that ended before the core kept the history
have none, and so does `device.exec`, which no agent ran.

## Searching every conversation's history

`core.history.search` finds words in the history of every conversation of
the core at once: every agent's, subagents' included, within a time window,
page by page.

```ts
let page = await core.history.search('browser login', {
  from: new Date('2026-10-05T00:00:00+08:00'),
  to: new Date('2026-10-06T00:00:00+08:00'),
})
for (const hit of page.hits) {
  // hit.conversation; hit.agent, 0 for the main agent, as command history
  // and usage name it; hit.node, which history.transcript and history.block
  // take; hit.blockId; hit.kind: 'message' | 'answer' | 'command';
  // hit.time; hit.text, the line around the first match; hit.ranges, where
  // the words are in it, as [start, end] UTF-16 offsets.
  const around = await core.conversations.open(hit.conversation)
    .history.transcript(hit.node, { around: hit.blockId })
}
// The next page: the same text and options, after the last.
if (page.more) {
  page = await core.history.search('browser login', {
    from: new Date('2026-10-05T00:00:00+08:00'),
    to: new Date('2026-10-06T00:00:00+08:00'),
    after: page.next,
  })
}
```

It searches what the core's search index holds of each agent: a message
or steer of the user or of the agent's parent (`message`), a text of the
agent (`answer`), and the title of a command it ran (`command`); `kinds`
keeps some of them. Scripts, command outputs, thinking and side questions
are not searched. A hit holds every word of the text, or any with
`any: true`, anywhere, case ignored, in any language. `from` keeps the
texts written at or after a moment, `to` those before one.

Hits come newest first, every hit of a conversation, at most `limit` to a
page, 1 to 200 and 50 by default. `more` says hits wait after the page,
and the same text and options with `after: page.next` read them: `next`
holds where the page ends, not what the search keeps, and is opaque. A
text of a conversation being deleted, or of a subagent whose database
cannot be read, is left out, so a page may hold fewer hits than `limit`,
even none while `more` is true.

A text is found a moment after its turn saved it, once the index took it;
after an upgrade builds the index again, a conversation's texts are found
as the index reaches it. Which of your users may search what is your
program's to decide: Jush answers every search of the core.

## Everything else a core does

Every capability of a core has a method, on the object it acts on, and its
input and answer types are exported from `@jush-agent/sdk`:

```ts
import { changes, subagents } from '@jush-agent/sdk/plugins'

// The root agent's transcript, whose id is the conversation's.
const page = await conversation.history.transcript(conversation.id, { latest: true })
const changed = await changes.of(conversation).status()
await subagents.settings(core).update({ enabled: false })
```

| Object | Methods |
| --- | --- |
| `core.conversations` | `list()`, `get(id)`, `create`, `open`, `remove(id)` |
| `conversation` | `get()`, `update`, `release()`, `remove()`, `fork`, `search(text)`, `cost('hour' \| 'day')` |
| `conversation.history` | `transcript(node, page)`, `block(node, id)`, `turn(id)`, `commandOrigin(id)`, `commandOutput(id)` |
| `conversation.sideQuestions` | `ask`, `followUp`, `retry`, `stop`, `fold`, `remove` |
| `conversation.files` | `list`, `drives`, `lists`, `read`, `readBytes`, `write`, `makeDirectory`, `remove`, `search` |
| `changes.of(conversation)` | `status`, `file`, `committed`, `branches`, `repositories`, `log`, `show(commit)` |
| `widget.of(conversation)` | `document(id)` |
| `conversation.plugins` | `state(plugin)`, `call(plugin, method, input)` |
| `core` | `blob(sha256)`, `upload` |
| `core.usage` | `totals()`, `report(options)`, `calls({ conversation, after })` |
| `core.commands` | `history(options)` |
| `core.history` | `search(text, options)` |
| `core.models` | `search(text)`, `refresh()`, `ask` |
| `core.providers` | `list`, `create`, `update`, `remove`, `catalog`, `order`, `status`, `quota`, `test`, `cli`, `installCli`, `accounts(id)`, `signIn` |
| `subagents.of(conversation)` | `agents`, `sendToAgent`, `events(id)`, `history(id)` |
| `subagents.settings(core)` | `get()`, `update(patch)`, `profiles.create`, `profiles.update`, `profiles.remove` |
| `core.plugins` | `enable(plugin, on)`, `enableFeature(plugin, feature, on)`, `call(plugin, method, input)` |
| `core.devices` | `list`, `of(id)` |
| `device` | `connect`, `spawn`, `online`, `token`, `exec`, `update`, `announce`, `remove` |
| `device.files` | `list(path)`, `drives()`, `makeDirectory(path)` |
| `core.portForwards` | `list`, `create`, `update`, `remove`, `retry` |

`changes` is one of [Jush's plugins](#jushs-plugins): until you add it, and in
a core that has it off, its methods fail with a `JushError` whose `code` is
`plugin_disabled`. Only `branches` answers either way. `widget` answers a page
that says the widget is not there.

## Your own pages

A page in a browser is yours: your server signs its reader in, chooses what
of a conversation the page has, and gives it that from the core.
[`<jush-transcript>`](../web-components/README.md) of
`@jush-agent/web-components` draws an agent's transcript, as it streams, from
the events your server passes on:

```ts
import { widget } from '@jush-agent/sdk/plugins'

async function answer(request: Request): Promise<Response> {
  const chat = await signedInChat(request) // your sign-in, your chat
  const conversation = core.conversations.open(chat.conversation)
  const [, what, id] = chat.path.split('/') // what follows /chats/42
  switch (what) {
    case 'events':
      return stream(conversation.events()) // each as JSON, over your stream
    case 'widgets':
      return widget.of(conversation).document(id)
    default:
      return new Response(null, { status: 404 })
  }
}
```

| To show or do | Use |
| --- | --- |
| The transcript, as it streams | `events()`, with `<jush-transcript>` or your own view |
| Older parts, and a long block whole | `conversation.history.transcript` and `conversation.history.block` |
| What a running command writes | the `shell_output` events |
| A subagent's transcript | `subagents.of(conversation).events(id)` |
| An image or another file of a message | `core.blob(sha256)` |
| A chart or a small page in a reply | `widget.of(conversation).document(id)` |
| A composer, a Stop button, a choice of model | your own controls, with `send`, `steer`, `abort` and `update` |
| Files and changes | your own views, with `conversation.files` and `changes.of(conversation)` |

- `core.blob` answers any file of the core by its SHA-256, whichever
  conversation it is of: when a core serves several of your users, look the
  file up among those your page showed before you answer it.
- `widget.of(conversation).document(id)` answers a whole `Response`. Pass its
  headers on: they keep the widget's scripts away from your page and your
  cookies. A widget of another conversation is a page with the status 404. A
  reply that names one all the same has its title and size in its events.

## Your server's addresses

One kind of call comes from outside, and reaches your server, not Jush: a
plugin's vendor that sends the browser back once the user signed in, such
as Exa for the `web` plugin's search. Tell Jush where your server takes it,
as a URI template whose `{name}`s Jush fills:

```ts
const jush = await Jush.start({
  plugins: [web, chat],
  addresses: {
    signInReturn: 'https://bot.example.com/sign-in/{core}/{plugin}',
  },
})
```

- `signInReturn` may hold `{core}`, the core's id (`core.id`), and
  `{plugin}`, the plugin's: leave out what your server knows from its own
  session. The core registers the address with the vendor itself.
- A template that holds another name or a fragment (`#…`), or that is no
  `http` or `https` URL once filled, fails `Jush.start` and
  `Jush.connect`. Without `signInReturn`, a plugin's sign-in is refused.

Your server answers the call at its route, and hands it to Jush. With
`Bun.serve`, as with any server that gives a standard `Request`:

```ts
const text = (body: string) => new Response(body, { headers: { 'content-type': 'text/plain; charset=utf-8' } })

Bun.serve({
  routes: {
    '/sign-in/:core/:plugin': async (request) => {
      const { core, plugin } = request.params
      const query = new URL(request.url).searchParams
      const done = await jush.plugins.completeSignIn({ core, plugin, query })
      return text(done.type === 'signedIn' ? `You're signed in to ${done.vendor}.` : "The sign-in didn't finish. Try again.")
    },
  },
})
```

`jush.plugins.completeSignIn({ core, plugin, query })` takes the query the
browser came back with, as `URLSearchParams`, a string or a record. It
answers `{ type: 'signedIn', vendor }` or `{ type: 'refused', reason }`:

| `reason` | When |
| --- | --- |
| `unknownPlugin` | The core has no plugin of the id that signs in, or has it off. |
| `expired` | No open core of the id started the sign-in, or it started over 10 minutes ago, or the sign-in ended already. |
| `declined` | The vendor sent the browser back with an error, such as the user's refusal. |
| `vendorFailed` | The vendor issued no tokens. |

## Errors

A request the core refuses fails with a `JushError`: `status` is the HTTP
status, `code` the refusal's code, such as `core_open`, and `message` says
why in words. `requestId` names the request in the core's log.

Part of [Jush](../../README.md). The package is under the Apache License 2.0.
