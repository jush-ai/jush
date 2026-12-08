---
status: accepted
---

# An Antigravity process takes the messages that come with a tool result

Supersedes:

- 0352 (An Antigravity subscription runs through Jush's copy of Google's
  agy): the part of **Turns** where a message that comes beside a result,
  such as a steer, is answered by a new process.
- 0395 (Antigravity's model sees a tool result whole, without agy's
  read_file): the part where a result without images is given at once, which
  now holds only for a result that no message follows.

## Problem

Alex's subagent runs on an Antigravity subscription, 300,000 tokens into
its work. The model runs `jush agent cwd /Users/alex/app`. The result comes
back, and after it the transcript gains two context blocks: the new working
directory and the instruction files found there. A minute later a build the
subagent started in the background ends while the model waits on another
call, and the build's report joins the transcript beside that call's
result.

`agy` holds the subagent's turn in one process, but Jush gives that process
a result only when nothing came with it. Each time a message comes with a
result, Jush closes the process and opens a new one: `agy` makes a new
session, Jush writes the whole history into it, and the new process sends
it. The history Jush writes is not byte for byte what `agy` sent before, so
the new session's first request often reads nothing from the cache and pays
for the 300,000 tokens again.

Measured over an evening of ten subagents on one account:

| | Count |
| --- | --- |
| Processes opened | 92 |
| Opened for a message that came with a result: context blocks after a call, a command's report, another agent's message | 65 |
| Of those, first requests that read none of the history from the cache | 14, with 3.7 million uncached tokens |
| Requests of a kept process that read none of it | 1 in about 1,400 |

Nothing logs why a kept process was not used, so these causes were found by
matching each opening with the blocks before it.

## Decision

A kept process takes a call's result together with the user messages the
transcript gained after it, the way it takes a result's images (0395):

```text
model     mcp_jush_shell  jush agent cwd /Users/alex/app
Jush      session/prompt  (the result's images, if any)
                          the context blocks after the result
agy       answers the turn's prompt: end_turn, the new prompt took the turn
Jush      MCP result      Working directory: /Users/alex/app
model     reads the result, then the messages, in one request
```

- A kept process goes on with a request that continues what it received,
  with the same system prompt, and gives it the result of the call it
  holds, with the user messages that follow the result in the call's turn.
  Before, the messages had to be none.
- A message in another turn, as after Alex pressed Stop during the call,
  is answered by a new process, as before. The response that made the call
  may have made more calls, which `agy` would run before it read the new
  turn's message, after Alex stopped them.
- The prompt holds the result's images first, after their line, then each
  new message as `session/prompt` gives a turn's messages. The result waits
  for `agy`'s answer to the turn's prompt, as for images.
- The process counts the messages as received. Its turn's answer is the
  text after the last of them, as the transcript has it, so a process closed
  between turns leaves a session the next process can load.
- A reasoning level Alex changes while the turn runs applies from the next
  turn, as it does today when a result comes alone: the provider sets the
  model and its level as it starts a turn's prompt.

### Why a process is replaced is logged

When a run finds a kept process it cannot use, it logs
`antigravity.process_replaced` with the reason before it closes the
process:

| Reason | When |
| --- | --- |
| `exited` | The process ended by itself. |
| `system_prompt` | The request's system prompt is not the one the process runs. |
| `messages` | The transcript does not continue what the process received, as after a compaction or a turn retried. |
| `another_turn` | Messages follow the held call's result in a turn after the call's, as after a Stop. |
| `no_input` | The request gives the process nothing it can take: no result for the call it holds, or no new message after its turn's end. |

With `antigravity.session_opened`, which says whether the new process
loaded the session the last one left or a written one, a session written
for a kept process that could not go on has its cause in the log.

## Spike

| Question | Result |
| --- | --- |
| Does a prompt sent while a call runs join the turn, with the result read before it? | Yes, measured for 0395 with images: the turn's prompt answers `end_turn` at once, and the model reads the new prompt after the call's result. |
| Does a steer of text take the same way, end to end? | Yes, on a test server: a conversation of about 20,000 tokens ran `sleep 30; echo done`, and a steer sent during it asked for one more command. The kept process took the result and the steer in one request, which read 17,939 tokens from the cache; the model ran the extra command once the first ended; no process was replaced. |
| What made the 65 openings above? | The blocks before each: after `jush agent cwd`, the `instructions` and `working_directory` context blocks; after a background command, its report as a steer; another agent's message; and the context blocks of a time or device change. Every other opening followed a compaction or a backend restart. |
| Does Google's cache follow `agy`'s session id? | No. On one account, a history of about 42,000 tokens loaded under its own session id read the cache 7 times in 7; the same database with every id replaced by a new one read it 4 times in 4, the same tokens as its pair each time. The same conversation made as a new session and filled with `agy`'s own steps read 42,105 of 44,192 from the cache; filled with the steps Jush writes, it read none of 42,571. So what misses is the history Jush writes, not a new session. |
| Does a database copied under a new file name load? | No: `agy` stores the session id in 14 places of the database and answers `trajectory … loaded but executor not found in map`. |

## Prior art

- **pi-agy-bridge** keeps an `agy` session across a tool call and sends only
  the result, and keeps a pooled session only while the client's history
  extends exactly what the session saw. It has no message beside a result:
  its client sends the next message after the turn.
- **Claude Code's provider in Jush** also opens a new process for a message
  beside a result, since the CLI would fold the message into the result.
  It resumes the same session, and Anthropic's cache follows the bytes
  sent, not the session, so the new process still reads the cache.

## Alternatives

- **Wait for the turn's end to give the messages.** The model would not
  see a steer or a new working directory until it stopped working, and a
  steer exists to reach it during the turn.
- **Fold the messages into the result's text.** The model would read a
  steer as the output of its own command, and the transcript, which keeps
  them apart, would no longer match what the model read.
- **Open the new process under the old session's id, as proxies that call
  Google themselves keep one session id per conversation.** Inside `agy`
  the id makes no difference to the cache (see Spike); the steps written
  from Jush's blocks do.

## Open questions

None.
