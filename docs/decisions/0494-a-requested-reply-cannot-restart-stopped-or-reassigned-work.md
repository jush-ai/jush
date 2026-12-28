---
status: accepted
---

# A requested reply cannot restart stopped or reassigned work

Supersedes, in part: 0419 (A wake returns to the agent that asked for it)
and 0420 (An answer to another conversation reaches the agent that wrote),
where a requested reply follows a member or goes to a parent after a stop.
This narrows the wake policy left unchanged by 0477 and 0481 (Only a saved
turn can answer other work).

## Problem

A writer asks a printer for a quote with `--wake-when-done`. Alex stops the
writer. The quote arrives and starts the writer again. If a second editor
has borrowed the writer in the meantime, the writer reads the old quote as
part of the new job. Even a writer that finished normally can change jobs
before the quote arrives.

## Decision

The answer stays in the printer's history. Whether it also starts work
depends on the request that asked for it:

| Who asked | What a requested reply does |
| --- | --- |
| A top-level conversation | Follows that conversation as before. |
| A member still on that assignment | Joins it once. |
| A member that finished or failed on its own, without a new assignment | Can continue that work under the existing wake policy. |
| A member stopped or given other work in a new round | Wakes nobody. Doesn't follow a new borrower or go to a parent. |

A new dispatch counts even from the same caller. A direct new round and an
unrelated wake also count. A message added to a running assignment isn't a
new assignment. If the writer asked for several quotes, continuing for one
of those replies doesn't cancel the others. Stop cancels the remaining
requests for that work. It doesn't cancel the printer's work or prevent a
new question after Stop.

This applies to the requested reply to `conversation send` and
`conversation new`, not to a new message, an automatic report or a schedule.
The command describes that distinction. There is no new control. An answer
already taken is history, not something Stop can retract. Reuse still
shares the member's history. This isn't isolation of two transcripts.

### Delivery

Keep the existing request key, saved end, notice ID and receipt check.
Use the existing return address in the control database:

```rust
enum ReturnTo {
    Conversation(ConversationId),
    Assignment { member: ConversationId, round: u64, generation: u64 },
}
```

- A requested wake has `wake_kind = 'conversation'`, not a report. Use
  `pending_wakes.sender_round` for the round that asked. A top-level
  sender has none. Prove the sending job belongs to that round before it
  can ask for a reply. Never substitute the member's latest round for the
  job's. A late registration cannot undo a stop or a reassignment.
- The existing assignment owner orders admission, closing and reuse. Stop
  and an unrelated opening retire the old requests in the same transaction
  as the change of work. Only an opening for a verified requested reply can
  move the other requests for that assignment to its continuation. A request
  neither keeps a member busy nor creates a wait between assignments.
- A member's round can stay open after Alex stops its turn, for example
  while a child is still working. The next turn can ask a new question in
  that very round. Conversely, one assignment can span several rounds of
  replies. Neither the round number alone nor a permanent ban on replies to
  that round works. Keep one `reply_generation` on the member. Advance it
  on a new assignment or a stop of the member's own turn, not on a
  continuation for a requested reply. A stopped assignment accepts nothing.
- Record the generation with the round when a device job starts. Keep both
  on its request and on the queued reply. Even if the source and request
  have been deleted, or earlier rounds released, the current generation
  identifies the work that can still take the reply. No request needs to
  be rewritten. Use the notice ID for the turn it opens. If the opening
  commits before the first input is saved, restore that reply in the turn
  it opened, ahead of later queued messages. A failure in an earlier turn
  can't claim it. Without a committed opening, keep the usual order.
- Check eligibility before preparing files and at admission, including a
  saved notice, a retry, a deletion notice and a restart. An earlier read
  grants no right to deliver later. A queued reply is not a receipt. Keep
  its assignment with it until taken, including in a checkpoint. Discard an
  ineligible queued reply before it can start or join another turn. Never
  hold the assignment lock waiting for the model or the receipt.
- A revoked address ends delivery with a logged reason, not a forwarded
  message. A failed read keeps the request pending. An exact saved receipt
  settles it without another turn. A conflicting receipt isn't success.
- Old pages and runners need no new field. For a member's job that predates
  the upgrade, even a matching round can't rule out a stop since it began.
  Don't give it a new return address. Apply the same rule to old requests
  and queued replies. A missing round on a top-level request is normal.
  Don't change saved history.

## Spike

A delayed answer restarted a stopped member. After a new dispatch the old
answer reached the member's next model request, even when the member didn't
repeat it to the new caller. The same crossover occurred after a normal
finish. Without a new dispatch, a normal finish followed by the delayed
answer correctly started a continuation. Rejecting all late answers would
break that case. No timing threshold distinguishes them.

Stopping just the writer while it had a live child exposed both errors:
leaving the round eligible let the old quote through; closing its return
address for good rejected a new question Alex asked the writer to send.
The generation separates those requests without moving the child.

## Prior art

[Erlang's request aliases](https://github.com/erlang/otp/blob/d00e4f8db19b0d8c072969c449b52674f28551e6/lib/stdlib/src/gen.erl#L317-L320)
address the request rather than the process alone.
[Abandoning the request](https://github.com/erlang/otp/blob/d00e4f8db19b0d8c072969c449b52674f28551e6/lib/stdlib/src/gen.erl#L385-L403)
removes the monitor.
[The NATS Go client](https://github.com/nats-io/nats.go/blob/bb9a25c942474374633a637d20d6399785a647e8/nats.go#L5075-L5101)
uses a response token and removes the matching entry. Jush must persist
eligibility across restarts and cannot guess from a single remaining
recipient when the address is missing.

## Alternatives

- **Always answer the nearest original caller.** A new turn after Stop is
  surprising, and an explicit request isn't the caller's automatic report.
- **Require the sender to stay running.** A member could no longer end its
  turn to wait for an answer. Keeping the round busy instead would prevent
  reuse and introduce waits between unrelated conversations.

## Open questions

None.
