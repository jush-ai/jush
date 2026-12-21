---
status: accepted
---

# Claude Code reads the opening context where its own stands

Supersedes: 0401 (static context precedes the opening message), the order of the
opening turn for Claude Code alone. Every other provider keeps it.

## Problem

Alex has 40 skills on a laptop and opens a conversation with Claude Opus 5.5:
"Which files did we change today?" The first answer begins with
`<thinking_mode>` and the model's reasoning, in English, runs into the reply.
Other first answers begin with a tool call written out as text, which runs
nothing. Reasoning that stays in the history as text can then have the vendor's
filter refuse later turns.

In one installation's history of Claude Opus 5.5, by what the first request of a
session held:

| First request | Broken first outputs |
| --- | --- |
| No skills, or one | 0 of 38 |
| 40 skills or more, after the message | 0 of 23 |
| 40 skills or more, before the message | 22 of 128 |
| Claude Code's own, outside Jush | 0 of 142 |

No later request broke so, among about 6,500. The numbers show what goes
together, not the cause: the first three rows also differ in their dates and
their tasks.

What differs from Claude Code's own first request is where the context stands:

```text
Claude Code                          Jush
user    reminder: instructions       user    capabilities
        the message                          instructions
system  the machine                          the device
        the skills                           8,000 characters of skills
        the date                             the message
                                             the time
                                     system  the CLI's own machine, the date
```

The last line is a second defect. The session names its machine so that the CLI
describes none, but it named the shell otherwise than the CLI does, so the model
read that it worked in the CLI's directory on Linux beside a block that named the
user's Mac.

## Decision

Claude Code reads the context that opens a session where its own stands:

```text
user    reminder: instructions, pinned documents, what was asked aside
        the message
system  the capabilities, the device, the skills, the time
        the model's name, the date (the CLI's)
```

- What the user or their project wrote is in the user's message, before the
  text. What Jush says of itself and the machine is a system message after it.
- `RequestBlock` names whose words a context block holds, from its source:

  ```rust
  pub context: Option<ContextAuthor>, // User | Harness
  ```

  Only `provider-claude-code` reads it.
- The session file holds such a block as an `attachment` entry with its text
  already rendered, which the CLI sends as it is, ahead of the user's message.
  The session so ends with that message, which the CLI answers.
- An answered session keeps the layout it was answered with, since the vendor
  binds reasoning to what came before it. The provider marks each block it
  writes this way with an entry of its own; an answered session without marks,
  every one from an earlier release, is written as before. Nothing migrates.
- Context that arrives after the first answer stays the user's text, as a kept
  process is given it.
- The CLI's process is told one shell, `/bin/bash`, and the session names the
  same, so the CLI describes no machine.

Two siblings no longer share the context's cached prefix past the system prompt
and tools with Claude Code when their messages differ. A first request with 40
skills writes about 4,000 tokens it could have read.

## Spike

Requests of Claude Code 2.1.348, captured on a machine without a network:

- An `attachment` of a type the CLI does not know is sent with its rendered text:
  `user` ones before the message, `system` ones in one system message after it.
- A session that ends with an attachment gains "Continue from where you left
  off."; one whose attachments precede the message does not.
- The same session with an answer and a second message begins with the first
  request's messages, equal byte for byte.
- The CLI names its shell `bash` when `SHELL` is unset or names bash. With any
  other it names both, and no entry Jush could write matched.

Whether first answers stop breaking shows only in use.

## Prior art

Claude Code itself, whose request is above. opencode runs Claude Code through
the Agent SDK with the CLI's own preset and appends to it (0438), so what the
CLI loads stands where the CLI puts it.

## Alternatives

- **Leaving the skills out of the first request.** The model would not know them
  when it needs them most.
- **Putting the message back before the context.** It showed no broken answer,
  but on few sessions of one kind, and is not what the model was made with.
- **Dropping an answer that begins with such a tag and asking again.** It hides
  the symptom, costs a call and cannot tell an answer about such tags.

## Open questions

None.
