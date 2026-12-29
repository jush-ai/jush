---
status: accepted
---

# Responses keeps the task deadline and a reusable prompt across tool calls

Supersedes: 0405 (Persistent mode uses a separated reasoning choice, append-only
turn budgets, and cache-preserving effort updates), only the restriction to
Codex subscriptions. Narrows 0401 (sibling cache affinity) for compatible
API gateways, not for subscriptions or first-party APIs.

## Problem

Alex can run a long task on Astra with a subscription but can't choose
Persistent with an OpenAI key. Sending the subscription request to the public
API wouldn't fix that: it needs a hosted clock, not a fixed effort. Some
compatible endpoints take the subscription request and reject the clock.
A second problem shows up on long tasks: the same system prompt and unchanged
reasoning history can cost uncached input tokens on every tool call. Setting
a fixed session header can restore cache reads, but then the gateway may
queue unrelated conversations as one session.

## Decision

Use the existing reasoning picker and per-turn budget. Offer Persistent on
OpenAI's GPT-6.3 Astra and its dated snapshots. In a manual Responses catalog,
the operator chooses the model's capabilities as for other efforts.

```text
Thinking     [ Low ] [ Medium ] [ High ] [ Extra High ]   [ Persistent ]
```

The Responses provider chooses the wire format, not the page or the agent:

- Send `reasoning.experimental.persistent.deadline: "24h"`, no effort, and
  the hosted `clock` tool. Repeat those settings on tool continuations. Never
  renew the deadline to get past an error. Keep timing items and assistant
  phases in the provider's transcript entries, not as tools for Jush to run.
  Replay them in order with encrypted reasoning on a full resend. Keep the
  active deadline when Jush summarizes an ongoing turn. Record it as soon
  as the completed item arrives, on the input the response follows, not on
  speculative output that a retry or audio eviction may discard. A vendor
  can mark a private transcript entry as state for one input turn. Resume
  continues that turn even when a partial answer gave the action a new ID.
  After a final answer the entries are history, not active state. A new
  task doesn't inherit a failed or stopped task's deadline. A summary
  carries the last such entry per owner for the ongoing turn, including
  for a borrowed provider. The transcript doesn't interpret the payload.
- For a compatible endpoint, check its model list on first use of Persistent.
  Only a matching Codex model declaration with Persistent and a 24-hour turn
  budget selects the subscription encoding (`effort: "disabled"` and Jush's
  existing developer instructions). A missing declaration means the public
  protocol. Keep the choice for the turn, even if a failed lookup succeeds
  later. No host list, speculative inference or fallback to a fixed effort.
- Put reusable guidance first in `input` as a developer message on GPT-6.2
  and later. Don't drop reasoning to improve cache hits.
- On a compatible gateway, use each agent's own session for routing. Send
  it as `session-id` and `prompt_cache_key` for Responses (HTTP and the
  WebSocket handshake), or `X-Claude-Code-Session-Id` for Messages. Keep
  the existing affinity of a side question with its conversation. The
  headers the operator sets still win, including a fixed value or the
  `{conversation}` placeholder (0211). Never rewrite a saved header.
- When a protocol or catalog change removes Persistent, show the saved
  choice as unavailable. Selecting the model again takes its current
  default, even when it has no reasoning menu. Don't change a running
  request's effort on the user's behalf.

There is no new setting or stored credential. Existing manual catalogs opt in
by adding the effort. Old transcripts have no timing entries. A fixed effort,
a summary, and a different model don't inherit a hosted deadline. Other APIs
and the subscription's effort updates keep their protocols.

## Spike

The public endpoint streamed an activated deadline before a billing refusal;
that verifies activation, not completion. A compatible endpoint rejected the
clock but advertised the Codex budget and completed a function round trip
with the subscription encoding.

With synthetic requests, repeating a long top-level instruction got no cache
reads. Moving it to the first developer message reused almost the whole input.
Alternating the session header on identical continuations with encrypted
reasoning produced hits with it and misses without it. Five successive tool
continuations with the header all reused the prefix. That shows a routing
requirement at one endpoint, not how it routes internally or a guaranteed hit.

A local endpoint waited for two simultaneous requests before answering either.
It saw independent session IDs for conversations and sibling agents on HTTP,
WebSocket, and Messages, and the parent's ID for a side question. Two concurrent
conversations on each live route reused about 99% of the next input, but first
output still took tens of seconds. The Messages route rewrote the header, so
only the local check establishes which value Jush sends. A cache hit doesn't
establish that a gateway ran the requests in parallel.

## Prior art

The [OpenAI Python SDK](https://github.com/openai/openai-python/blob/bf69c6d0b4cd2891da381c2caff3f16048f998b3/src/openai/types/shared_params/reasoning.py)
models persistent reasoning separately from effort and its
[input types](https://github.com/openai/openai-python/blob/bf69c6d0b4cd2891da381c2caff3f16048f998b3/src/openai/types/responses/response_input_param.py)
include the hosted timing items. Follow OpenAI's
[stateless replay](https://developers.openai.com/api/docs/guides/persistent-reasoning)
and [cache guidance](https://developers.openai.com/api/docs/guides/prompt-caching).
[Codex](https://github.com/openai/codex/blob/cfbdbdcc4a6308425c91e70d30fca332f1bdd530/codex-rs/core/src/context/world_state/persistent_mode.rs)
tracks a budget in developer context. Jush keeps that context for both wires,
but only the public protocol uses a hosted clock.

[Claude Code's gateway headers](https://code.claude.com/docs/en/llm-gateway-protocol#request-headers)
name the session and the subagent separately. Jush subagents are independent
conversations. Give each its own session even on gateways that route only by
that header. This doesn't change a gateway's account-wide limits.

## Alternatives

A second picker would ask the user to identify the backend behind a gateway.
Retrying a failed generation with another format risks doing work twice and
hides unrelated errors. Stored responses would make replay depend on the
vendor retaining the conversation.

## Open questions

None.
