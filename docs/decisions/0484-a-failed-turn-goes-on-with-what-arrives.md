---
status: accepted
---

# A failed turn goes on with what arrives

Supersedes: none. The rule it replaces, that a failed turn holds what arrives
until the user acts, came with a fix and has no record. What
[0088](0088-a-conversation-messages-another.md) decided, that a message wakes an
idle conversation, holds again.

## Problem

Alex's conversation *Coordinate the release* has *Fix the cart total* work on a
bug. The provider is overloaded for ten seconds, and the turn of *Fix the cart
total* fails. A minute later the provider answers again, and the coordinator
sends "Please go on". The command says that the conversation did not wake
because its last turn failed, and that the message waits until the user resumes
it. Alex, who is asleep, is the only one who can.

The rule was made for a used-up subscription: five subagents that report to a
main agent out of its limit would each send the whole history to be refused. It
holds after every failure, though, and nearly always until the user acts:

| What arrives after a failure | Today |
| --- | --- |
| The user's message or Resume, a schedule's message | Goes on |
| Another conversation's message | Waits for the user |
| The end of a background command, a subagent's report | Waits for the user |
| The notice that work in another conversation ended | Waits for the user |

Of 11 failures tried, 10 hold a message: an overload, a server error, a rate
limit with and without a time, no credit, a refused key, no permission, a model
that is gone, an invalid request, a reply cut at its limit. Only a filtered
reply does not, since its turn goes on by itself. Another model or a restart of
the backend changes nothing. When the failure names a time, the time passes and
what waited still starts nothing.

An overload also ends a turn soon: four attempts, four to five seconds.

## Decision

What arrives after a failure makes the turn go on, whatever the failure was. It
waits only while the provider has said when it takes requests again and that time
is still to come, and then it goes on by itself.

| The last turn failed | What arrives |
| --- | --- |
| The provider named a time to come: a usage limit, or a rate limit or an overload longer than a retry waits | Shows at once, and the turn goes on with all of it at that time |
| Any other failure | The turn goes on at once |
| The backend crashed during the turn | As today: another conversation's message or a subagent's report wakes it, and nothing starts as the conversation opens |

The wait ends before its time when a request could succeed:

- The entry rotates its accounts and one of them has room.
- The entry uses another account than the one that was refused.
- The account's usage, read after the refusal, shows room.
- The conversation uses another model.

At the time, with nothing waiting, the user's **Resume after a usage limit
resets** decides, as today. The page does not change.

A failure that has not gone away, such as a refused key, costs one more refused
request for what arrived. It cannot repeat by itself: the new failure has nothing
after it, so nothing starts.

### What the sender reads

```text
$ jush conversation send 6f1c… <<<'Please go on'
Sent to conversation “Fix the cart total” (6f1c…).

$ jush conversation send 6f1c… <<<'Please go on'
Delivered to conversation “Fix the cart total” (6f1c…). Its provider refuses
requests until 2026-12-28T07:01:00Z; it goes on with the message then.
```

`jush agent send parent` says the same of the parent. The help of both commands
says "an idle one wakes, at the latest when its provider's limit resets" in
place of the exception for a failed turn.

### Retries

A request that fails for an overload, a rate limit or the network is tried up to
10 times instead of 4. The waits stay as they are: random, below a cap that
doubles from 1 second to 30, so about 75 seconds together on average and 151 at
most. When the provider is down, the failure shows that much later. When each
attempt itself times out after 20 seconds, it shows after 4 to 5 minutes. Stop
works throughout.

Jush alone retries. Claude Code's CLI and Antigravity's `agy` retry by themselves
too, up to 11 requests in 3 minutes and 9 in 2 minutes for each attempt of
Jush's, so they run with `CLAUDE_CODE_MAX_RETRIES=0` and
`AGY_CLI_MODEL_API_MAX_RETRIES=0`. A server error that lasts then ends a turn on a
Claude subscription after about 75 seconds instead of 12 minutes, and an overload
later than today.

### The session

```rust
/// What a failed turn that took input while it waited does once its failure
/// has passed.
pub enum TakenInput {
    /// The turn goes on with it.
    GoesOn,
    /// It stays for what arrives next, as after a restore.
    Stays,
}

impl AgentSession {
    /// Answers whether the turn goes on.
    pub fn failure_passed(&self, failure: &BlockId, taken: TakenInput) -> bool;
}
```

- A root's failed turn still takes what arrives into itself, where it shows at
  once. When its failure passes, the same turn goes on after those blocks, with
  no `resume` block: the model reads the message last, as if it had arrived at
  that moment, and not "Continue from where you left off."
- A turn goes on once after each failure, since what ends it again may leave no
  new record, as media that cannot be read.
