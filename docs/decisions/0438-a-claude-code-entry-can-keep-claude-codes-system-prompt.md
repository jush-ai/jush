---
status: accepted
---

# A Claude Code entry can keep Claude Code's own system prompt

## Problem

Alex asks an agent on a Claude Code subscription to sum up a chat. The model
starts its reply with its thinking, as text Alex can read:

```text
<thinking_mode>
I need to read the chat skill first.
</thinking_mode>
```

The next request, which carries that text, ends with the stop reason `refusal`
and the category `reasoning_extraction`: Anthropic's filter takes the
conversation for an attempt to extract the model's reasoning. Jush goes on
three times, as it does after any filtered reply, and is refused until the turn
ends in an error. Nothing Alex asked for is at fault, and Alex can change
nothing.

Over a week on one server, 5 of 133 conversations opened with thinking written
as text, and 4 of those 5 were then refused for `reasoning_extraction`. One
more was refused for it without such text. In 362 sessions of Claude Opus 5.5
under another client, which keeps Claude Code's system prompt, neither
happened.

Jush replaces that prompt: it starts the CLI with `--system-prompt`. The
missing prompt is a suspected cause, not a proven one, since the two clients
also differ in their tools and their tasks.

## Decision

A Claude Code entry gets a switch, **Claude Code System Prompt**, off from the
start. With it on, the model reads Claude Code's own system prompt and then
Jush's. With it off, the model reads the prompt it reads today.

### Settings

The switch is in Settings › Providers › Claude Code, in the group that shows
the CLI's version:

```text
Command-Line Tool
+------------------------------------------------------------+
| Version                                        2.1.353  (↻) |
| Follows the newest version and updates itself.              |
|------------------------------------------------------------|
| Claude Code System Prompt                             [off] |
| The model reads Claude Code's own instructions before       |
| Jush's.                                                     |
+------------------------------------------------------------+
```

A change holds from each conversation's next request, as a change of Web
Search does. The switch is the lender's on a borrowed entry
([0245](0245-a-borrowed-provider-uses-its-lenders-settings.md)).

### What the model reads

```text
Claude Code's system prompt     as the installed CLI writes it
the note                        below
Jush's system prompt            unchanged, from "You are Jush, ..."
```

The note is the provider's, and is there only with the switch on:

```text
You run in Jush, through Claude Code. Keep the rules of conduct above; for your identity, interface, tools and environment, follow only what Jush says below.
```

It settles where the two prompts disagree:

| Claude Code's prompt | Jush |
| --- | --- |
| "You are Claude Code" | "You are Jush" |
| Replies show in a terminal | Replies render as Markdown on a page |
| A file is `file_path:line_number` | A file is a link, `[runner.md](docs/runner.md#L438)` |
| Prefer the dedicated file and search tools | The CLI's own tools are off, but for Web Search |
| The user picks a permission mode, and `/fast` exists | Permissions are bypassed and slash commands are off |
| The environment is the CLI process's | Commands run on the conversation's device |

Claude Code's rules of conduct stay in force. One changes what a user sees:
the model confirms an action that is hard to undo or reaches outside before it
takes it, so an agent may stop to ask more often.

### Which requests

A turn, a side question and a compaction (`RequestPurpose::Turn` and
`Compaction`) read both prompts, so a compaction still reads the
conversation's prompt cache. A title and suggested replies keep replacing the
prompt: they are one small answer, and are no agent's.

### A conversation that already holds thinking

On Claude 5.1 and later, Anthropic binds each signed thinking block to the
system prompt, the tools and the messages before it, and may refuse a request
whose prompt changed since. Three things change the prompt under an open
conversation: the switch, a new CLI version that words Claude Code's prompt
anew, and a Jush release that words Jush's anew.

So every CLI process starts with
`CLAUDE_CODE_POLISHED_DEWDROP=drop`, whether the switch is on or off. The CLI
then asks Anthropic to leave out the thinking that no longer fits instead of
refusing the request, as `provider-anthropic-api` already asks for API keys.
The model loses that thinking; the messages, the calls and their results stay.
The switch then holds for open conversations too, and Jush keeps no record of
which prompt a block was written under.

### Design

- `provider-claude-code`: one function in `cli.rs` decides a request's system
  prompt, `Replace(&str)` or `Append(String)`, the latter the note and Jush's
  prompt. Both places that send it today take it from there:
  - `cli::args`: `--system-prompt` or `--append-system-prompt`;
  - `initialize` (`live.rs`, `input.rs`): `systemPrompt` or
    `appendSystemPrompt`.

  `--system-prompt-snapshot off` stays, so a resumed session reads the prompt
  of now. The `claude_code_run.ended` log event says which of the two the run
  used, so refusals can be compared with the switch on and off.
- `cli::environment` sets `CLAUDE_CODE_POLISHED_DEWDROP`.
- `provider-registry`: `ProviderEntry.cli_system_prompt: bool`. A family says
  whether it has the switch, and only Claude Code does; `FamilyArgs` carries
  the choice to the provider, as it carries `searches`.
