---
status: accepted
---

# A command sends only new output after its first view

## Problem

Alex runs a long script that prints a progress line every quarter second.
Each page receives the script and up to 4,096 characters of output with
*every* line, including on a tab showing another conversation. In a sample
with a 7 KB script and 9 KB of output, the command frames alone cost 381 KB
per page. The terminal discards the repetitions.

## Decision

Keep every live follow (0359), the same times and the same view on every
page. Folding a side question does not end the taskbar's follow of a running
command. Keep that node until its last visible command ends. After an
unfollow, frames already on their way still advance the wire base but do not
reach the old view. The tree and HTTP reads still give complete command views. Encode
only the difference for each ordered outbox whose `open.understands` names
`shell_progress`. Other pages and internal clients get `shell_output` as
before. As in 0346 the server ships the page that opts in.

```text
shell_output   { node, status: ShellStatus<CommandView> }
shell_progress { node, status: ShellStatus<CommandProgress> }
shell_reset    { node }
```

- The first view of each command on a follow is complete. A command's ID
  and tool call identify the same title, script, device and service setting
  for its lifetime. Keep only the call ID, output position and last tail per
  live command in the outbox, not another copy of the script.
- `CommandProgress { commandId, chars, runningMs, keep, append }` replaces
  the changing fields. Keep the last `keep` UTF-16 units of the previous
  tail and append `append`. The position `chars` still counts Unicode code
  points. Find the overlap by that position and verify the actual text
  before reusing it. With a gap or a replacement, keep zero. Send the
  complete current state, including a stop in progress or a final exit code,
  never an overlay that could leave an old flag set.
- `ConversationClient` reconstructs `shell_output` before the transcript
  reader or any listener handles it. A read does not change the wire base.
  The command's end, a stale follow or the connection's end releases the
  base. Unfollowing with live commands sends `shell_reset` after the frames
  already queued, so even a page that follows again immediately knows when
  to forget those commands. Reconnecting starts with no bases. A client
  attaches to only one lane at a time. Nothing is stored or shared between
  lanes.

## Spike

A short video conversion produced 34 command frames in about eight seconds.
Of 152 KB of JSON, 121 KB was the repeatedly sent tail and 8 KB was the
script. Extending just the script brought the total to 381 KB. The runner
can settle a stream with its whole output. A position alone is not proof
that two tails overlap.

With the same conversion on three pages at once, the previous client took
147 KB in 33 frames, the new one 19.6 KB in 33 frames. With the longer
script the three pages agreed on all 33 views again, 370 KB versus 26.3 KB.
One new page was hidden and showing another conversation. Switching back
made no transcript request. The separate lane of a running subagent needed
its own opt-in, so the page's common lane factory supplies it. Two commands
there, one printing mixed Unicode, took 395 KB versus 105 KB. Unfollowing,
following with a stale version and reconnecting each gave a fresh base.

## Prior art

- Jenkins' [LargeText](https://github.com/jenkinsci/stapler/blob/master/core/src/main/java/org/kohsuke/stapler/framework/io/LargeText.java)
  resumes a progressive log at the reader's offset and starts over if the
  log rolled over. Here an ordered lane, not a request, carries the offset.
- VS Code's [TerminalRecorder](https://github.com/microsoft/vscode/blob/main/src/vs/platform/terminal/common/terminalRecorder.ts)
  keeps terminal events for bounded replay. Jush already has one bounded
  live view, so a new follow takes that view, not a second log.

## Alternatives

- Slow the updates or pause background tabs. This delays progress or makes
  switching back wait for a read.
- Diff once at the tree. Two pages can have different first views and
  follow different nodes. Only the outbox knows what went to each page.
- Compress the repetitions. A compressor still has to read them and can
  forget an old script. Avoid sending them in the first place.

## Open questions

None.
