---
status: proposed
---

# A conversation has a context limit of its own

## Problem

A program answers in several hundred chat rooms, one conversation for each,
all on one model with a window of 1,000,000 tokens. Most rooms should compact
at 272,000 tokens, to keep each request cheap. The room of a long research
project should go to 600,000, and a busy support room should stay at 120,000.

The program can set a limit for the model, which holds for every conversation
of the core (0293), or for a subagent profile. Neither tells one room from
another, so every room gets 272,000.

## Decision

A conversation carries a limit that the program sets, changes and clears:

```ts
const research = await core.conversations.create({ model, target, contextLimit: 600_000 })
// From the next check of each agent's history:
await research.update({ contextLimit: 120_000 })
// Back to the core's limit on the model, or else the model's window:
await research.update({ contextLimit: null })
```

The first of these that is set decides the window that Jush uses for an
agent:

1. The Context of the subagent's profile.
2. The conversation's `contextLimit`.
3. The core's limit on the model.
4. The model's window.

On a model whose window is 1,000,000, with a core's limit of 272,000:

| Conversation | Profile | The agent's window |
| --- | --- | --- |
| none | none | 272,000 |
| 600,000 | none | 600,000 |
| 600,000 | 200,000 | 200,000 |
| 2,000,000 | none | 1,000,000 |

- **More than the window.** A limit at or above the model's window means the
  full window, as the other limits do. It is stored as given, so it applies
  again when the conversation moves to a model with a larger window. The
  window is the one the provider's catalog states; no limit makes a vendor
  serve more.
- **Lowered below what the conversation holds.** Nothing fails. The next
  check, before a turn or after an answer of the model, compacts the history
  at the new threshold, and the turn goes on. A request that a running tool
  holds back goes first.
- **Subagents.** One whose profile names no Context takes the conversation's
  limit, on whatever model it runs, and so does a side question. One that
  takes its parent's model takes its parent's Context with it, as now.
- **Forks.** A fork, and a conversation an agent starts with
  `jush conversation new`, take the limit of the one they come from, as they
  take its `projectInstructions`.
- **The web app** sets no such limit and offers no control for one. The usage
  indicator of an embedded conversation reads the window in use, and follows
  a change at once.

The protocol and the record:

```rust
// web-api-protocol: CreateConversation; none when absent. At least 1.
pub context_limit: Option<u32>,
// ConversationPatch: absent leaves it, null clears it.
pub context_limit: Option<Option<u32>>,
// ConversationMetadata, which `conversation.get()` answers.
pub context_limit: Option<u32>,
```

- The conversation's record keeps it in a nullable column `context_limit`,
  added by a new step of the core's schema history after release 0.3.6551.
  A core of an earlier release opens with no conversation limited.
- `session_context_window` (`crates/shared-types/src/context_limit.rs`) takes
  the conversation's limit between the profile's and the model's. It stays
  the one place that orders them.
- The core reads the record at each check, as it reads the model's limit now,
  so a change needs no restart of a turn.
- A process older than this release refuses the field, as the protocol denies
  unknown fields. A program updates its `jush-core serve` process first.

## Spike

None run. The code already reads the window in use at each check, whatever
its size (0293), and compacts before a turn whose history is over the
threshold.

## Prior art

- Codex takes `model_context_window` and `model_auto_compact_token_limit`
  from its configuration, and holds the second to 90% of the window
  ([`openai_models.rs`](https://github.com/openai/codex/blob/main/codex-rs/protocol/src/openai_models.rs)).
  Jush likewise never goes above the window. It departs in keeping the limit
  with the conversation, because one core serves many.
- OpenCode states a model's `limit.context` in its configuration, one for
  every session on that model.

## Alternatives

- The lower of the conversation's and the core's limits: the core's limit
  would become a ceiling, and the research room could not go above it.
- One provider entry for each limit: several hundred rooms would need an
  entry for each size, each with the same key.
- The limit as an option of `run`: compaction also happens between turns,
  where no option holds.

## Open questions

None.
