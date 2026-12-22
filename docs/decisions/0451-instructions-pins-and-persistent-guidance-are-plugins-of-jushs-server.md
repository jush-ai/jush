---
status: proposed
---

# Instructions, pins and Persistent mode's guidance are plugins of Jush's server

Supersedes in part:

- 0443 (The core runs agents; Jush's product is built on it): a turn's time
  budget as an option of `run`. Nothing enforces that budget; it is a
  sentence the model reads. The core gives plugins the facts, and a plugin
  writes the sentence.
- 0437 (A program turns off a conversation's project instructions), all of
  it: the core reads no instruction files.

This is the first half of 0443's fourth package. Workflows and the task board
are the second (0452).

## Problem

A program runs a team's chat bot and writes its agents' whole system prompt.
Its core still adds three texts of Jush's web app to their requests:

- The `AGENTS.md` of the working directory, which the program has to turn off
  for each conversation with `projectInstructions: false`.
- `jush pin`, whose documents a user sees and unpins above the composer. The
  program shows no composer.
- On the `persistent` effort, guidance that tells the model to use
  `jush notify send` and `jush schedule`. Neither command exists in the
  program's core since 0445 and 0450.

The program cannot write such texts as well as Jush does. Its plugin's context
block is cut in the middle when it is long, comes after every block of Jush's
own, and cannot be a developer message. The core treats blocks in those ways
by the names of its own sources.

## Decision

A user of the web app sees no change. Settings › Instructions, the pinned
documents above the composer, `jush pin`, the context card with its list of
instruction files, and Persistent mode work as they do now.

A program's agents read no instruction files, have no `jush pin`, and get no
guidance on the `persistent` effort: the effort still reaches the model, and
the program says what it wants of it. A program writes any of the three
itself:

```ts
const handbook = definePlugin({
  id: 'handbook',
  name: 'Team Handbook',
  description: "Gives every agent the team's handbook.",
  // Sent whole, as the user's words, ahead of what differs by agent.
  contextBlock: { role: 'user', whole: true, place: 'shared' },
  async context({ seen }) {
    const text = await readFile('handbook.md', 'utf8')
    return seen.at(-1) === text ? undefined : text
  },
})
```

### The server's plugins

The server registers three fixed plugins, as it does `notifications` (0450).

| Plugin | What it holds |
| --- | --- |
| `instructions` | The personal instructions, a value of the user's; the search for `AGENTS.md`, `CLAUDE.md` and `.jush/instructions.md`; the block that holds both; the method that Settings saves with |
| `pins` | `jush pin`; each conversation's pinned documents, a value for each conversation; the block that gives them back after a compaction; the method that unpins |
| `persistent-mode` | The guidance, the deadline and the notice that ends them |

Their texts, limits and rules move as they are.

### What the core gains

**A plugin says what its context block is.** `Manifest.context` changes from a
flag to a declaration:

```rust
pub struct ContextBlockKind {
    /// Who speaks: the user or their project, the product with a fact, or
    /// the product with a direction, which goes as a developer message where
    /// the provider has one.
    pub role: ContextRole, // User | Product (default) | Developer
    /// Sent whole however long. Without it, a long text keeps its start and
    /// its end.
    pub whole: bool,
    /// Where it goes among a request's new blocks.
    pub place: ContextPlace, // Shared | Agent (default) | Turn
}
```

- `Shared` comes first, for a text that is the same for the agents of a
  conversation, so that they share the provider's cache of it. `Turn` comes
  last, for a text that belongs to one turn. The core puts a request's new
  blocks in this order once every source has answered.
- The core writes the declaration on each block it stores. A request replays
  a block by what the block says, so it stays the same when its plugin is
  turned off, changed or gone.

**A context request says more.** `Request::Context` names the agent whole in
place of its number, and gains the rest:

```rust
    /// The agent that asks, as a `before_command` request names it.
    agent: CallingAgent,
    /// Whether it answers a side question.
    side: bool,
    thinking_effort: Option<String>,
    turn_started_at: Timestamp,
    /// The time the model's catalog gives a turn on this effort.
    turn_budget_seconds: Option<u32>,
    /// What the plugin's search of the agent's working directory last found.
    working_directory: Option<Value>,
```

**A plugin searches the directory each agent works in.** Today's
`projectSearch` searches the conversation's directory on its primary device; a
subagent may work in another directory, on another device. A plugin that
declares `workingDirectorySearch` is asked for each directory that an agent
works in. The core keeps the answer and searches again when a watched file
changes, as it does for `projectSearch`. A conversation keeps the searches of
each device its agents work on, and a search that failed runs again at the
next request.

**A block carries facts for the page.** `Reply::Context` gains `facts`, a JSON
object that the model does not see, as the facts of a message that a plugin
sends are. The page gets the newest facts of each source for the agent it
shows, as `contextFacts`, so the context card still lists the instruction
files when their block lies outside the loaded part of the transcript. A
context request carries the facts of the plugin's newest block back.

**The context card counts each source by its name.** The core reports the
tokens of each plugin's blocks under the plugin's id. The page shows
`instructions` and `skills` in rows of their own and adds the others up as
Other Context, as now.

**A plugin reads files on any device the conversation reaches.**
`ReadDeviceFiles` takes the port's device, as package calls do. A document
pinned on an attached device is read there again. `DescribeDevice` answers
what the user calls a device and how it writes its paths, without asking it.

**A page state comes with the conversation.** The states that plugins hold for
the tabs already come with a conversation's metadata, as `tabStates`. The
pinned documents come the same way, so the page shows them at once, also from
its copy on disk. The field is called `heldStates` now, since a held state
needs no tab.

### What the core loses

- The sources `instructions`, `pinned_documents` and `persistent_mode`, and
  the functions that treat a block by its source's name.
- `core.instructions`, `projectInstructions`, `conversation.unpin`, a
  conversation's `pins`, the `pins` operation of a page and `jush pin`.
- "pinned documents" in the prompt that asks for a compaction summary. It
  says instead that the context blocks come again after the summary.

Until 0452, the text of a conversation's workflow stays in the core as a
source of its own, `workflows`. Today it is a part of the instructions block.

### Data

- The split of the server's database into one core for each user, which no
  server has run yet, writes the personal instructions and the pins as the
  plugins' values.
- Stored blocks get their declaration from the names of their sources, and
  `pinned_documents` and `persistent_mode` become `pins` and
  `persistent-mode`, which are possible plugin ids. A conversation's next
  request sends the same bytes for its earlier blocks. Its system prompt
  loses the line that names `jush pin`, so that request writes the provider's
  cache once more.
- A conversation that uses a workflow reads its instructions once more on its
  next request, because the workflow's text leaves that block.
- A core that a program made with an earlier version drops the personal
  instructions, the pins and `projectInstructions` when it opens. A program
  that wants the instructions reads them first, with
  `core.instructions.get()` of the SDK it has, and gives them as its own
  plugin's context.

## Spike

None run. Read in the code:

- The deadline of Persistent mode is only text. The core stops no turn at it
  (`crates/core/src/conversation/persistent_mode.rs`).
- Every rule by a source's name is one of four functions
  (`crates/shared-types/src/block.rs`), and each maps to one field of the
  declaration.

The build checks one thing that reading cannot show: a stored transcript that
holds all three blocks replays to the same bytes before and after the change.

## Prior art

- Demi, on Jush's `legacy` branch, reads no instruction files. Its harness
  has `systemPrompt` and `preamble`, which the product answers.
- The [Claude Agent SDK](https://code.claude.com/docs/en/agent-sdk/claude-code-features)
  reads `CLAUDE.md` files by default, as Claude Code does, and a program
  passes `settingSources: []` to stop it. 0437 was the same kind of switch.
- [Codex](https://developers.openai.com/codex/guides/agents-md) reads one
  instruction file in each directory from the project's root down, up to 32 KiB
  in all. Its `developer_instructions` setting adds a text of the program's
  own.

Jush departs from the last two: the harness reads nothing by itself, and the
product's own instructions use the interface that a program's do.

## Alternatives

- **Keep the three in the core and hide them from programs.** 0443 rejects
  this for every mechanism: the next change still reaches every program.
- **Let a plugin set each block's role, length and place in its answer.** No
  plugin needs two kinds of block. A program would have to repeat the three
  in each answer, and a block that took another place by mistake would cost
  the agents the cache they share.
- **Run `projectSearch` for each agent's directory.** The skills plugin gives
  every agent the skills of the conversation's project. It would then give a
  subagent in another directory other skills.
- **One plugin for all three.** Each has its own data and its own part of the
  page, and a program may later want one without the others.

## Open questions

None.
