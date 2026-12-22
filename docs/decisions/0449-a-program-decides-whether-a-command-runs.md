---
status: proposed
---

# A program decides whether a command runs

## Problem

A program's main agent posts to a chat with `acme post` and edits a wiki with
`acme wiki edit`. It starts subagents of the profiles `review` and `verify`,
which only read: what they find goes into their reply, and the main agent
decides what to post. Nothing holds them to that. A `review` agent that runs
`acme post` posts.

`commands` (0370) lists the commands of a conversation, the same for all its
agents. The run of the program's own command learns the calling agent's
number, and not its profile. A command of Jush's own, such as `jush browser`,
never asks the program.

## Decision

A plugin may say `beforeCommand`. The core calls it before an agent's command
runs, and the plugin allows the command or refuses it with a reason:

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

### What the plugin learns

| Field | What it holds |
| --- | --- |
| `conversation` | The conversation's id |
| `agent` | The agent's `id`, `number` (0 for the main agent), `profile` (null for the main agent and for a subagent started without one), `description`, and `ancestors`: the same facts of the agents above it, nearest first |
| `command` | The command's path as the agent writes it, such as `acme post` or `jush browser open` |
| `args` | Its arguments, already valid against its input |
| `labels`, `assignmentId` | Those of the work the command is part of |

`ancestors` is there because a `review` agent may start a subagent of its own,
which has another profile or none.

### Which commands it covers

- Every `jush` command and every plugin's command that an agent's work runs,
  whichever process runs it: the agent's shell, a script, a child process
  such as Python, a background command, or `jush device shell` on another
  device.
- Not other programs. `curl`, `git` or a script's own HTTP request never
  reaches Jush. A program that has to stop those keeps the credentials away
  from the device or uses a sandbox.
- Not `--help`, arguments that do not fit the command, or a script the
  program itself runs outside a conversation.
- A command is asked about once, before it starts. One that resumes after a
  restart of the core or of the program is not asked about again. Only a
  question that a dropped connection lost, or its answer, is asked again.

### When the program does not answer

The command is refused. The core waits 10 seconds in all, for a program that
is restarting to come back and for its answer. The agent then reads:

```text
acme post: the program did not say whether this command may run
```

An error that `beforeCommand` throws refuses the command as well, with the
error's message. Without a limit, a program that hangs would hang every
command of every agent. 10 seconds is what a plugin's command already waits
for its program.

### Rules and conversations

- The program's function decides at each call, so a new rule holds from the
  next command. No conversation is created again.
- The core asks the plugin in every conversation, whatever its `commands`
  names, and in the version the conversation chose (0381). `fixed: true`
  keeps a user from turning it off.
- A conversation that chose a version no program declares, such as a canary
  node's before that node connects, has its commands refused as if the
  program did not answer, when another version of the plugin says
  `beforeCommand`. Otherwise the rules would not hold until the node is back.
  When no version declared says it, the core cannot know that the missing one
  would.
- The facts of the agent are those it has as the command starts. Work a
  subagent left running counts as its new profile's once it has another.
- When several plugins say `beforeCommand`, the core asks them at once, and
  one refusal refuses. The agent reads the reason of the first in the order
  of the plugins.
- Without such a plugin, as in the web app, nothing is asked and nothing
  costs time.

### How it is built

```text
 a job on the device                      the core            the program
 `acme post` (rpc)    ---- RpcCall ------> check args
                                           BeforeCommand --> beforeCommand()
                                           <-- allow or refuse ---
                      <--- output, exit -- run the handler

 `jush browser open`  --- CommandCheck --> BeforeCommand --> beforeCommand()
 (native)             <-- CommandChecked - <-- allow or refuse ---
   runs on the device
```

- An `rpc` command already reaches the core (`CorePolicy::dispatch`), which
  asks between the check of the arguments and the handler.
- A native command, such as those of `jush browser`, `jush file` and
  `jush mobile`, runs on the device and does not reach the core now. The
  runner asks first, with a new message, once the core tells it to: as the
  connection opens, and when a program declares the first plugin that decides.
  So a rule holds for the jobs that run already too. The wire's version goes
  up by one, so a device needs the runner of the same release, as with every
  such change.
- A native command whose device lost its connection waits for the next one, as
  an `rpc` command does, and is refused when the runner ends.

```rust
// plugin-interface: Manifest
pub before_command: bool,
// Request
BeforeCommand {
    user: UserId,
    conversation: ConversationId,
    agent: CallingAgent, // AgentFacts, its profile, and its ancestors
    command: String,
    args: Map<String, Value>,
    labels: Labels,
    assignment_id: Option<TurnId>,
},
// Reply: none allows.
CommandDecision { refusal: Option<String> },

// runner-protocol
Inbound::CheckCommands { check: bool }
Outbound::CommandCheck { id, job_id, command, args }
Inbound::CommandChecked { id, refusal: Option<String> }
```

The core stores nothing. The runner keeps whether it asks in the record a
job's next runner takes it over by, so the job's commands are asked about
before that runner's first connection too.

## Spike

None run. Read in the code: a native command goes from the runner to its
package without a message to the core
(`crates/runner-jobs/src/commands/dispatch.rs`), so a check in the core alone
would miss `jush browser`, `jush file` and `jush mobile`.

## Prior art

- The Claude Agent SDK's
  [`PreToolUse` hook](https://code.claude.com/docs/en/agent-sdk/hooks) allows
  or denies a tool call with a reason that the model reads. It names the
  subagent and its type. A callback that exceeds its timeout, 600 seconds by
  default, blocks the call.
- Codex's
  [`PreToolUse` hook](https://github.com/openai/codex/blob/main/codex-rs/hooks/src/events/pre_tool_use.rs)
  gives the subagent's type too, and blocks with a reason. A hook that fails
  does not block.
- OpenCode's `execute.before` hook gives the agent, and an error it raises
  rejects the call. In
  [an issue](https://github.com/anomalyco/opencode/issues/5894), a user
  reports that an earlier version did not call it for subagents.
- All three decide on a tool call, which for a shell is a whole script. Jush
  decides on each command, because an agent reaches everything through one
  shell tool and a script's text does not say what it will run.

## Alternatives

- A list of commands for each profile: the program could not decide by the
  conversation, the arguments or the assignment, and each new rule would need
  a new field.
- Each command of the program decides in its own `run`: it works for the
  program's commands today, once the program looks the agent's number up in
  `conversation.agents`. It repeats the rule in each command and never sees
  Jush's own.
- Ask only about `rpc` commands: no change to the runner, but the hook would
  silently miss `jush browser` and `jush file`.
- Allow when the program does not answer: a restart of the program would lift
  every rule for its duration.
- Give the plugin the shell script before it runs: variables, `sh -c` and
  files hide what the script runs, so a rule on its text is easy to pass by
  accident.

## Open questions

None.