- A report that opens no turn, as of a lost service, waits for the next one.
- The turn stays whose it was, so the end of one the user asked for notifies the
  user.
- The backend looks at a failure as the root comes to rest and passes it at once
  unless it names a time to come. The session knows no kinds of failure.

### The wait

`retry_resume.rs` becomes `failure_waits.rs`, the one owner of when a failure
passes. It keeps each wait in the control database, so a restart of the backend
loses none:

```sql
CREATE TABLE failure_waits (
  conversation_id TEXT PRIMARY KEY REFERENCES conversations (id) ON DELETE CASCADE,
  error_id        TEXT NOT NULL,
  retry_at        INTEGER NOT NULL,
  account_id      TEXT
) STRICT;
```

- `account_id` is the account that was refused.
- The row is written as the root rests after the failure, and goes when the user
  acts, when the failure passes, and with the conversation.
- A start of the backend arms every row's timer. A row is removed before its
  conversation opens, so a turn that brings the backend down does not run again
  at each start, and only a few conversations open at a time, as after a restart.
- The shard looks again at the conversations that wait when a provider entry of
  the user's or a conversation's model changes.
- `WakeReceipt::held_by_failure`, the failure's text, becomes `held: bool`; the
  shard, which knows the time, tells the sender.

**Resume after a usage limit resets** uses the same row, so it survives a restart
of the backend too, which it does not today.

### Data from before

Conversations that failed before the upgrade may hold messages from weeks ago.
They have no row, so neither opening one nor its time makes it go on with them.
The next thing that arrives does, and the agent reads all of it.

## Spike

- **The turn goes on with what it took.** On the session's scripted provider, a
  turn failed at a usage limit and took a message. Once the failure passed, the
  same turn sent one request, which held the user's message and then the agent's,
  and nothing else. A failure that took nothing started nothing.
- **What the CLI retries.** Claude Code 2.1.358 against a local endpoint that
  always fails, counting the requests of one turn:

  | The endpoint answers | By default | `CLAUDE_CODE_MAX_RETRIES=0` |
  | --- | --- | --- |
  | 500 | 11 in 179 s | 1 |
  | 429 | 11 in 188 s | 1 |
  | Drops the connection | 11 in 175 s | 1 |
  | 529 | 3 in 2 s | 1 |
  | 401, with a sign-in | 2 | 2 |

  Jush's 4 attempts are therefore 44 requests in 12 minutes for a 500 today, and
  10 would be 110 in half an hour. With 0 the CLI still names each failure as it
  does by default, and the second request after a 401, its own recovery of a
  sign-in, stays.
- **What `agy` retries.** `agy` 1.6.4 against the same kind of endpoint, reached
  through its LLM gateway settings:

  | The endpoint answers | By default | `AGY_CLI_MODEL_API_MAX_RETRIES=0` |
  | --- | --- | --- |
  | 500 | 9 in 140 s | 1 |
  | 503 | 9 in 129 s | 1 |
  | 429 | 9 in 147 s | 1 |
  | Drops the connection | 9 in 151 s | 1 |

  `agy acp`, which Jush runs, reads the variable too: a prompt's request is sent
  once with 0 and three times with 2. The variable is in no document of Google's.

## Prior art

- Codex wakes an idle thread for an agent's message whatever ended its last turn;
  only the user's interrupt stops it
  ([turn_input.rs](https://github.com/openai/codex/blob/main/codex-rs/core/src/session/turn_input.rs),
  `should_wake_on_agent_messages`). It retries a request 4 times and a stream 5
  times
  ([model-provider-info](https://github.com/openai/codex/blob/main/codex-rs/model-provider-info/src/lib.rs)).
- Claude Code retries up to 10 times with exponential backoff
  ([Automatic retries](https://code.claude.com/docs/en/errors#automatic-retries)).
- OpenCode retries 10 times, about 84 seconds of waiting
  ([model-retry.ts](https://github.com/anomalyco/opencode/blob/dev/packages/core/src/model-retry.ts)).

Jush departs from Codex in one point: it waits while the provider has said that it
refuses requests until a time.

## Alternatives

- **Wake whatever the failure**, as Codex does: a main agent out of its limit
  whose five subagents report sends its whole history five times to be refused,
  the reason for the rule of today.
- **An option on `send` that resumes the other conversation**: the sender has to
  learn of the failure first, and a command's end or a subagent's report has
  nobody to give the option.
- **Resume the turn when its failure passes**, as the user's Resume does: the
  model reads "Continue from where you left off." after a message that may tell it
  to stop.
- **Retry without a limit**, as Claude Code does with its watchdog: the
  conversation says for hours that it works.

## Open questions

None.
