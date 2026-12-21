---
status: proposed, superseded in part by 0443
---

# A program turns off a conversation's project instructions

## Problem

A program runs a help desk whose conversations work in `/srv/desk` on its
device, with its own system prompt (0371) and the commands it names (0370):

```ts
await core.conversations.create({
  systemPrompt: "You are the help desk's assistant. Reply in the team's chat format…",
  commands: ['schedule', 'tickets'],
  target: { kind: 'device', deviceId, path: '/srv/desk' },
})
```

Every agent of the conversation still reads the instruction files of that
directory: the `AGENTS.md`, or else `CLAUDE.md`, and `.jush/instructions.md`
of each directory from the repository's root down to `/srv/desk`, or of
`/srv/desk` alone outside a repository. They come as a context block after
the program's prompt. Today the desk reads none only because `/srv/desk`
holds none. Once an engineer leaves an `AGENTS.md` there for the coding
agent they run in the same directory, "Run the tests before you answer"
reaches the help desk's assistant, and the program can do nothing to stop
it: it writes the whole system prompt, but not this block.

## Decision

A conversation says whether its agents read the project's instruction
files:

```ts
const desk = await core.conversations.create({
  model,
  target: { kind: 'device', deviceId, path: '/srv/desk' },
  systemPrompt: "You are the help desk's assistant. …",
  commands: ['schedule', 'tickets'],
  projectInstructions: false,
})
// Read them again from each agent's next request:
await desk.update({ projectInstructions: true })
```

- `projectInstructions: false`: no agent of the conversation, its subagents
  included, reads the instruction files of its working directory, and the
  core neither searches nor watches the device for them; turning them off
  ends at once what it kept of them for the conversation. `true`, the value
  when absent, reads them as a conversation of the web app does.
- The instructions block keeps what the program sets itself: the personal
  instructions (`core.instructions`), and a workflow's instructions, which
  come only when the program chose that workflow. A conversation with
  neither and its files off has no instructions block.
- Skills stay the `skills` plugin's: a conversation whose `commands` do not
  name `skills` reads no skills, the repository's `.agents/skills` included
  (0370); one that names it reads them as before.
- A change reaches each agent from its next request. Turning the files off
  writes the block again without them; when nothing is left, the line
  "There are no longer any personal instructions or project instruction
  files." retires the earlier block, as the deletion of the last file does
  today. Turning them on searches the directory then, and the request waits
  for that first search for at most 5 seconds, as a new conversation's
  first request does.
- A fork, and a conversation an agent starts with `jush conversation new`,
  take the setting of the conversation they come from, as they take its
  `systemPrompt` and `commands`.
- The web app sets nothing: its conversations read their files as they do
  now.

The protocol and the record:

```rust
// web-api-protocol: CreateConversation; true when absent.
pub project_instructions: Option<bool>,
// ConversationPatch: from each agent's next request.
pub project_instructions: Option<bool>,
// ConversationMetadata, beside `system_prompt` and `commands`, which
// `conversation.get()` answers.
pub project_instructions: bool,
```

- The conversation's record keeps it in a column `project_instructions`,
  `INTEGER NOT NULL DEFAULT 1`, added by a new step of the core's schema
  history after the one release 0.2.6483 shipped. A core an earlier release
  made opens with every conversation reading its files, as it did.
- The instructions source (`crates/core/src/conversation/instructions.rs`)
  reads the record's value and, when it is off, renders the block from the
  personal instructions and the workflow alone, without asking for the kept
  files, so that no search and no subscription starts.
- A process older than this release refuses the field, as
  `CreateConversation` and `ConversationPatch` deny unknown fields: a
  program updates its `jush-core serve` process first.

## Spike

- On 0.2.6483, a conversation with a program's system prompt and the
  commands `['schedule']`, working in a directory outside any repository
  that held an `AGENTS.md` saying "Answer in French.", sent the model the
  program's prompt and then the instructions block with that sentence.
- With the file deleted, the conversation's next request carried the
  retirement line, which turning the files off reuses.

## Prior art

- The Claude Agent SDK reads `CLAUDE.md` of the working directory and its
  parents when `settingSources` names `"project"`, which an omitted option
  does; `settingSources: []` reads none
  ([Use Claude Code features in the SDK](https://code.claude.com/docs/en/agent-sdk/claude-code-features)).
- Codex reads each `AGENTS.md` from the project's root, found by `.git`,
  down to the working directory, and none when `project_doc_max_bytes` is 0
  or the project is not trusted
  ([`agents_md.rs`](https://github.com/openai/codex/blob/main/codex-rs/core/src/agents_md.rs)).
- OpenCode skips the project's `AGENTS.md` for the whole process when
  `OPENCODE_DISABLE_PROJECT_CONFIG` is set, and every `CLAUDE.md` with
  `OPENCODE_DISABLE_CLAUDE_CODE_PROMPT`
  ([Instructions](https://opencode.ai/docs/instructions/)).
- Jush reads by default, as all three do, and departs in deciding it for
  each conversation rather than for a process or a call: one core serves
  conversations of different products, and the conversation already holds
  the program's prompt and commands.

## Alternatives

- Turn the files off whenever a conversation has a `systemPrompt`: a coding
  product that writes its own prompt would lose the repository's rules, and
  one setting would silently decide another.
- One switch for the core: a core that runs both a help desk and a coding
  assistant needs both values.
- Off by default for a program's conversations: the programs that rely on
  the files today would lose them on update, and a program's conversation
  would read otherwise than the web app's.
- A list of the file names to read: no program needs a part of the files;
  a list can replace the switch when one does.

## Open questions

None.
