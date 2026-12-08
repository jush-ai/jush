---
status: accepted
---

# Antigravity's model sees a tool result whole, without agy's read_file

Supersedes:

- 0352 (An Antigravity subscription runs through Jush's copy of Google's
  agy): `agy` taking input only between turns.
- 0354 (Antigravity's model reads the tool results agy saves): the agent's
  `tools: [view_file]`, the sentence its body ends with, and the `read_file`
  step.
- 0355 (Gemini models read audio, and Antigravity's model reads every
  medium Gemini reads): Antigravity's model reading every medium Gemini
  reads.
- 0356 (Antigravity lets its model's read of a missing file fail): all of it.

## Problem

Alex's conversation runs on an Antigravity subscription. The model runs
`jush file view chart.png`, a 40 KB screenshot. `agy` gives the model no
image of an MCP tool's result over 10,240 bytes, only the path of a file it
saved the image to, so the model calls `read_file` on that path, a second
step and a second request for each image. The same `read_file` is the only
file tool the model has, so it also takes it for a way to read Alex's own
files, such as `/Users/alex/app/main.rs`, and fails with `file does not
exist`: `read_file` reads the machine `agy` runs on, not Alex's Mac. After a
few such failures the model stops looking at images at all.

Text has the same limit. A command that prints 15,000 bytes reaches the
model as its first and last 5,000 bytes around a line that names a file
with the whole output, which the model can read only with `read_file`.

## Decision

The model has none of `agy`'s tools. A result's images reach it in a
prompt, and a result's text fits in 10,240 bytes:

```text
model     mcp_jush_shell  jush file view chart.png
Jush      session/prompt  [the images of the tool result above, in its order]
                          + the image
agy       answers the turn's prompt: end_turn, the new prompt took the turn
Jush      MCP result      ... [image 1: shown to you, not to the user; attachment_id: a3]
model     reads the result and the image in one request
```

### The agent has no tools of agy's

- `jush.md` lists `tools: []`, and its body is the request's system prompt
  alone, without 0354's sentence.
- Jush allows a permission request only for a call of its own MCP server,
  `mcp_jush_<tool>`, and denies every other one.
- The provider's media module, which named `read_file`'s steps and read
  paths, goes.

### A result's images come in a prompt

`agy` takes a `session/prompt` while an MCP call runs, answers the turn's
prompt with `end_turn`, and goes on with the turn under the new prompt,
whose images the model reads after the call's result (see Spike).

- When the held call's result has images, the run takes them out of the
  result, sends them in a `session/prompt` after one line, `[the images of
  the tool result above, in its order]`, and keeps the result.
- When `agy` answers the turn's prompt, the run gives the kept result
  without its images. The result's own line for each image, such as
  `[image 1: shown to you, not to the user; attachment_id: a3]`, names it,
  so the result gains no text. The new prompt is then the one whose answer
  ends the turn.
- The images go before the result: a result given first is answered
  without them (see Spike).
- An error answer to the turn's prompt is logged as
  `antigravity.replaced_prompt_refused`, and the result is given all the
  same.
- The usage in `agy`'s answer to the replaced prompt is not read; each
  request's tokens come from the session's transcript, as before.
- A result without images is given at once, as before.

### Antigravity's model reads images only

An ACP prompt carries images only (`promptCapabilities: image true, audio
false`): a PDF as a resource is dropped, and a PDF as an image is refused.
Antigravity's request limits carry images in a message and in a tool
result, and its models accept image files only, so a PDF, a video or an
audio file reaches the model as its text line, as on any wire that does not
carry the kind.

### A result's text fits in 10,240 bytes

```rust
pub struct RequestLimits {
    // ...
    /// The most bytes of text a tool result reaches the model with whole;
    /// the vendor shows only the start and end of a longer one.
    pub tool_result_bytes: Option<usize>,
}
```

- Antigravity sets `Some(10_240)`; every other provider `None`.
- A `shell` result is cut where it is made, from the request limits of the
  model the call runs on: with `tool_result_bytes`, each line counts its
  UTF-8 bytes against that limit, at most `REPLAY_CHARS`, less the result's
  other lines and the lines about its media, which `agy` counts with the
  output; without it, as now, its characters against `REPLAY_CHARS`. Bytes
  are never fewer than characters, so a result within the byte limit is
  within the character one.
- The line between the start and the end is the one a result has today:

  ```text
  [... lines 195-404 not shown (5,040 bytes); read them: jush shell output 7 --lines 195-404 ...]
  ```

- A page of `jush shell output` fits in the calling agent's result: its
  budget is the result's, less the room a result's own lines take beside a
  page today (`REPLAY_CHARS` less `PAGE_CHARS`, 4,000). That is 12,000
  characters as now, or 6,240 bytes for Antigravity, so a page the model
  reads is never cut again. A part of a long line that the cut's line points
  to holds as many characters as a page could: 12,000, or a quarter of the
  page's bytes, since a character takes at most four.
- Pages of `jush conversation history open` stay at 12,000 characters. One
  over the limit is cut like any result, and its line points to the pages
  of `jush shell output`, which fit.
- The look an interrupted call's result shows is cut the same way. A
  command's report, which reaches `agy` in a prompt and not as a tool
  result, and `jush shell status` keep `REPLAY_CHARS`.
- Replay sends a result as it was made. A result made for Antigravity and
  replayed to another model is smaller than it would be, never too large.

## Spike

All on `agy` 1.5.26, through ACP and a stub MCP server, with a test
account.

| Question | Result |
| --- | --- |
| Does 1.5.26 still save a result's image over 10,240 bytes? | Yes, as `[Resource offloaded to file:///…/media_0.png]`. |
| Does a prompt sent while a call runs join the turn? | Yes: the turn's prompt answers `end_turn` at once, and the model reads the new prompt's image after the call's result, in 2 requests in all. |
| Images first or result first? | Result first: 3 requests, and the model answers wrongly before it sees the image. Images first: 2 requests, right answer. |
| Does a prompt carry a PDF, a video or audio? | No: a PDF as a resource is dropped; as an image it is refused with `unsupported mimeType`. |
| Where does the text limit start? | 10,240 bytes reach the model whole; 10,241 are cut to the start and end around `<truncated 353 of 10241 bytes …>`. |
| Does splitting the text into parts help? | No: two text parts of 7,200 bytes are joined and cut as one. |
| End to end on a test server | A 345 KB image with a random code and three shapes: the model named the code and the three colors right before it read the answer file, with no `read_file` step and no extra request. A 15,047-byte output lost its middle 5,227 bytes, which this decision's text limit fixes. |

## Prior art

- [opencode-antigravity-bridge](https://github.com/DylanLIiii/opencode-antigravity-bridge),
  [dsh-antigravity-acp](https://github.com/AlaIchhe/dsh-antigravity-acp) and
  [learnharness](https://github.com/Kozlvign/learnharness) give `agy`
  `tools: []`, as this does. None of them gets a large image to the model:
  dsh-antigravity-acp tested a 32×32 image only, which stays under the
  limit.
- [pi-agy-bridge](https://github.com/ackneal/pi-agy-bridge) keeps
  `read_file`, limits it with a `PreToolUse` hook, and hides its steps; the
  model can still call it on files it cannot reach.
- Projects that call Google's endpoints themselves see every image, but
  their users' accounts are suspended, and Jush uses a subscription only
  through an unmodified `agy`.

## Alternatives

- **Keep `read_file`, limited to the saved results (0354, 0356).** Every
  image costs a step and a request, and the model keeps reading the user's
  files with it and failing.
- **Make `read_file` read the user's device.** A conversation has several
  devices, and `read_file` names none.
- **Write a `read_file` step into the history.** `agy` reads a session's
  history when a process loads it, never during a turn, so a step written
  mid-turn does nothing.
- **Cut the text in the provider.** The provider sees a result's text, not
  its command's lines, so its line could not say how to read what it left
  out; the shell result's cut already does.

## Open questions

None.
