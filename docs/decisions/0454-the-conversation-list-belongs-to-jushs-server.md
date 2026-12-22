---
status: proposed
---

# The conversation list belongs to Jush's server

Supersedes in part:

- 0443 (The core runs agents; Jush's product is built on it): a core still
  answers which conversations it holds, without what a list shows of them, and
  ACP, its tenth package, leaves with this one.
- 0367 (Every capability of a core is a typed method of the SDK): the methods
  of what leaves the core.
- 0089 (A project is its folder) and 0085 (A worktree stays in its project):
  the project of a conversation is no longer stored with it, and follows from
  the directory it works in.

This is 0443's sixth package.

## Problem

A program gives each support ticket a conversation. Its own database has the
ticket's title, its state and the person who handles it.

The core has the same things once more, in the shape of Jush's sidebar. A
conversation must be in a workspace, so the core makes one. It has a title,
which the core writes with a request to a small model that the program pays for
and never shows. After each answer, a second such request writes suggested
replies, for a row of buttons the program's page does not have. A conversation
on a device is in a project, may be pinned, has a place in an order, is read or
unread, and holds a draft and messages saved for later.

Archiving shows the mix best. In Jush, it takes a conversation out of the
sidebar. In the core, it also refuses messages, and makes the device delete the
conversation's scratch files. A program that only wants to free the device has
to archive.

## Decision

A user of the web app sees no change. The list, with everything the sidebar
shows of a conversation, belongs to Jush's server.

A program names a conversation and keeps what it wants to know of it:

```ts
const desk = await core.conversations.create({ id: ticket.id, model, target })
await db.tickets.update(ticket.id, { title: 'Refund of order 1042' })
```

### What stays in the core

| Part | What it covers |
| --- | --- |
| A conversation | Its id, when it was made and last used, the directory it works in, its model and other settings |
| How it stands | Running, waiting for the user, failed or at rest, and how its last turn ended |
| Its operations | `create`, `open`, `update`, `fork`, `delete`, and what an agent does in it |
| Search | `core.history.search` over every conversation, and `conversation.search` in one |

`core.conversations.list()` stays, and answers those facts alone: the id, the
target, the model, the times, the status and `waitsForUser`. Other settings come
with `conversation.get()`, as before. 0443 took the method out. Without it, a
program could not find a conversation it made right before a crash, and the
server would have no way to compare its list with the core.

### What moves to the server

| Part | What it covers |
| --- | --- |
| The list | Title, archived, pinned, order, workspace |
| Projects | Projects, linked worktrees, and what a new conversation in one starts with |
| Read and unread | The mark of an answer nobody has read, and of a conversation that needs the user |
| What the user wrote and did not send | Drafts, and messages saved for later |
| What a small model writes | Titles and suggested replies |
| The search box | Titles, with the messages that `core.history.search` finds |
| ACP | An editor opens a conversation in a project, with that project's last model |

### What the core gains

Each is an interface that any program can use.

**A program frees what a conversation holds.** `release` closes a conversation
at rest: its open transfers end, and its devices close its browser and delete
its scratch files, the browser's sign-ins among them. A device that is away does
so once it is back, unless the conversation went on by then. The history stays,
and the next message goes on as usual. A conversation that runs refuses.

```ts
await desk.release()
```

An archive in Jush is a `release` and a date in the server's list, and a
project's deletion the same for all of its conversations. The server writes its
list while the core holds each of them, so one that runs refuses the whole
change.

**A program decides whether a conversation runs.** 0449 lets a plugin refuse a
command. `beforeRun` does the same for a message and for what else starts work:

```ts
const tickets = definePlugin({
  id: 'tickets',
  name: 'Tickets',
  description: 'Closed tickets take no messages.',
  // action: 'message' | 'resume' | 'retry' | 'compact' | 'side_question'
  beforeRun: ({ conversation, action, agent, message }) =>
    isClosed(conversation) ? { refuse: 'The ticket is closed.' } : undefined,
})
```

The core asks wherever the message comes from: a page, the program or another
plugin. An error, no answer in 10 seconds, several plugins, and the versions of
one count as they do for `beforeCommand`. Whoever sent the message gets
`run_refused` with the reason. A message is asked about once, as it comes, and
not again when it leaves the queue. `agent` names the subagent a message is for,
and is absent for the main agent.

Jush's server refuses this way for an archived conversation, and reads the first
message here for the title. An edited first message, and one sent while the
agent works, name the conversation the same way while it has no title.

**A program asks a small model.** A title is one short request without tools or
history, on the small model Jush picks for the user. It becomes a method, for a
program and for its plugins:

```ts
const title = await core.models.ask({
  conversation: desk.id,
  purpose: 'title',
  instructions: 'Name this conversation in at most six words.',
  input: firstMessage,
})
```

The call counts in `core.usage` under its purpose, a name the program chooses.
The core keeps using it for the title of a side question's card. A plugin asks
with the port message `ask_model`.

**A plugin reads a transcript and hears of a move.** The port message
`transcript` answers a page of a conversation's blocks, as the SDK's
`conversation.history.transcript` does; suggested replies read the last messages
with it. `onConversationMoved` tells a plugin that a conversation works in
another directory, such as after `jush device move`.

**A plugin's `projectSearch` runs for every directory but the home.** A core has
no projects any more, so the directory a conversation works in is the one
searched. A skill source that a program adds for a workspace becomes a source
for every conversation, since a core has no workspaces either.

### The server's part

```text
 page ──► the server ──► list.sqlite   title, archive, order, projects,
            │                          drafts, read, suggested replies
            │
            └──────────► the core      messages, turns, settings, how the
                          │            conversation stands
                          ▼
           plugin `conversations` ◄── beforeRun, onConversationRunning,
                                      onConversationMoved, ...
```

- Each user has a database `list.sqlite` beside their core's. A draft is
  written while the user types, so one database for every user would make them
  wait for each other.
- The page keeps its routes and what they answer. The server serves the routes
  of the list itself, and joins its row with the core's facts where an answer
  holds both, such as the state a page loads first.
- The plugin `conversations` of 0453 hears what happens in the core. The
  commands `list`, `projects`, `new` and `rename` read the list there. The
  schedules, notifications, skills and workflows plugins ask the server for a
  title, a workspace or a project, and hear from it when a conversation is
  archived.
- The files of a draft or a saved message stay in the core's store for as long
  as the server's list names them: before the core deletes files nobody names,
  it asks whoever started it which ones are still in use.
- Suggested replies reach the page as a value of their own beside the
  conversation's metadata, which holds only what the core knows.
- `jush device current` and the block that tells an agent where it works name
  the directory, and no longer a project.

**The project follows from the directory.** The core knows that a conversation
works in `~/app-2` on a laptop. The server finds the project of that directory
in the conversation's workspace, or the project whose repository has it as a
linked worktree, and makes one when there is none. Today both the project and
the directory are stored.

**Two databases never disagree for long.** The server writes the row before it
makes the conversation, and removes it after the conversation is deleted. When a
crash comes between, the next start removes a row without a conversation, and
gives a conversation without a row one with no title. It also finishes an
archive the core had not heard of, and puts messages saved for later into their
project's list after a move that ended halfway.

### A program's page

The element `jush-conversation` shows a conversation on a program's own page,
served by the core alone. What the server keeps is not there:

- It shows no title, and the operation `rename` is gone. The program's page says
  around it what the conversation is.
- What a user typed and did not send stays in their browser, not in the core.
- It has no Save for Later and no suggested replies.

### What the core loses

- In the SDK: `core.workspaces`, `core.projects`, `core.search`,
  `conversations.updateMany`, the option `archived` of `list`, the target
  `project`, and the fields `title`, `workspaceId`, `archived`, `pinned`,
  `unread` and `readRevision`.
- From `core.state`: `workspaces`, `projects` and `startingChoices`.
- For plugins: `onConversationArchived`, and a conversation's title, project and
  archive in the port message `conversation`. `workingDirectorySearch` still
  gets the main directory of a linked worktree, which the core reads from the
  worktree's `.git` file on the device.
- ACP, which only the server serves.

### Data

- The split of the server's database, which no server has run yet, writes the
  list into each user's `list.sqlite`.
- A core that a program made with an earlier version drops the list when it
  opens. A conversation in a project works in the project's directory from then
  on, or in its worktree. A program that wants the titles reads them first, with
  the SDK of the release before.
- The search index is built again without titles, in the background.

### Order of the work

ACP moves first, in a commit of its own that changes no behavior. The list
follows in one commit, since a list split over two stores would have to be kept
equal in between.

Until 0443's eighth package takes devices out, a runner reports linked worktrees
to the core. The server names the projects' directories to the core and gets the
reports from it, both through the starter.

## Spike

None run. Read in the code before writing:

- Archiving does three things in the core: it refuses while the conversation
  runs, it tells the devices to let go, and it writes the date
  (`crates/core-device-access/src/transition.rs`). Only the first two need the
  core.
- A creation takes an id already, and a repeated one answers the first
  conversation, so a program can keep its own record first.
- The core lets the server add its own parts to a page's state and sync
  messages (`crates/core-api/src/caller.rs`), and a conversation's shares to its
  lane. The list needs the same for more fields.

## Prior art

- [OpenCode](https://github.com/sst/opencode) keeps all of this in its core. The
  table `session_v2` (`packages/core/src/session/sql.ts`) has `title`,
  `project_id`, `workspace_id`, `time_archived` and `time_viewed`, and
  `session/title.ts` names a session. OpenCode is one product with several
  clients, and each shows the same list.
- [Codex](https://github.com/openai/codex/tree/main/codex-rs/app-server)'s app
  server lists, searches and archives threads, and keeps for each whether it was
  read. It serves Codex's own apps and editors.
- The [Claude Agent SDK](https://code.claude.com/docs/en/agent-sdk/typescript)
  has `listSessions()`, with a title, a first prompt and one tag, and
  `renameSession()`. It has no archive, order, project or draft.
- Demi, on Jush's `legacy` branch, keeps no list. The application names a
  session and knows the rest.

Jush's server is in the place of OpenCode and Codex here, and keeps the list.
Its core is in the place of the Claude Agent SDK and Demi. It departs from the
former by having no title, since a program that shows a list has a record for
each entry anyway.

## Alternatives

- **Keep a title in the core, as the Claude Agent SDK does.** The core would
  store a text it never reads. The commands and notifications that show a title
  are the server's.
- **Let a program attach data of its own to a conversation**, such as
  `{ title, archived }`. The server could not sort by it, or change ten
  conversations at once, and a program has a database already.
- **Keep `archived` in the core as a general "closed" state.** It would be the
  archive under another name. Whether a conversation takes a message is the
  program's rule, and `beforeRun` carries any such rule.
- **Keep the list as values of a plugin**, as 0452 and 0453 do. A plugin's state
  goes to the page whole at each change. With a thousand conversations, each new
  title would send all of them.
- **Put the list into the server's one database.** Every keystroke that saves a
  draft would wait for the writes of all other users.

## Open questions

None.
