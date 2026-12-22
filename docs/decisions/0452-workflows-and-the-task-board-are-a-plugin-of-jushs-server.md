---
status: proposed
---

# Workflows and the task board are a plugin of Jush's server

Supersedes in part:

- 0431 (Toggleable capabilities update by appended context): an unavailable
  workflow no longer hides `jush agent spawn`.

This is the second half of 0443's fourth package, after instructions, pins and
Persistent mode's guidance (0451).

## Problem

A program runs a team's chat bot. Questions about billing go to a subagent
with its own instructions and a small model. In a group chat of the finance
team, the agent should have that subagent only; elsewhere it should have
others.

The core has two ways to say which subagents an agent can start, and neither
fits:

- `core.subagents`, one list for every conversation of the core.
- A workflow, a `.jush/workflows/*.yaml` file of the directory that the
  conversation works in. The program would write files on a device, in a
  format made for Jush's Workflow menu.

Meanwhile the core reads those files, stores which workflow each conversation
and project chose, runs `jush board` and carries the board's columns and rows
in a conversation's metadata. All of it belongs to one menu and one window of
the web app.

## Decision

A user of the web app sees no change in the Workflow menu, the task board or
what a workflow file means. An agent's `jush agent workflows list`, `check` and
`use` become `jush workflows list`, `check` and `use`. As before, only the main
agent picks a workflow, and `use` refuses while the user has No Subagents;
`list` and `check` always answer.

The core asks a plugin which subagents a conversation has. Jush's workflows are
one such plugin. A program writes its own:

```ts
const team = definePlugin({
  id: 'team',
  name: 'Team Subagents',
  description: "Gives each chat the subagents of its team.",
  async subagents({ conversation }) {
    if (!(await isFinanceChat(conversation))) {
      return undefined // The profiles of `core.subagents`.
    }
    return {
      type: 'profiles',
      name: 'Finance',
      profiles: [{
        name: 'billing',
        description: 'Use for a question about an invoice.',
        instructions: 'Look the invoice up before you answer.',
        model: { id: 'claude-haiku-5-5' },
      }],
    }
  },
})
```

### What the core gains

**A plugin gives a conversation's subagents.** A plugin that declares
`subagents` is asked when an agent starts a subagent, when it lists its
profiles, and before each request, which tells the agent whether it has
subagents at all. The first plugin that answers with an offer decides; when
none does, the conversation has the profiles of `core.subagents`.

```rust
pub enum SubagentOffer {
    /// The conversation has no subagents.
    Off,
    /// It would have some, but they cannot be used now, and why. A spawn
    /// fails with the reason.
    Unavailable { name: String, reason: String },
    Profiles {
        /// What the lists and the errors call them.
        name: String,
        profiles: Vec<OfferedProfile>,
        /// Whether the profiles of `core.subagents` come after them.
        with_settings: bool,
        /// What every subagent reads before its profile's instructions.
        instructions: Option<String>,
    },
}

pub struct OfferedProfile {
    pub name: String,
    pub description: String,
    pub instructions: Option<String>,
    pub can_spawn: bool,
    pub web_search: bool,
    /// None for the parent's model.
    pub model: Option<OfferedModel>, // id, provider, effort, tier, context
}
```

The core finds the provider entry that offers a profile's model, as it does for
a workflow file now. A profile whose model no entry offers is listed as
unavailable, with the reason.

A plugin is asked in every conversation, whatever commands the conversation's
list names: the offer also says what an agent may not start. A plugin that
fails, or plugins that take longer than 10 seconds together, fail the spawn
with the error, so no agent starts a subagent that the program would not have
given.

While an offer is `Unavailable` or a plugin fails, an agent keeps
`jush agent spawn`, and running it says why. This replaces a rule of 0431,
which took the command away while a workflow could not be used: the agent then
read that subagents were turned off, which was not the reason.

A plugin says `subagents_changed` once its answer changed. The message returns
after the agents' commands follow, so a script can run
`jush workflows use review` and `jush agent spawn` in its next line. Without
it, they follow before the agents' next request. A script keeps the commands
that it started with, as before: an agent that had no subagents has
`jush agent spawn` from its next command on.