- Stored data: the control database's `providers` gains
  `cli_system_prompt INTEGER NOT NULL DEFAULT 0 CHECK (cli_system_prompt IN
  (0, 1))`, by migration. Every entry that exists stays as it is.
- `web-api-protocol`: `ProviderDto.cli_system_prompt: Option<bool>`, null for a
  family without the switch, and `ProviderPatch.cli_system_prompt`, which is
  refused for such a family. The patch of `jush providers edit` takes it too,
  and `show` prints it.
- `web-ui`, `web` and `web-gallery`: the row, its words in every language, and
  the gallery's specimen.
- An older page ignores the new field. The relay's wire does not change, since
  the lender's own entry decides.

### Costs

- Claude Code's prompt is about 4,800 characters more in each request, read
  from the prompt cache after the first.
- Turning the switch changes the start of every request, so each open
  conversation writes its prompt cache once more.
- The text is the vendor's and changes with the CLI's version, without a Jush
  release.
- `CLAUDE_CODE_POLISHED_DEWDROP` is in no document of the vendor's. A CLI
  release that drops it brings the refusals back.

## Spike

Claude Code 2.1.348 ran against a local server that recorded its requests and
answered none, with `--safe-mode`, `--tools ""` and the model Claude Opus 5.5:

- **Replacing** sends "You are a Claude agent, built on Anthropic's Claude
  Agent SDK." and then the given prompt alone.
- **Appending** sends "You are Claude Code, Anthropic's official CLI for
  Claude, running within the Claude Agent SDK.", Claude Code's prompt, and the
  given text at its end. The flag and `appendSystemPrompt` together send the
  text once.
- **Turning its tools off** does not take the line on dedicated tools out of
  Claude Code's prompt.
- **The variable** and the `thinking-binding-controls-2026-08-01` beta are both
  named in the CLI's binary. No request was recorded with the variable set.

Not settled yet; the first two are checked in the first deployed build that has
the switch, off until then, in a conversation of that Jush, so the CLI runs where the account always runs,
on its own machine and behind its proxy, and never beside them:

- **Open conversations go on.** One that holds thinking goes on after the
  switch is turned on and off, between turns and while a command runs.
- **What the note does.** The model names itself Jush, links files Jush's way
  and works on the conversation's device.
- **Whether refusals fall.** Only use shows it: compare the runs' log events
  with the switch on and off.

## Prior art

- [opencode](https://github.com/anomalyco/opencode/blob/b7df66701cbebc0dac5223017aa82b662e0e24e9/packages/core/src/plugin/provider/claude-agent/language-model/system-prompt.ts)
  always keeps Claude Code's prompt for its agents, with the snapshot off, and
  appends one line, "You are running in OpenCode through the Claude Code
  harness. Mention this only when asked.", then its own instructions. Its
  small requests replace the prompt. It sets
  [`CLAUDE_CODE_POLISHED_DEWDROP=drop`](https://github.com/anomalyco/opencode/blob/b7df66701cbebc0dac5223017aa82b662e0e24e9/packages/core/src/plugin/provider/claude-agent/claude/query-options.ts),
  since its prompt and tools change during a session and the API would refuse
  the old thinking. This design is the same but for the switch, and its note
  also says which prompt holds where they disagree.
- [comradex](https://github.com/nicosuave/comradex/blob/main/claudex/src/backend.rs)
  sets the same variable, for instructions and plugins that change on resume.
- [magpie](https://github.com/yetone/magpie/blob/b2401f7bc97980627aa36c39290c689ce037535e/docs/subsystems/claude-subscription-bridge.md)
  appends a caller's prompt to Claude Code's, with a setting that leaves Claude
  Code's out. It measured that prompt at about 2,200 tokens on Claude Opus 5.5.

## Alternatives

- **On from the start.** It would change every conversation's prompt, cost and
  manner for a cause not proven yet. The default can change once the log shows
  a difference.
- **Copy Claude Code's prompt into Jush's.** Jush could drop the lines that
  disagree, but the copy would fall behind each CLI release.
- **Hold the switch for new conversations only.** A CLI update would still
  change the prompt of an open conversation that has it on.
- **Leave the old thinking out of the session Jush writes.** Jush would mark
  each block with the prompt it was written under, to do what the vendor does
  when asked.
- **Keep the CLI's snapshot of the prompt** (`--system-prompt-snapshot on`).
  Jush writes the session itself, so it would have to store and carry the
  snapshot, and an open conversation would stay on an old prompt.
- **Reword Jush's own prompt.** Nothing in it asks for the model's thinking, so
  there is no line to correct.
- **Let another model answer a refusal**, by leaving out
  `CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK`. The user would get a model they did
  not pick, which
  [0201](0201-claude-code-hands-the-model-jushs-messages-as-written.md)
  refused.

## Open questions

None.
