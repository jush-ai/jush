---
status: proposed
---

# Schedules are a plugin of Jush's server

## Problem

Alex's agent watches a build:

```text
$ jush schedule create --name "Nightly build" --watch ./check-build.sh \
    --every 10m --for 7d <<< "The build changed; say what broke."
```

Every 10 minutes the command runs where the agent works. When its output
changes, a message wakes the agent, and the transcript names "Nightly
build" above it. The conversation's Schedules menu lists the schedule, and
`jush schedule show` lists its runs. After 7 days its end wakes the agent
once and deletes it.

All of this is in the core (0443 says it moves out): the `schedules`,
`schedule_runs` and `schedule_calls` tables, the scheduler, the change
watches, the `jush schedule` group, the `/hooks/<id>` address, the
`schedule` field of a `user` block, the schedules of a conversation's
entry, and the SDK's `conversation.schedules`, `jush.schedules.call` and
`schedule` address. A program that wakes its conversations from its own
timers and webhooks carries all of it anyway.

## Decision

Alex sees no change in the web app, and the agent sees none in
`jush schedule`. A program's agents have no `jush schedule`, and the SDK
has no schedule methods. A program wakes its conversations with its own
timers and `send`, or builds schedules as a plugin of its own on the
interfaces below.

### The plugin

The server registers a plugin, `schedules` (`crates/plugin-schedules`),
after `credentials`. The `jush-core` process does not. Its manifest says
`fixed`, `opened`, `conversations` and `running`.

- **The same commands and behavior.** `jush schedule list`, `show`,
  `create`, `edit`, `run` and `delete` keep their arguments, help and
  output. Times, repeats, holidays, cron, change watches, URL calls,
  another conversation's finish, ends, the limit on runs a day, `--if-busy`,
  and each run's states and notes work as before. The plan, the holidays
  table, the words of a run's message and the rules of a URL's calls move
  with the plugin unchanged. The default time zone is the user's, from the
  call's command context.
- **Storage.** Each schedule is a value of the plugin, `schedule.<id>`: its
  record, its watch's last output, how often it woke the conversation, the
  day's count of runs, the delivery IDs of the last hour, and its latest 50
  runs, the most that anything shows. A URL trigger's secret is the
  plugin's secret `<id>`. A call that waits for a run is a value
  `call.<schedule>.<id>`, and its body is a blob of the user's.
- **The scheduler** runs in the request that says the core opened, as the
  credentials plugin's expiry timer does. It reads the schedules, fires
  what is due and what a closed core missed, and sleeps until the nearest
  time or end, or the next change.
- **A run** sends its message with `Send`. On each `ConversationRunning`
  of its conversation, it reads its turn with `Turn` and ends done, failed
  or skipped, as the core's runs did. A run whose message woke a subagent
  so ends when the conversation next starts or stops running, not the
  moment the subagent's turn ends. A run that a closed core left running
  is read again when the core opens.
- **Another conversation's finish** fires a run when that conversation
  stops running with a `lastTurn` that ended after the schedule was set
  and after the turn whose end last fired it, so a finish told again, as
  when the core opens, fires nothing.
- **The URL.** `POST /hooks/<id>` stays the server's, with its limits on
  size and rate. The plugin tells the server, with `PortMessage::Starter`,
  the owner of each URL schedule it makes or deletes, and asks it for the
  address that `jush schedule show` prints. The server hands each call to
  the owner's plugin with `Request::Starter`. The plugin checks the secret
  or the signature, the delivery ID and the day's limit, as the core did.
- **Notified.** `jush notify send` stays in the core until notifications
  move (0443). Its notification to the server carries the call's
  `wokenBy`, and the server hands it to that plugin with
  `Request::Starter`, so the schedules plugin ends the run as notified.
- **The web app reads it as it reads any plugin.** The plugin's user state
  is every conversation's schedules, which the sidebar and the Schedules
  menu read in place of the conversation entry's `schedules`. Its
  conversation methods `update` and `delete` serve the menu's switch and
  Delete. The line above a schedule's message reads the block's `sentBy`.
  The plugin's page package holds only the types generated from its
  manifest.

### What the core gains

Each of these is an interface that any program's plugin can use, through
`call.ask` in `definePlugin`. None of them knows about schedules.

