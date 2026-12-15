---
status: accepted
---

# An answer to another conversation reaches the agent that wrote

Supersedes: 0088 (An agent sends a message to another conversation), the
part that says a message reaches the main agent of the conversation only,
never one of its subagents.

## Problem

In Alex's conversation *Ship the checkout*, agent 3, *Time the checkout
tests*, needs the staging server's address, which the conversation *Run
staging* knows. Agent 3 asks it:

```text
$ jush conversation send 7a2e… <<'MSG'
Which address does the staging checkout listen on?
MSG
```

The agent of *Run staging* answers as its line tells it, with `jush
conversation send` to *Ship the checkout*, which reaches that conversation's
main agent. The main agent did not ask, and either guesses that the answer
is agent 3's and sends it on, or acts on it itself; agent 3, meanwhile, has
ended its turn to wait and never hears. A brief from a subagent through
`jush conversation new` is answered the same way. Only `--wake-when-done`
brings an answer back to the subagent, and only the last one.

## Decision

`jush conversation send` takes `--agent <n>`: the message goes to that agent
of the other conversation, by the rule of 0419 (*Where a wake goes*); without
it, to the main agent, as today. The agent that receives a message from a
subagent of another conversation reads how to answer that agent.

### What the model reads

* `send`'s option: "`--agent <n>`: Send to that agent of the conversation,
  by the number its message to you gives, instead of its main agent. One
  that has ended goes on with your message."
* The line before a message from another conversation names the sender and
  the command that answers it:

  ```text
  A message from agent 3 of another conversation of the user. Follow the
  real user's task and constraints. Your answers reach that agent only by
  `jush conversation send 4c9d… --agent 3`.
  ```

  The sender's description, *Time the checkout tests*, stays in the
  message's JSON, escaped: an agent wrote it, and no agent's text reads as
  Jush's own line. A message that asks to wake its sender says instead that
  the last answer of this conversation's main agent goes back to that
  agent, and that the same command sends what it needs before then. A
  message from the main agent keeps today's line, whose command needs no
  `--agent`, except that a wake's line names the main agent's answer too,
  since a subagent may now receive it. A brief that `jush conversation new`
  sends from a subagent is such a message, so the new conversation's agent
  reads the same line.
* Any agent of the other conversation may be named, not only one that
  wrote. A subagent there still works for its parent: what it does with the
  message goes to its parent in its next report.
* A number the conversation has no agent of is refused: "conversation
  “Ship the checkout” (4c9d…) has no agent 9".
* The answer names the agent that took the message: "Sent to agent 3 of
  conversation “Ship the checkout” (4c9d…)." When agent 3 cannot go on, as
  after a stop, and the agent above it takes the message (0419), it says
  so: "Sent to the main agent of conversation “Ship the checkout” (4c9d…):
  agent 3 cannot go on, so the agent above it took the message."

### What the user sees

Nothing new. The answer shows in agent 3's transcript as a message from
*Run staging*, as one shows in the main agent's today, and the Agents
window shows agent 3 working again when the answer made it go on.

### The design to build from

* `SendArgs` gains `agent: Option<u64>`. The command finds the node of that
  number in the recipient's tree store and delivers with `AgentServer::wake`
  (0419) as a `Wake::Notice`, which holds the agent message; `--agent 0` is
  the main agent. `--wake-when-done` keeps waking the sender, whichever agent
  received the message: `pending_wakes.recipient_node` keeps the agent that
  took it, NULL for the main agent, and the wake settles at the recipient's
  first rest once that agent's path holds the message, with the main
  agent's last turn, as for any message.
* The line before the message is formatted from the sender the envelope
  already carries (`AgentMessage::sender`, its `number` and
  `conversation`), so nothing new is stored. The lines change for messages
  already in a transcript too, so a conversation that holds such a message
  reads its prompt cache only up to it once, on its first request after the
  upgrade.
* An older runner, whose `jush` has no `--agent`, sends to the main agent,
  as today.

## Spike

None: the delivery is 0419's, and the sender's number is already in every
message from another conversation.

## Prior art

* Erlang's `gen_server:call` sends the caller's address with the request,
  and the server answers that address
  ([gen_server:reply/2](https://www.erlang.org/doc/apps/stdlib/gen_server.html#reply/2)).
* Codex's `send_message` and `followup_task` name the agent they go to by
  its path
  ([multi_agents_v2](https://github.com/openai/codex/tree/main/codex-rs/core/src/tools/handlers/multi_agents_v2)).

## Alternatives

* **Send each answer to the agent whose message came last.** `send` cannot
  tell an answer from a new message, and the last sender may not be the one
  the answer is for.
* **`--reply-to <message>`.** The model would need a message's id, which it
  does not read; it reads the sender's number, which `jush conversation
  history --agent` already takes.
* **Only an agent that wrote to this conversation may be named**, which
  keeps 0088's rule that a conversation's subagents are its main agent's to
  direct. It needs a record of who wrote to whom kept for this check alone,
  while `jush conversation history --conversation` already shows every
  agent of another conversation, and the parent still hears what its
  subagent did.

## Open questions

None.
