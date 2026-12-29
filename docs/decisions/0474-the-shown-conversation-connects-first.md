---
status: accepted
---

# The shown conversation connects first, and the others one after another

Supersedes:

- 0090 (A running conversation stays connected), the part that opens every
  running conversation in the same moment.
- 0126 (A conversation catches up in one round trip), the random wait of up to
  two seconds before a conversation that is not shown reads again.

## Problem

Alex has 20 conversations at work and looks at *Fix the login page*. The server
restarts for an upgrade. As it is back, the page opens all 20 within 20 ms, each
with a lane and its reads, while the server resumes the turns the restart
interrupted. *Fix the login page* is the 17th of them, and Alex waits for it
behind 16 conversations nobody looks at. The same happens as the page loads.

## Decision

The page still opens every running conversation, in turns:

| What needs the connection | When it opens |
| --- | --- |
| The conversation on screen, the subagent its Agents window shows, and a conversation with a message on its way | At once |
| The other subagents of the conversation on screen | Next |
| Every other conversation, and its subagents | After those, in the order they asked |

What opens at once waits for nothing. The rest open one at a time, each once the
one before it opened and read what was stale, failed, or took five seconds. A
conversation that Alex shows while it waits opens at once.

Going to a conversation whose turn has not come shows its copy first and then
what is new, as going to one that does not run does.

`packages/web/src/conversation/opening-turns.ts` owns the turns, one set for the
page. Each attempt to open a conversation or a subagent takes one:

```ts
type OpeningNeed = 'now' | 'next' | 'later'

interface OpeningTurns {
  take(need: () => OpeningNeed, signal: AbortSignal): Promise<() => void>
}
```

`need` is asked again whenever what it reads changes, so nothing tells the turns
that the user went elsewhere.

A read that the backend calls stale no longer waits at random. The wait spread
the reads of one page, which the turns do now, and those of the pages of all
users. Each page connects again at a random point of one to two seconds after a
restart, and now reads one conversation at a time.

A command that the user ends while its subagent's lane waits to open is ended as
the lane opens. Before, nothing happened.

## Spike

In a development setup with 20 running conversations, two of six subagents in the
one shown:

- **Before:** after a restart, all 20 lanes opened within 20 ms, the shown one
  17th.
- **After:** the shown one opened first, with at most one other whose turn had
  begun while the backend was away. The last of 26 opened 5 seconds later.
- **With 2 seconds added to each request:** a conversation clicked while it
  waited had its lane 0.9 seconds later, ahead of all that still waited.
- **A conversation whose reads never answer** kept every one behind it waiting
  until a turn had a longest time.

## Prior art

[matrix-rust-sdk](https://github.com/matrix-org/matrix-rust-sdk), which Element X
is built on, syncs a small range of rooms first and then the rest in growing
batches (`crates/matrix-sdk-ui/src/room_list_service/state.rs`). After a long
absence it goes back to the small range, so that the first answer is fast. Jush
does the same for one conversation instead of a range, because each one is a
connection of its own with its reads.

## Alternatives

- **Open a running conversation only when the user shows it.** This costs the
  server least, but each switch to a working conversation shows old content and
  then a jump, which 0090 removed.
- **Open several at a time.** The last one would be current sooner, but the shown
  one would share the server with more of them in the moments after a restart.

## Open questions

None.