| Interface | What it does |
| --- | --- |
| `PortMessage::Send` | Sends a message to an agent of a conversation: `steer` hands it to the agent's running turn as Steer does, and otherwise it waits behind that turn. The main agent takes it when `agent` names none or a side question's node; a subagent that ended goes on with it. An `id` is taken once, as `send` takes one, and the message's turn has its id. It carries `labels` and an `assignment`, and `facts` for its `sentBy`. It answers the agent that took it, once the conversation holds the message. |
| A message's `sentBy` | The `user` block and the queued message of a plugin's message name the plugin and its `facts`, which a page draws above it. A turn that such a message opens is not one the user asked for: it marks nothing unread and sends no notification, as a schedule's turn does now. |
| `PortMessage::Turn` | Where the turn `turn` of an agent stands, as `GET /conversations/{id}/turns/{turnId}` answers it for the main agent: queued, running, ended with its answer or its error, or gone, when its message left the queue without running. |
| `lastTurn` in `Request::ConversationRunning` | The main agent's latest ended turn when the conversation started or stopped running: the block that ended it and when, how it ended, its answer and its error. |
| `PortMessage::Agents` | A conversation's agents, as `conversation.agents` lists them, each with the number and description that the Agents window names it by. |
| `PortMessage::RunCommand` | Runs `command` where an agent works, as its shell runs one, `jush` commands included, under `labels` and an `assignment`. It stops at `timeout` or when the plugin drops the call, and answers the exit status, the SHA-256 of the whole standard output, and its last `tail` bytes. |
| `PortMessage::WriteScratch` | Writes files, each from a blob, into the conversation's scratch directory on the device where an agent works, never into the project. A name that is taken gets a new one, and it answers each file's path. |
| `Request::Starter` | A message from whoever runs the core to one of its plugins, the reverse of `PortMessage::Starter`. A program's process sends none. |
| `wokenBy` on a command's call | The `sentBy` of the plugin's message that the calling agent works for: its own latest one, until it is written to again, or else the main agent's. |

Three more serve what the core still holds, and leave with it:

| Interface | What it does | Leaves with |
| --- | --- | --- |
| `PortMessage::Conversation` | A conversation's id as it spells it, its title and whether it is archived; none when it is gone. | The conversation list |
| `Request::ConversationArchived` | The user archived or restored a conversation, for a plugin that keeps something of a conversation. | The conversation list |
| `PortMessage::Reach` | Whether the device where an agent works is online, after waiting out one that is coming back. | Devices and runners |

### Data

- The server has not yet split its database into one core per user. The
  split writes each user's schedules, their latest 50 runs, their secrets
  and their waiting calls as the plugin's values, secrets and blobs.
- The block format's next version reads the `schedule` of a `user` block
  as `sentBy` of the `schedules` plugin, with the schedule's id and name,
  the run's id and the time it fired as its facts, and a step of the
  conversation schema rewrites a queued message's the same way.
- A core made by an SDK of 0.2.6483 or earlier drops its schedules, runs
  and calls when it opens, as 0443 says.

## Spike

None. Each interface is what the core's schedules call now:
`AgentServer::wake`, `Core::agent_turn`, the device access a change watch
runs through, and the write of a URL's bodies into the scratch directory.

## Prior art

- [OpenCode's plugins](https://opencode.ai/docs/plugins/) get an SDK client
  for the sessions and an `event` hook that hears events such as
  `session.idle`. Work between turns is built on those. Jush's port is that
  client, for the plugin's user.
- [LangGraph's cron jobs](https://docs.langchain.com/langgraph-platform/cron-jobs)
  start runs on a thread through the same runs API that any client calls.

## Alternatives

- **Move `jush schedule` alone, and keep the scheduler in the core.** The
  core would still decide when a conversation wakes, which 0443 moves out.
- **The server's own tables.** A second store would hold a user's data
  beside the core's, and the split would write both.
- **Each run as a value of its own.** `ListValues` reads every value of the
  plugin, and a schedule that fires every minute keeps tens of thousands of
  runs; nothing shows more than the latest 50.
- **Wake through the core's conversation operations, outside the plugin
  contract.** The server's product would reach the core by a path that a
  program's plugin does not have.

## Open questions

None.
