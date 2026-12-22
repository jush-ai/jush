---
status: proposed
---

# Notifications are a plugin of Jush's server

## Problem

A program answers a team in its chat. Its agent finds `jush notify send`
among its commands and runs it, although the program has no browser to
notify:

```text
$ jush notify send "Deploy finished"
jush notify send: warning: no browser of the user takes the agent's
notifications now; the conversation shows the user a card that turns them on
```

The program shows no such card. The command, its texts about browsers, the
card's state on each conversation and the choice of which turns notify are
all in the core, and a program can only take what the core decided to send,
through `core.on('notify')`.

0443 puts notifications in the product layer. This record says how they move
and what the core gains for it.

## Decision

A user of the web app sees no change. `jush notify send` and
`jush notify status` keep their arguments and output; the same turns notify;
the card, Settings › Notifications and each browser's choices stay as they
are.

A program's agents have no `jush notify`, and the SDK loses
`core.on('notify')`. A program tells its users in its own way, from two
places it already has:

```ts
const chat = definePlugin({
  id: 'chat',
  name: 'Chat Commands',
  description: 'Gives the agent `jush chat send`, which posts to the chat.',
  // What the agent wants to say: a command of the program's own.
  commands: { chat: { /* send */ } },
  // A turn that the user asked for ended.
  async onConversationRunning({ conversation, askedTurn }) {
    if (askedTurn?.outcome === 'failed') {
      await postToChat(conversation, 'The answer failed. Try again.')
    }
  },
})
```

### The server's plugin

The server registers a fixed plugin `notifications`
(`crates/plugin-notifications`), as it does `credentials` (0444) and
`schedules` (0445).

```text
 the core                  the plugin `notifications`        the server
 a turn ended  ----------> ConversationRunning, askedTurn
                           reads the title -- Starter -----> which browsers,
 jush notify send -------> Command ---------- Starter -----> push
                             <-- sending, shown, nowhere --
 the page <--------------- the cards' state <-- Starter ---- a browser
                                                             subscribed
```

- **Commands.** `jush notify send` and `status` move with their texts, but
  for the help's limit of 3 notifications a minute and 30 an hour, which
  nothing enforces any more. The plugin asks the server where a notification
  goes with `PortMessage::Starter`, and words the answer as now.
- **Turn ends.** The plugin notifies of each `askedTurn`: finished with the
  start of its answer, or failed.
- **The card.** Its state, `shown` or `dismissed`, is a plugin value for each
  conversation, removed with the conversation. The page reads which
  conversations show it from the plugin's user state and dismisses it with
  the method `dismiss`. When a browser that takes the agent's notifications
  subscribes, the server tells the plugin with `Request::Starter`, and every
  shown card goes.
- **What stays the server's.** Subscriptions, the pages that are open, who is
  quiet on another device, the order of deliveries and the push itself
  (`page_notifications.rs`), with the `/push` routes.
- **The other plugins.** A credential request goes from its plugin to the
  server as now. The server still tells the schedules plugin when an agent
  that worked for one of its runs notified the user.

### What the core gains

| Interface | What it does |
| --- | --- |
| `askedTurn` in `Request::ConversationRunning` | The ended turn that marked the conversation unread as it stopped: the latest one that the user asked for since the conversation started to run, with its outcome, its answer and its error. None when a plugin or another conversation started the turn, when an ACP client shows it, or when the user stopped the last turn. |

The core already judges this turn to mark the conversation unread in the
sidebar. It hands the same turn to the plugins, so that a dot and a
notification still never disagree. It tells each such turn once, also when a
start and a stop come too close to tell apart: `running` then says that the
conversation runs again. The unread mark stays in the core until the
conversation list moves (0443).

### What the core loses

- The `notify` commands, `Starter::notify`, `Starter::reach` and
  `Starter::agent_reaches`.
- The starter lane of a program's connection, which carried only
  notifications, with `core.on('notify')`, `CoreNotification` and `Notified`
  in the SDK.
- `notificationsCard` in a conversation's metadata, its column, and the route
  that dismissed the card.

### Data

- The split of the server's database into one core for each user, which no
  server has run yet, writes each card's state as the plugin's value.
- A core that a program made with an earlier version drops the column when it
  opens. It held only whether a card showed.
- A conversation whose `commands` names `notify` opens as before; the name
  reaches no command.

## Spike

None run. Read in the code: the core judges the end of a turn in the same
callback that tells the plugins that a conversation stopped, and before it
(`crates/core/src/conversation/mod.rs`), so `askedTurn` is known when the
plugins are told.

## Prior art

- Codex's
  [`notify`](https://developers.openai.com/codex/config-advanced) runs a
  program that the user names when a turn completes, with the turn's facts.
  It gives the agent no command to notify.
- The Claude Agent SDK's
  [`Notification` and `Stop` hooks](https://code.claude.com/docs/en/agent-sdk/hooks)
  call the program, which forwards what it wants to a service of its own.
- Jush does the same with `onConversationRunning`. It departs in saying which
  turn the user asked for, because a conversation also runs turns that
  schedules, subagents and other conversations start.

## Alternatives

- **Keep `core.on('notify')` for turn ends alone.** Two interfaces would tell
  a program that a turn ended, one of them shaped by what a browser's
  notification shows.
- **Let the plugin judge which turn the user asked for**, from the blocks of
  each turn. The unread mark needs the same judgment in the core, and two
  copies would come to differ.
- **Move the push subscriptions into the plugin.** They belong to browser
  sessions, which the server owns, and the plugin has no access to open
  pages.

## Open questions

None.
