---
status: accepted
---

# An agent can read the history instead of a summary

Supersedes: the assumption in 0107 (An idle conversation compacts before its
cache expires) and 0412 (Compaction keeps running in long turns and reuses
session cache) that each compaction asks a model for a summary.

## Problem

Alex is comparing several offers. A summary drops an exception in one offer.
The next agent sees the conclusion but not the exception. Alex would rather
have it look up the original exchange, without paying the outgoing model to
write a summary first. Clear leaves the transcript available but gives up an
unfinished turn and does not ask the agent to read it.

## Decision

Keep Summarize as the default. Offer Read History alongside it, both as a
preference in Settings > Agent and for one conversation in its context card.

```text
Context                                      Context      120K / 200K (60%)
Compaction         [Summarize       v]       ===================----------
                                             Compaction [Default (Summarize) v]
                                             47K until compaction [Clear] [Compact]

                                                * Default (Summarize)
                                                  Summarize
                                                  Read History
```

Default follows the setting, including later changes. An explicit choice
stays put even when it matches the setting. A change applies at the next
compaction. It does not compact anything or rewrite earlier compactions.
The same choice covers Compact, idle compaction, a long turn, a refusal for
context length and a switch to a smaller model. The thresholds, providers
that manage their own context and the separate Clear action do not change.
The choice needs no percentage. Once an estimate arrives, offer it even
when a custom model has no known window. Do not invent a window size.

With Read History, Jush asks neither model for a summary. The next request
starts with a direction like this in place of the summary, copied user
messages and recent work:

```text
Context was compacted without a summary. Before continuing, read
`jush conversation history read 42..76` for the task and recent work.
If paged, check the end of the range too. Use `search` for earlier
messages and `open` for details.
```

The numbers point into this agent's transcript. Start at the latest request
in the omitted history and end before the retained input. Across several
passes in one turn, keep pointing to the request, not to a chain of notes.
After a summary, find that request in the transcript index, not in the
words the summary kept. Never reach back through Clear. The agent chooses
how much more to look up. Jush does not replay the transcript or require a
tool call to unlock a reply. Reading it costs a tool round and space in
the new context.

- A finished exchange is gone from replay, including its last answer. Keep
  input not answered yet, including steers and incoming reports. A fork
  can end at a completed answer without its usage record. If the
  latest answer called tools, the step and its results still await the next
  request. Never split them or compact through a pending call.
- Keep the current turn, running work and the usual return of instructions,
  pins and device context. An idle or manual compaction does not wake the
  agent. A running turn continues, and Resume and Retry remain available.
- The page keeps every block. A compaction with no summary shows the
  compaction divider without a summary size. A history read names the
  exchange to read, not a nonexistent summary.
- A request can consist entirely of comments on a selection. `history read`
  shows the comments with the words they quote, as the model received them.
  `open` keeps the numbers of the message's own files and numbers files in
  the comments after them. A quoted picture is a file of its own. Messages
  from other conversations keep their original reply instructions. A command
  report that woke the agent has a line in `read` and its text in `open`,
  not a second copy of its output in every read. The search index does not
  change.

```rust
enum CompactionMethod { Summary, History }
// Preferences: absent means Summary.
// ConversationMetadata: null means follow Preferences.
compaction_method: Option<CompactionMethod>
// ConversationPatch: absent leaves it alone, null restores Default.
compaction_method: Option<Option<CompactionMethod>>
```

The control database adds one nullable column to `conversations`. The
conversation's resolver reads the choice at the start of a pass, not when
the page opens or a session starts. `agent-transcript` finds the cut and
the inclusive range to read. `agent-session` installs the same boundary and
marker, saves the history and releases old media for either method. A
boundary with a history range holds no copied words and zero summary tokens.
Existing boundaries have no range and replay as before. The saved boundary,
not the current preference, determines replay after a restart. Older pages
need not send a choice. No runner change is needed.

## Spike

A bounded `history read` returned both endpoints by their transcript
indices. The reader resolves the caller's own transcript and pages long
ranges. A read does not show the full output of a tool, and some results
cannot be opened at all. This is why the latest unconsumed tool step stays.
If that step alone exceeds the window, a history pass cannot make it fit.

With a scripted provider, a manual history pass made no model request. A
summary pass made one. Three automatic history passes in a single turn all
pointed to the original request and kept the newest tool step. After a change
of default and a restart, the saved direction still led to the original
exchange. In one separate model trial, given that direction and a question
without the answer, the model ran the indicated command first and answered
from a replay of the command's output. The direction is not a guarantee.

## Prior art

- [Safari](https://support.apple.com/guide/safari/ibrw7f78f7fe/mac) has a
  default and per-site exceptions. Here a conversation can also choose the
  opposite method when the default changes.
- [aider](https://github.com/Aider-AI/aider/blob/5dc9490bb35f9729ef2c95d00a19ccd30c26339c/aider/commands.py#L379-L409)
  clears the current and completed messages without dropping files. Jush
  keeps the transcript as well and directs the agent to it.
- [Pi](https://github.com/earendil-works/pi/blob/58ac65df2476a35430267a9d0c77fb9f9cb9a5a4/packages/coding-agent/src/core/compaction/compaction.ts#L403-L449)
  cuts at a message boundary and never starts at a tool result. Its
  compaction normally keeps recent work and writes a summary. Read History
  retains only what the next request still has to handle.

## Alternatives

- Run Clear. That would end the very turn that should continue (0337).
- Let the old model write a shorter summary. It still decides what matters
  to the next model and still needs a working account.
- Put the global choice into every conversation. An existing conversation
  would stop following the default, with no way to tell which ones should.

## Open questions

None.
