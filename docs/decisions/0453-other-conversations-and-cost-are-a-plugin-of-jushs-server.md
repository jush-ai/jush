---
status: proposed
---

# Other conversations and a conversation's cost are a plugin of Jush's server

Supersedes in part:

- 0057 (An agent reads other transcripts): `jush conversation history` is
  `jush history`, and reading another conversation needs a plugin that allows
  it.
- 0088 (An agent sends a message to another conversation): the message is from
  a plugin, not from an agent of another conversation.
- 0207 (An agent starts a conversation) and 0233 (A conversation's cost is read
  by a command): the commands are the plugin's.

This is 0443's fifth package.

## Problem

A program gives each chat of a team its own conversation. In the support chat,
someone asks the agent what the finance chat decided about salaries. The agent
runs `jush conversation list`, finds the finance chat, and reads it with
`jush conversation history --conversation <id>`. With `send` it can also put
that chat's agent to work.

The core gives every agent these commands. They suit Jush, where all
conversations belong to one user. In a program, each chat has its own readers,
and the program has to find out about the commands and turn them off.

## Decision

A user of the web app sees no change, and `jush conversation list`,
`projects`, `send`, `new`, `rename` and `cost` work as before. One command has
a new name: `jush conversation history` is `jush history`.

An agent of a program has `jush history` for its own conversation, and no
`jush conversation`.

### What stays in the core

`jush history` with `search`, `read`, `open`, `timing` and `cost`, over the
transcripts of the conversation's own agents. A compaction leaves out what only
this command can read again, so every core needs it.

### What the core gains

**A plugin allows reading another conversation.** `jush history` has the option
`--conversation <id>` while a plugin that declares `readableHistory` is on. The
core asks it at each use:

```ts
const team = definePlugin({
  id: 'team',
  name: 'Team',
  description: 'Lets the chats of one team read each other.',
  readableHistory: ({ conversation, other }) => sameTeam(conversation, other),
})
```

One plugin that answers true is enough. An error, or no answer in 10 seconds,
counts as false. The agent then reads what it reads for an ID that does not
exist, so it does not learn that the conversation is there. The core asks about
an ID that no conversation has too, so the time an answer takes tells nothing
either.

**A plugin's message says how it arrives.** Until now, the port message `send`
had a switch, `steer`: the message waited behind the running turn, or ended it
at its next step. Neither suits a note from another conversation, which must
wait for nothing and cut nothing short. The switch becomes `delivery`:

```rust
enum Delivery {
    /// It waits behind the running turn and opens a turn of its own.
    Queue, // the default
    /// It ends the running turn at its next step and opens the next one.
    Now,
    /// It joins the running turn at its next step, as another agent's message
    /// does, and cuts nothing short.
    Join {
        /// What the model reads before the text, and the page does not show.
        lead: Option<String>,
        /// The message tells the end of something the agent waited for. The
        /// turn it opens is one the user asked for when that work was.
        /// The turn any other message of a plugin opens is one the user did
        /// not ask for, which notifies nobody.
        continues: bool,
    },
}
```

Each opens a turn at once when none runs, except that a message that joins waits
in a failed turn until the user goes on with it.

A message that joins is an `agent_message` block, as a message between agents of
one conversation is. Its event `plugin` holds `sentBy`, `lead` and `continues`
in place of a sender. A restart keeps it, whether the agent has read it or not.

The port message `turn` answers for such a message too, with the turn it joined.
Until now, it knew only a message that opened a turn.

**A plugin asks whether a conversation still runs.** The new port message
`running` answers it, with how the main agent's last turn ended. A message can
end its turn while a subagent or a command that it started goes on.

**A command knows the block of its call.** The invocation a plugin's command
gets has `callBlock`, the block of the shell call that ran it. The page opens
the sender's conversation there.

**A program reads single calls to the model.** `usage.report` sums calls.
`core.usage.calls` returns them one by one, oldest first, a page at a time:

```ts
const page = await core.usage.calls({ conversation: desk.id })
// page.calls[0]: { agent: 0, turn, purpose: 'turn', provider, account, model,
//   tokens, outcome: 'answered', startedAt, endedAt, cost, apiPrice,
//   cacheMiss: null }
// The next page: { conversation: desk.id, after: page.next }
```

**A creation names the conversation that asked for it.**
`conversations.create` takes `startedBy`, which 0452's `onConversationCreated`
passes to the plugins. Until now only `jush conversation new` could set it.

### The server's plugin

The server registers a fixed plugin `conversations`. It holds:

- the commands `list`, `projects`, `send`, `new`, `rename` and `cost`;
- the answer to `readableHistory`, always true, since every conversation of a
  core belongs to its user;
- the wakes of `--wake-when-done`, one value for each message that asked for
  one.

A message to another conversation goes with the port message `send`. For
example, agent 2 of *Release notes* writes to *Login test*:

