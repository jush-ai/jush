---
status: superseded by 0397
---

# An Antigravity session goes on from what its last runtime left

Supersedes: 0375 (Antigravity keeps agy's own session record, and Jush
compacts within agy's limit), the part of **A new process loads the session
the last one left** where the runtime keeps the database and lets it go with
itself.

## Problem

Alex's lead agent runs on Claude Code and keeps a second opinion in a
subagent on Gemini 4 Carbon through Antigravity. The lead sends the subagent
a question, the subagent answers, and the lead sends the next one a minute
later.

A subagent's session closes when its turn ends, and its provider runtime
with it. The process closes between turns, and the provider reads the
session's database it left, as 0375 says, but the runtime keeps it, and the
runtime goes. The next turn opens the subagent with a runtime of its own,
which has nothing to load, so a first process makes a new session and the
provider writes the history into it.

The written history holds the same bytes the last request sent: on one day,
8 of 14 such turns read 98 to 99 percent of their prompt from Google's
cache. The other 6 read 0 or 2,226 tokens of it, though the request before
had been sent 35 seconds to 3 minutes earlier, and sent 90,000 to 430,000
tokens uncached. Those requests cost about a fifth of the subagent's quota
that day; one of them, about an eighth of a five-hour window.

The lead's own runtime lives as long as its conversation, so its next
process loads the session the last one left, and on the same account those
requests read the cache after 5, 12 and 24 minutes idle.

## Decision

The session a process left between turns is kept with its machine, by the
provider entry, the account and the session's node, until a process of the
session opens or three hours pass. A runtime that replaces the session's,
as a subagent's next turn opens one, goes on from it as the session's own
runtime would: when the request continues it, the new process loads that
database, with its session's id, and its first request starts with the
bytes the last one sent.

A request continues the database when it has the same system prompt, its
history holds the user messages the process received and none after them,
as 0375 says, and its history's last turn answered with the text the
process's last turn gave. The answer is new: a runtime that a switch to
another version of an answer replaced used to take nothing with it, and a
history that switched versions holds the same messages and another answer.

The Placement gives the store, as it gives the machine's idle processes
(`crates/provider-subscription-cli/src/left.rs`):

```rust
pub trait Placement {
    // …
    /// What the processes of the placement's machine left for the next
    /// runtime of their session, which every placement of that machine
    /// shares.
    fn left(&self) -> Arc<LeftSessions>;
}

impl LeftSessions {
    pub fn put<T: Any + Send + Sync>(&self, key: LeftKey, value: T, keep: Duration);
    pub fn get<T: Any + Send + Sync>(&self, key: &LeftKey) -> Option<Arc<T>>;
    pub fn remove(&self, key: &LeftKey);
}

pub struct LeftKey {
    pub entry: String,
    pub account: Option<String>,
    pub node: String,
}
```

The backend's Subscriptions machine owns one, beside its idle processes; the
placement of a sign-in or a probe, whose processes leave no session, and one
that starts nothing give an empty one. Antigravity keeps its `Parked` there
instead of in its runtime.

- A value goes after three hours, about the longest a session is worth
  loading for Google's cache: a request read its conversation's history from
  the cache 2.7 hours after the request before, and another did not 2.9
  hours after. The store drops what passed it whenever it is used.
- A session's database is a few megabytes, as 0375 measured, and one is
  kept per session and account, with the user messages the process
  received.
- A request that is no session's, such as a title's, carries its session's
  id; it neither takes what the session left nor leaves anything.
- A copy of the session, such as a compaction's summary request, serves the
  same node. Its request continues a database the session left, as after
  the session's process closed idle, so it loads it and lets it go, and the
  summary request reads the history from the cache. It then leaves its own
  database in the session's place, which nothing continues: the session's
  next process makes a new session, as after any compaction, and lets it go.
  A summary that fails leaves the session's next request to write its
  history anew.
- Nothing is stored: the store lives in the backend's memory, as the
  runtime's did, and a restart empties it, after which a session is written
  from the blocks, as today.
- Each process that opens a session's history logs
  `antigravity.session_opened`, with whether it loaded the database left or
  wrote the history, and when one was left, what of the request differs
  from it.

## Spike

None ran. The measurements above come from the usage ledger and the
backend's log of one day's conversation: every turn of the subagent started
a process that made a session, and the process before had left its database
the moment the turn ended. Why Google's cache misses a session written anew
that holds the same bytes is not known; a loaded session keeps its id as
well as its bytes, which covers either cause. The effect is measured on the
dogfooding server after the change lands, by `antigravity.session_opened`
and the usage ledger.

## Prior art

Claude Code's provider writes the session from the blocks for every new
process, and the CLI mirrors its records onto them so the written session
holds the bytes it sent (`crates/provider-claude-code/src/session.rs`);
Anthropic's cache keys on the bytes alone. `agy`'s own clients keep its
`HOME`, where `agy` keeps every session, and load a session by its id
(`session/load`), which is what loading the left database does for a
process whose directory is its own.

## Alternatives

- **Keep the database in the runtime, as 0375 does.** A subagent's turn
  writes its session anew every time.
- **Write a new session under the session's last id.** It would also cover
  a backend restart, but it rewrites `agy`'s record of the session's id, and
  helps only if the id is what Google's cache follows.
- **Keep the database on the machine's disk.** It survives a restart, but
  the machine then holds files no process owns, which something must clean.

## Open questions

None.