**A new conversation carries options for its plugins.**
`conversations.create` takes `pluginOptions`, a JSON value for each plugin id.
Each plugin that keeps something of a conversation hears
`onConversationCreated` with its value before the first message is taken. The
request also names the conversation that started this one, if one did. The web
app gives the Workflow menu's choice there, so a conversation's first request
already has its workflow. A plugin that fails the request fails the creation,
and no conversation remains. A repeated creation of the same id waits until the
plugins took the first.

**A search knows a linked worktree's project.** `workingDirectorySearch` (0451)
also gets the directory of the project that a linked worktree belongs to. The
menu shows the workflows of both while they differ. `projectSearch` does not
fit: it is not asked for a conversation outside a project, and a workflow may
be in any directory.

**A plugin reads what its search found in any request** of a conversation, such
as a command, with the port message `working_directory`: what it last found for
the main agent's directory. A search that finds something else, or fails while
nothing is held, marks the plugin's page state of each conversation in that
directory as changed.

**A page's method can read a device's files before a conversation exists.** A
method of the user's scope may name one of the user's devices, with `?device=`.
The menu of a new conversation lists the workflows of the directory that the
user chose.

### The server's plugin

The server registers a fixed plugin `workflows`. It holds:

- the parser and the help of the file format, and the search for the files;
- one value for each conversation: the choice, and the board's rows. A change
  of the choice and a change of a row can then never cross. A row no longer
  records which agent wrote it, which nothing read;
- one value for the last choices, outside projects and in each project, which
  a new conversation starts with;
- the list each directory last had, which the menu shows at once. The lists of
  a removed device go when another directory's is first stored;
- a context block for the main agent with the workflow's instructions and
  profiles, with 0451's `role: 'user'` and `whole: true`. It names the user's
  own profiles whenever the file allows them, since the plugin does not read
  the subagent settings;
- the answer to `subagents`;
- `jush board`, and `jush workflows`, which lists, checks and picks a workflow;
- the page's data for the Workflow menu and the task board: the state of a
  conversation, which arrives with its metadata, and the last choices as the
  user's state. The components stay in `web-ui`.

### What the core loses

- The `workflow` and `board` fields of a conversation's metadata, a project's
  and the user's last workflow, and the routes that list workflows.
- `conversation.workflows()`, `device.workflows()` and the `workflow` option in
  the SDK, and the `chooseWorkflow` operation of a page.
- `jush board`, and the `workflows` group of `jush agent`.

### Data

- The split of the server's database into one core for each user, which no
  server has run yet, writes the choices, the last choices, the stored lists and
  the boards as the plugin's values.
- A core that a program made with an earlier version drops them when it opens.
  Its conversations then use the profiles of `core.subagents`.
- A fork keeps the workflow and starts with an empty board, as now.

## Spike

None run. Read in the code: a spawn, the list of profiles and the check before
each request already ask one function, `conversation_profiles`
(`crates/agent-server/src/server/tree/profiles.rs`). The offer replaces its
answer.

## Prior art

- Demi, on Jush's `legacy` branch, has `agents(ctx)` in its harness: the
  product answers the subagent profiles of a session each time.
- The [Claude Agent SDK](https://code.claude.com/docs/en/agent-sdk/subagents)
  takes `agents` in the options of a `query()`: a description, a prompt, tools
  and a model for each. Files in `.claude/agents` are a second source, and the
  program's own take precedence.
- [Codex](https://developers.openai.com/codex/subagents) has custom agents that
  its user configures, each with its own model and instructions.

Jush keeps Demi's shape. It departs in letting the product also offer the
profiles of the user's settings, which the web app's workflows need.

## Alternatives

- **Store the profiles as a setting of the conversation**, which a program or a
  plugin writes. A workflow file changes while a conversation lives, and a
  spawn uses the file as it is then. A stored copy would have to be written
  again after each change, in every conversation that chose it.
- **Let the page save the choice with a method just before the first message.**
  It needs no `pluginOptions`. A send that fails would leave a choice for a
  conversation that does not exist, and the two calls could arrive in the wrong
  order.
- **Two plugins, for workflows and for the board.** A workflow file holds the
  board's columns, so the second would read the first's files.
- **Keep the commands in `jush agent workflows`.** The `agent` group is the
  core's, so a plugin would have to place a group inside one of the core's, an
  interface that only this plugin would use. The new name adds a line to the
  agent's list of commands, and a document that names the old one has to change.

## Open questions

None.
