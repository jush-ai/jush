---
status: proposed
---

# The core runs agents; Jush's product is built on it

Supersedes in part:

- 0296 (One core runs Jush's agents, in the server and in any program): what
  a core holds. Schedules, permission requests, notifications, devices and
  the conversation list leave it.
- 0302 (A program's page shows a conversation with the web app's own views)
  and 0368 (A program's page shows one conversation, through the program's
  own address): the core serves no page. A program builds its page from the
  core's data and events.
- 0351 (A program manages the schedules of its conversations), all of it,
  and 0384 (A schedule ends at a time, and its end wakes the conversation
  once) for a program: a core has no schedules. The web app's schedules
  keep what both records give them.
- 0367 (Every capability of a core is a typed method of the SDK): the methods
  of what leaves the core.
- 0369 (A program serves its own addresses): the `schedule` address and
  `jush.schedules.call`.
- 0393 (An agent asks no permission): the credential request, which the
  product layer keeps.
- 0437 (A program turns off a conversation's project instructions): the
  `projectInstructions` setting. The core reads no instruction files.

## Problem

A program runs a team's chat bot on Jush's core. Each group chat is a
conversation; the program writes the whole system prompt (0371), names the
commands its agents have (0370) and wakes a conversation from its own chat
events, webhooks and timers. Its agents never ask the user for anything.

Each recent release of the core still changed what the program has to do,
because each changed a feature of Jush's web app that the core runs for
every program:

- Permission requests became credential requests. The program rewrote its
  handling of the `permission_request` event as `credential_request`, for
  a card its users never see.
- The core's schedules woke the program's conversations by the web app's
  rules: every change of a watch's output wakes the conversation, and a
  check stops after 60 seconds. Each rule the program needed, such as a
  wake that carries the person who set it, waited for a release of Jush, so
  the program took its wakes back into its own code.
- The core reads the `AGENTS.md` of the working directory into every
  request. The program, which writes its whole prompt, needed a switch to
  stop it (0437).

Each of these is policy: who is asked, when a conversation wakes, what the
model reads. The program has its own answers, and the core's answers reach
it anyway: in the index of commands its agents read, in the events it must
handle, in the records its store keeps and in every release note it must
follow. A setting that turns one off, such as `commands` or
`projectInstructions`, leaves the next one to arrive on.

## Decision

The core is the harness: what an agent needs to run a turn, and the
interfaces a product is built on. Everything else is Jush's product, built
on those interfaces the way any program builds its own. The web app keeps
every feature it has.

The core reaches as far as Demi, Jush's TypeScript toolkit on the `legacy`
branch, does:

- a session runtime that runs turns with one shell tool, compaction,
  retries and subagents, each session named by whoever created it;
- providers behind one contract, with their model catalogs;
- a Host contract: what a command needs of the machine it runs on;
- a harness through which the product gives the prompt, the commands and
  the context;
- a protocol that clients follow a session with.

Two things that Demi left to each application are the core's too: provider
entries with their keys, and the plugin system, through which a product
extends the agent. Over the transcripts it keeps, the core gives primitives,
such as a search of every conversation's history; what a product builds on
them, such as a conversation list and its search box, is the product's.

A capability stays in the core when a program cannot run an agent without
it, or cannot build it from the core's interfaces. Everything else moves to
the product layer.

A program sees a core that does only what it asks:

```ts
const jush = await Jush.start({ plugins: [chat] })
const core = await jush.open('/srv/bot/cores/alex')
const desk = await core.conversations.create({
  model,
  systemPrompt: "You are the team's assistant. …",
})
// The agent's index of commands lists `jush shell`, `jush agent` and the
// program's `jush chat`; no `jush notify`, `jush credentials` or
// `jush schedule`. Its requests carry no instruction files and no pins.
// Its commands run on the Host the program gives the core, such as the
// program's own containers; the core pairs no device.
```

A user of the web app sees no change: `jush notify "The build passed"`
still reaches their phone, because the server gives each user's core the
product layer, and the notify command is part of it.

### What stays in the core: the harness

| Capability | What it covers |
| --- | --- |
| Model calls | Provider entries and their API keys, stored in the core; model catalogs, each family's runtime, the way a subscription CLI is called |
| A turn | The shell tool, `jush shell`, retries of a failed request (0390), resuming an interrupted turn |
| Context | Compaction, idle compaction, caching, the context window's accounting |
| A conversation's own history | `jush conversation history` of the conversation itself, which a compaction summary points the agent to |
| Transcripts | Their storage |
| Subagents | `jush agent` and its profiles |
| Side questions | A turn that shares the conversation's cached prefix |
| Hosts | The Host contract: the files, processes and store a command uses on its machine. The product names the Host of each command; Jush's runner is one Host adapter |
| Attachments of a message | `core.upload` and the files a message's input carries, whose bytes the core keeps for as long as a transcript names them |
| The user's time | The context block that tells the agent the user's time |
| A turn's time budget | Persistent mode's deadline, as an option of `run` |

### What stays in the core: the interfaces

| Interface | What a product builds with it |
| --- | --- |
| The plugin system (`PluginPort`) | Commands (0364), context, versions (0381), switches, values, secrets, OAuth, tabs, page states and methods, web requests, media |
| A conversation's settings | `systemPrompt`, `commands`, the locale and time zone (0365) |
| A conversation's operations | `create`, with `history`; `open` and `delete` by its id; `fork`; `send`, `steer` and `run`; its events |
| What a product reads back | Labels, assignments, `usage.report`, the command history (0380), `history.search` over every conversation's history |

### What moves to the product layer

| Capability | Note |
| --- | --- |
| Credentials | `jush credentials`, credential requests, Settings › Credentials and their storage, kept in the product layer's plugin secrets |
| Notifications | `jush notify` and push |
| Schedules | `jush schedule`: times, watches, URLs, the end of another conversation's work, `endsAt` |
| Instructions | Personal instructions (`core.instructions`) and project instruction files (`AGENTS.md`, `CLAUDE.md`, `.jush/instructions.md`) |
| Workflows | `.jush/workflows` and `jush board` |
| Other conversations | `jush conversation` `list`, `rename`, `send` and `new`, reading another conversation's history, and the answer that returns to the agent that asked |
| The conversation list | Which conversations a user has, their titles, workspaces, projects, worktrees, order, archiving, read and unread, drafts, saved messages, comments, and the search box, built on `history.search` |
| Pins | `jush pin`, with the line of the compaction prompt that names pinned documents |
| Files for the user | `jush attachment` and the attachment window |
| Devices and runners | Device records, pairing, a runner's connection, the handover of commands between runners (0389), attached devices, cleanup of what a command leaves, `jush device` and `jush forward`. Jush's runner becomes a Host adapter the product gives the core |
| Provider commands | `jush providers`, the model menu's preferences, the Test button of a provider |
| Accounts and machines | Subscription sign-in, account machines, proxies, Cloud machines, Settings › Storage |
| What a model writes for the page | Titles and suggested replies |
| Built-in plugins | Browser, mobile, skills, web, image, video, audio, widget, `jush file`, changes, the file browser: optional packages the web app adds |
| ACP | Like a program, a user of the core |
| Cost | `jush conversation cost`; `usage.report` stays |
| Pages | `<jush-conversation>` and `conversation.page`; the core gives data and events |
| Persistent mode's guidance | The prompt text; the time budget stays |

### Where the product layer lives

```text
 the server                              a program's process
 +---------------------------------+     +------------------------------+
 | the product layer: credentials, |     | the program's plugins and    |
 | notify, schedules, instructions,|     | code, its Host adapters, and |
 | the conversation list, devices  |     | the optional packages it     |
 | and runners, pages, ...         |     | chooses to add               |
 +----------------+----------------+     +--------------+---------------+
                  | plugins, Hosts, the starter, the     |
                  | core's conversation operations       |
                  v                                      v
 +--------------------------------------------------------------------+
 | the core: turns, context, providers and their entries, subagents,  |
 | transcripts and their search, the Host contract, the plugin        |
 | system, settings, operations, usage                                |
 +--------------------------------------------------------------------+
```

- The server gives each core it runs the product layer: its plugins, which
  give the agent its commands and context, and its starter, which delivers
  what only the server can, such as a push to a phone.
- The `jush-core` process that the SDK runs starts with none of it. A
  program adds the optional packages it wants, such as the browser, and
  gives its conversations machines through a Host adapter: its own, or
  Jush's runner as an optional package.
- The product layer uses no private path into the core. It keeps its state
  in its plugins' values and secrets or in the server's own tables, gives
  the model what it adds through a plugin's `context`, and starts a turn,
  such as a schedule's run, with `send` and the labels and assignment of
  the work it continues.
- When a feature needs what the core cannot do yet, its work package adds
  that to the core as an interface any program can use. A schedule that a
  subagent made, for example, wakes that subagent, so the schedules package
  adds a message addressed to one agent of a conversation.

### What a program and its data meet

Each method of a mechanism that leaves the core leaves the SDK in the same
package:

| Leaves the SDK | With |
| --- | --- |
| `core.credentials`, `conversation.credentialRequests`, the `credential_request` event | Credentials |
| `conversation.schedules`, `jush.schedules.call`, the `schedule` address | Schedules |
| `core.instructions`, `projectInstructions` | Instructions |
| `core.workspaces`, `core.projects`, `core.search`, `core.conversations.list`, a conversation's title and archive | The conversation list |
| `core.devices` and a device's runner | Devices and runners, whose Host adapter brings a program's machines back |
| `conversation.changes`, and the methods of each built-in plugin | Its optional package, which brings them back |
| `conversation.page`, `<jush-conversation>` | Pages |

- In the server, each package's migration moves what the core stored for
  the mechanism into the product layer's store, so a user finds every
  credential, schedule, pin, project and device where it was.
- A core that a program made with an earlier version opens. The package's
  migration deletes what the core stored for a mechanism that left it; a
  program that wants those records, such as its schedules, reads them with
  the SDK of the release before.

### The series

The packages land on one branch, each one commit, in this order:

1. Credentials.
2. Schedules.
3. Notifications.
4. Instructions, workflows and pins, with Persistent mode's guidance.
5. Other conversations, and `jush conversation cost`.
6. The conversation list, with titles and suggested replies.
7. The attachment and provider commands.
8. Devices and runners: the core takes Hosts, and the runner, pairing,
   `jush device`, `jush forward`, accounts and machines become the
   product's.
9. Built-in plugins as optional packages.
10. ACP.
11. Pages.

A package writes a record of its own when it decides more than this one
does, such as how the server stores what it moved or an interface it adds
to the core.

## Spike

- **A command that waits for a person.** A credential request keeps the
  agent's command running until the user answers, which can take hours. A
  plugin command whose `run` awaited an answer the program gave after 150
  seconds returned it to the agent, and an abort of the turn reached its
  `call.signal`. The core limits only the wait for a plugin's lane to open
  (`crates/core-api/src/plugin_lanes.rs`), not a call.
- **Secrets.** A plugin command wrote a value with `write_secret` and read
  it back with `read_secret` in the same turn, and again after the core was
  closed and opened. The product layer's credentials fit there.

## Prior art

- Demi, on Jush's `legacy` branch, assembles an agent from a harness (the
  system prompt, the registered commands, subagent profiles and the Host of
  each action), a list of providers and a shell. A session is named by the
  caller, and Demi keeps no list of sessions, titles, devices or plugins.
  The core keeps that boundary and adds the two parts every Demi
  application had to build itself: provider entries and a plugin system.
- The [Claude Agent SDK](https://code.claude.com/docs/en/agent-sdk/permissions)
  asks the program whether a tool may run through its `canUseTool` callback,
  and a tool that asks the user waits on the program's answer
  ([user input](https://code.claude.com/docs/en/agent-sdk/user-input)). The
  SDK has no request card or policy of its own.
- [LangGraph's cron jobs](https://docs.langchain.com/langgraph-platform/cron-jobs)
  belong to its hosted Agent Server, not to the open-source library that
  runs a graph.
- [Codex](https://developers.openai.com/codex/config-reference)'s `notify`
  runs a program the user names when a turn completes; the agent has no
  notification service of its own.

Each keeps the run of an agent apart from what a product does around it.
Jush departs in one way: its own product is built on the same interfaces
as any program, so whatever the web app needs, a program can also have.

## Alternatives

- **Keep the features in the core and let `commands` hide them (0370).** A
  hidden command still leaves its events, records and prompts in place, and
  its next change still reaches every program.
- **A switch for each feature**, as 0437 is for instruction files. Each new
  feature needs its switch, and a program learns of each by a change that
  has already reached it.
- **Two builds of the core**, with the product and without it. Both would
  share the code the product changes, and Jush would test two cores.
- **Keep devices and runners in the core.** A paired runner is one way to
  reach a machine; a program that runs its agents in its own containers has
  another, and pairing would reach it as policy does now.
- **Leave provider entries and plugins to each product, as Demi did.** Each
  application of Demi built its own store of keys and its own way to add
  commands and context, and none of them could share what another built.

## Open questions

None.