```text
lead    A message from agent 2 of another conversation of the user. … Your
        answers reach that agent only by
        `jush conversation send 4b1e… --agent 2`.
        {"conversation":"4b1e…","title":"Release notes","agent":2,
         "description":"Tidy the notes"}
text    Does the fix need a note?
facts   { conversation, title, agent: 2, node, origin }
```

The sender's title and description, which agents write, stand in the lead as
JSON, so no agent's text reads as Jush's own.

The page draws the name above the bubble from `facts`, as it does for a
schedule. `node` is the subagent's ID and `origin` the block of its call. The
labels and the assignment of the sender's work go with the message, as now.

With `--wake-when-done`, the plugin keeps the wake before it sends the message,
and hears when the other conversation stops running. Once `turn` says that the
message's turn ended, and the conversation stopped after it, it sends the end of
the conversation's last turn to the agent that asked, with `continues`. After a
restart, it asks `running` in place of the stop it did not hear. It also says so
when the message was edited away or the conversation was deleted. A notice that
failed is sent again under the same ID, which a conversation takes once, at the
next stop of any conversation or when the core opens.

`list`, `projects`, `new` and `rename` read and change the conversation list,
which stays in the core until the next package. The plugin asks the server for
them with the port message `starter`, and the server uses the core's public
operations. `cost` asks the server too, which sums the calls of the usage
ledger, and the plugin prints the report. The next package then changes the
server alone, and the core gets no interface that would leave again. A
program's own plugin needs none of this: its commands run in the program, where
`core.conversations` is at hand.

### What the core loses

- The commands above, the wakes, and the option `--conversation` without a
  plugin that allows it.
- `sender.conversation` of an `agent_message`. A sender is an agent of the same
  conversation.

In the SDK, a program that lists `conversation` in `commands` names `history`
instead, and a plugin that sends with `steer: true` sends with
`delivery: { type: 'now' }`.

### Data

- The transcripts' next format turns each stored message from another
  conversation, and each notice that work there ended, into a message of the
  plugin `conversations`, also one that still waits for its agent. The model
  reads such a message in slightly different words, so a conversation that has
  one reads its prompt without the cache once.
- The split of the server's database, which no server has run yet, writes the
  waiting wakes as the plugin's values. A core that a program made with an
  earlier version drops them when it opens.
- A conversation that names its agents' commands with `conversation` or
  `conversation history` names `history` once its core opens.
- A compaction's summary written before may name `jush conversation history`.
  The note in front of each summary, which is not stored, names `jush history`.

## Spike

None run. Read in the code before building:

- The four commands on the conversation list use only what the SDK also offers:
  `core.conversations`, `core.projects` and `core.search`.
- `ConversationRunning` already carries the last turn with its answer. With
  `turn` as above, the wakes need no more: none means that the conversation no
  longer holds the message.

A message to a running turn was planned as a `steer` block. The port's `steer`
ended the running turn, and a `steer` block that waits is lost at a restart.
The message between agents of one conversation has neither fault, so a plugin's
message joins by the same way.

## Prior art

- [OpenCode](https://github.com/sst/opencode) has both kinds of tools as
  built-in plugins (`packages/core/src/tool/plugin/`):
  - `cross-session.ts` creates a session and prompts another one. The message
    is a user's message with the metadata `sessionOrigin`, and a hook puts a
    line in front of it that says which session it came from. `facts` and
    `lead` are the same two parts.
  - `session-search.ts` lists, searches and reads sessions, the agent's own
    history from before a compaction included.
- The [Claude Agent SDK](https://code.claude.com/docs/en/agent-sdk/typescript)
  gives the program `listSessions()` and `getSessionMessages()`, and its agents
  no tool for other sessions.
- Demi, on Jush's `legacy` branch, does not know of other sessions.

Jush departs from OpenCode in two places:

- An agent reads its own history without a plugin, since a compaction relies on
  it. A plugin only allows the same command to read another conversation.
- Whether an agent reaches other conversations is the program's choice, not a
  default of the core.

## Alternatives

- **Keep the name `jush conversation history`, and let the plugin add commands
  to the core's group.** 0452 refused a plugin's group inside `jush agent` for
  the same reason: the core would need an interface for two owners of one group.
- **Keep the name, and rename the plugin's group.** `jush conversation send` and
  `rename` are named in workflow files and other documents of users; `history`
  is named almost only by Jush's own texts.
- **Give the plugin a history command of its own.** It would copy about 1,400
  lines, and the port would have to carry blocks, commands and attachments.
- **Leave `--conversation` on and let `beforeCommand` (0449) refuse it.** A
  program that does not know of the option would still give every chat's history
  to every agent.
- **Keep another conversation as the sender of an `agent_message`.** The core
  would keep a notion of conversations that know each other, and words that name
  the plugin's commands. The block now names the plugin alone.
- **Move `jush history cost` too.** It reads the conversation's own calls by the
  block numbers that `jush history` prints. A program hides it with `commands`.

## Open questions

None.
